//! Modular assembly on top of [`MeshDocument`]: reusable definitions with
//! typed connection ports, placed uses with stable `useId`s, parent paths and
//! optional placeholder boxes.
//!
//! Every change goes through [`Assembly::apply`]: a batch of [`AssemblyOp`]s
//! validated against an expected revision on a copy of the state. A stale
//! revision, a mistyped port, a parent cycle, an overlapping placeholder or a
//! reference to an outdated definition revision rejects the whole batch with
//! nothing written. Undo and redo restore a previous state in one step.
//!
//! The mesh document keeps owning geometry, materials and object identities;
//! this layer only adds the assembly relations around them.

use std::collections::BTreeMap;

use geometry::{Aabb3, Affine3, Vec3};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::document::{DefinitionId, MeshDocument, ObjectId};
use crate::Mesh;

/// One connection port on a definition: a typed frame in definition space.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PortDef {
    /// Port name, unique within the definition.
    pub name: String,
    /// Port kind; only two ports of the same kind can be attached.
    pub kind: String,
    /// Port frame in definition space (millimetres).
    pub local: Affine3,
}

/// A local occupancy box reserving space for a use (millimetres).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PlaceholderBox {
    /// Minimum corner in the use's local frame.
    pub min: Vec3,
    /// Maximum corner in the use's local frame.
    pub max: Vec3,
}

impl PlaceholderBox {
    fn aabb(&self) -> Option<Aabb3> {
        if self.min.iter().zip(self.max.iter()).all(|(min, max)| min.is_finite() && max.is_finite() && min <= max) {
            Some(Aabb3::from_points(&[self.min, self.max]))
        }
        else {
            None
        }
    }
}

/// How a child use attaches to its parent: one parent port and one own port.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    /// Port name on the parent's definition.
    pub parent_port: String,
    /// Port name on the child's own definition.
    pub own_port: String,
}

/// One placed use of a definition.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UseRecord {
    /// Stable use identity.
    pub use_id: String,
    /// Object that carries this use in the mesh document.
    pub object: ObjectId,
    /// Definition drawn by this use.
    pub definition: DefinitionId,
    /// Definition revision this use was attached against.
    pub definition_revision: u32,
    /// Parent use, when attached.
    pub parent: Option<String>,
    /// The port pair the attachment went through.
    pub attachment: Option<Attachment>,
    /// Local transform relative to the parent (or to the world for a root);
    /// derived from the port pair when attached.
    pub local: Affine3,
    /// Optional reserved space, separate from the rendered mesh.
    pub placeholder: Option<PlaceholderBox>,
    /// Collision proxy box, also separate from the rendered mesh and from
    /// `placeholder`.
    #[serde(default)]
    pub collision: Option<PlaceholderBox>,
}

/// One operation inside an atomic assembly batch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum AssemblyOp {
    /// Register a new definition from a mesh and its ports.
    AddDefinition {
        /// Definition name, unique in the document.
        name: String,
        /// Local geometry, millimetres.
        mesh: Mesh,
        /// Connection ports.
        #[serde(default)]
        ports: Vec<PortDef>,
    },
    /// Register a new definition built from a parameterised part (box,
    /// cylinder or ring) instead of an authored mesh.
    AddShapeDefinition {
        /// Definition name, unique in the document.
        name: String,
        /// Part parameters; the mesh is rebuilt from them.
        shape: crate::ParametricShape,
        /// Connection ports.
        #[serde(default)]
        ports: Vec<PortDef>,
    },
    /// Add a document-level material slot that overrides can point at.
    AddMaterial {
        /// Unique material name.
        name: String,
        /// `#rgb`, `#rrggbb` or `#rrggbbaa`.
        color: String,
    },
    /// Replace a definition's mesh; its revision bumps and uses keep their
    /// identity. Overrides stay; source edits reach every use sharing it.
    SetDefinitionMesh {
        /// Definition to edit.
        definition: DefinitionId,
        /// New local geometry.
        mesh: Mesh,
    },
    /// Place a new use of a definition.
    AddUse {
        /// Stable use identity.
        use_id: String,
        /// Definition to place.
        definition: DefinitionId,
        /// Parent use when attached; omitted for a root.
        #[serde(default)]
        parent: Option<String>,
        /// Port pair when attached; the local transform is derived from it.
        #[serde(default)]
        attachment: Option<Attachment>,
        /// Local transform for a root (or for an attached use, must be identity).
        #[serde(default)]
        local: Affine3,
        /// Reserved occupancy box, checked for overlaps with same-parent siblings.
        #[serde(default)]
        placeholder: Option<PlaceholderBox>,
        /// Collision proxy box, kept apart from occupancy and from the rendered mesh.
        #[serde(default)]
        collision: Option<PlaceholderBox>,
    },
    /// Replace one use's collision proxy; `None` removes it.
    SetCollision {
        /// Use to edit.
        use_id: String,
        /// New collision proxy box.
        #[serde(default)]
        collision: Option<PlaceholderBox>,
    },
    /// Move or rotate a root use (or re-seat an attached use's local frame).
    SetUseLocal {
        /// Use to move.
        use_id: String,
        /// New local transform.
        local: Affine3,
    },
    /// Override one material slot of one use only, or clear the override.
    SetMaterialOverride {
        /// Use to edit.
        use_id: String,
        /// Definition-side material slot.
        slot: u16,
        /// Replacement document material slot; `None` clears the override.
        material: Option<u16>,
        /// Definition revision this edit was authored against.
        expected_definition_revision: u32,
    },
    /// Remove a use; uses still attached to it are refused.
    RemoveUse {
        /// Use to remove.
        use_id: String,
    },
}

/// Identities created by one operation.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpOutcome {
    /// Definition created, if any.
    pub definition: Option<DefinitionId>,
    /// Object created, if any.
    pub object: Option<ObjectId>,
    /// Material slot created, if any.
    #[serde(default)]
    pub material: Option<u16>,
}

/// What a committed batch produced.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// Revision before the batch.
    pub revision_before: u32,
    /// Revision after the batch.
    pub revision_after: u32,
    /// One outcome per operation, in order.
    pub outcomes: Vec<OpOutcome>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
struct AssemblyState {
    document: MeshDocument,
    revision: u32,
    ports: BTreeMap<DefinitionId, Vec<PortDef>>,
    definition_revisions: BTreeMap<DefinitionId, u32>,
    uses: BTreeMap<String, UseRecord>,
}

/// A resident assembly: a mesh document plus ports, uses, revisions and history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assembly {
    state: AssemblyState,
    #[serde(skip)]
    undo_stack: Vec<AssemblyState>,
    #[serde(skip)]
    redo_stack: Vec<AssemblyState>,
}

impl Default for Assembly {
    fn default() -> Self {
        Self::new()
    }
}

impl Assembly {
    /// An empty assembly at revision 0.
    #[must_use]
    pub fn new() -> Self {
        let state = AssemblyState { document: MeshDocument::new(), revision: 0, ..AssemblyState::default() };
        Self { state, undo_stack: Vec::new(), redo_stack: Vec::new() }
    }

    /// Current assembly revision.
    #[must_use]
    pub fn revision(&self) -> u32 {
        self.state.revision
    }

    /// The mesh document this assembly drives.
    #[must_use]
    pub fn document(&self) -> &MeshDocument {
        &self.state.document
    }

    /// Ports declared on a definition.
    #[must_use]
    pub fn ports(&self, definition: DefinitionId) -> &[PortDef] {
        self.state.ports.get(&definition).map_or(&[], Vec::as_slice)
    }

    /// Current revision of a definition.
    #[must_use]
    pub fn definition_revision(&self, definition: DefinitionId) -> Option<u32> {
        self.state.definition_revisions.get(&definition).copied()
    }

    /// A placed use by id.
    #[must_use]
    pub fn use_record(&self, use_id: &str) -> Option<&UseRecord> {
        self.state.uses.get(use_id)
    }

    /// Every use, in `useId` order.
    #[must_use]
    pub fn uses(&self) -> impl Iterator<Item = &UseRecord> {
        self.state.uses.values()
    }

    /// The object that carries a use; distinct uses always have distinct objects.
    #[must_use]
    pub fn object_of(&self, use_id: &str) -> Option<ObjectId> {
        self.state.uses.get(use_id).map(|record| record.object)
    }

    /// The effective local transform of a use in the parent's frame.
    ///
    /// An attached use derives it from its port pair: the child's own port
    /// frame is placed exactly onto the parent's port frame,
    /// `local = parent_port ∘ own_port⁻¹`.
    pub fn local_transform(&self, use_id: &str) -> Result<Affine3, Error> {
        let record = self.state.uses.get(use_id).ok_or_else(|| Error::invalid_input(format!("use `{use_id}` does not exist")))?;
        self.effective_local(&self.state, record)
    }

    /// World transform of a use, composing every ancestor's local frame.
    pub fn world_transform(&self, use_id: &str) -> Result<Affine3, Error> {
        let mut chain = Vec::new();
        let mut current = Some(use_id.to_string());
        let mut depth = 0;
        while let Some(id) = current {
            if depth > self.state.uses.len() {
                return Err(Error::invalid_input(format!("use `{use_id}` has a cyclic parent chain")));
            }
            let record = self.state.uses.get(&id).ok_or_else(|| Error::invalid_input(format!("use `{id}` does not exist")))?;
            chain.push(effective_local_for(&self.state, record)?);
            current = record.parent.clone();
            depth += 1;
        }
        let mut world = Affine3::IDENTITY;
        for local in chain.iter().rev() {
            world = world.then(local);
        }
        Ok(world)
    }

    fn effective_local(&self, state: &AssemblyState, record: &UseRecord) -> Result<Affine3, Error> {
        effective_local_for(state, record)
    }

    /// Effective material slot for a face slot on one use: its own override
    /// when set, otherwise the slot itself.
    pub fn material_of(&self, use_id: &str, slot: u16) -> Result<u16, Error> {
        let record = self.state.uses.get(use_id).ok_or_else(|| Error::invalid_input(format!("use `{use_id}` does not exist")))?;
        let object = self
            .state
            .document
            .object(record.object)
            .ok_or_else(|| Error::invalid_input(format!("use `{use_id}` lost its object {}", record.object.0)))?;
        Ok(object.material_overrides.get(&slot).copied().unwrap_or(slot))
    }

    /// Applies a batch atomically at `expected_revision`.
    ///
    /// All operations run on a copy; the first failure returns its error and
    /// leaves the assembly (and its history) untouched. On success the
    /// assembly revision becomes `expected_revision + 1` and the previous
    /// state is pushed for undo.
    ///
    /// # Errors
    /// `stale_revision` when the revision moved; `invalid_input` for a
    /// duplicate or missing name, a mistyped or missing port, a parent cycle,
    /// an overlapping placeholder or a reference to an outdated definition
    /// revision.
    pub fn apply(&mut self, expected_revision: u32, ops: &[AssemblyOp]) -> Result<Receipt, Error> {
        if expected_revision != self.state.revision {
            return Err(Error::stale(format!(
                "assembly is at revision {}, not {expected_revision}",
                self.state.revision
            )));
        }
        let mut next = self.state.clone();
        let revision_before = next.revision;
        let mut outcomes = Vec::with_capacity(ops.len());
        for (index, op) in ops.iter().enumerate() {
            let outcome = apply_op(&mut next, op).map_err(|error| {
                let message = format!("op {index}: {}", error.message);
                if error.code() == "stale_revision" { Error::stale(message) } else { Error::invalid_input(message) }
            })?;
            outcomes.push(outcome);
        }
        next.revision = revision_before + 1;
        next.document.revision = next.revision;
        self.undo_stack.push(std::mem::replace(&mut self.state, next));
        self.redo_stack.clear();
        Ok(Receipt { revision_before, revision_after: self.state.revision, outcomes })
    }

    /// Reverts the last batch at `expected_revision`.
    ///
    /// # Errors
    /// `stale_revision` when the revision moved or nothing is left to undo.
    pub fn undo(&mut self, expected_revision: u32) -> Result<u32, Error> {
        if expected_revision != self.state.revision {
            return Err(Error::stale(format!(
                "assembly is at revision {}, not {expected_revision}",
                self.state.revision
            )));
        }
        let previous = self.undo_stack.pop().ok_or_else(|| Error::stale("nothing to undo"))?;
        let current = std::mem::replace(&mut self.state, previous);
        self.redo_stack.push(current);
        Ok(self.state.revision)
    }

    /// Reapplies the last undone batch at `expected_revision`.
    ///
    /// # Errors
    /// `stale_revision` when the revision moved or nothing is left to redo.
    pub fn redo(&mut self, expected_revision: u32) -> Result<u32, Error> {
        if expected_revision != self.state.revision {
            return Err(Error::stale(format!(
                "assembly is at revision {}, not {expected_revision}",
                self.state.revision
            )));
        }
        let next = self.redo_stack.pop().ok_or_else(|| Error::stale("nothing to redo"))?;
        let current = std::mem::replace(&mut self.state, next);
        self.undo_stack.push(current);
        Ok(self.state.revision)
    }
}

fn find_port<'a>(state: &'a AssemblyState, definition: DefinitionId, name: &str) -> Result<&'a PortDef, Error> {
    state
        .ports
        .get(&definition)
        .and_then(|ports| ports.iter().find(|port| port.name == name))
        .ok_or_else(|| Error::invalid_input(format!("definition {} has no port `{name}`", definition.0)))
}

fn validate_ports(ports: &[PortDef]) -> Result<(), Error> {
    for (index, port) in ports.iter().enumerate() {
        if port.name.trim().is_empty() || port.kind.trim().is_empty() {
            return Err(Error::invalid_input(format!("port {index} needs a non-empty name and kind")));
        }
        if ports[..index].iter().any(|earlier| earlier.name == port.name) {
            return Err(Error::invalid_input(format!("port `{}` is declared twice", port.name)));
        }
        if port.local.inverse().is_none() {
            return Err(Error::invalid_input(format!("port `{}` frame must be invertible", port.name)));
        }
    }
    Ok(())
}

fn register_definition(state: &mut AssemblyState, name: &str, mesh: Mesh, ports: &[PortDef]) -> Result<OpOutcome, Error> {
    validate_ports(ports)?;
    let id = state.document.add_definition(name, mesh)?;
    state.ports.insert(id, ports.to_vec());
    state.definition_revisions.insert(id, 1);
    Ok(OpOutcome { definition: Some(id), object: None, material: None })
}

fn apply_op(state: &mut AssemblyState, op: &AssemblyOp) -> Result<OpOutcome, Error> {
    let none = OpOutcome { definition: None, object: None, material: None };
    match op {
        AssemblyOp::AddDefinition { name, mesh, ports } => register_definition(state, name, mesh.clone(), ports),
        AssemblyOp::AddShapeDefinition { name, shape, ports } => {
            let mesh = shape.build()?;
            register_definition(state, name, mesh, ports)
        }
        AssemblyOp::AddMaterial { name, color } => {
            let slot = state.document.add_material(name, color)?;
            Ok(OpOutcome { definition: None, object: None, material: Some(slot) })
        }
        AssemblyOp::SetDefinitionMesh { definition, mesh } => {
            let known = state
                .definition_revisions
                .get(definition)
                .copied()
                .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", definition.0)))?;
            state.document.set_definition_mesh(*definition, mesh.clone())?;
            state.definition_revisions.insert(*definition, known + 1);
            Ok(none)
        }
        AssemblyOp::AddUse { use_id, definition, parent, attachment, local, placeholder, collision } => {
            if use_id.trim().is_empty() {
                return Err(Error::invalid_input("a use needs a non-empty id"));
            }
            if state.uses.contains_key(use_id) {
                return Err(Error::invalid_input(format!("use `{use_id}` is declared twice")));
            }
            let definition_revision = state
                .definition_revisions
                .get(definition)
                .copied()
                .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", definition.0)))?;
            if parent.is_some() != attachment.is_some() {
                return Err(Error::invalid_input(format!("use `{use_id}` needs both a parent and an attachment, or neither")));
            }
            if parent.is_some() && *local != Affine3::IDENTITY {
                return Err(Error::invalid_input(format!(
                    "use `{use_id}` is attached by ports; its local transform is derived, not given"
                )));
            }
            if local.inverse().is_none() {
                return Err(Error::invalid_input(format!("use `{use_id}` local transform must be invertible")));
            }
            if let Some(placeholder) = placeholder {
                if placeholder.aabb().is_none() {
                    return Err(Error::invalid_input(format!("use `{use_id}` placeholder must be a finite min..=max box")));
                }
            }
            if let Some(collision) = collision {
                if collision.aabb().is_none() {
                    return Err(Error::invalid_input(format!("use `{use_id}` collision proxy must be a finite min..=max box")));
                }
            }
            if let (Some(parent_id), Some(attachment)) = (parent, attachment) {
                let parent_use = state
                    .uses
                    .get(parent_id)
                    .ok_or_else(|| Error::invalid_input(format!("use `{use_id}` names missing parent `{parent_id}`")))?;
                // A cycle is any parent chain that already contains this id.
                let mut cursor = Some(parent_id.clone());
                while let Some(id) = cursor {
                    if id == *use_id {
                        return Err(Error::invalid_input(format!("use `{use_id}` would become its own ancestor")));
                    }
                    cursor = state.uses.get(&id).and_then(|record| record.parent.clone());
                }
                let parent_port = find_port(state, parent_use.definition, &attachment.parent_port)?;
                let own_port = find_port(state, *definition, &attachment.own_port)?;
                if parent_port.kind != own_port.kind {
                    return Err(Error::invalid_input(format!(
                        "use `{use_id}`: port `{}` is `{}` but `{}` is `{}`",
                        attachment.own_port, own_port.kind, attachment.parent_port, parent_port.kind
                    )));
                }
            }
            let mut record = UseRecord {
                use_id: use_id.clone(),
                object: ObjectId(0),
                definition: *definition,
                definition_revision,
                parent: parent.clone(),
                attachment: attachment.clone(),
                local: *local,
                placeholder: *placeholder,
                collision: *collision,
            };
            // An attached use stores its derived local transform (parent port ∘ own port⁻¹);
            // a root use keeps the transform the caller supplied.
            let effective = effective_local_for(state, &record)?;
            record.local = effective;
            let object = state.document.add_object(use_id, *definition, effective)?;
            record.object = object;
            // Occupancy is checked against every sibling in the shared parent
            // frame, using the derived local transform for attached uses.
            if let Some(placeholder) = placeholder {
                let own_box = placeholder
                    .aabb()
                    .expect("validated above")
                    .transformed(&effective);
                for sibling in state.uses.values() {
                    if &sibling.parent != parent {
                        continue;
                    }
                    let Some(other) = sibling.placeholder else { continue };
                    let other_box = other.aabb().expect("validated on insert").transformed(&sibling.local);
                    if own_box.intersects(other_box) {
                        return Err(Error::invalid_input(format!(
                            "use `{use_id}` placeholder overlaps sibling `{}`",
                            sibling.use_id
                        )));
                    }
                }
            }
            state.uses.insert(use_id.clone(), record);
            Ok(OpOutcome { definition: None, object: Some(object), material: None })
        }
        AssemblyOp::SetCollision { use_id, collision } => {
            let record = state.uses.get_mut(use_id).ok_or_else(|| Error::invalid_input(format!("use `{use_id}` does not exist")))?;
            if collision.is_some_and(|proxy| proxy.aabb().is_none()) {
                return Err(Error::invalid_input(format!("use `{use_id}` collision proxy must be a finite min..=max box")));
            }
            record.collision = *collision;
            Ok(none)
        }
        AssemblyOp::SetUseLocal { use_id, local } => {
            let record = state.uses.get_mut(use_id).ok_or_else(|| Error::invalid_input(format!("use `{use_id}` does not exist")))?;
            if record.attachment.is_some() {
                return Err(Error::invalid_input(format!("use `{use_id}` is attached by ports; edit its parent instead")));
            }
            if local.inverse().is_none() {
                return Err(Error::invalid_input(format!("use `{use_id}` local transform must be invertible")));
            }
            record.local = *local;
            let object = record.object;
            state.document.set_object_transform(object, *local)?;
            Ok(none)
        }
        AssemblyOp::SetMaterialOverride { use_id, slot, material, expected_definition_revision } => {
            let record = state.uses.get(use_id).ok_or_else(|| Error::invalid_input(format!("use `{use_id}` does not exist")))?;
            let current = state
                .definition_revisions
                .get(&record.definition)
                .copied()
                .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", record.definition.0)))?;
            if current != *expected_definition_revision {
                return Err(Error::stale(format!(
                    "use `{use_id}` is bound to definition {} revision {current}, not {expected_definition_revision}",
                    record.definition.0
                )));
            }
            let object = record.object;
            state.document.set_material_override(object, *slot, *material)?;
            Ok(none)
        }
        AssemblyOp::RemoveUse { use_id } => {
            let record = state.uses.get(use_id).ok_or_else(|| Error::invalid_input(format!("use `{use_id}` does not exist")))?;
            if let Some(child) = state.uses.values().find(|other| other.parent.as_deref() == Some(use_id.as_str())) {
                return Err(Error::invalid_input(format!(
                    "use `{use_id}` is still the parent of `{}`",
                    child.use_id
                )));
            }
            let object = record.object;
            state.document.remove_object(object)?;
            state.uses.remove(use_id);
            Ok(none)
        }
    }
}

fn effective_local_for(state: &AssemblyState, record: &UseRecord) -> Result<Affine3, Error> {
    let (Some(parent), Some(attachment)) = (&record.parent, &record.attachment) else {
        return Ok(record.local);
    };
    let parent_use = state
        .uses
        .get(parent)
        .ok_or_else(|| Error::invalid_input(format!("use `{}` names missing parent `{parent}`", record.use_id)))?;
    let parent_port = find_port(state, parent_use.definition, &attachment.parent_port)?;
    let own_port = find_port(state, record.definition, &attachment.own_port)?;
    let inverse = own_port
        .local
        .inverse()
        .ok_or_else(|| Error::invalid_input(format!("port `{}` on definition {} is not invertible", own_port.name, record.definition.0)))?;
    Ok(parent_port.local.then(&inverse))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mesh;

    /// A unit square in the XY plane, 10 mm to the side; geometry is irrelevant
    /// to the assembly rules, only that each definition owns real vertices.
    fn panel() -> Mesh {
        Mesh::from_indexed(
            &[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]],
            &[vec![0, 1, 2, 3]],
        )
        .expect("valid quad")
    }

    fn port(name: &str, kind: &str, local: Affine3) -> PortDef {
        PortDef { name: name.to_string(), kind: kind.to_string(), local }
    }

    fn ok(receipt: &Receipt, index: usize) -> OpOutcome {
        receipt.outcomes[index]
    }

    fn cabinet(id: &str) -> AssemblyOp {
        AssemblyOp::AddUse {
            use_id: id.to_string(),
            definition: DefinitionId(0),
            parent: None,
            attachment: None,
            local: Affine3::IDENTITY,
            placeholder: None,
            collision: None,
        }
    }

    /// A document with one cabinet definition (ports: `top` of kind `shelf`)
    /// and one blue material, at revision 2.
    fn seeded() -> (Assembly, DefinitionId) {
        let mut assembly = Assembly::new();
        let receipt = assembly
            .apply(
                0,
                &[
                    AssemblyOp::AddDefinition {
                        name: "cabinet".to_string(),
                        mesh: panel(),
                        ports: vec![port("top", "shelf", Affine3::translate([0.0, 20.0, 0.0]))],
                    },
                    AssemblyOp::AddMaterial { name: "blue".to_string(), color: "#3366ff".to_string() },
                ],
            )
            .expect("seed batch applies");
        let definition = ok(&receipt, 0).definition.expect("definition created");
        assert_eq!(ok(&receipt, 1).material, Some(1), "default is slot 0, blue is slot 1");
        (assembly, definition)
    }

    #[test]
    fn two_instances_override_one_slot_edit_source_and_clear_without_crosstalk() {
        let (mut assembly, _) = seeded();
        let r1 = assembly.apply(1, &[cabinet("A"), cabinet("B"), cabinet("C")]).unwrap();
        assert_eq!(assembly.object_of("A"), Some(ok(&r1, 0).object.unwrap()));
        assert_ne!(assembly.object_of("A"), assembly.object_of("B"), "每个使用有自己的对象身份");

        // Only A gets the blue cabinet; B and C stay on the default slot.
        let r2 = assembly
            .apply(
                2,
                &[AssemblyOp::SetMaterialOverride {
                    use_id: "A".to_string(),
                    slot: 0,
                    material: Some(1),
                    expected_definition_revision: 1,
                }],
            )
            .unwrap();
        assert_eq!(r2.revision_after, 3);
        assert_eq!(assembly.material_of("A", 0).unwrap(), 1);
        assert_eq!(assembly.material_of("B", 0).unwrap(), 0);
        assert_eq!(assembly.material_of("C", 0).unwrap(), 0);

        // Editing the shared definition reaches all three and bumps its revision.
        let taller = Mesh::from_indexed(
            &[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 40.0, 0.0], [0.0, 40.0, 0.0]],
            &[vec![0, 1, 2, 3]],
        )
        .unwrap();
        assembly
            .apply(3, &[AssemblyOp::SetDefinitionMesh { definition: DefinitionId(0), mesh: taller }])
            .unwrap();
        assert_eq!(assembly.definition_revision(DefinitionId(0)), Some(2));
        for use_id in ["A", "B", "C"] {
            let record = assembly.use_record(use_id).unwrap();
            let mesh = assembly.document().definition_mesh(record.definition).unwrap();
            assert_eq!(assembly.document().definition_mesh(DefinitionId(0)).unwrap(), mesh, "同一份源定义");
        }
        assert_eq!(assembly.material_of("A", 0).unwrap(), 1, "改源不丢 A 的覆盖");
        assert_eq!(assembly.material_of("B", 0).unwrap(), 0, "改源不串改 B");

        // An override authored against the old definition revision is stale.
        let before = assembly.clone();
        let stale = assembly.apply(
            4,
            &[AssemblyOp::SetMaterialOverride {
                use_id: "B".to_string(),
                slot: 0,
                material: Some(1),
                expected_definition_revision: 1,
            }],
        );
        assert_eq!(stale.unwrap_err().code(), "stale_revision");
        assert_eq!(assembly.revision(), 4);
        assert_eq!(assembly.clone().state, before.state, "过期修订不写任何东西");

        // Clearing A's override returns it to the shared definition's slot 0.
        assembly
            .apply(
                4,
                &[AssemblyOp::SetMaterialOverride {
                    use_id: "A".to_string(),
                    slot: 0,
                    material: None,
                    expected_definition_revision: 2,
                }],
            )
            .unwrap();
        assert_eq!(assembly.material_of("A", 0).unwrap(), 0);
        assert_eq!(assembly.material_of("B", 0).unwrap(), 0);
    }

    #[test]
    fn attached_uses_align_port_frames_by_hand_computed_millimetres() {
        let mut assembly = Assembly::new();
        let quarter = geometry::Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("90° about Z");
        let receipt = assembly
            .apply(
                0,
                &[
                    // Parent with a `top` port at (0, 20, 0), no rotation.
                    AssemblyOp::AddDefinition {
                        name: "base".to_string(),
                        mesh: panel(),
                        ports: vec![port("top", "shelf", Affine3::translate([0.0, 20.0, 0.0]))],
                    },
                    // Child with its own `foot` port at (0, 5, 0) turned 90° about Z.
                    AssemblyOp::AddDefinition {
                        name: "lamp".to_string(),
                        mesh: panel(),
                        ports: vec![port("foot", "shelf", Affine3::from_quat(quarter).then(&Affine3::translate([0.0, 5.0, 0.0])))],
                    },
                    AssemblyOp::AddUse {
                        use_id: "desk".to_string(),
                        definition: DefinitionId(0),
                        parent: None,
                        attachment: None,
                        local: Affine3::translate([100.0, 0.0, 0.0]),
                        placeholder: None,
                        collision: None,
                    },
                    AssemblyOp::AddUse {
                        use_id: "lamp".to_string(),
                        definition: DefinitionId(1),
                        parent: Some("desk".to_string()),
                        attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "foot".to_string() }),
                        local: Affine3::IDENTITY,
                        placeholder: None,
                        collision: None,
                    },
                ],
            )
            .unwrap();
        assert!(receipt.outcomes[3].object.is_some());

        // local = parent_port ∘ own_port⁻¹. own_port = Rz(90)·T(0,5,0), so
        // own_port⁻¹(p) = Rz(-90)·p − (0,5,0); fed the origin it yields (0,-5,0);
        // parent_port = T(0,20,0) then places the child origin at (0,15,0).
        let local = assembly.local_transform("lamp").unwrap();
        let origin = local.apply_point([0.0, 0.0, 0.0]);
        assert!((origin[0]).abs() < 1e-4 && (origin[1] - 15.0).abs() < 1e-4 && origin[2].abs() < 1e-4, "局部原点 = {origin:?}");
        // And the child's own port frame coincides with the parent's port frame.
        let placed_port = local
            .then(&Affine3::from_quat(quarter).then(&Affine3::translate([0.0, 5.0, 0.0])))
            .apply_point([0.0, 0.0, 0.0]);
        for (got, want) in placed_port.iter().zip([0.0_f32, 20.0, 0.0]) {
            assert!((got - want).abs() < 1e-4, "端口对齐后 {placed_port:?}");
        }
        // World transform composes the parent's (100, 0, 0) translation first.
        let world = assembly.world_transform("lamp").unwrap();
        let world_origin = world.apply_point([0.0, 0.0, 0.0]);
        assert!((world_origin[0] - 100.0).abs() < 1e-4 && (world_origin[1] - 15.0).abs() < 1e-4, "世界原点 = {world_origin:?}");
        let world_port = world
            .then(&Affine3::from_quat(quarter).then(&Affine3::translate([0.0, 5.0, 0.0])))
            .apply_point([0.0, 0.0, 0.0]);
        assert!((world_port[0] - 100.0).abs() < 1e-4 && (world_port[1] - 20.0).abs() < 1e-4, "世界端口 = {world_port:?}");

        // The document object carries the derived local frame the mesh is drawn with.
        let object = assembly.document().object(assembly.object_of("lamp").unwrap()).unwrap();
        assert_eq!(object.transform, local);
        // Moving a root moves its attached children with it.
        assembly
            .apply(1, &[AssemblyOp::SetUseLocal { use_id: "desk".to_string(), local: Affine3::translate([0.0, 0.0, 30.0]) }])
            .unwrap();
        let moved = assembly.world_transform("lamp").unwrap().apply_point([0.0, 0.0, 0.0]);
        assert!((moved[2] - 30.0).abs() < 1e-4, "父移动后子随父: {moved:?}");
    }

    #[test]
    fn mistyped_port_missing_parent_overlap_and_bad_batches_write_nothing() {
        let (mut assembly, _) = seeded();
        // A second definition whose port has another kind.
        assembly
            .apply(
                1,
                &[AssemblyOp::AddDefinition {
                    name: "drawer".to_string(),
                    mesh: panel(),
                    ports: vec![port("top", "drawer-rail", Affine3::IDENTITY)],
                }],
            )
            .unwrap();
        let before = assembly.clone().state;

        // Valid first op, invalid second op (port kind mismatch): nothing lands.
        let error = assembly
            .apply(
                2,
                &[
                    cabinet("A"),
                    AssemblyOp::AddUse {
                        use_id: "D".to_string(),
                        definition: DefinitionId(1),
                        parent: Some("A".to_string()),
                        attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                        local: Affine3::IDENTITY,
                        placeholder: None,
                        collision: None,
                    },
                ],
            )
            .unwrap_err();
        assert!(error.message.contains("`drawer-rail`") && error.message.contains("`shelf`"), "{error:?}");
        assert_eq!(assembly.revision(), 2);
        assert_eq!(assembly.uses().count(), 0, "整批失败，第一条合法使用也不落");
        assert_eq!(assembly.state, before);

        // Missing parent is refused.
        let missing = assembly.apply(
            2,
            &[AssemblyOp::AddUse {
                use_id: "E".to_string(),
                definition: DefinitionId(0),
                parent: Some("ghost".to_string()),
                attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                local: Affine3::IDENTITY,
                placeholder: None,
                collision: None,
            }],
        );
        assert!(missing.unwrap_err().message.contains("missing parent"));

        // Two siblings with overlapping placeholders under one parent: refused.
        let boxed = |min: [f32; 3], max: [f32; 3]| Some(PlaceholderBox { min, max });
        assembly
            .apply(
                2,
                &[
                    cabinet("A"),
                    AssemblyOp::AddUse {
                        use_id: "A1".to_string(),
                        definition: DefinitionId(0),
                        parent: Some("A".to_string()),
                        attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                        local: Affine3::IDENTITY,
                        placeholder: boxed([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
                        collision: None,
                    },
                ],
            )
            .unwrap();
        let overlap = assembly.apply(
            3,
            &[AssemblyOp::AddUse {
                use_id: "A2".to_string(),
                definition: DefinitionId(0),
                parent: Some("A".to_string()),
                attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                local: Affine3::IDENTITY,
                placeholder: boxed([5.0, 5.0, 5.0], [15.0, 15.0, 15.0]),
                collision: None,
            }],
        );
        assert!(overlap.unwrap_err().message.contains("overlaps sibling `A1`"), "占位冲突被拒");
        // The same box under another parent is fine.
        assembly
            .apply(
                3,
                &[
                    cabinet("B"),
                    AssemblyOp::AddUse {
                        use_id: "B1".to_string(),
                        definition: DefinitionId(0),
                        parent: Some("B".to_string()),
                        attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                        local: Affine3::IDENTITY,
                        placeholder: boxed([5.0, 5.0, 5.0], [15.0, 15.0, 15.0]),
                        collision: None,
                    },
                ],
            )
            .unwrap();
        assert!(assembly.use_record("A2").is_none());
        assert!(assembly.use_record("B1").is_some());

        // Attached uses cannot be given a hand transform.
        let derived = assembly.apply(
            4,
            &[AssemblyOp::AddUse {
                use_id: "B2".to_string(),
                definition: DefinitionId(0),
                parent: Some("B".to_string()),
                attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                local: Affine3::translate([1.0, 0.0, 0.0]),
                placeholder: None,
                collision: None,
            }],
        );
        assert!(derived.unwrap_err().message.contains("derived"));
    }

    #[test]
    fn adjacent_parts_keep_their_own_identity_and_removal_is_guarded() {
        let (mut assembly, _) = seeded();
        assembly
            .apply(1, &[offset_use("left", 0.0), offset_use("right", 10.0)])
            .unwrap();
        // Two same-colour, touching panels stay two independently named objects.
        let left = assembly.object_of("left").unwrap();
        let right = assembly.object_of("right").unwrap();
        assert_ne!(left, right);
        assert_eq!(assembly.material_of("left", 0).unwrap(), assembly.material_of("right", 0).unwrap());
        assert_eq!(assembly.document().objects().len(), 2);

        // Removing the parent of an attached use is refused; removing a leaf works alone.
        assembly
            .apply(
                2,
                &[AssemblyOp::AddUse {
                    use_id: "child".to_string(),
                    definition: DefinitionId(0),
                    parent: Some("left".to_string()),
                    attachment: Some(Attachment { parent_port: "top".to_string(), own_port: "top".to_string() }),
                    local: Affine3::IDENTITY,
                    placeholder: None,
                    collision: None,
                }],
            )
            .unwrap();
        assert!(assembly.apply(3, &[AssemblyOp::RemoveUse { use_id: "left".to_string() }]).unwrap_err().message.contains("parent of"));
        assembly.apply(3, &[AssemblyOp::RemoveUse { use_id: "right".to_string() }]).unwrap();
        assert!(assembly.use_record("right").is_none());
        assert!(assembly.document().object(right).is_none());
        assert!(assembly.document().object(left).is_some(), "移除一个使用不碰相邻的另一个");
        assert_eq!(assembly.document().objects().len(), 2, "left 与 child 仍在");
    }

    fn offset_use(id: &str, x: f32) -> AssemblyOp {
        AssemblyOp::AddUse {
            use_id: id.to_string(),
            definition: DefinitionId(0),
            parent: None,
            attachment: None,
            local: Affine3::translate([x, 0.0, 0.0]),
            placeholder: None,
            collision: None,
        }
    }

    #[test]
    fn undo_redo_restore_exact_states_and_reopen_keeps_them() {
        let (mut assembly, _) = seeded();
        assembly.apply(1, &[cabinet("A")]).unwrap();
        let after_a = assembly.state.clone();
        assembly
            .apply(
                2,
                &[AssemblyOp::SetMaterialOverride {
                    use_id: "A".to_string(),
                    slot: 0,
                    material: Some(1),
                    expected_definition_revision: 1,
                }],
            )
            .unwrap();
        let after_blue = assembly.state.clone();

        assert_eq!(assembly.apply(2, &[cabinet("B")]).unwrap_err().code(), "stale_revision");
        assert_eq!(assembly.undo(3).unwrap(), 2, "撤销回到上一修订");
        assert_eq!(assembly.state, after_a);
        assert_eq!(assembly.material_of("A", 0).unwrap(), 0);
        assert_eq!(assembly.redo(2).unwrap(), 3, "重做回到被撤销的一步");
        assert_eq!(assembly.state, after_blue);
        assert_eq!(assembly.material_of("A", 0).unwrap(), 1);

        // Save and reopen: the JSON round-trip carries the same state; history is not persisted.
        let text = serde_json::to_string(&assembly).unwrap();
        let reopened: Assembly = serde_json::from_str(&text).unwrap();
        assert_eq!(reopened.revision(), 3);
        assert_eq!(reopened.state, assembly.state);
        assert_eq!(reopened.material_of("A", 0).unwrap(), 1);
        assert_eq!(reopened.world_transform("A").unwrap(), Affine3::IDENTITY);
    }

    #[test]
    fn parametric_parts_a_plain_plane_and_a_separate_collision_proxy_share_one_assembly() {
        use crate::ParametricShape;
        let mut assembly = Assembly::new();
        // A plain four-corner plane (not a pegboard) built by hand: it must reuse the same path.
        let plane = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 0.0, 10.0], [0.0, 0.0, 10.0]], &[vec![0, 3, 2, 1]]).unwrap();
        let receipt = assembly
            .apply(
                0,
                &[
                    AssemblyOp::AddDefinition { name: "plane".to_string(), mesh: plane, ports: Vec::new() },
                    AssemblyOp::AddShapeDefinition {
                        name: "peg".to_string(),
                        shape: ParametricShape::Cylinder { radius: 2.5, height: 4.0, segments: 12 },
                        ports: Vec::new(),
                    },
                    AssemblyOp::AddShapeDefinition {
                        name: "bead".to_string(),
                        shape: ParametricShape::Ring { outer_radius: 2.5, inner_radius: 1.0, height: 5.0, segments: 12 },
                        ports: Vec::new(),
                    },
                ],
            )
            .unwrap();
        assert_eq!(receipt.revision_after, 1);
        let plane_id = receipt.outcomes[0].definition.unwrap();
        let peg_id = receipt.outcomes[1].definition.unwrap();
        let bead_id = receipt.outcomes[2].definition.unwrap();
        assert_eq!(assembly.document().definition(peg_id).unwrap().mesh.vertices.len(), 24);
        assert_eq!(assembly.document().definition(bead_id).unwrap().mesh.faces.len(), 48);

        // Two uses of the same plane on two different frames, one carrying a collision proxy
        // that is not its placeholder and not its rendered mesh.
        assembly
            .apply(
                1,
                &[
                    AssemblyOp::AddUse {
                        use_id: "table".to_string(),
                        definition: plane_id,
                        parent: None,
                        attachment: None,
                        local: Affine3::IDENTITY,
                        placeholder: None,
                        collision: Some(PlaceholderBox { min: [0.0, -1.0, 0.0], max: [10.0, 0.0, 10.0] }),
                    },
                    AssemblyOp::AddUse {
                        use_id: "wall".to_string(),
                        definition: plane_id,
                        parent: None,
                        attachment: None,
                        local: Affine3::translate([0.0, 30.0, 0.0]),
                        placeholder: Some(PlaceholderBox { min: [0.0, 0.0, 0.0], max: [10.0, 1.0, 10.0] }),
                        collision: None,
                    },
                    AssemblyOp::AddUse {
                        use_id: "on-table".to_string(),
                        definition: peg_id,
                        parent: None,
                        attachment: None,
                        local: Affine3::translate([5.0, 0.0, 5.0]),
                        placeholder: None,
                        collision: None,
                    },
                ],
            )
            .unwrap();
        let table = assembly.use_record("table").unwrap();
        assert_eq!(table.collision.unwrap().min, [0.0, -1.0, 0.0]);
        assert!(table.placeholder.is_none(), "碰撞代理不是占位，也不替代渲染网格");
        assert_eq!(assembly.world_transform("table").unwrap().apply_point([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        assert_eq!(assembly.world_transform("wall").unwrap().apply_point([0.0, 0.0, 0.0]), [0.0, 30.0, 0.0]);
        assert_eq!(assembly.world_transform("on-table").unwrap().apply_point([0.0, 0.0, 0.0]), [5.0, 0.0, 5.0]);

        // Clearing the collision proxy leaves the mesh and occupancy untouched.
        assembly.apply(2, &[AssemblyOp::SetCollision { use_id: "table".to_string(), collision: None }]).unwrap();
        assert!(assembly.use_record("table").unwrap().collision.is_none());
        assert!(assembly.document().object(assembly.object_of("table").unwrap()).is_some());
        assert!(assembly.use_record("wall").unwrap().placeholder.is_some(), "另一使用的占位不变");
        // An inverted proxy is refused and writes nothing.
        let before = assembly.state.clone();
        let error = assembly
            .apply(
                3,
                &[AssemblyOp::SetCollision {
                    use_id: "wall".to_string(),
                    collision: Some(PlaceholderBox { min: [5.0, 5.0, 5.0], max: [1.0, 1.0, 1.0] }),
                }],
            )
            .unwrap_err();
        assert_eq!(error.code(), "invalid_input");
        assert_eq!(assembly.state, before);
        // A bad shape parameter rejects its batch too.
        let error = assembly
            .apply(
                3,
                &[
                    AssemblyOp::AddMaterial { name: "red".to_string(), color: "#ff0000".to_string() },
                    AssemblyOp::AddShapeDefinition {
                        name: "bad".to_string(),
                        shape: ParametricShape::Ring { outer_radius: 2.0, inner_radius: 3.0, height: 1.0, segments: 12 },
                        ports: Vec::new(),
                    },
                ],
            )
            .unwrap_err();
        assert!(error.message.contains("inner radius"), "{error:?}");
        assert_eq!(assembly.state, before, "同批材质也不落");

        // The shape survives save and reopen as parameters, and rebuilds to the same mesh.
        let text = serde_json::to_string(&assembly).unwrap();
        let reopened: Assembly = serde_json::from_str(&text).unwrap();
        assert_eq!(reopened.state, assembly.state);
        assert_eq!(reopened.document().definition(peg_id).unwrap().mesh.vertices.len(), 24);
    }
}
