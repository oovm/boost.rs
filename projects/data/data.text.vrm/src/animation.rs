//! The VRM Animation 1.0 node map; sample data stays with core glTF.
use std::collections::{BTreeMap, BTreeSet};

use data_text_json::{JsonValueNode, parse};
use media_types::Error;

/// Source node roles in one VRM Animation 1.0 container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VrmAnimation {
    /// Canonical human bone name to source glTF node index.
    pub bones: BTreeMap<String, usize>,
    /// VRM expression name and whether it comes from the preset group.
    pub expressions: BTreeMap<usize, (String, bool)>,
    /// Node whose local rotation drives gaze.
    pub look_at: Option<usize>,
}

/// Reads the extension from the GLB JSON, leaving range validation against the carrier to its consumer.
pub fn import_vrm_animation(json: &str) -> Result<VrmAnimation, Error> {
    let invalid = |what: &str| Error::invalid_input(format!("VRMA: {what}"));
    let parsed = parse(json).map_err(|error| Error::invalid_input(format!("VRMA JSON: {error}")))?;
    let ext =
        parsed.get("extensions").and_then(|v| v.get("VRMC_vrm_animation")).ok_or_else(|| invalid("missing VRMC_vrm_animation extension"))?;
    if ext.get("specVersion").and_then(JsonValueNode::as_str) != Some("1.0") {
        return Err(Error::unsupported("VRMA: expected specVersion 1.0"));
    }
    let node = |v: &JsonValueNode| {
        v.get("node").and_then(JsonValueNode::as_i128).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| invalid("invalid node mapping"))
    };
    let mut claimed = BTreeSet::new();
    let mut bones = BTreeMap::new();
    let mut expressions = BTreeMap::new();
    if let Some(human) = ext.get("humanoid") {
        let fields =
            &human.get("humanBones").and_then(JsonValueNode::as_object).ok_or_else(|| invalid("expected humanoid.humanBones object"))?.fields;
        for f in fields {
            let n = node(&f.value)?;
            if !claimed.insert(n) || bones.insert(f.name.value.clone(), n).is_some() {
                return Err(invalid("duplicate humanoid name or node"));
            }
        }
    }
    if let Some(groups) = ext.get("expressions") {
        if groups.as_object().is_none() {
            return Err(invalid("expected expressions object"));
        }
        let mut names = BTreeSet::new();
        for kind in ["preset", "custom"] {
            let Some(group) = groups.get(kind)
            else {
                continue;
            };
            for f in &group.as_object().ok_or_else(|| invalid("expected expression group object"))?.fields {
                let n = node(&f.value)?;
                if !claimed.insert(n) || !names.insert(f.name.value.clone()) {
                    return Err(invalid("duplicate expression name or node"));
                }
                expressions.insert(n, (f.name.value.clone(), kind == "preset"));
            }
        }
    }
    let look_at = match ext.get("lookAt") {
        Some(value) if value.as_object().is_none() => return Err(invalid("expected lookAt object")),
        Some(value) if value.get("node").is_some() => Some(node(value)?),
        _ => None,
    };
    if look_at.is_some_and(|n| !claimed.insert(n)) {
        return Err(invalid("lookAt shares another role's node"));
    }
    Ok(VrmAnimation { bones, expressions, look_at })
}
