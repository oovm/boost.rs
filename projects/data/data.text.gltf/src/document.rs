//! The typed glTF 2.0 document: every collection the format defines, with the
//! spelling the format prescribes.
//!
//! Only the parts a writer can make exact are modelled: accessors address one
//! buffer view, sparse accessors and extensions are absent because a document
//! that needs them cannot be represented without guessing. Arrays the format
//! treats as optional are omitted from the JSON when empty, which is the same
//! choice the format's own examples make.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One glTF 2.0 document.
///
/// The field order is the order the JSON carries, matching the format's own
/// examples: asset first, then the scene graph, then the data collections.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    /// Format version and the tool that wrote the file.
    pub asset: Asset,
    /// Index of the scene a viewer opens first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<usize>,
    /// Scenes: the roots a viewer can open.
    #[serde(default)]
    pub scenes: Vec<Scene>,
    /// Nodes: the scene graph, including joints and placements.
    #[serde(default)]
    pub nodes: Vec<Node>,
    /// Meshes, each one a set of primitives.
    #[serde(default)]
    pub meshes: Vec<Mesh>,
    /// Materials referenced by primitives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub materials: Vec<Material>,
    /// Accessors: typed views into the buffer views.
    #[serde(default)]
    pub accessors: Vec<Accessor>,
    /// Buffer views: byte ranges of the buffers.
    #[serde(default)]
    pub buffer_views: Vec<BufferView>,
    /// Buffers; a binary glTF carries its data in buffer zero.
    #[serde(default)]
    pub buffers: Vec<Buffer>,
    /// Images, embedded through a buffer view or named by a URI.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    /// Texture samplers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samplers: Vec<Sampler>,
    /// Textures: an image and the sampler that reads it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub textures: Vec<Texture>,
    /// Skins: joint lists and inverse bind matrices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skins: Vec<Skin>,
    /// Animations, baked into samplers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub animations: Vec<Animation>,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    /// An empty document that declares glTF 2.0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            asset: Asset { version: "2.0".to_owned(), generator: None },
            scene: None,
            scenes: Vec::new(),
            nodes: Vec::new(),
            meshes: Vec::new(),
            materials: Vec::new(),
            accessors: Vec::new(),
            buffer_views: Vec::new(),
            buffers: Vec::new(),
            images: Vec::new(),
            samplers: Vec::new(),
            textures: Vec::new(),
            skins: Vec::new(),
            animations: Vec::new(),
        }
    }
}

/// `asset`: the version a reader must understand and the optional generator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    /// The glTF version, `"2.0"` for this model.
    pub version: String,
    /// The tool that wrote the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<String>,
}

/// One scene: its root nodes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Indices of the root nodes, in the order a viewer walks them.
    #[serde(default)]
    pub nodes: Vec<usize>,
}

/// One node of the scene graph.
///
/// A node carries either a local transform as translation, rotation and scale
/// or none at all; a matrix is deliberately absent because the format forbids
/// animating a node that has one, and animation is the reason nodes exist here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Mesh this node places.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh: Option<usize>,
    /// Skin that poses the mesh; only valid together with a mesh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<usize>,
    /// Child nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<usize>,
    /// Local translation in metres.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<[f32; 3]>,
    /// Local rotation as a unit quaternion in `x, y, z, w` order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<[f32; 4]>,
    /// Local scale, one factor per axis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<[f32; 3]>,
}

/// One mesh: a set of primitives plus the authored shape-key weights.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mesh {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Primitives, one per material in this writer's output.
    #[serde(default)]
    pub primitives: Vec<Primitive>,
    /// Authored weight per morph target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<f32>,
}

/// One primitive: attribute accessors, optional indices and optional morph
/// targets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Primitive {
    /// Attribute name (for example `POSITION`) to accessor index.
    #[serde(default)]
    pub attributes: BTreeMap<String, usize>,
    /// Index accessor; without one the vertices are read in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indices: Option<usize>,
    /// Material of this primitive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<usize>,
    /// How the vertices form primitives; glTF's default is triangles.
    #[serde(default = "PrimitiveMode::triangles")]
    pub mode: PrimitiveMode,
    /// Morph targets, one attribute map each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<BTreeMap<String, usize>>,
}

impl Default for Primitive {
    fn default() -> Self {
        Self { attributes: BTreeMap::new(), indices: None, material: None, mode: PrimitiveMode::Triangles, targets: Vec::new() }
    }
}

/// The primitive topology a `mode` selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum PrimitiveMode {
    /// Independent points.
    Points = 0,
    /// Independent line segments.
    Lines = 1,
    /// A closed line loop.
    LineLoop = 2,
    /// A connected line strip.
    LineStrip = 3,
    /// Independent triangles.
    Triangles = 4,
    /// A connected triangle strip.
    TriangleStrip = 5,
    /// A triangle fan.
    TriangleFan = 6,
}

impl PrimitiveMode {
    /// Triangles, the mode every mesh primitive in this stack uses.
    #[must_use]
    pub const fn triangles() -> Self {
        Self::Triangles
    }

    /// The number the format stores.
    #[must_use]
    pub const fn number(self) -> u32 {
        self as u32
    }

    /// The mode a stored number names, or `None` when it names none.
    #[must_use]
    pub const fn from_number(value: u32) -> Option<Self> {
        Some(match value {
            0 => Self::Points,
            1 => Self::Lines,
            2 => Self::LineLoop,
            3 => Self::LineStrip,
            4 => Self::Triangles,
            5 => Self::TriangleStrip,
            6 => Self::TriangleFan,
            _ => return None,
        })
    }
}

impl Serialize for PrimitiveMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.number())
    }
}

impl<'de> Deserialize<'de> for PrimitiveMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = u32::deserialize(deserializer)?;
        Self::from_number(value).ok_or_else(|| serde::de::Error::custom(format!("mode {value} is not a primitive mode")))
    }
}

/// How glTF treats material alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlphaMode {
    /// Alpha is ignored for visibility.
    #[serde(rename = "OPAQUE")]
    Opaque,
    /// Alpha below `alphaCutoff` is discarded.
    #[serde(rename = "MASK")]
    Mask,
    /// Alpha blends linearly over the background.
    #[serde(rename = "BLEND")]
    Blend,
}

/// One material as `pbrMetallicRoughness` plus optional alpha and normal maps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Material {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The metallic-roughness workflow every primitive here uses.
    pub pbr_metallic_roughness: PbrMetallicRoughness,
    /// Alpha visibility mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha_mode: Option<AlphaMode>,
    /// Alpha cutoff used by `MASK` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha_cutoff: Option<f32>,
    /// Whether back faces remain visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub double_sided: Option<bool>,
    /// Normal map at the material root, as the format places it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_texture: Option<NormalTextureInfo>,
}

/// `pbrMetallicRoughness`: base colour and the metallic-roughness pair.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PbrMetallicRoughness {
    /// Linear RGBA multiplier.
    pub base_color_factor: [f32; 4],
    /// Metalness factor.
    pub metallic_factor: f32,
    /// Roughness factor.
    pub roughness_factor: f32,
    /// Base colour map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color_texture: Option<TextureInfo>,
    /// Metallic-roughness map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic_roughness_texture: Option<TextureInfo>,
}

/// One texture reference with the UV set it reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextureInfo {
    /// Texture index.
    pub index: usize,
    /// Texture coordinate set; zero is the only set this writer emits.
    #[serde(default)]
    pub tex_coord: u32,
}

/// A normal-map reference; the format allows a scale beside the index.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalTextureInfo {
    /// Texture index.
    pub index: usize,
    /// Texture coordinate set.
    #[serde(default)]
    pub tex_coord: u32,
    /// Multiplier applied to the sampled normal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
}

/// One accessor: a typed window onto a buffer view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Accessor {
    /// Buffer view that holds the elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_view: Option<usize>,
    /// Byte offset inside the view; defaults to zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<usize>,
    /// Component type, one of the [`crate::component_type`] numbers.
    pub component_type: u32,
    /// Whether integer components are read as normalized values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized: Option<bool>,
    /// Number of elements.
    pub count: usize,
    /// Element type; the format spells this field `type`.
    #[serde(rename = "type")]
    pub kind: AccessorKind,
    /// Per-component minimum, required for positions and animation input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Vec<f32>>,
    /// Per-component maximum, required for positions and animation input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Vec<f32>>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Accessor {
    /// An accessor over one buffer view, without bounds.
    #[must_use]
    pub fn new(buffer_view: usize, component_type: u32, count: usize, kind: AccessorKind) -> Self {
        Self { buffer_view: Some(buffer_view), byte_offset: None, component_type, normalized: None, count, kind, min: None, max: None, name: None }
    }

    /// The same accessor with per-component bounds.
    #[must_use]
    pub fn with_bounds(mut self, min: Vec<f32>, max: Vec<f32>) -> Self {
        self.min = Some(min);
        self.max = Some(max);
        self
    }

    /// Bytes one component occupies, or `None` for a component type the format
    /// does not define.
    #[must_use]
    pub const fn component_size(&self) -> Option<usize> {
        match self.component_type {
            crate::component_type::BYTE | crate::component_type::UNSIGNED_BYTE => Some(1),
            crate::component_type::SHORT | crate::component_type::UNSIGNED_SHORT => Some(2),
            crate::component_type::UNSIGNED_INT | crate::component_type::FLOAT => Some(4),
            _ => None,
        }
    }

    /// Bytes one element occupies.
    #[must_use]
    pub const fn element_size(&self) -> Option<usize> {
        match self.component_size() {
            Some(size) => Some(size * self.kind.component_count()),
            None => None,
        }
    }

    /// Bytes every element occupies together.
    #[must_use]
    pub const fn byte_length(&self) -> Option<usize> {
        match self.element_size() {
            Some(size) => Some(size * self.count),
            None => None,
        }
    }
}

/// The element type of an accessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AccessorKind {
    /// One component.
    Scalar,
    /// Two components.
    Vec2,
    /// Three components.
    Vec3,
    /// Four components.
    Vec4,
    /// Four components in two columns.
    Mat2,
    /// Nine components in three columns.
    Mat3,
    /// Sixteen components in four columns.
    Mat4,
}

impl AccessorKind {
    /// How many components one element carries.
    #[must_use]
    pub const fn component_count(self) -> usize {
        match self {
            Self::Scalar => 1,
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Vec4 | Self::Mat2 => 4,
            Self::Mat3 => 9,
            Self::Mat4 => 16,
        }
    }
}

/// One buffer view: a byte range of a buffer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BufferView {
    /// Buffer that holds the bytes.
    pub buffer: usize,
    /// Byte offset inside the buffer; must be a multiple of four.
    #[serde(default)]
    pub byte_offset: usize,
    /// Length in bytes.
    pub byte_length: usize,
    /// What reads this view: a vertex or index target, or nothing for opaque
    /// data such as inverse bind matrices and animation samplers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<u32>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl BufferView {
    /// A view into buffer zero, which is how a binary glTF stores its data.
    #[must_use]
    pub fn embedded(byte_offset: usize, byte_length: usize, target: Option<u32>) -> Self {
        Self { buffer: 0, byte_offset, byte_length, target, name: None }
    }
}

/// One buffer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Buffer {
    /// Declared length in bytes.
    pub byte_length: usize,
    /// External file; absent for the buffer a binary glTF embeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

/// One image, either embedded in a buffer view or named by a URI.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    /// Buffer view that holds the encoded image bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_view: Option<usize>,
    /// Media type of the encoded bytes, required when a buffer view is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// External file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

/// One texture sampler.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sampler {
    /// Magnification filter, one of the [`crate::sampler_filter`] numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mag_filter: Option<u32>,
    /// Minification filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_filter: Option<u32>,
    /// Wrapping over U, one of the [`crate::sampler_wrap`] numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_s: Option<u32>,
    /// Wrapping over V.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrap_t: Option<u32>,
}

/// One texture: a source image and the sampler that reads it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Texture {
    /// Sampler index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampler: Option<usize>,
    /// Image index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
}

/// One skin: the joints that pose a mesh and their inverse bind matrices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skin {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Joint nodes.
    #[serde(default)]
    pub joints: Vec<usize>,
    /// `MAT4` accessor with one inverse bind matrix per joint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inverse_bind_matrices: Option<usize>,
    /// The joint the skin's hierarchy starts at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skeleton: Option<usize>,
}

/// One animation: samplers plus the channels that play them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Animation {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Sampled values.
    #[serde(default)]
    pub samplers: Vec<AnimationSampler>,
    /// Channels that bind a sampler to a node property.
    #[serde(default)]
    pub channels: Vec<AnimationChannel>,
}

/// One animation sampler: an input time accessor and an output value accessor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnimationSampler {
    /// `SCALAR` float accessor of sample times in seconds.
    pub input: usize,
    /// Accessor of sampled values.
    pub output: usize,
    /// How values between samples are read.
    #[serde(default = "Interpolation::linear")]
    pub interpolation: Interpolation,
}

/// One animation channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnimationChannel {
    /// Sampler this channel plays.
    pub sampler: usize,
    /// Node property the sampler drives.
    pub target: AnimationTarget,
}

/// The node property an animation channel drives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnimationTarget {
    /// Node index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<usize>,
    /// Which property of the node.
    pub path: AnimationPath,
}

/// Which node property an animation channel drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnimationPath {
    /// The node's translation.
    Translation,
    /// The node's rotation.
    Rotation,
    /// The node's scale.
    Scale,
    /// The mesh's morph weights.
    Weights,
}

/// How an animation sampler interpolates between samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interpolation {
    /// Linear interpolation.
    #[serde(rename = "LINEAR")]
    Linear,
    /// Hold the previous sample.
    #[serde(rename = "STEP")]
    Step,
    /// Cubic spline through the samples, stored as tangents and values.
    #[serde(rename = "CUBICSPLINE")]
    CubicSpline,
}

impl Interpolation {
    /// Linear interpolation, the only form a baked animation needs.
    #[must_use]
    pub const fn linear() -> Self {
        Self::Linear
    }
}
