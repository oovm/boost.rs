//! Shot revision contract: stable targets, scoped edits and change footprint.
//!
//! The production book already keeps every entity on a stable handle. This
//! module fixes the remaining revision rules for P1-E:
//!
//! - A modification names a target by its **identity** (shot / node /
//!   component / asset handle). It never references a shot or node by its
//!   position in a `Vec`, so deleting an earlier shot cannot re-link the rest
//!   by array index.
//! - A single edit describes itself by target, property, local time window and
//!   the source version it was authored against. The Cut timeline owns the
//!   absolute scene `start`; the MV side owns its beat-to-frame mapping. The
//!   core stores no second positional index shared between the two hosts.
//! - A local edit is scoped to one placement unless it targets the shared
//!   source. A change to a shared source invalidates every placement that
//!   references it, across both versions of the work.
//!
//! The footprint reported here is a dependency and sampling analysis over the
//! IR. The actual renderer reuse, re-encode and container repack decisions
//! stay downstream; this module never claims a frame was recomputed that the
//! renderer did not revisit.

use std::collections::{HashMap, HashSet};

use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::production::{AssetId, CueId, Production, ShotId};
use crate::scene::{Item, Node, NodeId};

/// Stable identity an edit points at.
///
/// Variants carry the handle the target was authored under; a missing target
/// is a validation error, never a silent fallback to the first entry in a
/// list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum EditTarget {
    /// One production shot by its stable handle.
    Shot {
        /// Shot handle.
        shot: ShotId,
    },
    /// One node inside a scene, addressed by scene id and node id.
    Node {
        /// Scene id the node lives in.
        scene: String,
        /// Node handle.
        node: NodeId,
    },
    /// One reusable component definition.
    Component {
        /// Component handle.
        component: NodeId,
    },
    /// One referenced asset by its stable handle.
    Asset {
        /// Asset handle.
        asset: AssetId,
    },
}

/// Where a single local modification is allowed to reach.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum EditScope {
    /// Only this one placement (use). A placement-scoped edit never reaches
    /// the shared source or any other placement: the "spatter" touches a
    /// single breach, not every jump.
    Placement {
        /// Stable handle of the placement this edit is confined to.
        r#use: String,
    },
    /// The shared source definition: every placement referencing it follows
    /// the change.
    Source,
}

/// One recorded revision: target, property, local time window and source
/// version.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevisionEntry {
    /// Stable handle of this revision, used to undo or revert it.
    pub id: String,
    /// What the edit writes to.
    pub target: EditTarget,
    /// Property slot written, e.g. `color`, `content`, `window`.
    pub property: String,
    /// Shot-local half-open frame range this edit applies to, `[start, end)`.
    pub local: [u32; 2],
    /// Source revision or digest the edit was authored against.
    pub source: String,
    /// How far the edit is allowed to reach.
    pub scope: EditScope,
}

/// One place a referenced file is consumed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AssetUser {
    /// Stable handle of the referenced asset.
    pub asset: AssetId,
    /// Shot the reference belongs to, when the scene is mapped to a shot.
    pub shot: Option<ShotId>,
    /// Node handle that carries the source, when the node has an identity.
    pub node: Option<NodeId>,
    /// Source-bearing slot, e.g. `image` or `video`.
    pub role: String,
    /// Absolute project half-open window, `[start, end)`.
    pub window: [u32; 2],
}

/// What a change forces the chain to revisit.
///
/// All frame intervals are absolute project frames, half-open. The report lists
/// shots by handle; it never orders them by a vector position.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct Footprint {
    /// Shots the change touches, by stable handle.
    pub shots: Vec<ShotId>,
    /// Absolute half-open intervals whose samples depend on the changed
    /// source and must be recomputed.
    pub recompute: Vec<[u32; 2]>,
    /// Absolute half-open interval that must be re-encoded, expanded by the
    /// transition, matte and trail sampling windows around the recompute set.
    pub reencode: [u32; 2],
    /// Whether the container must be resealed because the shot sequence or
    /// duration changed (a property/content edit leaves this `false`).
    pub remux: bool,
}

impl Production {
    /// Validates one recorded revision against the book.
    ///
    /// The target must resolve by identity, the local range must be a
    /// non-empty window inside the owning scene, and a placement scope must
    /// name a concrete use. A missing target, an empty property/source or an
    /// out-of-window range is an explicit error instead of a silently dropped
    /// edit.
    ///
    /// # Errors
    /// Reports every contract violation as an `invalid_input` message.
    pub fn validate_revision(&self, entry: &RevisionEntry) -> Result<(), Error> {
        let mut problems = Vec::new();
        if entry.id.trim().is_empty() {
            problems.push("revision id must not be empty".to_owned());
        }
        if entry.property.trim().is_empty() {
            problems.push(format!("revision `{}` has no property", entry.id));
        }
        if entry.source.trim().is_empty() {
            problems.push(format!("revision `{}` has no source version", entry.id));
        }
        let [local_start, local_end] = entry.local;
        if local_start >= local_end {
            problems.push(format!("revision `{}` has an empty local range {:?}", entry.id, entry.local));
        }

        match &entry.target {
            EditTarget::Shot { shot } => match self.shots.iter().find(|candidate| &candidate.id == shot) {
                Some(shot_entry) => {
                    let Some(scene_entry) = self.scene_by_id(&shot_entry.scene) else {
                        problems.push(format!("shot `{shot}` references unknown scene `{}`", shot_entry.scene));
                        return Err(Error::invalid_input(problems.join("; ")));
                    };
                    if local_end > scene_entry.duration {
                        problems.push(format!(
                            "revision `{}` ends at local frame {local_end} but shot `{shot}` covers {} frames",
                            entry.id, scene_entry.duration
                        ));
                    }
                }
                None => problems.push(format!("revision `{}` targets unknown shot `{shot}`", entry.id)),
            },
            EditTarget::Node { scene, node } => {
                let Some(scene_entry) = self.scene_by_id(scene) else {
                    problems.push(format!("revision `{}` targets unknown scene `{scene}`", entry.id));
                    return Err(Error::invalid_input(problems.join("; ")));
                };
                let present = scene_entry.items.iter().any(|item| item.id.as_ref() == Some(node));
                if !present {
                    problems.push(format!("revision `{}` targets unknown node `{node}` in scene `{scene}`", entry.id));
                }
                if local_end > scene_entry.duration {
                    problems.push(format!(
                        "revision `{}` ends at local frame {local_end} but scene `{scene}` covers {} frames",
                        entry.id, scene_entry.duration
                    ));
                }
            }
            EditTarget::Component { component } => {
                let present = self
                    .project
                    .components
                    .iter()
                    .any(|definition| &definition.id == component);
                if !present {
                    problems.push(format!("revision `{}` targets unknown component `{component}`", entry.id));
                }
            }
            EditTarget::Asset { asset } => {
                let present = self.assets.iter().any(|entry| &entry.id == asset);
                if !present {
                    problems.push(format!("revision `{}` targets unknown asset `{asset}`", entry.id));
                }
            }
        }

        if let EditScope::Placement { r#use } = &entry.scope
            && r#use.trim().is_empty()
        {
            problems.push(format!("revision `{}` placement scope needs a use id", entry.id));
        }

        if problems.is_empty() {
            Ok(())
        } else {
            Err(Error::invalid_input(problems.join("; ")))
        }
    }

    /// Finds a scene by its stable id.
    pub fn scene_by_id(&self, id: &str) -> Option<&crate::scene::Scene> {
        self.project.scenes.iter().find(|scene| scene.id.as_deref() == Some(id))
    }

    /// Every asset reference in the book, resolved by asset id.
    ///
    /// References are collected from scene nodes and component definitions,
    /// walking nested layers and matte groups. A source that a component uses
    /// is reported once per placement that instantiates it is resolved
    /// downstream; at this layer the component's own source references are
    /// listed under no shot.
    #[must_use]
    pub fn asset_users(&self) -> Vec<AssetUser> {
        let by_path: HashMap<&str, &AssetId> =
            self.assets.iter().map(|asset| (asset.path.as_str(), &asset.id)).collect();
        let mut users = Vec::new();

        for scene in &self.project.scenes {
            let shot = self.shots.iter().find(|shot| shot.scene == scene.id.clone().unwrap_or_default()).map(|shot| &shot.id);
            let absolute = scene.start;
            collect_node_users(scene.items.iter(), absolute, shot, &by_path, &mut users);
        }

        for component in &self.project.components {
            collect_node_users(component.items.iter(), 0, None, &by_path, &mut users);
        }

        users
    }

    /// References to one asset, by stable handle.
    #[must_use]
    pub fn asset_users_for(&self, asset: &AssetId) -> Vec<AssetUser> {
        self.asset_users().into_iter().filter(|user| &user.asset == asset).collect()
    }

    /// References whose recorded asset digest no longer matches the current
    /// one.
    ///
    /// A shared source that changed returns every placement that references it
    /// as stale: the invalidation is not scoped to one shot or one version,
    /// because both versions read the same file through the same handle.
    ///
    /// `current` maps an asset id to the digest measured on disk now. An
    /// asset absent from the map is treated as unknown and its references are
    /// reported stale rather than assumed fresh.
    #[must_use]
    pub fn stale_asset_users(&self, current: &HashMap<AssetId, String>) -> Vec<AssetUser> {
        let recorded: HashMap<&AssetId, &str> = self.assets.iter().map(|asset| (&asset.id, asset.digest.as_str())).collect();
        self.asset_users()
            .into_iter()
            .filter(|user| {
                let Some(recorded) = recorded.get(&user.asset) else { return true };
                match current.get(&user.asset) {
                    Some(now) => now != *recorded,
                    None => true,
                }
            })
            .collect()
    }

    /// Removes one shot and the cues that belong to it, by stable handle.
    ///
    /// Other shots, panels and cues keep their handles and references. The
    /// removed shot's handle is never reassigned to a remaining entry, so an
    /// old reference to it fails validation instead of silently pointing at
    /// the shot that shifted up in the list.
    ///
    /// # Errors
    /// The shot is absent from the book.
    pub fn remove_shot(&mut self, shot: &ShotId) -> Result<RemovedShot, Error> {
        if !self.shots.iter().any(|entry| &entry.id == shot) {
            return Err(Error::invalid_input(format!("cannot remove unknown shot `{shot}`")));
        }
        self.shots.retain(|entry| &entry.id != shot);
        let removed_cues: Vec<CueId> = self.cues.iter().filter(|cue| &cue.shot == shot).map(|cue| cue.id.clone()).collect();
        self.cues.retain(|cue| &cue.shot != shot);
        Ok(RemovedShot { shot: shot.clone(), cues: removed_cues })
    }

    /// Footprint of a set of affected shots, expanded for transition, matte
    /// and trail sampling.
    ///
    /// `margin` is the sampling frame count added on both sides of each
    /// affected window (the incoming transition overlap plus the fade trail).
    /// It is clamped to the project duration. A content/property edit leaves
    /// [`Footprint::remux`] `false`; callers that changed the shot sequence
    /// set it themselves.
    #[must_use]
    pub fn footprint_for_shots(&self, shots: &[ShotId], margin: u32) -> Footprint {
        let mut affected: HashSet<&ShotId> = HashSet::new();
        let mut recompute: Vec<[u32; 2]> = Vec::new();
        let mut lo: Option<u32> = None;
        let mut hi: Option<u32> = None;

        for shot in shots {
            let Some(entry) = self.shots.iter().find(|entry| &entry.id == shot) else { continue };
            let Some(scene) = self.scene_by_id(&entry.scene) else { continue };
            let start = scene.start;
            let end = start.saturating_add(scene.duration);
            affected.insert(shot);
            recompute.push([start, end]);
            lo = Some(lo.map_or(start, |value: u32| value.min(start)));
            hi = Some(hi.map_or(end, |value: u32| value.max(end)));
        }

        recompute.sort_unstable();
        let reencode = match (lo, hi) {
            (Some(lo), Some(hi)) => {
                let lo = lo.saturating_sub(margin);
                let hi = hi.saturating_add(margin).min(self.project.duration_frames);
                [lo, hi]
            }
            (None, None) | (None, Some(_)) | (Some(_), None) => [0, 0],
        };

        Footprint {
            shots: affected.iter().map(|id| (*id).clone()).collect(),
            recompute,
            reencode,
            remux: false,
        }
    }

    /// Footprint of one revision against the book.
    ///
    /// A shot/node/component edit touches the owning shot; an asset edit
    /// touches every shot referencing that asset. A placement-scoped edit
    /// still recomputes that one placement's shot; it does not reach the
    /// shared source or other placements.
    #[must_use]
    pub fn footprint_for_revision(&self, entry: &RevisionEntry) -> Footprint {
        let margin = self.transition_margin();
        match &entry.target {
            EditTarget::Shot { shot } => self.footprint_for_shots(&[shot.clone()], margin),
            EditTarget::Node { scene, node: _ } => {
                let Some(shot) = self.shots.iter().find(|shot| shot.scene == *scene).map(|shot| shot.id.clone()) else {
                    return Footprint::default();
                };
                self.footprint_for_shots(&[shot], margin)
            }
            EditTarget::Component { component } => {
                // A shared definition change reaches every shot that places it.
                let users: Vec<ShotId> = self
                    .shots
                    .iter()
                    .filter(|shot| self.component_used_by_shot(shot, component))
                    .map(|shot| shot.id.clone())
                    .collect();
                self.footprint_for_shots(&users, margin)
            }
            EditTarget::Asset { asset } => {
                let users = self.asset_users_for(asset);
                let shots: Vec<ShotId> = users.iter().filter_map(|user| user.shot.clone()).collect();
                self.footprint_for_shots(&shots, margin)
            }
        }
    }

    /// The transition/trail sampling margin in frames: the longest incoming
    /// transition overlap declared on the project's scenes.
    fn transition_margin(&self) -> u32 {
        self.project
            .scenes
            .iter()
            .filter_map(|scene| scene.transition.as_ref())
            .map(|transition| transition.frames)
            .max()
            .unwrap_or(0)
    }

    /// Whether a shot's scene places the given component directly or through
    /// a nested group.
    fn component_used_by_shot(&self, shot: &crate::production::Shot, component: &NodeId) -> bool {
        let Some(scene) = self.scene_by_id(&shot.scene) else { return false };
        scene.items.iter().any(|node| node_uses_component(node, component))
    }
}

/// Result of removing one shot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RemovedShot {
    /// Handle of the removed shot.
    pub shot: ShotId,
    /// Handles of the cues removed with it.
    pub cues: Vec<CueId>,
}

fn collect_node_users<'a>(
    nodes: impl Iterator<Item = &'a Node>,
    absolute: u32,
    shot: Option<&ShotId>,
    by_path: &HashMap<&str, &AssetId>,
    users: &mut Vec<AssetUser>,
) {
    for node in nodes {
        let (at, dur) = node.item.window();
        let window = [absolute.saturating_add(at), absolute.saturating_add(at).saturating_add(dur)];
        match &node.item {
            Item::Image { src, .. } | Item::Video { src, .. } => {
                if let Some(asset) = by_path.get(src.as_str()) {
                    users.push(AssetUser {
                        asset: (*asset).clone(),
                        shot: shot.cloned(),
                        node: node.id.clone(),
                        role: if matches!(node.item, Item::Image { .. }) { "image" } else { "video" }.to_owned(),
                        window,
                    });
                }
            }
            _ => {}
        }
        collect_node_users(node.item.children(), absolute, shot, by_path, users);
    }
}

fn node_uses_component(node: &Node, component: &NodeId) -> bool {
    match &node.item {
        Item::Instance { component: id, .. } => id == component,
        _ => node.item.children().any(|child| node_uses_component(child, component)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssetId, CueId, EditScope, EditTarget, NodeId, Production, RevisionEntry, ShotId};
    use serde_json::json;

    /// Two shots sharing one whale image, plus a cue on each shot.
    fn shared_book() -> Production {
        serde_json::from_value(json!({
            "project": {
                "width": 64, "height": 64, "fps": 24, "duration_frames": 48,
                "scenes": [
                    {
                        "id": "a", "start": 0, "duration": 24,
                        "items": [{
                            "kind": "image", "id": "whale-1", "at": 0, "dur": 24,
                            "src": "whale.png", "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
                        }]
                    },
                    {
                        "id": "b", "start": 20, "duration": 24,
                        "transition": { "kind": "crossfade", "frames": 4 },
                        "items": [{
                            "kind": "image", "id": "whale-2", "at": 0, "dur": 24,
                            "src": "whale.png", "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
                        }]
                    }
                ],
                "components": [
                    {
                        "id": "whale-comp",
                        "items": [{
                            "kind": "image", "at": 0, "dur": 24,
                            "src": "whale.png", "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
                        }]
                    }
                ]
            },
            "assets": [
                { "id": "whale", "path": "whale.png", "kind": "image", "digest": "old", "source": { "kind": "file" } }
            ],
            "shots": [
                { "id": "s1", "scene": "a" },
                { "id": "s2", "scene": "b" }
            ],
            "cues": [
                { "id": "c1", "shot": "s1", "range": [0, 24], "text": "第一跃", "timing": { "kind": "estimated" } },
                { "id": "c2", "shot": "s2", "range": [0, 24], "text": "第二跃", "timing": { "kind": "estimated" } }
            ]
        }))
        .unwrap()
    }

    fn revision(target: EditTarget, scope: EditScope, local: [u32; 2]) -> RevisionEntry {
        RevisionEntry {
            id: "r1".to_owned(),
            target,
            property: "color".to_owned(),
            local,
            source: "old".to_owned(),
            scope,
        }
    }

    #[test]
    fn placement_edit_reaches_one_shot_only() {
        let book = shared_book();
        let entry = revision(
            EditTarget::Shot { shot: ShotId::new("s1").unwrap() },
            EditScope::Placement { r#use: "use-s1".to_owned() },
            [0, 12],
        );
        book.validate_revision(&entry).unwrap();
        let footprint = book.footprint_for_revision(&entry);
        assert_eq!(footprint.shots, vec![ShotId::new("s1").unwrap()]);
        assert_eq!(footprint.reencode, [0, 28]);
        assert!(!footprint.remux);
    }

    #[test]
    fn shared_source_change_flags_every_reference() {
        let book = shared_book();
        let whale = AssetId::new("whale").unwrap();
        let users = book.asset_users_for(&whale);
        // Both placements read the shared whale image, and the component
        // definition carries its own source reference.
        assert_eq!(users.len(), 3);
        let shots: Vec<_> = users.iter().filter_map(|user| user.shot.clone()).collect();
        assert_eq!(shots, vec![ShotId::new("s1").unwrap(), ShotId::new("s2").unwrap()]);

        // The shared file changed on disk: every reference goes stale, both
        // placements and the component definition, not just the shot edited.
        let mut current = std::collections::HashMap::new();
        current.insert(whale.clone(), "new".to_owned());
        let stale = book.stale_asset_users(&current);
        assert_eq!(stale.len(), 3);
        let footprint = book.footprint_for_revision(&revision(
            EditTarget::Asset { asset: whale },
            EditScope::Source,
            [0, 24],
        ));
        assert_eq!(footprint.shots.len(), 2);
    }

    #[test]
    fn deleting_first_shot_keeps_other_handles() {
        let mut book = shared_book();
        let removed = book.remove_shot(&ShotId::new("s1").unwrap()).unwrap();
        assert_eq!(removed.shot, ShotId::new("s1").unwrap());
        assert_eq!(removed.cues, vec![CueId::new("c1").unwrap()]);

        // Remaining shots and cues keep their ids; nothing shifted up by index.
        let shots: Vec<_> = book.shots.iter().map(|shot| shot.id.as_str().to_owned()).collect();
        assert_eq!(shots, vec!["s2"]);
        let cues: Vec<_> = book.cues.iter().map(|cue| cue.id.as_str().to_owned()).collect();
        assert_eq!(cues, vec!["c2"]);

        // The old handle fails validation instead of pointing at s2.
        let entry = revision(
            EditTarget::Shot { shot: ShotId::new("s1").unwrap() },
            EditScope::Source,
            [0, 24],
        );
        assert!(book.validate_revision(&entry).is_err());
    }

    #[test]
    fn unknown_target_empty_property_and_bad_range_are_rejected() {
        let book = shared_book();

        let unknown = revision(
            EditTarget::Shot { shot: ShotId::new("nope").unwrap() },
            EditScope::Source,
            [0, 24],
        );
        assert!(book.validate_revision(&unknown).is_err());

        let mut empty_property = revision(
            EditTarget::Shot { shot: ShotId::new("s1").unwrap() },
            EditScope::Source,
            [0, 24],
        );
        empty_property.property = String::new();
        assert!(book.validate_revision(&empty_property).is_err());

        let bad_range = revision(
            EditTarget::Shot { shot: ShotId::new("s1").unwrap() },
            EditScope::Source,
            [24, 24],
        );
        assert!(book.validate_revision(&bad_range).is_err());

        let empty_use = revision(
            EditTarget::Shot { shot: ShotId::new("s1").unwrap() },
            EditScope::Placement { r#use: String::new() },
            [0, 12],
        );
        assert!(book.validate_revision(&empty_use).is_err());
    }

    #[test]
    fn component_edit_resolves_placements_downstream() {
        let book = shared_book();
        let entry = revision(
            EditTarget::Component { component: NodeId::new("whale-comp").unwrap() },
            EditScope::Source,
            [0, 24],
        );
        book.validate_revision(&entry).unwrap();
        // The component itself carries the source; its placements are resolved
        // downstream, so the component edit reports the component's own users.
        let footprint = book.footprint_for_revision(&entry);
        assert!(footprint.shots.is_empty());
    }

    #[test]
    fn footprint_expands_by_transition_margin() {
        let book = shared_book();
        let footprint = book.footprint_for_shots(&[ShotId::new("s1").unwrap()], 4);
        // Recompute the shot's own window; re-encode expands four frames on each
        // side for the incoming crossfade, clamped to the project start.
        assert_eq!(footprint.recompute, vec![[0, 24]]);
        assert_eq!(footprint.reencode, [0, 28]);
    }
}
