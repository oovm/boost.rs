//! The editable document: shared definitions, placed objects and material slots.
//!
//! A modelling session is not one mesh. Several objects share a definition, an
//! object carries the only transform, and materials are a document-level list a
//! face points into. That shape is what makes the two local-edit rules true:
//!
//! - editing a **definition** changes every object that shares it;
//! - editing an **object transform** changes that object alone, leaving the
//!   definition and every other placement bit-identical.
//!
//! Ids are stable and never reused, so an external override, a diff or a cache
//! can name the same definition or object across saves.

use geometry::{Aabb3, Affine3, Vec3};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{Mesh, MeshPreview};

/// Identity of a shared definition.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DefinitionId(pub u32);

/// Identity of a placed object.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectId(pub u32);

/// One shared mesh plus its name.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub id: DefinitionId,
    pub name: String,
    pub mesh: Mesh,
}

/// One placement of a definition.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Object {
    pub id: ObjectId,
    pub name: String,
    /// Which definition this object draws.
    pub definition: DefinitionId,
    /// Local-to-world transform; the mesh itself stays in local space.
    pub transform: Affine3,
    /// Hidden objects keep their identity and transform.
    #[serde(default = "default_visible")]
    pub visible: bool,
}

fn default_visible() -> bool {
    true
}

/// A material a face refers to by slot index.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MaterialSlot {
    pub name: String,
    /// Base colour as `#rgb`, `#rrggbb` or `#rrggbbaa`; validated on load.
    pub color: String,
}

/// Counts a host can show without opening the geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentSummary {
    pub definitions: usize,
    pub objects: usize,
    pub visible_objects: usize,
    pub vertices: usize,
    pub faces: usize,
    pub materials: usize,
}

/// A modelling document: definitions, placements and material slots.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MeshDocument {
    /// Wire schema; a loader refuses anything it does not know.
    pub schema: String,
    /// 修订号：每接受一批编辑加一。
    ///
    /// 宿主把自己的编辑基修订带回来，与文档当前修订不符即整批拒绝，
    /// 所以基于旧修订的编辑不会覆盖它没看过的改动。
    #[serde(default)]
    pub revision: u32,
    definitions: Vec<Definition>,
    objects: Vec<Object>,
    materials: Vec<MaterialSlot>,
    #[serde(default)]
    next_definition: u32,
    #[serde(default)]
    next_object: u32,
}

/// The schema this build writes and reads.
pub const DOCUMENT_SCHEMA: &str = "open-3d.doc/v0";

impl Default for MeshDocument {
    fn default() -> Self {
        Self::new()
    }
}

impl MeshDocument {
    /// A document with one neutral material and no geometry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema: DOCUMENT_SCHEMA.to_owned(),
            revision: 0,
            definitions: Vec::new(),
            objects: Vec::new(),
            materials: vec![MaterialSlot { name: "default".to_owned(), color: "#b8b8bd".to_owned() }],
            next_definition: 0,
            next_object: 0,
        }
    }

    /// 核对编辑基修订，接受时把修订推进一格。
    ///
    /// `base` 为 `None` 表示调用方不声明基修订（新建工程的第一批编辑）；
    /// 只要声明了，就必须与当前修订相同，否则整批按 `stale_revision` 拒绝。
    ///
    /// # Errors
    /// 基修订落后于当前修订时返回 `stale_revision`，消息同时给出两个修订号。
    pub fn begin_edit(&mut self, base: Option<u32>) -> Result<(), Error> {
        if let Some(base) = base
            && base != self.revision
        {
            return Err(Error::stale(format!("document is at revision {}, the edit was based on {base}", self.revision)));
        }
        self.revision += 1;
        Ok(())
    }

    /// 给还原出来的内容领取一个新的修订号，内容不变。
    ///
    /// 撤销与重做换回的是旧内容，但产生的是新状态：旧修订号永不复用，所以
    /// 拿着旧基修订的编辑仍会被拒绝。
    ///
    /// # Errors
    /// 新修订不高于当前修订时返回 `stale_revision`，修订号只能前进。
    pub fn stamp(&mut self, revision: u32) -> Result<(), Error> {
        if revision <= self.revision {
            return Err(Error::stale(format!(
                "revision {revision} is not newer than the document's {}",
                self.revision
            )));
        }
        self.revision = revision;
        Ok(())
    }

    /// Every definition in declaration order.
    #[must_use]
    pub fn definitions(&self) -> &[Definition] {
        &self.definitions
    }

    /// Every placement in declaration order.
    #[must_use]
    pub fn objects(&self) -> &[Object] {
        &self.objects
    }

    /// Every material slot.
    #[must_use]
    pub fn materials(&self) -> &[MaterialSlot] {
        &self.materials
    }

    /// One definition by id.
    #[must_use]
    pub fn definition(&self, id: DefinitionId) -> Option<&Definition> {
        self.definitions.iter().find(|definition| definition.id == id)
    }

    /// One object by id.
    #[must_use]
    pub fn object(&self, id: ObjectId) -> Option<&Object> {
        self.objects.iter().find(|object| object.id == id)
    }

    /// Adds a definition under the given name.
    ///
    /// # Errors
    /// A blank name or an empty mesh is `invalid_input`: an object placed from
    /// an empty definition could never be measured or exported.
    pub fn add_definition(&mut self, name: &str, mesh: Mesh) -> Result<DefinitionId, Error> {
        if name.trim().is_empty() {
            return Err(Error::invalid_input("a definition needs a name"));
        }
        if mesh.face_count() == 0 {
            return Err(Error::invalid_input("a definition needs at least one face"));
        }
        mesh.validate()?;
        let id = DefinitionId(self.next_definition);
        self.next_definition += 1;
        self.definitions.push(Definition { id, name: name.trim().to_owned(), mesh });
        Ok(id)
    }

    /// Replaces a definition's mesh, keeping its id and name.
    ///
    /// This is the "edit the shared definition" path: every object that refers
    /// to the definition draws the new mesh, and no object transform changes.
    ///
    /// # Errors
    /// An unknown definition or a mesh that does not validate is `invalid_input`.
    pub fn set_definition_mesh(&mut self, id: DefinitionId, mesh: Mesh) -> Result<(), Error> {
        mesh.validate()?;
        if mesh.face_count() == 0 {
            return Err(Error::invalid_input("a definition needs at least one face"));
        }
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        definition.mesh = mesh;
        Ok(())
    }

    /// The mesh of a definition, for a verb that reads it.
    #[must_use]
    pub fn definition_mesh(&self, id: DefinitionId) -> Option<&Mesh> {
        self.definition(id).map(|definition| &definition.mesh)
    }

    /// Places a definition.
    ///
    /// # Errors
    /// A blank name, an unknown definition or a non-invertible transform is
    /// `invalid_input`.
    pub fn add_object(&mut self, name: &str, definition: DefinitionId, transform: Affine3) -> Result<ObjectId, Error> {
        if name.trim().is_empty() {
            return Err(Error::invalid_input("an object needs a name"));
        }
        if self.definition(definition).is_none() {
            return Err(Error::invalid_input(format!("object names missing definition {}", definition.0)));
        }
        if transform.inverse().is_none() {
            return Err(Error::invalid_input("an object transform must be invertible"));
        }
        let id = ObjectId(self.next_object);
        self.next_object += 1;
        self.objects.push(Object { id, name: name.trim().to_owned(), definition, transform, visible: true });
        Ok(id)
    }

    /// Moves one placement; the definition and every other object stay as they are.
    ///
    /// # Errors
    /// An unknown object or a non-invertible transform is `invalid_input`.
    pub fn set_object_transform(&mut self, id: ObjectId, transform: Affine3) -> Result<(), Error> {
        if transform.inverse().is_none() {
            return Err(Error::invalid_input("an object transform must be invertible"));
        }
        let object = self
            .objects
            .iter_mut()
            .find(|object| object.id == id)
            .ok_or_else(|| Error::invalid_input(format!("object {} does not exist", id.0)))?;
        object.transform = transform;
        Ok(())
    }

    /// Shows or hides one placement.
    ///
    /// # Errors
    /// An unknown object is `invalid_input`.
    pub fn set_object_visible(&mut self, id: ObjectId, visible: bool) -> Result<(), Error> {
        let object = self
            .objects
            .iter_mut()
            .find(|object| object.id == id)
            .ok_or_else(|| Error::invalid_input(format!("object {} does not exist", id.0)))?;
        object.visible = visible;
        Ok(())
    }

    /// Adds a material slot and returns its index; the name must be unique and
    /// the colour readable.
    ///
    /// # Errors
    /// A blank or duplicated name, or an unreadable colour, is `invalid_input`.
    pub fn add_material(&mut self, name: &str, color: &str) -> Result<u16, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::invalid_input("a material needs a name"));
        }
        if geometry::parse(color).is_none() {
            return Err(Error::invalid_input(format!("material `{name}` has an unreadable colour `{color}`")));
        }
        if self.materials.iter().any(|slot| slot.name == name) {
            return Err(Error::invalid_input(format!("material `{name}` is declared twice")));
        }
        let index = u16::try_from(self.materials.len()).map_err(|_| Error::invalid_input("too many material slots"))?;
        self.materials.push(MaterialSlot { name: name.to_owned(), color: color.to_owned() });
        Ok(index)
    }

    /// The world box of one object, derived from its definition and transform.
    #[must_use]
    pub fn object_world_bounds(&self, id: ObjectId) -> Option<Aabb3> {
        let object = self.object(id)?;
        let definition = self.definition(object.definition)?;
        Some(definition.mesh.bounds().transformed(&object.transform))
    }

    /// The world point a local corner of an object's definition lands on.
    ///
    /// This is the hand-computation hook: a hinge check states a local corner
    /// and reads the world point back.
    #[must_use]
    pub fn object_world_point(&self, id: ObjectId, local: Vec3) -> Option<Vec3> {
        self.object(id).map(|object| object.transform.apply_point(local))
    }

    /// The union of every visible object's world box.
    #[must_use]
    pub fn world_bounds(&self) -> Aabb3 {
        self.objects
            .iter()
            .filter(|object| object.visible)
            .filter_map(|object| self.object_world_bounds(object.id))
            .fold(Aabb3::empty(), |bounds, object| bounds.union(object))
    }

    /// Counts for a host panel.
    #[must_use]
    pub fn summary(&self) -> DocumentSummary {
        DocumentSummary {
            definitions: self.definitions.len(),
            objects: self.objects.len(),
            visible_objects: self.objects.iter().filter(|object| object.visible).count(),
            vertices: self.definitions.iter().map(|definition| definition.mesh.vertex_count()).sum(),
            faces: self.definitions.iter().map(|definition| definition.mesh.face_count()).sum(),
            materials: self.materials.len(),
        }
    }

    /// A cheap preview of every definition: counts and bounds, no pixels.
    #[must_use]
    pub fn previews(&self) -> Vec<MeshPreview> {
        self.definitions
            .iter()
            .map(|definition| MeshPreview {
                definition: definition.id,
                name: definition.name.clone(),
                vertices: definition.mesh.vertex_count(),
                faces: definition.mesh.face_count(),
                bounds: definition.mesh.bounds(),
                groups: definition.mesh.face_groups().keys().cloned().collect(),
            })
            .collect()
    }

    /// Checks every cross-reference a loader could have broken.
    ///
    /// # Errors
    /// An unknown schema, a dangling definition reference, an out-of-range
    /// material slot or a mesh that does not validate are `invalid_input`.
    pub fn validate(&self) -> Result<(), Error> {
        if self.schema != DOCUMENT_SCHEMA {
            return Err(Error::invalid_input(format!("document schema `{}` is not `{DOCUMENT_SCHEMA}`", self.schema)));
        }
        let material_count = self.materials.len() as u16;
        for definition in &self.definitions {
            definition.mesh.validate()?;
            for face in definition.mesh.faces() {
                if face.material >= material_count {
                    return Err(Error::invalid_input(format!(
                        "face {} uses material slot {} of {}",
                        face.id.0, face.material, material_count
                    )));
                }
            }
        }
        for object in &self.objects {
            if self.definition(object.definition).is_none() {
                return Err(Error::invalid_input(format!("object {} names missing definition {}", object.id.0, object.definition.0)));
            }
        }
        Ok(())
    }

    /// Serializes the document.
    ///
    /// # Errors
    /// A serialization failure is `invalid_input`; validation is the caller's
    /// separate step so a draft can be saved while it is still being built.
    pub fn to_json(&self) -> Result<String, Error> {
        serde_json::to_string(self).map_err(|error| Error::invalid_input(format!("document json: {error}")))
    }

    /// Reads a document and validates it.
    ///
    /// # Errors
    /// Malformed JSON, an unknown schema, a dangling reference or a broken mesh
    /// are `invalid_input`; a rejected document is never returned.
    pub fn from_json(text: &str) -> Result<Self, Error> {
        let document: Self = serde_json::from_str(text).map_err(|error| Error::invalid_input(format!("document json: {error}")))?;
        document.validate()?;
        Ok(document)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FaceId;
    use geometry::Quat;

    fn boxed_document() -> (MeshDocument, DefinitionId, ObjectId) {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).unwrap();
        let object = document.add_object("crate-a", definition, Affine3::IDENTITY).unwrap();
        (document, definition, object)
    }

    #[test]
    fn two_objects_share_a_definition_and_the_edit_reaches_both() {
        let (mut document, definition, first) = boxed_document();
        let second = document.add_object("crate-b", definition, Affine3::translate([300.0, 0.0, 0.0])).unwrap();
        assert_eq!(document.summary().objects, 2);

        // Raise the shared top face by 40 mm: both placements must follow.
        let mesh = document.definition_mesh(definition).unwrap().clone();
        let top = mesh.face_at([0.0, 50.0, 0.0], 1e-3).unwrap();
        let raised = mesh.extrude_faces(&[top], 40.0).unwrap();
        document.set_definition_mesh(definition, raised).unwrap();

        assert!((document.object_world_bounds(first).unwrap().max[1] - 90.0).abs() < 1e-3);
        assert!((document.object_world_bounds(second).unwrap().max[1] - 90.0).abs() < 1e-3);
    }

    #[test]
    fn moving_one_object_leaves_the_other_placement_alone() {
        let (mut document, definition, first) = boxed_document();
        let second = document.add_object("crate-b", definition, Affine3::translate([300.0, 0.0, 0.0])).unwrap();
        let before = document.object_world_bounds(second).unwrap();
        document.set_object_transform(first, Affine3::translate([0.0, 0.0, 150.0])).unwrap();
        assert!((document.object_world_bounds(first).unwrap().min[2] - 100.0).abs() < 1e-3);
        assert_eq!(document.object_world_bounds(second).unwrap(), before, "the untouched placement is bit-identical");
    }

    #[test]
    fn a_restored_document_takes_a_newer_revision() {
        let (mut document, _definition, _object) = boxed_document();
        document.begin_edit(None).expect("first edit");
        document.begin_edit(Some(1)).expect("second edit");
        assert_eq!(document.revision, 2);
        document.stamp(3).expect("restoring content claims revision 3");
        assert_eq!(document.revision, 3);
        let error = document.stamp(3).expect_err("a revision is never reused");
        assert_eq!(error.code(), "stale_revision");
        let error = document.stamp(1).expect_err("a revision never moves backwards");
        assert_eq!(error.code(), "stale_revision");
        assert_eq!(document.revision, 3, "a refused stamp leaves the revision alone");
    }

    #[test]
    fn an_edit_based_on_an_old_revision_is_refused() {
        let (mut document, _definition, _object) = boxed_document();
        assert_eq!(document.revision, 0, "a new document starts before its first edit");
        document.begin_edit(None).expect("an unbased edit is accepted");
        assert_eq!(document.revision, 1);
        let error = document.begin_edit(Some(0)).expect_err("an edit based on revision 0 is stale");
        assert_eq!(error.code(), "stale_revision");
        assert!(error.message.contains("revision 1"), "the message names the current revision: {}", error.message);
        assert_eq!(document.revision, 1, "a refused edit never moves the revision");
        document.begin_edit(Some(1)).expect("an edit based on the current revision is accepted");
        assert_eq!(document.revision, 2);
    }

    #[test]
    fn a_hinge_corner_matches_a_hand_computed_world_point() {
        // A 100 mm lid hinged along its own edge through (0, -50, 50): the hinge
        // line runs parallel to +X, so a right-handed +90 degree turn about +X
        // takes +Y to +Z and stands the lid up vertically.
        let (mut document, _definition, lid) = boxed_document();
        let hinge = Affine3::around_pivot(
            [0.0, -50.0, 50.0],
            &Affine3::from_quat(Quat::from_axis_angle([1.0, 0.0, 0.0], 90.0).unwrap()),
        );
        document.set_object_transform(lid, hinge).unwrap();
        // A corner on the hinge line is the fixed point of the swing.
        let on_hinge = document.object_world_point(lid, [50.0, -50.0, 50.0]).unwrap();
        assert!(
            (on_hinge[0] - 50.0).abs() < 1e-3 && (on_hinge[1] + 50.0).abs() < 1e-3 && (on_hinge[2] - 50.0).abs() < 1e-3,
            "the hinge line holds: {on_hinge:?}"
        );
        // The far corner starts 100 mm from the hinge and ends at (50, -50, 150):
        // relative to the pivot it is (50, 100, 0), which the rotation maps to
        // (50, 0, 100) because y' = -z and z' = y.
        let swung = document.object_world_point(lid, [50.0, 50.0, 50.0]).unwrap();
        assert!((swung[1] + 50.0).abs() < 1e-3, "it lands on the hinge plane: {swung:?}");
        assert!((swung[2] - 150.0).abs() < 1e-3, "it rises 100 mm: {swung:?}");
    }

    #[test]
    fn the_document_bounds_union_only_visible_objects() {
        let (mut document, definition, first) = boxed_document();
        let second = document.add_object("crate-b", definition, Affine3::translate([300.0, 0.0, 0.0])).unwrap();
        let both = document.world_bounds();
        assert!((both.min[0] + 50.0).abs() < 1e-3);
        assert!((both.max[0] - 350.0).abs() < 1e-3);
        document.set_object_visible(second, false).unwrap();
        let only_first = document.world_bounds();
        assert!((only_first.max[0] - 50.0).abs() < 1e-3, "the hidden placement leaves the bounds");
        assert_eq!(document.summary().visible_objects, 1);
    }

    #[test]
    fn the_document_round_trips_through_the_wire_with_every_id() {
        let (mut document, definition, object) = boxed_document();
        document.add_material("brass", "#cc9933").unwrap();
        let text = document.to_json().unwrap();
        let parsed = MeshDocument::from_json(&text).unwrap();
        assert_eq!(parsed, document);
        assert_eq!(parsed.to_json().unwrap(), text, "serialization is deterministic");
        assert_eq!(parsed.definition(definition).unwrap().id, definition);
        assert_eq!(parsed.object(object).unwrap().id, object);
        let fresh = Mesh::boxy([10.0, 10.0, 10.0]);
        let _ = document.add_definition("second", fresh).unwrap();
        assert_eq!(document.summary().definitions, 2, "ids keep increasing after a reload");
    }

    #[test]
    fn a_broken_document_is_refused_with_the_field() {
        let (mut document, _, _) = boxed_document();
        let text = document.to_json().unwrap();
        assert!(MeshDocument::from_json(&text.replace("open-3d.doc/v0", "open-3d.doc/v9")).is_err(), "an unknown schema is refused");

        let mut dangling = document.clone();
        let removed = dangling.objects()[0].definition;
        dangling.objects.clear();
        dangling.definitions.clear();
        let object = Object {
            id: ObjectId(0),
            name: "orphan".into(),
            definition: removed,
            transform: Affine3::IDENTITY,
            visible: true,
        };
        dangling.objects.push(object);
        assert!(dangling.validate().is_err(), "a dangling definition reference is refused");

        let mut document = document;
        assert_eq!(document.add_material("steel", "#ffffff").unwrap(), 1);
        assert!(document.add_material("steel", "#ffffff").is_err(), "a duplicate material name is refused");
        assert!(document.add_definition("", Mesh::boxy([1.0, 1.0, 1.0])).is_err());
        assert!(document.add_definition("empty", Mesh::new()).is_err(), "an empty definition is refused");
    }

    #[test]
    fn a_slot_out_of_range_is_caught_by_validation() {
        let (mut document, definition, _) = boxed_document();
        let mesh = document.definition_mesh(definition).unwrap().clone();
        let mut broken = mesh.clone();
        let face = broken.faces().next().map(|face| face.id).unwrap_or(FaceId(0));
        broken.set_material(face, 7).unwrap();
        document.set_definition_mesh(definition, broken).unwrap();
        let error = document.validate().unwrap_err();
        assert!(error.message.contains("material slot 7"), "{}", error.message);
        // The untouched mesh still validates with the default slot.
        assert!(mesh.validate().is_ok());
    }

    #[test]
    fn an_object_cannot_be_placed_from_a_missing_definition() {
        let mut document = MeshDocument::new();
        assert!(document.add_object("ghost", DefinitionId(9), Affine3::IDENTITY).is_err());
        assert!(document.add_object("", DefinitionId(0), Affine3::IDENTITY).is_err());
        let definition = document.add_definition("cube", Mesh::boxy([1.0, 1.0, 1.0])).unwrap();
        assert!(document.add_object("squashed", definition, Affine3::scale([0.0, 1.0, 1.0])).is_err(), "a singular transform is refused");
        assert!(document.set_object_visible(ObjectId(9), false).is_err());
    }
}
