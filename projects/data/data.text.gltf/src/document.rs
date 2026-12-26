//! The typed glTF 2.0 document: every collection the format defines, with the
//! spelling the format prescribes.
//!
//! Only the parts a writer can make exact are modelled: accessors address one
//! buffer view, sparse accessors and extensions are absent because a document
//! that needs them cannot be represented without guessing. Arrays the format
//! treats as optional are omitted from the JSON when empty, which is the same
//! choice the format's own examples make.

use std::collections::BTreeMap;

/// One glTF 2.0 document.
///
/// The field order is the order the JSON carries, matching the format's own
/// examples: asset first, then the scene graph, then the data collections.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// Format version and the tool that wrote the file.
    pub asset: Asset,
    /// Index of the scene a viewer opens first.
    pub scene: Option<usize>,
    /// Scenes: the roots a viewer can open.
    pub scenes: Vec<Scene>,
    /// Nodes: the scene graph, including joints and placements.
    pub nodes: Vec<Node>,
    /// Meshes, each one a set of primitives.
    pub meshes: Vec<Mesh>,
    /// Materials referenced by primitives.
    pub materials: Vec<Material>,
    /// Accessors: typed views into the buffer views.
    pub accessors: Vec<Accessor>,
    /// Buffer views: byte ranges of the buffers.
    pub buffer_views: Vec<BufferView>,
    /// Buffers; a binary glTF carries its data in buffer zero.
    pub buffers: Vec<Buffer>,
    /// Images, embedded through a buffer view or named by a URI.
    pub images: Vec<Image>,
    /// Texture samplers.
    pub samplers: Vec<Sampler>,
    /// Textures: an image and the sampler that reads it.
    pub textures: Vec<Texture>,
    /// Skins: joint lists and inverse bind matrices.
    pub skins: Vec<Skin>,
    /// Animations, baked into samplers.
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
#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    /// The glTF version, `"2.0"` for this model.
    pub version: String,
    /// The tool that wrote the document.
    pub generator: Option<String>,
}

/// One scene: its root nodes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    /// Display name.
    pub name: Option<String>,
    /// Indices of the root nodes, in the order a viewer walks them.
    pub nodes: Vec<usize>,
}

/// One node of the scene graph.
///
/// Static nodes may carry a matrix instead of TRS.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    /// Column-major local transform in metres, mutually exclusive with TRS.
    pub matrix: Option<[f32; 16]>,
    /// Display name.
    pub name: Option<String>,
    /// Mesh this node places.
    pub mesh: Option<usize>,
    /// Skin that poses the mesh; only valid together with a mesh.
    pub skin: Option<usize>,
    /// Child nodes.
    pub children: Vec<usize>,
    /// Local translation in metres.
    pub translation: Option<[f32; 3]>,
    /// Local rotation as a unit quaternion in `x, y, z, w` order.
    pub rotation: Option<[f32; 4]>,
    /// Local scale, one factor per axis.
    pub scale: Option<[f32; 3]>,
}

/// One mesh: a set of primitives plus the authored shape-key weights.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    /// Display name.
    pub name: Option<String>,
    /// Primitives, one per material in this writer's output.
    pub primitives: Vec<Primitive>,
    /// Authored weight per morph target.
    pub weights: Vec<f32>,
}

/// One primitive: attribute accessors, optional indices and optional morph
/// targets.
#[derive(Clone, Debug, PartialEq)]
pub struct Primitive {
    /// Attribute name (for example `POSITION`) to accessor index.
    pub attributes: BTreeMap<String, usize>,
    /// Index accessor; without one the vertices are read in order.
    pub indices: Option<usize>,
    /// Material of this primitive.
    pub material: Option<usize>,
    /// How the vertices form primitives; glTF's default is triangles.
    pub mode: PrimitiveMode,
    /// Morph targets, one attribute map each.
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

/// How glTF treats material alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaMode {
    /// Alpha is ignored for visibility.
    Opaque,
    /// Alpha below `alphaCutoff` is discarded.
    Mask,
    /// Alpha blends linearly over the background.
    Blend,
}

/// A retained MToon extension payload. The typed projection is available for 1.0.
#[derive(Clone, Debug, PartialEq)]
pub struct Mtoon {
    pub(crate) raw: data_text_json::JsonValueNode,
    pub(crate) shading: Option<MtoonShading>,
}

impl Mtoon {
    /// Returns the supported shading inputs, or `None` for other versions.
    pub fn shading(&self) -> Option<&MtoonShading> {
        self.shading.as_ref()
    }

    /// Whether the source supplies this extension property.
    pub fn has_property(&self, key: &str) -> bool {
        match &self.raw {
            data_text_json::JsonValueNode::Object(object) => object.get(key).is_some(),
            _ => false,
        }
    }
}

/// Direct lighting inputs from MToon 1.0, with the specification defaults applied.
#[derive(Clone, Debug, PartialEq)]
pub struct MtoonShading {
    /// Linear RGB for the shaded side.
    pub shade_color: [f32; 3],
    /// sRGB RGB multiplier of the shade colour.
    pub shade_texture: Option<TextureInfo>,
    /// Offset added to the lighting dot product.
    pub shift: f32,
    /// Linear red channel offset map.
    pub shift_texture: Option<TextureInfo>,
    /// Multiplier of the shift texture.
    pub shift_scale: f32,
    /// Feather control, with one denoting a hard boundary.
    pub toony: f32,
    pub matcap_factor: [f32; 3],
    pub matcap_texture: Option<TextureInfo>,
    pub rim_color: [f32; 3],
    pub rim_power: f32,
    pub rim_lift: f32,
    pub rim_texture: Option<TextureInfo>,
    pub rim_mix: f32,
    /// Authored hull, absent when the outline mode is disabled.
    pub outline: Option<MtoonOutline>,
}

/// Authored line width before conversion into project units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MtoonOutlineWidth {
    /// Metres in world coordinates.
    World(f32),
    /// A fraction of the frame height.
    Screen(f32),
    /// A fraction of the frame height with the legacy perspective cap in metres.
    LegacyScreen {
        /// Fraction of frame height before the distance cap.
        width: f32,
        /// Distance in metres after which perspective starts reducing width.
        max_distance: f32,
    },
}

/// Outline shape and tint from an MToon material.
#[derive(Clone, Debug, PartialEq)]
pub struct MtoonOutline {
    /// Expansion mode with its width.
    pub width: MtoonOutlineWidth,
    /// Optional linear multiplier sampled at each vertex.
    pub width_texture: Option<TextureInfo>,
    /// Legacy MToon takes red; VRM 1.0 takes green.
    pub legacy_red_mask: bool,
    /// Linear RGB tint.
    pub color: [f32; 3],
    /// Fraction of the tint multiplied by surface shading.
    pub lighting_mix: f32,
}

impl MtoonOutline {
    pub(crate) fn is_valid(&self) -> bool {
        let nonnegative = |v: f32| v.is_finite() && v >= 0.0;
        let valid_width = match self.width {
            MtoonOutlineWidth::World(v) | MtoonOutlineWidth::Screen(v) => nonnegative(v),
            MtoonOutlineWidth::LegacyScreen { width, max_distance } => nonnegative(width) && nonnegative(max_distance),
        };
        valid_width && self.color.into_iter().all(|v| (0.0..=1.0).contains(&v))
            && (0.0..=1.0).contains(&self.lighting_mix)
    }
}

impl MtoonShading {
    pub(crate) fn texture_infos(&self) -> impl Iterator<Item = &TextureInfo> {
        [&self.shade_texture, &self.shift_texture, &self.matcap_texture, &self.rim_texture].into_iter().flatten()
            .chain(self.outline.as_ref().and_then(|outline| outline.width_texture.as_ref()))
    }
}

/// One material as `pbrMetallicRoughness` plus optional alpha and normal maps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Material {
    /// The source declares KHR_materials_unlit.
    pub unlit: bool,
    /// VRM supplies a separate shading model even when its glTF fallback is unlit.
    pub mtoon: Option<Mtoon>,
    pub emissive_factor: Option<[f32; 3]>,
    pub emissive_texture: Option<TextureInfo>,
    pub emissive_strength: Option<f32>,
    /// Display name.
    pub name: Option<String>,
    /// The metallic-roughness workflow every primitive here uses.
    pub pbr_metallic_roughness: PbrMetallicRoughness,
    /// Alpha visibility mode.
    pub alpha_mode: Option<AlphaMode>,
    /// Alpha cutoff used by `MASK` mode.
    pub alpha_cutoff: Option<f32>,
    /// Whether back faces remain visible.
    pub double_sided: Option<bool>,
    /// Normal map at the material root, as the format places it.
    pub normal_texture: Option<NormalTextureInfo>,
}

/// `pbrMetallicRoughness`: base colour and the metallic-roughness pair.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PbrMetallicRoughness {
    /// Linear RGBA multiplier.
    pub base_color_factor: [f32; 4],
    /// Metalness factor.
    pub metallic_factor: f32,
    /// Roughness factor.
    pub roughness_factor: f32,
    /// Base colour map.
    pub base_color_texture: Option<TextureInfo>,
    /// Metallic-roughness map.
    pub metallic_roughness_texture: Option<TextureInfo>,
}

/// KHR_texture_transform in glTF's top-left UV coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextureTransform {
    pub offset: [f32; 2],
    pub scale: [f32; 2],
    pub rotation: f32,
    pub tex_coord: Option<u32>,
}

impl Default for TextureTransform {
    fn default() -> Self {
        Self { offset: [0.0; 2], scale: [1.0; 2], rotation: 0.0, tex_coord: None }
    }
}

/// One texture reference with the UV set it reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextureInfo {
    /// Texture index.
    pub index: usize,
    /// Texture coordinate set; zero is the only set this writer emits.
    pub tex_coord: u32,
    pub transform: Option<TextureTransform>,
}

/// A normal-map reference; the format allows a scale beside the index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NormalTextureInfo {
    /// Texture index.
    pub index: usize,
    /// Texture coordinate set.
    pub tex_coord: u32,
    pub transform: Option<TextureTransform>,
    /// Multiplier applied to the sampled normal.
    pub scale: Option<f32>,
}

/// One accessor: a typed window onto a buffer view.
#[derive(Clone, Debug, PartialEq)]
pub struct Accessor {
    /// Buffer view that holds the elements.
    pub buffer_view: Option<usize>,
    /// Byte offset inside the view; defaults to zero.
    pub byte_offset: Option<usize>,
    /// Component type, one of the [`crate::component_type`] numbers.
    pub component_type: u32,
    /// Whether integer components are read as normalized values.
    pub normalized: Option<bool>,
    /// Number of elements.
    pub count: usize,
    /// Element type; the format spells this field `type`.
    pub kind: AccessorKind,
    /// Per-component minimum, required for positions and animation input.
    pub min: Option<Vec<f32>>,
    /// Per-component maximum, required for positions and animation input.
    pub max: Option<Vec<f32>>,
    /// Display name.
    pub name: Option<String>,
    /// Sparse element replacements, with a zero base if no view is present.
    pub sparse: Option<SparseAccessor>,
}

/// The two tightly packed byte ranges holding a sparse accessor's replacements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SparseAccessor {
    pub count: usize,
    pub indices_view: usize,
    pub indices_offset: usize,
    pub indices_component: u32,
    pub values_view: usize,
    pub values_offset: usize,
}

impl Accessor {
    /// An accessor over one buffer view, without bounds.
    #[must_use]
    pub fn new(buffer_view: usize, component_type: u32, count: usize, kind: AccessorKind) -> Self {
        Self { buffer_view: Some(buffer_view), byte_offset: None, component_type, normalized: None, count, kind, min: None, max: None, name: None, sparse: None }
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
            Some(size) => size.checked_mul(self.count),
            None => None,
        }
    }
}

/// The element type of an accessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Debug, PartialEq)]
pub struct BufferView {
    /// Buffer that holds the bytes.
    pub buffer: usize,
    /// Byte offset inside the buffer. Non-image data must be four-byte aligned.
    pub byte_offset: usize,
    /// Length in bytes.
    pub byte_length: usize,
    /// What reads this view: a vertex or index target, or nothing for opaque
    /// data such as inverse bind matrices and animation samplers.
    pub target: Option<u32>,
    /// Display name.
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
#[derive(Clone, Debug, PartialEq)]
pub struct Buffer {
    /// Declared length in bytes.
    pub byte_length: usize,
    /// External file; absent for the buffer a binary glTF embeds.
    pub uri: Option<String>,
}

/// One image, either embedded in a buffer view or named by a URI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Image {
    /// Buffer view that holds the encoded image bytes.
    pub buffer_view: Option<usize>,
    /// Media type of the encoded bytes, required when a buffer view is used.
    pub mime_type: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// External file.
    pub uri: Option<String>,
}

/// One texture sampler.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sampler {
    /// Magnification filter, one of the [`crate::sampler_filter`] numbers.
    pub mag_filter: Option<u32>,
    /// Minification filter.
    pub min_filter: Option<u32>,
    /// Wrapping over U, one of the [`crate::sampler_wrap`] numbers.
    pub wrap_s: Option<u32>,
    /// Wrapping over V.
    pub wrap_t: Option<u32>,
}

/// One texture: a source image and the sampler that reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Texture {
    /// Sampler index.
    pub sampler: Option<usize>,
    /// Image index.
    pub source: Option<usize>,
}

/// One skin: the joints that pose a mesh and their inverse bind matrices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Skin {
    /// Display name.
    pub name: Option<String>,
    /// Joint nodes.
    pub joints: Vec<usize>,
    /// `MAT4` accessor with one inverse bind matrix per joint.
    pub inverse_bind_matrices: Option<usize>,
    /// The joint the skin's hierarchy starts at.
    pub skeleton: Option<usize>,
}

/// One animation: samplers plus the channels that play them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Animation {
    /// Display name.
    pub name: Option<String>,
    /// Sampled values.
    pub samplers: Vec<AnimationSampler>,
    /// Channels that bind a sampler to a node property.
    pub channels: Vec<AnimationChannel>,
}

/// One animation sampler: an input time accessor and an output value accessor.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationSampler {
    /// `SCALAR` float accessor of sample times in seconds.
    pub input: usize,
    /// Accessor of sampled values.
    pub output: usize,
    /// How values between samples are read.
    pub interpolation: Interpolation,
}

/// One animation channel.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationChannel {
    /// Sampler this channel plays.
    pub sampler: usize,
    /// Node property the sampler drives.
    pub target: AnimationTarget,
}

/// The node property an animation channel drives.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationTarget {
    /// Node index.
    pub node: Option<usize>,
    /// Which property of the node.
    pub path: AnimationPath,
}

/// Which node property an animation channel drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    /// Linear interpolation.
    Linear,
    /// Hold the previous sample.
    Step,
    /// Cubic spline through the samples, stored as tangents and values.
    CubicSpline,
}

impl Interpolation {
    /// Linear interpolation, the only form a baked animation needs.
    #[must_use]
    pub const fn linear() -> Self {
        Self::Linear
    }
}
