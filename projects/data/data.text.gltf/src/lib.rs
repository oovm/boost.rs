//! glTF 2.0 **document model** for the `data.text` family.
//!
//! This crate owns one typed definition of a glTF document — its fields, its
//! indices, its accessor constraints — and the JSON read and write for it. The
//! binary carrier is `data-binary-glb`, which packs the JSON produced here and
//! a binary buffer into one file; neither crate knows about the other's
//! internals, and a program that only builds or checks a glTF document needs no
//! media crate at all.
//!
//! # What belongs here and what does not
//!
//! What the file's own specification can decide lives here: which arrays exist,
//! what an index addresses, how many bytes an accessor occupies, whether a
//! primitive's attributes agree, whether a skin's matrices match its joints.
//! What needs project units, a character's motion or a bake cannot: a document
//! here stores metres and quaternions as the format defines them, and whoever
//! converts a project into that representation does so before calling in.
//!
//! ```
//! use data_text_gltf::component_type::FLOAT;
//! use data_text_gltf::{Accessor, AccessorKind, Buffer, BufferView, Document, Mesh, Primitive, Scene};
//!
//! # fn main() -> Result<(), data_text_gltf::Error> {
//! let mut document = Document::new();
//! document.buffers.push(Buffer { byte_length: 36, uri: None });
//! document.buffer_views.push(BufferView::embedded(0, 36, Some(data_text_gltf::buffer_target::ARRAY_BUFFER)));
//! let positions = Accessor::new(0, FLOAT, 3, AccessorKind::Vec3)
//!     .with_bounds(vec![0.0, 0.0, 0.0], vec![1.0, 1.0, 0.0]);
//! document.accessors.push(positions);
//! let mut attributes = std::collections::BTreeMap::new();
//! attributes.insert("POSITION".to_owned(), 0);
//! document.meshes.push(Mesh { name: Some("triangle".to_owned()), primitives: vec![Primitive { attributes, ..Primitive::default() }], weights: Vec::new() });
//! document.nodes.push(data_text_gltf::Node { mesh: Some(0), ..data_text_gltf::Node::default() });
//! document.scenes.push(Scene { name: None, nodes: vec![0] });
//! document.scene = Some(0);
//! document.validate()?;
//! let json = document.to_json_string()?;
//! assert!(json.contains("\"POSITION\":0"));
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

mod document;
mod error;
mod json;
mod validate;

pub use document::{
    Accessor, AccessorKind, AlphaMode, Animation, AnimationChannel, AnimationPath, AnimationSampler, AnimationTarget, Asset, Buffer,
    BufferView, Document, Image, Interpolation, Material, Mesh, Mtoon, MtoonOutline, MtoonOutlineWidth, MtoonShading, Node, NormalTextureInfo, PbrMetallicRoughness, Primitive, PrimitiveMode,
    Sampler, Scene, Skin, SparseAccessor, Texture, TextureInfo, TextureTransform,
};
pub use error::Error;

use data_text_json::JsonValueNode;

/// Accessor component types, numbered as the glTF specification numbers them.
pub mod component_type {
    /// One byte, signed.
    pub const BYTE: u32 = 5120;
    /// One byte, unsigned.
    pub const UNSIGNED_BYTE: u32 = 5121;
    /// Two bytes, signed.
    pub const SHORT: u32 = 5122;
    /// Two bytes, unsigned.
    pub const UNSIGNED_SHORT: u32 = 5123;
    /// Four bytes, unsigned.
    pub const UNSIGNED_INT: u32 = 5125;
    /// Four bytes, IEEE 754 float.
    pub const FLOAT: u32 = 5126;
}

/// Buffer view targets, numbered as the glTF specification numbers them.
pub mod buffer_target {
    /// Vertex attribute data.
    pub const ARRAY_BUFFER: u32 = 34962;
    /// Index data.
    pub const ELEMENT_ARRAY_BUFFER: u32 = 34963;
}

/// Texture sampler filters, numbered as the glTF specification numbers them.
pub mod sampler_filter {
    /// Nearest-neighbour magnification.
    pub const NEAREST: u32 = 9728;
    /// Linear magnification.
    pub const LINEAR: u32 = 9729;
    /// Mipmapped nearest minification.
    pub const NEAREST_MIPMAP_NEAREST: u32 = 9984;
    /// Mipmapped linear minification.
    pub const LINEAR_MIPMAP_NEAREST: u32 = 9985;
    /// Nearest within a mip level.
    pub const NEAREST_MIPMAP_LINEAR: u32 = 9986;
    /// Trilinear minification.
    pub const LINEAR_MIPMAP_LINEAR: u32 = 9987;
}

/// Texture sampler wrapping modes, numbered as the glTF specification numbers
/// them.
pub mod sampler_wrap {
    /// Repeat the image.
    pub const REPEAT: u32 = 10497;
    /// Clamp to the edge pixel.
    pub const CLAMP_TO_EDGE: u32 = 33071;
    /// Mirror at every integer boundary.
    pub const MIRRORED_REPEAT: u32 = 33648;
}

impl Document {
    /// The document as a JSON value.
    ///
    /// # Errors
    /// A field the JSON encoder cannot represent, which for this model means a
    /// non-finite float.
    pub fn to_json_value(&self) -> Result<JsonValueNode, Error> {
        Ok(json::document_to_node(self))
    }

    /// The document as compact JSON text.
    ///
    /// # Errors
    /// A field the JSON encoder cannot represent.
    pub fn to_json_string(&self) -> Result<String, Error> {
        Ok(self.to_json_value()?.to_string())
    }

    /// The document as compact UTF-8 JSON bytes, which is what a binary glTF
    /// chunk carries.
    ///
    /// # Errors
    /// A field the JSON encoder cannot represent.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, Error> {
        Ok(self.to_json_string()?.into_bytes())
    }

    /// Parses a document from JSON text without validating its references.
    ///
    /// # Errors
    /// The text is not JSON or a field has the wrong type.
    pub fn from_json_str(text: &str) -> Result<Self, Error> {
        json::document_from_str(text)
    }

    /// Parses a document from JSON bytes without validating its references.
    ///
    /// # Errors
    /// The bytes are not JSON or a field has the wrong type.
    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, Error> {
        let text = std::str::from_utf8(bytes).map_err(|error| Error::Json(format!("invalid UTF-8: {error}")))?;
        Self::from_json_str(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn mtoon_outline_projects_without_dropping_source_json() {
        let source = r#"{"asset":{"version":"2.0"},"materials":[{"extensions":{"VRMC_materials_mtoon":{
            "specVersion":"1.0","shadingShiftFactor":-0.2,"outlineWidthMode":"worldCoordinates",
            "outlineWidthFactor":0.01}}}]}"#;
        let doc = Document::from_json_str(source).unwrap();
        let payload = doc.materials[0].mtoon.as_ref().unwrap();
        let shade = payload.shading().unwrap();
        assert_eq!((shade.shade_color, shade.shift, shade.toony), ([0.0; 3], -0.2, 0.9));
        assert_eq!(shade.outline.as_ref().unwrap().width, MtoonOutlineWidth::World(0.01));
        let saved = doc.to_json_string().unwrap();
        assert!(saved.contains("worldCoordinates") && saved.contains("outlineWidthFactor"));
        let reopened = Document::from_json_str(&saved).unwrap();
        assert!(reopened.materials[0].mtoon.as_ref().unwrap().has_property("outlineWidthMode"));
        let wrong_version = source.replace("1.0", "3.0");
        assert!(Document::from_json_str(&wrong_version).unwrap().materials[0].mtoon.as_ref().unwrap().shading().is_none());
        let invalid = source.replace("-0.2", "false");
        assert!(Document::from_json_str(&invalid).is_err());
        let dangling = source.replace("\"outlineWidthFactor\":0.01", "\"shadingShiftTexture\":{\"index\":1}");
        assert!(Document::from_json_str(&dangling).unwrap().validate().unwrap_err().to_string().contains("MToon shift"));
        let rim = source.replace("\"outlineWidthFactor\":0.01", "\"matcapFactor\":[0.2,0.5,1],\"matcapTexture\":{\"index\":1}");
        let rim_doc = Document::from_json_str(&rim).unwrap();
        let shading = rim_doc.materials[0].mtoon.as_ref().unwrap().shading().unwrap();
        assert_eq!(shading.matcap_factor, [0.2, 0.5, 1.0]);
        assert_eq!(shading.rim_power, 5.0);
        assert!(rim_doc.validate().unwrap_err().to_string().contains("MToon MatCap"));
    }

    /// A triangle with its positions in buffer view zero.
    fn triangle() -> Document {
        let mut document = Document::new();
        document.buffers.push(Buffer { byte_length: 36, uri: None });
        document.buffer_views.push(BufferView::embedded(0, 36, Some(buffer_target::ARRAY_BUFFER)));
        document
            .accessors
            .push(Accessor::new(0, component_type::FLOAT, 3, AccessorKind::Vec3).with_bounds(vec![0.0, 0.0, 0.0], vec![1.0, 1.0, 0.0]));
        let mut attributes = BTreeMap::new();
        attributes.insert("POSITION".to_owned(), 0);
        document.meshes.push(Mesh {
            name: Some("triangle".to_owned()),
            primitives: vec![Primitive { attributes, ..Primitive::default() }],
            weights: Vec::new(),
        });
        document.nodes.push(Node { mesh: Some(0), ..Node::default() });
        document.scenes.push(Scene { name: None, nodes: vec![0] });
        document.scene = Some(0);
        document
    }

    #[test]
    fn secondary_uv_accessors_round_trip_and_validate_independently() {
        let mut document = triangle();
        document.buffers[0].byte_length = 60;
        document.buffer_views.push(BufferView::embedded(36, 24, Some(buffer_target::ARRAY_BUFFER)));
        document.accessors.push(Accessor::new(1, component_type::FLOAT, 3, AccessorKind::Vec2));
        document.meshes[0].primitives[0].attributes.insert("TEXCOORD_1".into(), 1);
        let saved = document.to_json_string().unwrap();
        let mut reopened = Document::from_json_str(&saved).unwrap();
        assert_eq!(reopened.meshes[0].primitives[0].attributes["TEXCOORD_1"], 1);
        reopened.validate().unwrap();
        reopened.accessors[1].count = 2;
        assert!(reopened.validate().unwrap_err().to_string().contains("vertex count"));
        reopened.accessors[1].count = 3;
        reopened.accessors[1].component_type = component_type::UNSIGNED_SHORT;
        assert!(reopened.validate().unwrap_err().to_string().contains("normalized"));
    }

    #[test]
    fn indexed_skin_sets_validate_with_canonical_indices_and_component_types() {
        let mut document = triangle();
        document.buffers[0].byte_length = 84;
        document.buffer_views.push(BufferView::embedded(36, 48, Some(buffer_target::ARRAY_BUFFER)));
        document.accessors.push(Accessor::new(1, component_type::UNSIGNED_SHORT, 3, AccessorKind::Vec4));
        document.accessors.push(Accessor::new(1, component_type::FLOAT, 3, AccessorKind::Vec4));
        document.meshes[0].primitives[0].attributes.insert("JOINTS_1".into(), 1);
        document.meshes[0].primitives[0].attributes.insert("WEIGHTS_1".into(), 2);
        document.validate().expect("second skin set");
        let saved = document.to_json_string().unwrap();
        Document::from_json_str(&saved).unwrap().validate().expect("round trip second skin set");
        document.meshes[0].primitives[0].attributes.remove("JOINTS_1");
        document.meshes[0].primitives[0].attributes.insert("JOINTS_01".into(), 1);
        assert!(document.validate().unwrap_err().to_string().contains("not modelled"));
        document.meshes[0].primitives[0].attributes.remove("JOINTS_01");
        document.meshes[0].primitives[0].attributes.insert("JOINTS_".into(), 1);
        assert!(document.validate().unwrap_err().to_string().contains("not modelled"));
        document.meshes[0].primitives[0].attributes.remove("JOINTS_");
        document.meshes[0].primitives[0].attributes.insert("JOINTS_1".into(), 1);
        document.accessors[1].component_type = component_type::FLOAT;
        assert!(document.validate().unwrap_err().to_string().contains("requires"));
    }

    #[test]
    fn embedded_image_payload_can_start_between_geometry_boundaries() {
        let mut document = triangle();
        document.buffers[0].byte_length = 64;
        document.buffer_views.push(BufferView::embedded(37, 12, None));
        document.images.push(Image { buffer_view: Some(1), mime_type: Some("image/png".into()), ..Image::default() });
        document.validate().expect("opaque embedded image at offset 37");
        document.buffer_views[1].target = Some(buffer_target::ARRAY_BUFFER);
        assert!(document.validate().is_err());
        document.buffer_views[1].target = None;
        document.accessors[0].buffer_view = Some(1);
        assert!(document.validate().is_err());
    }

    #[test]
    fn unlit_defaults_and_static_matrix_are_not_lost() {
        let text = r#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[0]}],"nodes":[{"matrix":[1,0,0,0,0,1,0,0,0,0,1,0,2,3,4,1]}],"materials":[{"extensions":{"KHR_materials_unlit":{}},"pbrMetallicRoughness":{}}]}"#;
        let mut doc = Document::from_json_str(text).unwrap();
        assert_eq!(doc.nodes[0].matrix.unwrap()[12], 2.0);
        assert!(doc.materials[0].unlit);
        assert_eq!(doc.materials[0].pbr_metallic_roughness.base_color_factor, [1.0; 4]);
        assert_eq!(Document::from_json_str(&doc.to_json_string().unwrap()).unwrap(), doc);
        doc.nodes[0].translation = Some([0.0; 3]);
        assert!(doc.validate().is_err());
    }

    #[test]
    fn a_minimal_document_round_trips_through_json() {
        let document = triangle();
        document.validate().expect("a valid document");
        let text = document.to_json_string().expect("json");
        assert!(text.contains("\"asset\":{\"version\":\"2.0\"}"), "{text}");
        assert!(text.contains("\"bufferViews\":["), "the format spells the field camelCase: {text}");
        assert!(!text.contains("\"skins\""), "an empty collection is omitted");
        assert!(!text.contains("\"materials\""), "an empty collection is omitted");
        let parsed = Document::from_json_str(&text).expect("a document");
        assert_eq!(parsed, document);
        parsed.validate().expect("the round trip keeps the document valid");
    }

    #[test]
    fn mode_and_interpolation_keep_the_formats_spelling() {
        let mode = json::primitive_mode_to_node(PrimitiveMode::Triangles);
        assert_eq!(mode.to_string(), "4", "a mode is a number");
        assert_eq!(json::parse_primitive_mode(&data_text_json::parse("4").expect("json")).expect("a mode"), PrimitiveMode::Triangles);
        assert!(json::parse_primitive_mode(&data_text_json::parse("7").expect("json")).is_err(), "seven is not a mode");
        assert_eq!(json::interpolation_to_node(Interpolation::CubicSpline).to_string(), "\"CUBICSPLINE\"");
        assert_eq!(json::animation_path_to_node(AnimationPath::Weights).to_string(), "\"weights\"");
        assert_eq!(json::accessor_kind_to_node(AccessorKind::Mat4).to_string(), "\"MAT4\"");
    }

    #[test]
    fn optional_fields_and_collections_round_trip() {
        let mut document = triangle();
        document.materials.push(Material {
            unlit: false,
            name: Some("paint".to_owned()),
            pbr_metallic_roughness: PbrMetallicRoughness {
                base_color_factor: [0.25, 0.5, 0.75, 1.0],
                metallic_factor: 0.0,
                roughness_factor: 1.0,
                base_color_texture: Some(TextureInfo { index: 0, tex_coord: 0, transform: None }),
                metallic_roughness_texture: None,
            },
            alpha_mode: Some(AlphaMode::Mask),
            alpha_cutoff: Some(0.5),
            double_sided: Some(true),
            normal_texture: Some(NormalTextureInfo { index: 0, tex_coord: 1, scale: Some(0.5), transform: None }),
            ..Material::default()
        });
        document.images.push(Image { buffer_view: Some(0), mime_type: Some("image/png".to_owned()), name: None, uri: None });
        document.samplers.push(Sampler { mag_filter: Some(9729), min_filter: None, wrap_s: Some(33071), wrap_t: None });
        document.textures.push(Texture { sampler: Some(0), source: Some(0) });
        document.animations.push(Animation {
            name: Some("turn".to_owned()),
            samplers: vec![AnimationSampler { input: 1, output: 2, interpolation: Interpolation::Step }],
            channels: vec![AnimationChannel { sampler: 0, target: AnimationTarget { node: Some(0), path: AnimationPath::Rotation } }],
        });

        let text = document.to_json_string().expect("json");
        assert!(text.contains("\"alphaMode\":\"MASK\""), "{text}");
        assert!(text.contains("\"texCoord\":1"), "{text}");
        assert!(text.contains("\"normalTexture\":{\"index\":0,\"texCoord\":1,\"scale\":0.5}"), "{text}");
        assert!(!text.contains("\"metallicRoughnessTexture\""), "absent optional fields are omitted: {text}");
        let parsed = Document::from_json_str(&text).expect("a document");
        assert_eq!(parsed, document);
    }

    #[test]
    fn omitted_fields_use_the_formats_defaults() {
        let text = r#"{
            "asset": {"version": "2.0"},
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
            "bufferViews": [{"buffer": 0, "byteLength": 12}],
            "animations": [{"samplers": [{"input": 0, "output": 1}], "channels": []}]
        }"#;
        let document = Document::from_json_str(text).expect("a document");
        assert_eq!(document.asset.generator, None);
        assert!(document.scenes.is_empty() && document.nodes.is_empty());
        assert_eq!(document.meshes[0].primitives[0].mode, PrimitiveMode::Triangles);
        assert_eq!(document.buffer_views[0].byte_offset, 0);
        assert_eq!(document.animations[0].samplers[0].interpolation, Interpolation::Linear);
    }

    #[test]
    fn accessor_sizes_follow_component_and_element_counts() {
        let accessor = Accessor::new(0, component_type::FLOAT, 7, AccessorKind::Vec3);
        assert_eq!(accessor.component_size(), Some(4));
        assert_eq!(accessor.element_size(), Some(12));
        assert_eq!(accessor.byte_length(), Some(84));
        let joints = Accessor::new(0, component_type::UNSIGNED_SHORT, 7, AccessorKind::Vec4);
        assert_eq!(joints.element_size(), Some(8));
        let unknown = Accessor::new(0, 5000, 7, AccessorKind::Scalar);
        assert_eq!(unknown.component_size(), None);
    }

    #[test]
    fn a_missing_reference_is_refused() {
        let mut document = triangle();
        document.nodes[0].mesh = Some(9);
        let error = document.validate().expect_err("no such mesh");
        assert!(error.to_string().contains("node mesh index 9 is out of range"), "{error}");
    }

    #[test]
    fn an_accessor_past_its_view_is_refused() {
        let mut document = triangle();
        document.accessors[0].count = 4;
        let error = document.validate().expect_err("four elements do not fit");
        assert!(matches!(error, Error::AccessorBounds { needed: 48, available: 36, .. }), "{error}");
    }

    #[test]
    fn a_primitive_without_positions_is_refused() {
        let mut document = triangle();
        document.meshes[0].primitives[0].attributes.clear();
        let error = document.validate().expect_err("no attributes");
        assert!(error.to_string().contains("no attributes"), "{error}");
        let mut document = triangle();
        let mut normals = BTreeMap::new();
        normals.insert("NORMAL".to_owned(), 0);
        document.meshes[0].primitives[0].attributes = normals;
        let error = document.validate().expect_err("no positions");
        assert!(error.to_string().contains("needs POSITION"), "{error}");
    }

    #[test]
    fn a_skin_must_match_its_joints() {
        let mut document = triangle();
        document.buffers[0].byte_length = 100;
        document.buffer_views[0].byte_length = 100;
        document.nodes.push(Node::default());
        document.accessors.push(Accessor::new(0, component_type::FLOAT, 1, AccessorKind::Mat4));
        document.skins.push(Skin { name: None, joints: vec![0, 1], inverse_bind_matrices: Some(1), skeleton: Some(0) });
        let error = document.validate().expect_err("one matrix for two joints");
        assert!(error.to_string().contains("1 inverse bind matrices for 2 joints"), "{error}");
    }

    #[test]
    fn a_node_graph_must_be_a_forest() {
        let mut document = triangle();
        document.nodes.push(Node::default());
        document.nodes[0].children = vec![1];
        document.validate().expect("a chain is a forest");
        document.nodes[1].children = vec![0];
        let error = document.validate().expect_err("a cycle");
        assert!(error.to_string().contains("cycle"), "{error}");
        let mut document = triangle();
        document.nodes.push(Node::default());
        document.nodes.push(Node::default());
        document.nodes[0].children = vec![2];
        document.nodes[1].children = vec![2];
        let error = document.validate().expect_err("two parents");
        assert!(error.to_string().contains("two parents"), "{error}");
    }

    #[test]
    fn an_animation_input_needs_bounds() {
        let mut document = triangle();
        document.accessors.push(Accessor::new(0, component_type::FLOAT, 2, AccessorKind::Scalar));
        document.accessors.push(Accessor::new(0, component_type::FLOAT, 2, AccessorKind::Vec3));
        document.animations.push(Animation {
            name: None,
            samplers: vec![AnimationSampler { input: 1, output: 2, interpolation: Interpolation::Linear }],
            channels: vec![AnimationChannel { sampler: 0, target: AnimationTarget { node: Some(0), path: AnimationPath::Translation } }],
        });
        let error = document.validate().expect_err("no min or max");
        assert!(error.to_string().contains("min and max"), "{error}");
        document.accessors[1] = Accessor::new(0, component_type::FLOAT, 2, AccessorKind::Scalar).with_bounds(vec![0.0], vec![1.0]);
        document.validate().expect("bounded input");
    }

    #[test]
    fn an_image_needs_a_media_type_or_a_uri() {
        let mut document = triangle();
        document.images.push(Image { buffer_view: Some(0), mime_type: None, name: None, uri: None });
        let error = document.validate().expect_err("no mime type");
        assert!(error.to_string().contains("mimeType"), "{error}");
    }
}
