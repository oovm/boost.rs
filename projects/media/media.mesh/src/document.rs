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

use std::collections::BTreeMap;

use geometry::{Aabb3, Affine3, Vec3};
use media_skeletal_animation::{JointRecord, Skeleton};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{
    Mesh, MeshPreview, Modifier, Morph, audio::AudioTimelineRecord, clip::ClipRecord, morph,
    skin::{self, WeightedVertex},
};

/// Identity of a shared definition.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DefinitionId(pub u32);

/// Identity of a placed object.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectId(pub u32);

/// One shared mesh plus its name and its non-destructive stack.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub id: DefinitionId,
    pub name: String,
    /// 控制笼：作者直接编辑的那份网格。
    pub mesh: Mesh,
    /// 按顺序求值的修改器；控制笼始终保持原样。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<Modifier>,
    /// 逐顶点的骨骼权重；空表示这份定义不参与蒙皮。
    ///
    /// 权重按控制笼的顶点记，姿态先形变控制笼、再走修改器栈。绑定必须覆盖
    /// 每个活顶点，所以换掉控制笼时旧绑定只要还对得上就保留，对不上就整批拒绝。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<WeightedVertex>,
    /// 形态目标：按权重叠加的逐顶点位移，先于修改器栈求值。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub morphs: Vec<Morph>,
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
    /// 逐实例材质覆盖：键是定义里的材质槽，值是替换后的材质槽下标。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub material_overrides: BTreeMap<u16, u16>,
}

fn default_visible() -> bool {
    true
}

/// How a material treats alpha: opaque, alpha-mask or linear blend.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MaterialAlphaMode {
    /// Alpha is ignored for visibility.
    #[default]
    #[serde(rename = "OPAQUE")]
    Opaque,
    /// Alpha below `alpha_cutoff` is discarded before depth writes.
    #[serde(rename = "MASK")]
    Mask,
    /// Alpha blends linearly over whatever lies behind the fragment.
    #[serde(rename = "BLEND")]
    Blend,
}

impl MaterialAlphaMode {
    /// Canonical glTF spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::Opaque => "OPAQUE",
            Self::Mask => "MASK",
            Self::Blend => "BLEND",
        }
    }
}

fn default_alpha_cutoff() -> f32 {
    0.5
}

/// Blend operation of a view-space normal map used as a colour layer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SphereBlend {
    Multiply,
    Add,
}

/// Source colour layers for the Toon pass. These maps must be opaque;
/// coverage remains a property of the base surface.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToonLayers {
    pub ramp: Option<u16>,
    pub sphere: Option<(u16, SphereBlend)>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EmissionMode {
    Add,
    /// Linear glTF emission: the emissive map's alpha is not read.
    GltfAdd,
    Replace,
    Multiply,
    /// Use the mask to blend the lit surface towards its unlit base colour.
    Relight,
    Subtract,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmissionLayer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<u16>,
    pub color: [f32; 3],
    pub strength: f32,
    pub mode: EmissionMode,
}

/// Shared affine scale and offset for UV-sampled material maps, in mesh UV space.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaterialUvTransform {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
}

impl MaterialUvTransform {
    pub const IDENTITY: Self = Self { scale: [1.0; 2], offset: [0.0; 2] };
    /// Converts scale and offset from glTF's top-left texture coordinates.
    pub fn from_top_left(scale: [f32; 2], offset: [f32; 2]) -> Self {
        Self { scale, offset: [offset[0], (1.0 - scale[1]) - offset[1]] }
    }
    pub fn is_finite(self) -> bool {
        self.scale.into_iter().chain(self.offset).all(f32::is_finite)
    }
    pub fn apply(self, [u, v]: [f32; 2]) -> [f32; 2] {
        [u * self.scale[0] + self.offset[0], v * self.scale[1] + self.offset[1]]
    }
}

/// The MToon directional shade model, separate from alpha and the base layer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MtoonShading {
    pub shade_color: [f32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shade_texture: Option<u16>,
    pub shift: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shift_texture: Option<u16>,
    pub shift_scale: f32,
    pub toony: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rim: Option<MtoonRim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<MtoonOutline>,
}

/// Width of an inverted hull, in project millimetres or as a fraction of frame height.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "mode", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum MtoonOutlineWidth {
    World { millimetres: f32 },
    Screen { fraction: f32 },
    LegacyScreen { fraction: f32, max_distance_mm: f32 },
}

impl MtoonOutlineWidth {
    pub fn amount(self) -> f32 {
        match self {
            Self::World { millimetres } => millimetres,
            Self::Screen { fraction } | Self::LegacyScreen { fraction, .. } => fraction,
        }
    }
}

/// Optional source outline, kept separate from geometry and picking.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MtoonOutline {
    pub width: MtoonOutlineWidth,
    pub color: [f32; 3],
    pub lighting_mix: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<MtoonOutlineMask>,
}

/// Width texture's own top-left UV transform and linear component selection.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MtoonOutlineMask {
    pub texture: u16,
    pub transform: MaterialUvTransform,
    pub rotation: f32,
    pub legacy_red: bool,
}

/// Additive rim light in the same scene as the MToon diffuse layer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MtoonRim {
    pub color: [f32; 3],
    pub power: f32,
    pub lift: f32,
    pub lighting_mix: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcap: Option<MtoonMatcap>,
}

impl Default for MtoonRim {
    fn default() -> Self {
        Self { color: [0.0; 3], power: 5.0, lift: 0.0, lighting_mix: 1.0, mask: None, matcap: None }
    }
}

/// MatCap sampled in generated top-left coordinates independently of mesh UVs.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MtoonMatcap {
    pub factor: [f32; 3],
    pub texture: u16,
    pub transform: MaterialUvTransform,
    pub rotation: f32,
}

impl MtoonShading {
    pub(crate) fn textures(self) -> impl Iterator<Item = u16> {
        [self.shade_texture, self.shift_texture, self.rim.and_then(|rim| rim.mask),
            self.rim.and_then(|rim| rim.matcap.map(|map| map.texture)),
            self.outline.and_then(|outline| outline.mask.map(|mask| mask.texture))].into_iter().flatten()
    }

    fn validate(self, textures: &[Texture]) -> Result<(), Error> {
        for id in self.textures() {
            if textures.get(usize::from(id)).is_none() {
                return Err(Error::invalid_input(format!("MToon names missing texture {id}")));
            }
        }
        if !self.shade_color.into_iter().all(|v| (0.0..=1.0).contains(&v))
            || !self.shift.is_finite() || !self.shift_scale.is_finite() || !(0.0..=1.0).contains(&self.toony)
        {
            return Err(Error::invalid_input("invalid MToon shading factors"));
        }
        if let Some(outline) = self.outline {
            let nonnegative = |v: f32| v.is_finite() && v >= 0.0;
            if !nonnegative(outline.width.amount())
                || matches!(outline.width, MtoonOutlineWidth::LegacyScreen { max_distance_mm, .. } if !nonnegative(max_distance_mm))
                || !outline.color.into_iter().all(|v| (0.0..=1.0).contains(&v))
                || !(0.0..=1.0).contains(&outline.lighting_mix)
                || outline.mask.is_some_and(|mask| !mask.rotation.is_finite() || !mask.transform.is_finite())
            {
                return Err(Error::invalid_input("invalid MToon outline factors"));
            }
        }
        if let Some(rim) = self.rim {
            let color = |rgb: [f32; 3]| rgb.into_iter().all(|v| (0.0..=1.0).contains(&v));
            if !color(rim.color) || !rim.power.is_finite() || rim.power < 0.0 || !rim.lift.is_finite()
                || !(0.0..=1.0).contains(&rim.lighting_mix)
                || rim.matcap.is_some_and(|map| !color(map.factor) || !map.rotation.is_finite()
                    || !map.transform.scale.into_iter().chain(map.transform.offset).all(f32::is_finite))
            {
                return Err(Error::invalid_input("invalid MToon rim factors"));
            }
        }
        Ok(())
    }
}

/// A material a face refers to by slot index.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaterialSlot {
    pub name: String,
    /// Base colour as `#rgb`, `#rrggbb` or `#rrggbbaa`; validated on load.
    pub color: String,
    /// 基础色贴图；没有贴图时只用颜色。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture: Option<u16>,
    /// 切线空间法线贴图。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_texture: Option<u16>,
    /// 金属度与粗糙度贴图（glTF 把两者放在同一张图的 B、G 通道）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic_roughness_texture: Option<u16>,
    /// Scalar metallic multiplier, also driving specular without a texture when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metallic_factor: Option<f32>,
    /// Scalar roughness multiplier, also driving specular without a texture when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roughness_factor: Option<f32>,
    /// Tangent-space normal map XY strength (`1.0` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_scale: Option<f32>,
    /// Alpha visibility mode.
    #[serde(default)]
    pub alpha_mode: MaterialAlphaMode,
    /// Cutoff used by `MASK` mode.
    #[serde(default = "default_alpha_cutoff")]
    pub alpha_cutoff: f32,
    /// Whether back-facing triangles remain visible.
    #[serde(default)]
    pub double_sided: bool,
    /// Exact linear RGBA base factor when imported or authored beyond the
    /// 8-bit display colour; alpha stays linear here, never sRGB encoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color_factor: Option<[f32; 4]>,
    /// Optional source ramp and sphere colour layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toon_layers: Option<ToonLayers>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtoon: Option<MtoonShading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emission: Option<EmissionLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_transform: Option<MaterialUvTransform>,
}

impl MaterialSlot {
    /// Linear base colour as used by both viewport sampling and expression blending.
    pub fn linear_base_color(&self) -> [f32; 4] {
        if let Some(factor) = self.base_color_factor { return factor; }
        let Some(color) = self.color.strip_prefix('#') else { return [0.5,0.5,0.5,1.0] };
        let bytes: Vec<_> = match color.len() {
            3 => color.as_bytes().iter().map(|v| char::from(*v).to_digit(16).map(|x| x as u8 * 17)).collect(),
            6 | 8 => (0..color.len()).step_by(2).map(|i| color.get(i..i+2).and_then(|c| u8::from_str_radix(c,16).ok())).collect(),
            _ => return [0.5,0.5,0.5,1.0],
        };
        let values = bytes.into_iter().collect::<Option<Vec<_>>>();
        let Some(values) = values else { return [0.5,0.5,0.5,1.0] };
        let lin = |byte| { let v = f32::from(byte)/255.0; if v <= 0.04045 { v/12.92 } else { ((v+0.055)/1.055).powf(2.4) } };
        [lin(values[0]), lin(values[1]), lin(values[2]), f32::from(*values.get(3).unwrap_or(&255))/255.0]
    }
}

/// 一个材质槽能挂贴图的三条用途。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureUsage {
    /// 基础色。
    Base,
    /// 切线空间法线。
    Normal,
    /// 金属度与粗糙度。
    MetallicRoughness,
}

/// 一份内嵌纹理：名字、媒体类型与原始字节。
///
/// 字节按 base64 存进文档，所以一份文档仍然是「一个自包含的 JSON」；目前只收
/// PNG，写入时核对签名，免得把解释不了的字节带进资产。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Texture {
    /// 作者面名字，文档内唯一。
    pub name: String,
    /// 媒体类型；目前只认 `image/png`。
    pub media_type: String,
    /// 原始文件字节。
    #[serde(with = "crate::base64::bytes")]
    pub bytes: Vec<u8>,
}

/// 一条持久化的模型参数值：数字或颜色文本。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum ModelParamValue {
    /// 有限数字参数。
    Number(f32),
    /// 文本参数，例如 `#rrggbb` 颜色。
    Text(String),
}

/// 一个公开挂点的持久化几何数据，坐标在毫米下。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelPortRecord {
    /// 挂点位置。
    pub point: [f32; 3],
    /// 可选的朝外方向。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<[f32; 3]>,
    /// 可选的上方向提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up: Option<[f32; 3]>,
    /// 可选的朝向四元数，`xyzw` 顺序。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<[f32; 4]>,
}

/// 文档里持久化的一个模型实例：稳定路径、资产键、参数、端口与产物 id。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelInstanceRecord {
    /// 稳定局部键。
    pub key: String,
    /// 稳定实例路径，文档内唯一。
    pub path: String,
    /// 模型资产键。
    pub definition_key: String,
    /// 解析后的参数值。
    #[serde(default)]
    pub params: BTreeMap<String, ModelParamValue>,
    /// 公开挂点。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ports: BTreeMap<String, ModelPortRecord>,
    /// 该实例生成的摆放 id。
    #[serde(default)]
    pub objects: Vec<u32>,
    /// 该实例生成的网格定义 id。
    #[serde(default)]
    pub definitions: Vec<u32>,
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
    /// 内嵌纹理数。
    pub textures: usize,
    /// 文档里的动作片段数。
    pub clips: usize,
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
    pub(crate) definitions: Vec<Definition>,
    pub(crate) objects: Vec<Object>,
    pub(crate) materials: Vec<MaterialSlot>,
    /// 内嵌纹理；材质按纹理下标引用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) textures: Vec<Texture>,
    /// 动作片段：关节按名字、形态按「定义 + 名字」点名，保存重开不改指向。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) clips: Vec<ClipRecord>,
    /// 文档自己的骨架：权重里的关节编号指向这里的关节。
    ///
    /// 没有骨架的文档也能存权重（编号由宿主解释），但一旦装了骨架，权重就不
    /// 允许点名骨架外的关节，导出的蒙皮也能直接取到静置姿势与逆绑定矩阵。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) skeleton: Option<Skeleton>,
    /// Semantic human bone names bound to local skeleton names.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    humanoid: std::collections::BTreeMap<String, String>,
    /// Gaze mode and ranges from the source avatar; independent of any action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expression_gaze: Option<data_text_vrm::LookAtRangeMaps>,
    /// 时间轴音轨：嵌入资产、轨道与片段；没有音轨的工程省略这一节。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) audio: Option<AudioTimelineRecord>,
    /// 模型实例元数据：实例路径、资产键、参数、端口与产物 id。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) models: Vec<ModelInstanceRecord>,
    #[serde(default)]
    pub(crate) next_definition: u32,
    #[serde(default)]
    pub(crate) next_object: u32,
}

/// The schema this build writes and reads.
pub const DOCUMENT_SCHEMA: &str = "open-3d.doc/v0";

/// PNG 文件头：只收真 PNG，免得解释不了的字节进了资产才发现。
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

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
            materials: vec![MaterialSlot {
                name: "default".to_owned(),
                color: "#b8b8bd".to_owned(),
                texture: None,
                normal_texture: None,
                metallic_roughness_texture: None,
                metallic_factor: None,
                roughness_factor: None,
                normal_scale: None,
                alpha_mode: MaterialAlphaMode::Opaque,
                alpha_cutoff: default_alpha_cutoff(),
                double_sided: false,
                base_color_factor: None,
                toon_layers: None,
                mtoon: None,
                emission: None,
                uv_transform: None,
            }],
            textures: Vec::new(),
            clips: Vec::new(),
            skeleton: None,
            humanoid: Default::default(),
            expression_gaze: None,
            audio: None,
            models: Vec::new(),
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
            return Err(Error::stale(format!("revision {revision} is not newer than the document's {}", self.revision)));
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
        self.definitions.push(Definition {
            id,
            name: name.trim().to_owned(),
            mesh,
            modifiers: Vec::new(),
            weights: Vec::new(),
            morphs: Vec::new(),
        });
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
        // 新笼子的顶点集必须还能承载旧绑定与旧形态，否则整次替换被拒绝。
        skin::validate(&mesh, &definition.weights)?;
        for morph in &definition.morphs {
            morph::validate(&mesh, morph)?;
        }
        definition.mesh = mesh;
        Ok(())
    }

    /// 写入一份完整的逐顶点骨骼权重，覆盖这个定义的每个活顶点。
    ///
    /// 权重只记关节下标，不认识关节本身；绑定失败时整批拒绝，旧绑定保持原样。
    ///
    /// # Errors
    /// 定义不存在，或绑定没有覆盖每个活顶点、权重和不为 1、影响条数越界等。
    pub fn set_weights(&mut self, id: DefinitionId, weights: Vec<WeightedVertex>) -> Result<(), Error> {
        let skeleton = self.skeleton.clone();
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        skin::validate(&definition.mesh, &weights)?;
        if let Some(skeleton) = &skeleton {
            check_joints_of(&definition.name, &weights, skeleton)?;
        }
        definition.weights = weights;
        Ok(())
    }

    /// 摘掉一个定义的全部骨骼权重，回到不参与蒙皮的状态。
    ///
    /// # Errors
    /// 定义不存在。
    pub fn clear_weights(&mut self, id: DefinitionId) -> Result<(), Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        definition.weights.clear();
        Ok(())
    }

    /// 一个定义的骨骼权重；未绑定时为空。
    #[must_use]
    pub fn weights(&self, id: DefinitionId) -> &[WeightedVertex] {
        self.definition(id).map_or(&[], |definition| definition.weights.as_slice())
    }

    /// 文档自己的骨架；没有骨架时权重只按编号存。
    #[must_use]
    pub fn skeleton(&self) -> Option<&Skeleton> {
        self.skeleton.as_ref()
    }

    /// 骨架的书面声明，保存与再编辑都用这一份。
    #[must_use]
    pub fn skeleton_records(&self) -> Vec<JointRecord> {
        self.skeleton.as_ref().map(Skeleton::records).unwrap_or_default()
    }

    /// 按书面声明给文档装一副骨架，并核对每份定义已有的权重。
    ///
    /// 装骨架之前，权重只是一串编号；装骨架之后编号就有了名字，所以点名骨架外
    /// 关节的定义会让整次安装被拒绝，而不是留下一份导不出去的资产。
    ///
    /// # Errors
    /// 声明本身不合格，或某份定义的权重点名了这副骨架里没有的关节。
    pub fn set_skeleton(&mut self, records: &[JointRecord]) -> Result<(), Error> {
        let skeleton = Skeleton::from_records(records)?;
        for definition in &self.definitions {
            check_joints(definition, &skeleton)?;
        }
        for motion in self.clips.iter().filter_map(|clip| clip.fbx_motion.as_ref()) {
            motion.check_skeleton(Some(&skeleton))?;
        }
        for motion in self.clips.iter().filter_map(|clip| clip.timed_motion.as_ref()) {
            motion.check_skeleton(Some(&skeleton))?;
        }
        Self::check_humanoid(&self.humanoid, Some(&skeleton))?;
        self.skeleton = Some(skeleton);
        Ok(())
    }

    /// Defines the semantic map through validated local joint names.
    pub fn set_humanoid(&mut self, map: std::collections::BTreeMap<String, String>) -> Result<(), Error> {
        Self::check_humanoid(&map, self.skeleton())?;
        self.humanoid = map;
        Ok(())
    }

    /// The imported humanoid map, independent of joint array ordering.
    pub fn humanoid(&self) -> &std::collections::BTreeMap<String, String> { &self.humanoid }

    /// Records the avatar's expression response to authored gaze angles.
    pub fn set_expression_gaze(&mut self, maps: data_text_vrm::LookAtRangeMaps) -> Result<(), Error> {
        crate::timed_motion::check_gaze_maps(maps)?;
        self.expression_gaze = Some(maps);
        Ok(())
    }

    /// The imported expression gaze response, when supported by this document.
    pub fn expression_gaze(&self) -> Option<data_text_vrm::LookAtRangeMaps> {
        self.expression_gaze
    }

    fn check_humanoid(map: &std::collections::BTreeMap<String, String>, skeleton: Option<&Skeleton>) -> Result<(), Error> {
        let mut joints = std::collections::BTreeSet::new();
        for (semantic, name) in map {
            if semantic.trim().is_empty() || !joints.insert(name) || skeleton.and_then(|s| s.joint_by_name(name)).is_none() {
                return Err(Error::invalid_input(format!("invalid humanoid mapping {semantic:?} → {name:?}")));
            }
        }
        Ok(())
    }

    /// 去掉骨架；还有定义带权重时拒绝，否则那些权重就没有名字可回了。
    ///
    /// # Errors
    /// 仍有定义带着骨骼权重。
    pub fn clear_skeleton(&mut self) -> Result<(), Error> {
        if self.clips.iter().any(|clip| clip.fbx_motion.is_some()) {
            return Err(Error::invalid_input("the skeleton is still bound to an FBX clip"));
        }
        if let Some(definition) = self.definitions.iter().find(|definition| !definition.weights.is_empty()) {
            return Err(Error::invalid_input(format!(
                "definition `{}` still carries weights, so the skeleton cannot be removed",
                definition.name
            )));
        }
        if self.clips.iter().any(|clip| clip.timed_motion.as_ref().is_some_and(|m| m.check_skeleton(None).is_err())) {
            return Err(Error::invalid_input("the skeleton is still bound to a timed motion"));
        }
        self.humanoid.clear();
        self.skeleton = None;
        Ok(())
    }

    /// 往定义里加一个形态目标，名字必须在这份定义里唯一。
    ///
    /// # Errors
    /// 定义不存在、名字为空或重复、权重非有限、位移指向死顶点。
    pub fn add_morph(&mut self, id: DefinitionId, morph: Morph) -> Result<usize, Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        morph::validate(&definition.mesh, &morph)?;
        if definition.morphs.iter().any(|existing| existing.name == morph.name) {
            return Err(Error::invalid_input(format!("definition {} already has a morph named `{}`", id.0, morph.name)));
        }
        definition.morphs.push(morph);
        Ok(definition.morphs.len() - 1)
    }

    /// 按名字设置一个形态的权重，并回读它。
    ///
    /// # Errors
    /// 定义或形态不存在、权重不是有限数。
    pub fn set_morph_weight(&mut self, id: DefinitionId, name: &str, weight: f32) -> Result<f32, Error> {
        if !weight.is_finite() {
            return Err(Error::invalid_input(format!("morph `{name}` needs a finite weight, got {weight}")));
        }
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        let morph = definition
            .morphs
            .iter_mut()
            .find(|morph| morph.name == name)
            .ok_or_else(|| Error::invalid_input(format!("definition {} has no morph named `{name}`", id.0)))?;
        morph.weight = weight;
        Ok(weight)
    }

    /// 按名字摘掉一个形态并返回它。
    ///
    /// # Errors
    /// 定义或形态不存在。
    pub fn remove_morph(&mut self, id: DefinitionId, name: &str) -> Result<Morph, Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        let index = definition
            .morphs
            .iter()
            .position(|morph| morph.name == name)
            .ok_or_else(|| Error::invalid_input(format!("definition {} has no morph named `{name}`", id.0)))?;
        Ok(definition.morphs.remove(index))
    }

    /// 一个定义的形态目标；没有时为空。
    #[must_use]
    pub fn morphs(&self, id: DefinitionId) -> &[Morph] {
        self.definition(id).map_or(&[], |definition| definition.morphs.as_slice())
    }

    /// 把 `joint` 的权重抹到一个定义上，笔心、半径与坐标都在定义空间里。
    ///
    /// 只有已经写好完整权重的定义才能抹；一笔抹完仍是合法绑定，否则整笔拒绝。
    ///
    /// # Errors
    /// 定义不存在、这份定义还没有权重、笔参数非法，或抹完不再是合法绑定。
    pub fn paint_weights(&mut self, id: DefinitionId, joint: u32, point: Vec3, radius: f32, weight: f32) -> Result<usize, Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        if definition.weights.is_empty() {
            return Err(Error::invalid_input(format!("definition {} has no weights to paint", id.0)));
        }
        let mesh = definition.mesh.clone();
        skin::paint(&mesh, &mut definition.weights, joint, point, radius, weight)
    }

    /// The mesh of a definition, for a verb that reads it.
    #[must_use]
    pub fn definition_mesh(&self, id: DefinitionId) -> Option<&Mesh> {
        self.definition(id).map(|definition| &definition.mesh)
    }

    /// 控制笼先按形态叠加，再走修改器栈；渲染、测量与导出都用这一份。
    ///
    /// # Errors
    /// 形态或栈里有一层求值失败时返回该层的错误；定义不存在时返回 `Ok(None)`。
    pub fn evaluated_mesh(&self, id: DefinitionId) -> Result<Option<Mesh>, Error> {
        match self.definition(id) {
            None => Ok(None),
            Some(definition) => {
                let shaped = morph::apply(&definition.mesh, &definition.morphs)?;
                shaped.evaluate(&definition.modifiers).map(Some)
            }
        }
    }

    /// 用给定的形态权重替代已写权重后求值。
    ///
    /// 导出器需要 glTF 的语义：一份中性网加每个目标 1.0 时的位移。所以先传全 0
    /// 得到中性网，再逐一把某个权重设成 1 得到该目标的形状，两者之差就是目标。
    /// 权重按形态顺序给出，多出的忽略、缺的按 0 算，文档本身不被改写。
    ///
    /// # Errors
    /// 权重不是有限数，或形态/栈求值失败；定义不存在时返回 `Ok(None)`。
    pub fn evaluated_mesh_with_morphs(&self, id: DefinitionId, weights: &[f32]) -> Result<Option<Mesh>, Error> {
        let Some(definition) = self.definition(id)
        else {
            return Ok(None);
        };
        if !weights.iter().all(|weight| weight.is_finite()) {
            return Err(Error::invalid_input("morph weights must all be numbers"));
        }
        let mut morphs = definition.morphs.clone();
        for (index, morph) in morphs.iter_mut().enumerate() {
            morph.weight = weights.get(index).copied().unwrap_or(0.0);
        }
        let shaped = morph::apply(&definition.mesh, &morphs)?;
        shaped.evaluate(&definition.modifiers).map(Some)
    }

    /// 往定义栈尾追加一层修改器，并立刻按当前求值结果校验它。
    ///
    /// # Errors
    /// 定义不存在、下标参数非法，或这一层在当前求值网格上无法求值；
    /// 失败时栈保持原样。
    pub fn add_modifier(&mut self, id: DefinitionId, modifier: Modifier) -> Result<usize, Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        let mut candidate = definition.modifiers.clone();
        candidate.push(modifier);
        definition.mesh.evaluate(&candidate)?;
        definition.modifiers = candidate;
        Ok(definition.modifiers.len() - 1)
    }

    /// 摘掉栈里的一层并返回它。
    ///
    /// # Errors
    /// 定义不存在或下标越界。
    pub fn remove_modifier(&mut self, id: DefinitionId, index: usize) -> Result<Modifier, Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        if index >= definition.modifiers.len() {
            return Err(Error::invalid_input(format!("modifier {index} does not exist; the stack has {} layers", definition.modifiers.len())));
        }
        Ok(definition.modifiers.remove(index))
    }

    /// 替换栈里某一层，其余层顺序不变；新层必须能在当前控制笼上求值。
    ///
    /// # Errors
    /// 定义不存在、下标越界，或新层在当前控制笼上无法求值；失败时栈保持原样。
    pub fn update_modifier(&mut self, id: DefinitionId, index: usize, modifier: Modifier) -> Result<(), Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        if index >= definition.modifiers.len() {
            return Err(Error::invalid_input(format!("modifier {index} does not exist; the stack has {} layers", definition.modifiers.len())));
        }
        let mut candidate = definition.modifiers.clone();
        candidate[index] = modifier;
        definition.mesh.evaluate(&candidate)?;
        definition.modifiers = candidate;
        Ok(())
    }

    /// 把一层从 `from` 挪到 `to`，其余层相对顺序不变。
    ///
    /// # Errors
    /// 定义不存在、任一序号越界，或新顺序无法求值；失败时顺序不变。
    pub fn reorder_modifier(&mut self, id: DefinitionId, from: usize, to: usize) -> Result<(), Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        let count = definition.modifiers.len();
        if from >= count || to >= count {
            return Err(Error::invalid_input(format!("reorder needs two indexes below {count}, got {from} and {to}")));
        }
        let mut candidate = definition.modifiers.clone();
        let moved = candidate.remove(from);
        candidate.insert(to, moved);
        definition.mesh.evaluate(&candidate)?;
        definition.modifiers = candidate;
        Ok(())
    }

    /// 把栈烘到这一层（含）为止，剩下的层保留。
    ///
    /// # Errors
    /// 定义不存在、下标越界、求值失败，或烘完后剩下的层引用了不再存在的 id；
    /// 失败时定义保持原样。
    pub fn apply_modifier(&mut self, id: DefinitionId, index: usize) -> Result<(), Error> {
        let definition = self
            .definitions
            .iter_mut()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        if index >= definition.modifiers.len() {
            return Err(Error::invalid_input(format!("modifier {index} does not exist; the stack has {} layers", definition.modifiers.len())));
        }
        let (baked, rest) = crate::modifier::bake(&definition.mesh, &definition.modifiers, index)?;
        baked.evaluate(&rest)?;
        definition.mesh = baked;
        definition.modifiers = rest;
        Ok(())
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
        self.objects.push(Object { id, name: name.trim().to_owned(), definition, transform, visible: true, material_overrides: BTreeMap::new() });
        Ok(id)
    }

    /// 改写一个摆放的材质槽映射：只影响这个摆放，同一定义的其它实例不变。
    ///
    /// `material` 为目标材质槽；传 `None` 清除该槽的覆盖，回到定义自己的材质。
    /// 返回该槽当前生效的覆盖值。
    ///
    /// # Errors
    /// 摆放不存在，或源槽/目标槽索引越出文档的材质表。
    pub fn set_material_override(&mut self, id: ObjectId, slot: u16, material: Option<u16>) -> Result<Option<u16>, Error> {
        if slot as usize >= self.materials.len() {
            return Err(Error::invalid_input(format!("material slot {slot} does not exist")));
        }
        if let Some(target) = material
            && target as usize >= self.materials.len()
        {
            return Err(Error::invalid_input(format!("material slot {target} does not exist")));
        }
        let object = self
            .objects
            .iter_mut()
            .find(|object| object.id == id)
            .ok_or_else(|| Error::invalid_input(format!("object {} does not exist", id.0)))?;
        match material {
            Some(target) => {
                object.material_overrides.insert(slot, target);
            }
            None => {
                object.material_overrides.remove(&slot);
            }
        }
        Ok(object.material_overrides.get(&slot).copied())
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
        self.materials.push(MaterialSlot {
            name: name.to_owned(),
            color: color.to_owned(),
            texture: None,
            normal_texture: None,
            metallic_roughness_texture: None,
            metallic_factor: None,
            roughness_factor: None,
            normal_scale: None,
            alpha_mode: MaterialAlphaMode::Opaque,
            alpha_cutoff: default_alpha_cutoff(),
            double_sided: false,
            base_color_factor: None,
            toon_layers: None,
            mtoon: None,
            emission: None,
            uv_transform: None,
        });
        Ok(index)
    }

    /// Stores or clears the exact linear RGBA base factor of one material slot.
    ///
    /// # Errors
    /// An unknown slot or a non-finite/negative factor is `invalid_input`.
    pub fn set_material_base_factor(&mut self, slot: u16, factor: Option<[f32; 4]>) -> Result<(), Error> {
        let index = slot as usize;
        let Some(existing) = self.materials.get(index) else {
            return Err(Error::invalid_input(format!("material slot {slot} does not exist")));
        };
        if let Some(values) = factor
            && (!values.iter().all(|value| value.is_finite()) || values.iter().any(|value| *value < 0.0))
        {
            return Err(Error::invalid_input(format!("material `{}` has an invalid linear base factor", existing.name)));
        }
        self.materials[index].base_color_factor = factor;
        Ok(())
    }

    /// Sets the scalar metallic, roughness and normal-map strength of one slot.
    ///
    /// Metallic and roughness values are multipliers of any bound
    /// metallic-roughness texture (channel G roughness, channel B metallic) and
    /// also drive specular highlights without a texture when set. `None` clears
    /// the corresponding field back to the texture/legacy default.
    ///
    /// # Errors
    /// An unknown slot, a non-finite factor or a metallic/roughness factor outside
    /// `[0, 1]` is `invalid_input` and leaves every slot unchanged.
    pub fn set_material_pbr_factors(
        &mut self,
        slot: u16,
        metallic_factor: Option<f32>,
        roughness_factor: Option<f32>,
        normal_scale: Option<f32>,
    ) -> Result<(), Error> {
        let index = usize::from(slot);
        let Some(existing) = self.materials.get(index) else {
            return Err(Error::invalid_input(format!("material slot {slot} does not exist")));
        };
        for (label, value) in [("metallic", metallic_factor), ("roughness", roughness_factor)] {
            if let Some(v) = value
                && (!v.is_finite() || !(0.0..=1.0).contains(&v))
            {
                return Err(Error::invalid_input(format!("material `{}` has an invalid {label} factor (expected finite value in [0, 1])", existing.name)));
            }
        }
        if normal_scale.is_some_and(|scale| !scale.is_finite()) {
            return Err(Error::invalid_input(format!("material `{}` has a non-finite normal scale", existing.name)));
        }
        self.materials[index].metallic_factor = metallic_factor;
        self.materials[index].roughness_factor = roughness_factor;
        self.materials[index].normal_scale = normal_scale;
        Ok(())
    }

    /// Sets texture references for the source Toon colour layers.
    pub fn set_material_toon_layers(&mut self, slot: u16, layers: ToonLayers) -> Result<(), Error> {
        for texture in layers.ramp.into_iter().chain(layers.sphere.map(|(texture, _)| texture)) {
            if self.textures.get(usize::from(texture)).is_none() {
                return Err(Error::invalid_input(format!("toon layer names missing texture {texture}")));
            }
        }
        let entry = self.materials.get_mut(usize::from(slot))
            .ok_or_else(|| Error::invalid_input(format!("material slot {slot} does not exist")))?;
        entry.toon_layers = (layers != ToonLayers::default()).then_some(layers);
        Ok(())
    }

    /// Assigns the directional MToon inputs for this material.
    pub fn set_material_mtoon(&mut self, slot: u16, mtoon: Option<MtoonShading>) -> Result<(), Error> {
        if let Some(shade) = mtoon {
            shade.validate(&self.textures)?;
        }
        self.materials.get_mut(usize::from(slot))
            .ok_or_else(|| Error::invalid_input(format!("material slot {slot} does not exist")))?
            .mtoon = mtoon;
        Ok(())
    }

    /// Assigns a shared UV transform; identity is stored in its canonical absent form.
    pub fn set_material_uv_transform(&mut self, slot: u16, transform: MaterialUvTransform) -> Result<(), Error> {
        if !transform.is_finite() {
            return Err(Error::invalid_input("material UV transform must be finite"));
        }
        self.materials.get_mut(usize::from(slot))
            .ok_or_else(|| Error::invalid_input(format!("material slot {slot} does not exist")))?
            .uv_transform = (transform != MaterialUvTransform::IDENTITY).then_some(transform);
        Ok(())
    }

    pub fn set_material_emission(&mut self, slot: u16, emission: Option<EmissionLayer>) -> Result<(), Error> {
        if let Some(value) = emission {
            if [value.texture, value.mask].into_iter().flatten().any(|id| self.textures.get(usize::from(id)).is_none())
                || !value.color.iter().all(|v| v.is_finite() && *v >= 0.0)
                || !value.strength.is_finite() || value.strength < 0.0
            {
                return Err(Error::invalid_input("material emission has an invalid texture, colour or strength"));
            }
        }
        self.materials.get_mut(usize::from(slot))
            .ok_or_else(|| Error::invalid_input(format!("material slot {slot} does not exist")))?
            .emission = emission;
        Ok(())
    }

    /// Updates alpha mode, cutoff and double-sided visibility of one slot.
    ///
    /// # Errors
    /// An unknown slot or a non-finite/out-of-range cutoff is `invalid_input`.
    pub fn set_material_surface(&mut self, slot: u16, alpha_mode: MaterialAlphaMode, alpha_cutoff: f32, double_sided: bool) -> Result<(), Error> {
        let index = slot as usize;
        let Some(existing) = self.materials.get(index) else {
            return Err(Error::invalid_input(format!("material slot {slot} does not exist")));
        };
        if !alpha_cutoff.is_finite() || !(0.0..=1.0).contains(&alpha_cutoff) {
            return Err(Error::invalid_input(format!("material `{}` needs alpha cutoff in [0, 1], got {alpha_cutoff}", existing.name)));
        }
        let slot = &mut self.materials[index];
        slot.alpha_mode = alpha_mode;
        slot.alpha_cutoff = alpha_cutoff;
        slot.double_sided = double_sided;
        Ok(())
    }

    /// Updates one existing material slot's base colour, keeping its name and
    /// any texture maps.
    ///
    /// # Errors
    /// An unknown slot or unreadable colour is `invalid_input`; the slot stays
    /// untouched.
    pub fn update_material(&mut self, slot: u16, color: &str) -> Result<(), Error> {
        let index = slot as usize;
        let Some(existing) = self.materials.get(index) else {
            return Err(Error::invalid_input(format!("material slot {slot} does not exist")));
        };
        let name = existing.name.clone();
        if geometry::parse(color).is_none() {
            return Err(Error::invalid_input(format!("material `{name}` has an unreadable colour `{color}`")));
        }
        self.materials[index].color = color.to_owned();
        self.materials[index].base_color_factor = None;
        Ok(())
    }

    /// 文档里的内嵌纹理，按加入顺序。
    #[must_use]
    pub fn textures(&self) -> &[Texture] {
        &self.textures
    }

    /// 往文档里加一份内嵌纹理并回答它的下标。
    ///
    /// # Errors
    /// 名字为空或重复、媒体类型不是 `image/png`、字节为空或不是 PNG 签名。
    pub fn add_texture(&mut self, name: &str, media_type: &str, bytes: Vec<u8>) -> Result<u16, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::invalid_input("a texture needs a name"));
        }
        if self.textures.iter().any(|texture| texture.name == name) {
            return Err(Error::invalid_input(format!("texture `{name}` is declared twice")));
        }
        if !media_type.eq_ignore_ascii_case("image/png") {
            return Err(Error::invalid_input(format!("texture `{name}` is `{media_type}`, only `image/png` is written")));
        }
        if !bytes.starts_with(&PNG_SIGNATURE) {
            return Err(Error::invalid_input(format!("texture `{name}` is not a PNG file")));
        }
        let index = u16::try_from(self.textures.len()).map_err(|_| Error::invalid_input("too many textures"))?;
        self.textures.push(Texture { name: name.to_owned(), media_type: "image/png".to_owned(), bytes });
        Ok(index)
    }

    /// 把一个材质槽指向某份纹理，或清掉贴图。
    ///
    /// # Errors
    /// 材质槽或纹理下标不存在。
    pub fn assign_texture(&mut self, slot: u16, texture: Option<u16>) -> Result<(), Error> {
        self.assign_texture_usage(slot, texture, TextureUsage::Base)
    }

    /// 把一个材质槽的某条用途指向某份纹理，或清掉它。
    ///
    /// # Errors
    /// 材质槽或纹理下标不存在。
    pub fn assign_texture_usage(&mut self, slot: u16, texture: Option<u16>, usage: TextureUsage) -> Result<(), Error> {
        if let Some(texture) = texture
            && self.textures.get(texture as usize).is_none()
        {
            return Err(Error::invalid_input(format!("texture {texture} does not exist")));
        }
        let entry =
            self.materials.get_mut(slot as usize).ok_or_else(|| Error::invalid_input(format!("material slot {slot} does not exist")))?;
        match usage {
            TextureUsage::Base => entry.texture = texture,
            TextureUsage::Normal => entry.normal_texture = texture,
            TextureUsage::MetallicRoughness => entry.metallic_roughness_texture = texture,
        }
        Ok(())
    }

    /// 文档里的动作片段，按加入顺序。
    #[must_use]
    pub fn clips(&self) -> &[ClipRecord] {
        &self.clips
    }

    /// 按名字取一个片段。
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&ClipRecord> {
        self.clips.iter().find(|clip| clip.name == name)
    }

    pub(crate) fn validate_material_pose_slots(&self, poses: &[crate::MaterialPose]) -> Result<(), Error> {
        for pose in poses {
            let material = self.materials.get(usize::from(pose.slot))
                .ok_or_else(|| Error::invalid_input(format!("clip names missing material slot {}", pose.slot)))?;
            if pose.has_mtoon_channels() && material.mtoon.is_none() {
                return Err(Error::invalid_input(format!("clip names MToon colour on non-MToon slot {}", pose.slot)));
            }
            if pose.outline_color.is_some() && material.mtoon.and_then(|m| m.outline).is_none() {
                return Err(Error::invalid_input(format!("clip names outline colour on slot {} without an outline", pose.slot)));
            }
            if pose.matcap_color.is_some() && material.mtoon.and_then(|m| m.rim).and_then(|r| r.matcap).is_none() {
                return Err(Error::invalid_input(format!("clip names MatCap colour on slot {} without a MatCap texture", pose.slot)));
            }
        }
        Ok(())
    }

    /// 把一个片段存进文档。
    ///
    /// 片段的关节按名字点名：装了骨架就核对每个名字都能在骨架里找到；形态轨道
    /// 必须点到已存在的定义与形态。这样一份存下来的片段不会在重开后指向别的
    /// 骨头或一个不存在的形态。
    ///
    /// # Errors
    /// 片段本身不合格、名字重复、关节名不在骨架里、定义或形态不存在。
    pub fn add_clip(&mut self, clip: ClipRecord) -> Result<(), Error> {
        clip.validate()?;
        if let Some(motion) = &clip.timed_motion { motion.check_targets(self)?; }
        self.validate_material_pose_slots(clip.material_poses.as_slice())?;
        if let Some(motion) = &clip.fbx_motion { motion.check_skeleton(self.skeleton())?; }
        if let Some(motion) = &clip.vmd_motion { motion.check_skeleton(self.skeleton())?; }
        if self.clip(&clip.name).is_some() {
            return Err(Error::invalid_input(format!("clip `{}` is declared twice", clip.name)));
        }
        if let Some(skeleton) = &self.skeleton {
            for track in &clip.tracks {
                if skeleton.joint_by_name(&track.joint).is_none() {
                    return Err(Error::invalid_input(format!("clip `{}` names the unknown joint `{}`", clip.name, track.joint)));
                }
            }
            for track in &clip.translations {
                if skeleton.joint_by_name(&track.joint).is_none() {
                    return Err(Error::invalid_input(format!("clip `{}` names the unknown joint `{}`", clip.name, track.joint)));
                }
            }
        }
        for track in &clip.morphs {
            let definition = self
                .definition(DefinitionId(track.definition))
                .ok_or_else(|| Error::invalid_input(format!("clip `{}` names the missing definition {}", clip.name, track.definition)))?;
            if !definition.morphs.iter().any(|morph| morph.name == track.morph) {
                return Err(Error::invalid_input(format!(
                    "clip `{}` names the unknown morph `{}` of `{}`",
                    clip.name, track.morph, definition.name
                )));
            }
        }
        for track in &clip.objects {
            if !self.objects.iter().any(|object| object.name == track.object) {
                return Err(Error::invalid_input(format!("clip `{}` names the unknown placement `{}`", clip.name, track.object)));
            }
        }
        self.clips.push(clip);
        Ok(())
    }

    /// 按名字摘掉一个片段。
    ///
    /// # Errors
    /// 没有这个片段。
    pub fn remove_clip(&mut self, name: &str) -> Result<(), Error> {
        let index = self
            .clips
            .iter()
            .position(|clip| clip.name == name)
            .ok_or_else(|| Error::invalid_input(format!("clip `{name}` does not exist")))?;
        self.clips.remove(index);
        Ok(())
    }

    /// 移除一个摆放；仍被动作片段的摆放轨点名时拒绝。
    ///
    /// 删除后该 id 不再出现于任何求值或导出；不会回收给后续摆放复用。
    ///
    /// # Errors
    /// 摆放不存在，或仍有片段按名字驱动这个摆放。
    pub fn remove_object(&mut self, id: ObjectId) -> Result<Object, Error> {
        let index = self
            .objects
            .iter()
            .position(|object| object.id == id)
            .ok_or_else(|| Error::invalid_input(format!("object {} does not exist", id.0)))?;
        let name = self.objects[index].name.clone();
        if let Some(clip) = self.clips.iter().find(|clip| clip.objects.iter().any(|track| track.object == name)) {
            return Err(Error::invalid_input(format!("object `{name}` is still driven by clip `{}`", clip.name)));
        }
        Ok(self.objects.remove(index))
    }

    /// 移除一份定义；仍被摆放或动作片段的形态轨引用时拒绝。
    ///
    /// # Errors
    /// 定义不存在、仍有摆放引用它，或仍有片段的形态轨点名它的 id。
    pub fn remove_definition(&mut self, id: DefinitionId) -> Result<Definition, Error> {
        let index = self
            .definitions
            .iter()
            .position(|definition| definition.id == id)
            .ok_or_else(|| Error::invalid_input(format!("definition {} does not exist", id.0)))?;
        if let Some(object) = self.objects.iter().find(|object| object.definition == id) {
            return Err(Error::invalid_input(format!("definition {} is still used by object `{}`", id.0, object.name)));
        }
        if let Some(clip) = self.clips.iter().find(|clip| clip.morphs.iter().any(|track| track.definition == id.0)) {
            return Err(Error::invalid_input(format!("definition {} is still driven by clip `{}`", id.0, clip.name)));
        }
        Ok(self.definitions.remove(index))
    }

    /// 文档里持久化的模型实例记录，按写入顺序。
    #[must_use]
    pub fn models(&self) -> &[ModelInstanceRecord] {
        &self.models
    }

    /// 写入或替换一条模型实例记录（按 `path` 识别）。
    ///
    /// # Errors
    /// 记录字段为空、参数不是有限数、端口坐标非有限，或产物 id 指向不存在的
    /// 摆放或定义。
    pub fn upsert_model(&mut self, record: ModelInstanceRecord) -> Result<(), Error> {
        validate_model_record(&record, &self.definitions, &self.objects)?;
        if let Some(existing) = self.models.iter_mut().find(|entry| entry.path == record.path) {
            *existing = record;
        }
        else {
            self.models.push(record);
        }
        Ok(())
    }

    /// 按路径移除一条模型实例记录，回答是否曾经存在。
    pub fn remove_model(&mut self, path: &str) -> bool {
        let before = self.models.len();
        self.models.retain(|entry| entry.path != path);
        before != self.models.len()
    }

    /// 文档里的时间轴音轨；没有音轨时返回 `None`。
    #[must_use]
    pub fn audio(&self) -> Option<&AudioTimelineRecord> {
        self.audio.as_ref()
    }

    /// 替换或清除时间轴音轨；清除不触碰几何、材质与动作。
    ///
    /// # Errors
    /// 音轨记录不合法时返回 `invalid_input`，文档保持原样。
    pub fn set_audio(&mut self, audio: Option<AudioTimelineRecord>) -> Result<(), Error> {
        if let Some(record) = &audio {
            record.validate()?;
        }
        self.audio = audio;
        Ok(())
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

    /// 可见放置的求值包围盒：镜像、细分之后图画多大，这里就报多大。
    ///
    /// # Errors
    /// 某个定义的栈求值失败时返回该错误。
    pub fn evaluated_world_bounds(&self) -> Result<Aabb3, Error> {
        let mut bounds = Aabb3::empty();
        for object in self.objects.iter().filter(|object| object.visible) {
            if let Some(mesh) = self.evaluated_mesh(object.definition)? {
                bounds = bounds.union(mesh.bounds().transformed(&object.transform));
            }
        }
        Ok(bounds)
    }

    /// 一个放置的求值包围盒；对象不存在时返回 `Ok(None)`。
    ///
    /// # Errors
    /// 该定义的栈求值失败时返回该错误。
    pub fn evaluated_object_bounds(&self, id: ObjectId) -> Result<Option<Aabb3>, Error> {
        let Some(object) = self.object(id)
        else {
            return Ok(None);
        };
        Ok(self.evaluated_mesh(object.definition)?.map(|mesh| mesh.bounds().transformed(&object.transform)))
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
            textures: self.textures.len(),
            clips: self.clips.len(),
        }
    }

    /// A cheap preview of every definition: counts and bounds, no pixels.
    #[must_use]
    pub fn previews(&self) -> Vec<MeshPreview> {
        self.definitions
            .iter()
            .map(|definition| {
                let evaluated = definition.mesh.evaluate(&definition.modifiers);
                let (faces, vertices, stack_ok) = match &evaluated {
                    Ok(mesh) => (mesh.face_count(), mesh.vertex_count(), true),
                    Err(_) => (definition.mesh.face_count(), definition.mesh.vertex_count(), false),
                };
                MeshPreview {
                    definition: definition.id,
                    name: definition.name.clone(),
                    vertices: definition.mesh.vertex_count(),
                    faces: definition.mesh.face_count(),
                    bounds: definition.mesh.bounds(),
                    groups: definition.mesh.face_groups().keys().cloned().collect(),
                    uv_corners: definition.mesh.corner_uvs().len(),
                    seams: definition.mesh.seams().len(),
                    modifiers: definition.modifiers.len(),
                    evaluated_faces: faces,
                    evaluated_vertices: vertices,
                    stack_ok,
                    skinned: !definition.weights.is_empty(),
                    weighted_vertices: definition.weights.len(),
                    morphs: definition.morphs.len(),
                }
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
        for slot in &self.materials {
            if slot.uv_transform.is_some_and(|value| !value.is_finite()) {
                return Err(Error::invalid_input(format!("material {} has a non-finite UV transform", slot.name)));
            }
            if !slot.alpha_cutoff.is_finite() || !(0.0..=1.0).contains(&slot.alpha_cutoff) {
                return Err(Error::invalid_input(format!("material `{}` needs alpha cutoff in [0, 1]", slot.name)));
            }
            if let Some(values) = slot.base_color_factor
                && (!values.iter().all(|value| value.is_finite()) || values.iter().any(|value| *value < 0.0))
            {
                return Err(Error::invalid_input(format!("material `{}` has an invalid linear base factor", slot.name)));
            }
            if let Some(shade) = slot.mtoon {
                shade.validate(&self.textures).map_err(|error| error.with_context("material", slot.name.clone()))?;
            }
            let toon = slot.toon_layers.unwrap_or_default();
            for (usage, texture) in [
                ("base colour", slot.texture), ("normal", slot.normal_texture), ("metallic-roughness", slot.metallic_roughness_texture),
                ("toon ramp", toon.ramp), ("sphere colour", toon.sphere.map(|(texture, _)| texture)),
            ] {
                if let Some(texture) = texture
                    && self.textures.get(texture as usize).is_none()
                {
                    return Err(Error::invalid_input(format!("material `{}` names missing texture {texture} as its {usage}", slot.name)));
                }
            }
            if let Some(emission) = slot.emission {
                for texture in [emission.texture, emission.mask].into_iter().flatten() {
                    if self.textures.get(usize::from(texture)).is_none() {
                        return Err(Error::invalid_input(format!("material {} names missing emission texture {texture}", slot.name)));
                    }
                }
                if !emission.color.iter().all(|v| v.is_finite() && *v >= 0.0)
                    || !emission.strength.is_finite() || emission.strength < 0.0
                {
                    return Err(Error::invalid_input(format!("material {} has invalid emission colour or strength", slot.name)));
                }
            }
        }
        for definition in &self.definitions {
            definition.mesh.validate()?;
            definition.mesh.evaluate(&definition.modifiers).map_err(|error| error.with_context("definition", definition.name.clone()))?;
            skin::validate(&definition.mesh, &definition.weights).map_err(|error| error.with_context("definition", definition.name.clone()))?;
            if let Some(skeleton) = &self.skeleton {
                check_joints(definition, skeleton)?;
            }
            let mut names = std::collections::BTreeSet::new();
            for morph in &definition.morphs {
                morph::validate(&definition.mesh, morph).map_err(|error| error.with_context("definition", definition.name.clone()))?;
                if !names.insert(morph.name.as_str()) {
                    return Err(Error::invalid_input(format!("definition `{}` names the morph `{}` twice", definition.name, morph.name)));
                }
            }
            for face in definition.mesh.faces() {
                if face.material >= material_count {
                    return Err(Error::invalid_input(format!("face {} uses material slot {} of {}", face.id.0, face.material, material_count)));
                }
            }
        }
        for object in &self.objects {
            if self.definition(object.definition).is_none() {
                return Err(Error::invalid_input(format!("object {} names missing definition {}", object.id.0, object.definition.0)));
            }
            for (slot, target) in &object.material_overrides {
                if *slot >= material_count || *target >= material_count {
                    return Err(Error::invalid_input(format!(
                        "object `{}` overrides material slot {slot} to {target} of {material_count}",
                        object.name
                    )));
                }
            }
        }
        Self::check_humanoid(&self.humanoid, self.skeleton())?;
        if let Some(maps) = self.expression_gaze {
            crate::timed_motion::check_gaze_maps(maps)?;
        }
        let mut clip_names = std::collections::BTreeSet::new();
        for clip in &self.clips {
            clip.validate()?;
            if let Some(motion) = &clip.timed_motion { motion.check_targets(self)?; }
            self.validate_material_pose_slots(clip.material_poses.as_slice())?;
            if let Some(motion) = &clip.fbx_motion { motion.check_skeleton(self.skeleton())?; }
            if let Some(motion) = &clip.vmd_motion { motion.check_skeleton(self.skeleton())?; }
            if !clip_names.insert(clip.name.as_str()) {
                return Err(Error::invalid_input(format!("clip `{}` is declared twice", clip.name)));
            }
            for track in &clip.tracks {
                if let Some(skeleton) = &self.skeleton
                    && skeleton.joint_by_name(&track.joint).is_none()
                {
                    return Err(Error::invalid_input(format!("clip `{}` names the unknown joint `{}`", clip.name, track.joint)));
                }
            }
            for track in &clip.translations {
                if let Some(skeleton) = &self.skeleton
                    && skeleton.joint_by_name(&track.joint).is_none()
                {
                    return Err(Error::invalid_input(format!("clip `{}` names the unknown joint `{}`", clip.name, track.joint)));
                }
            }
            for track in &clip.morphs {
                let definition = self.definition(DefinitionId(track.definition)).ok_or_else(|| {
                    Error::invalid_input(format!("clip `{}` names the missing definition {}", clip.name, track.definition))
                })?;
                if !definition.morphs.iter().any(|morph| morph.name == track.morph) {
                    return Err(Error::invalid_input(format!(
                        "clip `{}` names the unknown morph `{}` of `{}`",
                        clip.name, track.morph, definition.name
                    )));
                }
            }
            for track in &clip.objects {
                if !self.objects.iter().any(|object| object.name == track.object) {
                    return Err(Error::invalid_input(format!("clip `{}` names the unknown placement `{}`", clip.name, track.object)));
                }
            }
        }
        if let Some(audio) = &self.audio {
            audio.validate()?;
        }
        let mut model_paths = std::collections::BTreeSet::new();
        for model in &self.models {
            validate_model_record(model, &self.definitions, &self.objects)?;
            if !model_paths.insert(model.path.as_str()) {
                return Err(Error::invalid_input(format!("model instance `{}` is declared twice", model.path)));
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

/// 一条定义里的权重是否都指向这副骨架。
fn check_joints(definition: &Definition, skeleton: &Skeleton) -> Result<(), Error> {
    check_joints_of(&definition.name, &definition.weights, skeleton)
}

/// 权重按编号找关节：编号必须落在骨架里，否则这份资产导不出去。
fn check_joints_of(name: &str, weights: &[WeightedVertex], skeleton: &Skeleton) -> Result<(), Error> {
    let joints = skeleton.len() as u32;
    for weighted in weights {
        for influence in &weighted.influences {
            if influence.joint >= joints {
                return Err(Error::invalid_input(format!(
                    "definition `{name}` binds vertex {} to joint {} of {joints}",
                    weighted.vertex.0, influence.joint
                )));
            }
        }
    }
    Ok(())
}

/// 核对一条模型实例记录：身份非空、参数与端口有限、产物 id 都存在。
fn validate_model_record(record: &ModelInstanceRecord, definitions: &[Definition], objects: &[Object]) -> Result<(), Error> {
    if record.key.trim().is_empty() || record.path.trim().is_empty() || record.definition_key.trim().is_empty() {
        return Err(Error::invalid_input(format!(
            "model instance `{}` needs a key, a path and a definition key",
            record.path
        )));
    }
    for (name, value) in &record.params {
        if name.trim().is_empty() {
            return Err(Error::invalid_input(format!("model instance `{}` has an unnamed parameter", record.path)));
        }
        if let ModelParamValue::Number(number) = value
            && !number.is_finite()
        {
            return Err(Error::invalid_input(format!(
                "model instance `{}` parameter `{name}` is not a finite number",
                record.path
            )));
        }
    }
    for (name, port) in &record.ports {
        if name.trim().is_empty() {
            return Err(Error::invalid_input(format!("model instance `{}` has an unnamed port", record.path)));
        }
        let finite3 = |value: [f32; 3]| value.iter().all(|entry| entry.is_finite());
        let valid = finite3(port.point)
            && port.normal.is_none_or(finite3)
            && port.up.is_none_or(finite3)
            && port.rotation.is_none_or(|value| value.iter().all(|entry| entry.is_finite()));
        if !valid {
            return Err(Error::invalid_input(format!(
                "model instance `{}` port `{name}` has a non-finite value",
                record.path
            )));
        }
    }
    for id in &record.objects {
        if !objects.iter().any(|object| object.id.0 == *id) {
            return Err(Error::invalid_input(format!(
                "model instance `{}` names missing placement {id}",
                record.path
            )));
        }
    }
    for id in &record.definitions {
        if !definitions.iter().any(|definition| definition.id.0 == *id) {
            return Err(Error::invalid_input(format!(
                "model instance `{}` names missing definition {id}",
                record.path
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FaceId;
    use geometry::Quat;
    use serde_json::json;

    fn boxed_document() -> (MeshDocument, DefinitionId, ObjectId) {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).unwrap();
        let object = document.add_object("crate-a", definition, Affine3::IDENTITY).unwrap();
        (document, definition, object)
    }

    fn joint(name: &str, parent: Option<&str>, head: Vec3, tail: Vec3) -> JointRecord {
        JointRecord {
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
            head,
            tail,
            up: [0.0, 0.0, 1.0],
            role: media_skeletal_animation::JointRole::Deform,
            hinge: None,
        }
    }

    #[test]
    fn a_document_carries_a_skeleton_its_weights_point_into() {
        let (mut document, definition, _) = boxed_document();
        let joints = [
            joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0]),
            joint("top", Some("root"), [0.0, 100.0, 0.0], [0.0, 150.0, 0.0]),
        ];
        document.set_skeleton(&joints).expect("a skeleton");
        assert_eq!(document.skeleton().map(|skeleton| skeleton.len()), Some(2));
        assert_eq!(document.skeleton_records(), joints, "the records come back as authored");
        // Weights are checked against the skeleton once it exists.
        let vertices = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id.0).collect::<Vec<_>>();
        let bound: Vec<WeightedVertex> = vertices
            .iter()
            .map(|vertex| WeightedVertex { vertex: crate::VertexId(*vertex), influences: vec![crate::skin::Influence { joint: 1, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound.clone()).expect("joint one exists");
        let mut outside = bound.clone();
        outside[0].influences[0].joint = 2;
        let error = document.set_weights(definition, outside).expect_err("joint two does not exist");
        assert!(error.message.contains("joint 2 of 2"), "{}", error.message);
        // A loaded document keeps the skeleton, and a mismatched one is refused.
        let text = document.to_json().expect("json");
        let reopened = MeshDocument::from_json(&text).expect("the same document");
        assert_eq!(reopened.skeleton_records(), joints);
        // The skeleton cannot leave while weights still name its joints.
        let error = document.clear_skeleton().expect_err("the weights still need names");
        assert!(error.message.contains("still carries weights"), "{}", error.message);
        document.clear_weights(definition).expect("clear the binding");
        document.clear_skeleton().expect("now it can go");
        assert!(document.skeleton().is_none());
    }

    #[test]
    fn a_skeleton_that_leaves_a_bound_definition_behind_is_refused() {
        let (mut document, definition, _) = boxed_document();
        let vertices = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id.0).collect::<Vec<_>>();
        let bound: Vec<WeightedVertex> = vertices
            .iter()
            .map(|vertex| WeightedVertex { vertex: crate::VertexId(*vertex), influences: vec![crate::skin::Influence { joint: 5, weight: 1.0 }] })
            .collect();
        // Without a skeleton the numbering is the host's business, so five is fine.
        document.set_weights(definition, bound).expect("a binding without a skeleton");
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0])];
        let error = document.set_skeleton(&joints).expect_err("joint five is not in this skeleton");
        assert!(error.message.contains("joint 5 of 1"), "{}", error.message);
        assert!(document.skeleton().is_none(), "a refused skeleton is not installed");
    }

    #[test]
    fn a_texture_is_embedded_as_base64_and_named_by_a_material() {
        let (mut document, _, _) = boxed_document();
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1, 2, 3].to_vec();
        let texture = document.add_texture("checker", "image/png", png.clone()).expect("a texture");
        assert_eq!(texture, 0);
        document.assign_texture(0, Some(0)).expect("the default slot takes it");
        assert_eq!(document.materials()[0].texture, Some(0));
        let text = document.to_json().expect("json");
        let payload: serde_json::Value = serde_json::from_str(&text).expect("json");
        let encoded = payload["textures"][0]["bytes"].as_str().expect("the payload is text");
        assert!(!text.contains("137,"), "the payload is not a number array");
        // The document is loadable as it was saved, bytes included.
        let reopened = MeshDocument::from_json(&text).expect("the same document");
        assert_eq!(reopened.textures()[0].bytes, png, "the bytes are the ones that went in");
        assert_eq!(encoded.len(), 16, "eleven bytes need sixteen base64 characters");
        assert_eq!(reopened.materials()[0].texture, Some(0));
        // A dangling texture index is refused when assigned and when loaded.
        let error = document.assign_texture(0, Some(3)).expect_err("no such texture");
        assert!(error.message.contains("texture 3 does not exist"), "{}", error.message);
        let dangling = text.replace("\"texture\":0", "\"texture\":5");
        let error = MeshDocument::from_json(&dangling).expect_err("a material names a missing texture");
        assert!(error.message.contains("names missing texture"), "{}", error.message);
        // Only PNG is stored, and only real PNG bytes.
        let error = document.add_texture("photo", "image/jpeg", vec![1, 2, 3]).expect_err("only png");
        assert!(error.message.contains("image/png"), "{}", error.message);
        let error = document.add_texture("fake", "image/png", vec![0x89, b'P']).expect_err("not a png");
        assert!(error.message.contains("not a PNG"), "{}", error.message);
        let error = document.add_texture("checker", "image/png", png).expect_err("the name is taken");
        assert!(error.message.contains("declared twice"), "{}", error.message);
        // Clearing the assignment goes back to the colour alone.
        document.assign_texture(0, None).expect("clear");
        assert_eq!(document.materials()[0].texture, None);
    }

    #[test]
    fn one_material_names_a_base_normal_and_metallic_roughness_map() {
        let (mut document, _, _) = boxed_document();
        let png = |tag: u8| [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', tag].to_vec();
        for (name, tag) in [("clay", 1), ("grain", 2), ("sheen", 3)] {
            document.add_texture(name, "image/png", png(tag)).expect("a texture");
        }
        document.assign_texture_usage(0, Some(0), TextureUsage::Base).expect("base colour");
        document.assign_texture_usage(0, Some(1), TextureUsage::Normal).expect("normal");
        document.assign_texture_usage(0, Some(2), TextureUsage::MetallicRoughness).expect("metallic-roughness");
        let slot = &document.materials()[0];
        assert_eq!((slot.texture, slot.normal_texture, slot.metallic_roughness_texture), (Some(0), Some(1), Some(2)));
        // All three survive a save and re-open under their wire names.
        let text = document.to_json().expect("json");
        let payload: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(payload["materials"][0]["normalTexture"], json!(1));
        assert_eq!(payload["materials"][0]["metallicRoughnessTexture"], json!(2));
        let reopened = MeshDocument::from_json(&text).expect("the same document");
        assert_eq!(reopened.materials()[0], *slot);
        // Each usage is checked on its own, and the message says which one is broken.
        let dangling = text.replace("\"normalTexture\":1", "\"normalTexture\":5");
        let error = MeshDocument::from_json(&dangling).expect_err("a normal map names a missing texture");
        assert!(error.message.contains("as its normal"), "{}", error.message);
        let error = document.assign_texture_usage(0, Some(9), TextureUsage::MetallicRoughness).expect_err("no such texture");
        assert!(error.message.contains("texture 9 does not exist"), "{}", error.message);
        // Clearing one usage leaves the other two in place.
        document.assign_texture_usage(0, None, TextureUsage::Normal).expect("clear the normal map");
        assert_eq!(document.materials()[0].normal_texture, None);
        assert_eq!(document.materials()[0].metallic_roughness_texture, Some(2));
    }

    #[test]
    fn a_clip_names_joints_and_survives_a_save_and_re_open() {
        let (mut document, _, _) = boxed_document();
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0]), joint("top", Some("root"), [0.0, 100.0, 0.0], [0.0, 150.0, 0.0])];
        document.set_skeleton(&joints).expect("a skeleton");
        let clip = crate::ClipRecord {
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: false,
            expression_overrides: None,
            material_poses: Vec::new(),
            name: "wave".to_owned(),
            length: 12,
            loop_mode: media_skeletal_animation::LoopMode::Repeat,
            window: Some(media_motion::TimeWindow::once(24, 12)),
            tracks: vec![crate::RotationTrack {
                joint: "top".to_owned(),
                keys: vec![
                    crate::RotationKey { at: 0, axis: [0.0, 0.0, 1.0], degrees: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                    crate::RotationKey { at: 12, axis: [0.0, 0.0, 1.0], degrees: 90.0, ease: media_skeletal_animation::Ease::OutCubic, curve: None },
                ],
            }],
            translations: vec![crate::TranslationTrack {
                joint: "root".to_owned(),
                keys: vec![
                    crate::TranslationKey { at: 0, offset: [0.0, 0.0, 0.0], ease: media_skeletal_animation::Ease::Linear, curve: None },
                    crate::TranslationKey { at: 12, offset: [0.0, 40.0, 0.0], ease: media_skeletal_animation::Ease::Linear, curve: None },
                ],
            }],
            objects: vec![crate::ObjectTrack {
                object: "crate-a".to_owned(),
                keys: vec![
                    crate::ObjectKey { at: 0, offset: [0.0, 0.0, 0.0], ease: media_skeletal_animation::Ease::Linear, curve: None },
                    crate::ObjectKey { at: 12, offset: [0.0, 25.0, 0.0], ease: media_skeletal_animation::Ease::Linear, curve: None },
                ],
            }],
            morphs: Vec::new(),
        };
        document.add_clip(clip.clone()).expect("a clip");
        assert_eq!(document.summary().clips, 1);
        let text = document.to_json().expect("json");
        assert!(text.contains("\"window\":{\"start\":24,\"len\":12"), "the window is written: {text}");
        let reopened = MeshDocument::from_json(&text).expect("the same document");
        assert_eq!(reopened.clip("wave"), Some(&clip), "the clip comes back as authored");
        // A second clip with the same name, a joint the skeleton lacks, a window
        // that disagrees with the length, and an unknown morph are all refused.
        let error = document.add_clip(clip.clone()).expect_err("the name is taken");
        assert!(error.message.contains("declared twice"), "{}", error.message);
        let mut stranger = clip.clone();
        stranger.name = "elbow".to_owned();
        stranger.tracks[0].joint = "wing".to_owned();
        let error = document.add_clip(stranger).expect_err("no such joint");
        assert!(error.message.contains("unknown joint"), "{}", error.message);
        let mut stray = clip.clone();
        stray.name = "hop".to_owned();
        stray.objects[0].object = "crate-z".to_owned();
        let error = document.add_clip(stray).expect_err("no such placement");
        assert!(error.message.contains("unknown placement"), "{}", error.message);
        let mut short = clip.clone();
        short.name = "short".to_owned();
        short.window = Some(media_motion::TimeWindow::once(0, 6));
        let error = document.add_clip(short).expect_err("the window is shorter");
        assert!(error.message.contains("time window"), "{}", error.message);
        let mut ghost = clip.clone();
        ghost.name = "ghost".to_owned();
        ghost.morphs = vec![crate::MorphTrack { definition: 0, morph: "puff".to_owned(), keys: vec![crate::WeightKey { at: 0, weight: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None }] }];
        let error = document.add_clip(ghost).expect_err("no such morph");
        assert!(error.message.contains("unknown morph"), "{}", error.message);
        document.remove_clip("wave").expect("remove");
        assert_eq!(document.summary().clips, 0);
        let error = document.remove_clip("wave").expect_err("already gone");
        assert!(error.message.contains("does not exist"), "{}", error.message);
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
    fn a_definition_carries_weights_that_survive_save_and_reopen() {
        let (mut document, definition, _object) = boxed_document();
        let weights: Vec<WeightedVertex> = (0..8)
            .map(|vertex| WeightedVertex {
                vertex: crate::VertexId(vertex),
                influences: vec![crate::Influence { joint: vertex / 4, weight: 1.0 }],
            })
            .collect();
        document.set_weights(definition, weights.clone()).expect("a full binding");
        let preview = document.previews().into_iter().find(|preview| preview.definition == definition).expect("a preview");
        assert!(preview.skinned);
        assert_eq!(preview.weighted_vertices, 8);
        let text = document.to_json().expect("json");
        let reopened = MeshDocument::from_json(&text).expect("a document");
        assert_eq!(reopened.weights(definition), weights.as_slice(), "the binding round-trips");
        assert!(reopened.validate().is_ok());
    }

    #[test]
    fn a_mesh_swap_keeps_a_binding_only_while_it_still_fits() {
        let (mut document, definition, _object) = boxed_document();
        let weights: Vec<WeightedVertex> = (0..8)
            .map(|vertex| WeightedVertex { vertex: crate::VertexId(vertex), influences: vec![crate::Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, weights).expect("a full binding");
        // Replacing the cage with the same box keeps every vertex id.
        let same = Mesh::boxy([100.0, 100.0, 100.0]);
        document.set_definition_mesh(definition, same).expect("the same topology");
        assert_eq!(document.weights(definition).len(), 8);
        // A different topology has vertices the binding never saw, so the swap is
        // refused until the weights are cleared rather than silently deforming
        // half a mesh.
        let boxed = document.definition_mesh(definition).expect("a mesh").clone();
        let top = boxed.face_at([0.0, 50.0, 0.0], 1e-3).expect("the top face");
        let taller = boxed.extrude_faces(&[top], 40.0).expect("an extrusion");
        let error = document.set_definition_mesh(definition, taller.clone()).expect_err("a stale binding");
        assert!(error.message.contains("no weights"), "{}", error.message);
        document.clear_weights(definition).expect("cleared");
        assert!(document.weights(definition).is_empty());
        document.set_definition_mesh(definition, taller).expect("an unskinned swap");
    }

    #[test]
    fn a_broken_binding_is_refused_before_it_reaches_the_document() {
        let (mut document, definition, _object) = boxed_document();
        let partial: Vec<WeightedVertex> = (0..7)
            .map(|vertex| WeightedVertex { vertex: crate::VertexId(vertex), influences: vec![crate::Influence { joint: 0, weight: 1.0 }] })
            .collect();
        let error = document.set_weights(definition, partial).expect_err("one vertex is missing");
        assert!(error.message.contains("no weights"), "{}", error.message);
        assert!(document.weights(definition).is_empty(), "a refusal leaves the old binding alone");
    }

    #[test]
    fn a_brush_reaches_a_definition_only_after_it_has_weights() {
        let (mut document, definition, _object) = boxed_document();
        let error = document.paint_weights(definition, 1, [0.0; 3], 50.0, 1.0).expect_err("nothing to paint yet");
        assert!(error.message.contains("no weights"), "{}", error.message);
        let bound: Vec<WeightedVertex> = (0..8)
            .map(|vertex| WeightedVertex { vertex: crate::VertexId(vertex), influences: vec![crate::Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound).expect("a full binding");
        let painted = document.paint_weights(definition, 1, [-50.0, -50.0, -50.0], 120.0, 1.0).expect("a stroke");
        assert!(painted > 0, "the near corners take the second joint");
        document.validate().expect("the document still validates");
    }

    #[test]
    fn a_morph_reshapes_the_evaluated_mesh_and_its_weight_scales_it() {
        let (mut document, definition, _object) = boxed_document();
        let top: Vec<crate::VertexOffset> = (0..8)
            .filter(|vertex| document.definition_mesh(definition).expect("a mesh").position(crate::VertexId(*vertex)).expect("alive")[1] > 0.0)
            .map(|vertex| crate::VertexOffset { vertex: crate::VertexId(vertex), offset: [0.0, 40.0, 0.0] })
            .collect();
        assert_eq!(top.len(), 4, "the box has four top corners");
        document.add_morph(definition, Morph { normal_offsets: Vec::new(), name: "taller".to_owned(), weight: 1.0, offsets: top.clone() }).expect("a morph");
        let raised = document.evaluated_mesh(definition).expect("evaluated").expect("a mesh");
        assert!((raised.bounds().max[1] - 90.0).abs() < 1e-3, "the top rises by 40 mm");
        assert!((raised.bounds().min[1] + 50.0).abs() < 1e-3, "the bottom stays");
        assert!((document.definition_mesh(definition).expect("cage").bounds().max[1] - 50.0).abs() < 1e-3, "the cage is untouched");
        document.set_morph_weight(definition, "taller", 0.5).expect("half");
        let half = document.evaluated_mesh(definition).expect("evaluated").expect("a mesh");
        assert!((half.bounds().max[1] - 70.0).abs() < 1e-3, "half of the offset");
        let error = document
            .add_morph(definition, Morph { normal_offsets: Vec::new(), name: "taller".to_owned(), weight: 0.0, offsets: Vec::new() })
            .expect_err("a duplicate name");
        assert!(error.message.contains("already has a morph"), "{}", error.message);
        let removed = document.remove_morph(definition, "taller").expect("removed");
        assert_eq!(removed.name, "taller");
        assert_eq!(document.evaluated_mesh(definition).expect("evaluated").expect("a mesh").bounds().max[1], 50.0);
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
        let hinge = Affine3::around_pivot([0.0, -50.0, 50.0], &Affine3::from_quat(Quat::from_axis_angle([1.0, 0.0, 0.0], 90.0).unwrap()));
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
        let object = Object { id: ObjectId(0), name: "orphan".into(), definition: removed, transform: Affine3::IDENTITY, visible: true, material_overrides: BTreeMap::new() };
        dangling.objects.push(object);
        assert!(dangling.validate().is_err(), "a dangling definition reference is refused");

        let mut document = document;
        assert_eq!(document.add_material("steel", "#ffffff").unwrap(), 1);
        assert!(document.add_material("steel", "#ffffff").is_err(), "a duplicate material name is refused");
        document.update_material(1, "#123456").unwrap();
        assert_eq!(document.materials()[1].color, "#123456");
        assert_eq!(document.materials()[1].name, "steel", "updating a colour keeps the slot name");
        assert!(document.update_material(9, "#123456").is_err(), "an unknown slot is refused");
        assert!(document.update_material(1, "red").is_err(), "an unreadable colour is refused");
        assert_eq!(document.materials()[1].color, "#123456");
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

    #[test]
    fn a_modifier_stack_lives_on_the_definition_and_the_cage_stays() {
        let mut document = MeshDocument::new();
        let id = document.add_definition("crate", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        let index = document.add_modifier(id, Modifier::Subdivide { levels: 1 }).expect("a subdivision");
        assert_eq!(index, 0);
        assert_eq!(document.definition_mesh(id).expect("a cage").face_count(), 6, "the cage keeps its six faces");
        assert_eq!(document.evaluated_mesh(id).expect("evaluated").expect("a mesh").face_count(), 24);
        let preview = document.previews().remove(0);
        assert_eq!(preview.faces, 6);
        assert_eq!(preview.evaluated_faces, 24);
        assert_eq!(preview.modifiers, 1);
        assert!(preview.stack_ok);
        document.validate().expect("a valid stack");
        let error = document.reorder_modifier(id, 0, 1).expect_err("there is only one layer");
        assert!(error.message.contains("below 1"), "{}", error.message);
        let removed = document.remove_modifier(id, 0).expect("removed");
        assert_eq!(removed.kind(), "subdivide");
        assert_eq!(document.evaluated_mesh(id).expect("evaluated").expect("a mesh").face_count(), 6);
    }

    #[test]
    fn applying_a_modifier_bakes_it_and_drops_the_layer() {
        let mut document = MeshDocument::new();
        let id = document.add_definition("crate", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        document.add_modifier(id, Modifier::Subdivide { levels: 1 }).expect("a layer");
        document.apply_modifier(id, 0).expect("bake");
        assert_eq!(document.definition_mesh(id).expect("a cage").face_count(), 24, "the cage becomes the evaluated mesh");
        assert!(document.definition(id).expect("a definition").modifiers.is_empty());
        let refused = document.add_modifier(id, Modifier::Bevel { edges: vec![[999, 998]], width: 1.0, segments: 1 });
        assert!(refused.is_err(), "a chamfer on missing edges is refused");
        assert!(document.definition(id).expect("a definition").modifiers.is_empty(), "the refused layer was not kept");
    }

    #[test]
    fn a_modifier_layer_can_be_replaced_in_place() {
        let mut document = MeshDocument::new();
        let id = document.add_definition("crate", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        document.add_modifier(id, Modifier::Subdivide { levels: 1 }).expect("a layer");
        assert_eq!(document.evaluated_mesh(id).expect("evaluated").expect("a mesh").face_count(), 24);
        document.update_modifier(id, 0, Modifier::Subdivide { levels: 2 }).expect("replace");
        assert_eq!(document.evaluated_mesh(id).expect("evaluated").expect("a mesh").face_count(), 96, "the replacement drives evaluation");
        assert_eq!(document.definition(id).expect("definition").modifiers.len(), 1, "the stack keeps its length");
        let error = document
            .update_modifier(id, 0, Modifier::Bevel { edges: vec![[999, 998]], width: 1.0, segments: 1 })
            .expect_err("an invalid replacement is refused");
        assert!(error.message.contains("bevel names edge"), "{}", error.message);
        assert_eq!(document.evaluated_mesh(id).expect("evaluated").expect("a mesh").face_count(), 96, "the old layer stays after a refusal");
        let error = document.update_modifier(id, 3, Modifier::Subdivide { levels: 1 }).expect_err("no such layer");
        assert!(error.message.contains("modifier 3"), "{}", error.message);
    }

    #[test]
    fn a_stack_that_cannot_evaluate_is_refused_by_validation() {
        let mut document = MeshDocument::new();
        let id = document.add_definition("crate", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        // Bypass the guarded API on purpose: a hand-edited document can carry
        // any stack, so validation has to evaluate it.
        let definition = document.definitions.iter_mut().find(|definition| definition.id == id).expect("the definition");
        definition.modifiers.push(Modifier::Bevel { edges: vec![[999, 998]], width: 1.0, segments: 1 });
        let error = document.validate().expect_err("the stack cannot evaluate");
        assert!(error.context().iter().any(|(key, _)| *key == "definition"), "{:?}", error.context());
        let preview = document.previews().remove(0);
        assert!(!preview.stack_ok, "the preview says the stack is broken");
        assert_eq!(preview.evaluated_faces, 6, "and falls back to the cage numbers");
    }

    #[test]
    fn model_records_persist_and_report_changes() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("body", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        let object = document.add_object("hero/body", definition, Affine3::IDENTITY).expect("a placement");
        let before = document.clone();
        let record = ModelInstanceRecord {
            key: "hero".to_owned(),
            path: "hero".to_owned(),
            definition_key: "characters/demo".to_owned(),
            params: BTreeMap::from([
                ("scale".to_owned(), ModelParamValue::Number(2.0)),
                ("paint".to_owned(), ModelParamValue::Text("#aabbcc".to_owned())),
            ]),
            ports: BTreeMap::from([(
                "tip".to_owned(),
                ModelPortRecord { point: [0.0, 200.0, 0.0], normal: None, up: None, rotation: None },
            )]),
            objects: vec![object.0],
            definitions: vec![definition.0],
        };
        document.upsert_model(record.clone()).expect("a model record");
        assert_eq!(document.models().len(), 1);
        assert_eq!(document.changes_since(&before).models, Some(crate::PresenceChange::Added));
        let restored = MeshDocument::from_json(&document.to_json().expect("json")).expect("reopen");
        assert_eq!(restored.models(), document.models());
        let mut invalid = record.clone();
        invalid.path = "ghost".to_owned();
        invalid.objects = vec![99];
        let error = document.upsert_model(invalid).expect_err("missing placement is refused");
        assert!(error.message.contains("missing placement 99"), "{}", error.message);
        let replaced = ModelInstanceRecord {
            params: BTreeMap::from([("scale".to_owned(), ModelParamValue::Number(3.0))]),
            ..record.clone()
        };
        document.upsert_model(replaced.clone()).expect("replace by path");
        assert_eq!(document.models().len(), 1);
        assert_eq!(document.models()[0].params["scale"], ModelParamValue::Number(3.0));
        let previous = MeshDocument::from_json(&document.to_json().expect("json")).expect("previous");
        document.upsert_model(record).expect("restore earlier params");
        assert_eq!(document.changes_since(&previous).models, Some(crate::PresenceChange::Changed));
        assert!(document.remove_model("hero"));
        assert!(!document.remove_model("hero"));
        assert!(document.models().is_empty());
    }

    #[test]
    fn removing_objects_and_definitions_honours_references() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        let object = document.add_object("crate", definition, Affine3::IDENTITY).expect("a placement");
        let clip = ClipRecord {
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: false,
            expression_overrides: None,
            material_poses: Vec::new(),
            name: "hop".to_owned(),
            length: 6,
            loop_mode: media_skeletal_animation::LoopMode::Once,
            window: None,
            tracks: Vec::new(),
            translations: Vec::new(),
            objects: vec![crate::ObjectTrack {
                object: "crate".to_owned(),
                keys: vec![crate::ObjectKey {
                    at: 0,
                    offset: [0.0, 10.0, 0.0],
                    ease: media_skeletal_animation::Ease::Linear,
                    curve: None,
                }],
            }],
            morphs: Vec::new(),
        };
        document.add_clip(clip).expect("a clip about the placement");
        let error = document.remove_object(object).expect_err("a driven placement stays");
        assert!(error.message.contains("driven by clip `hop`"), "{}", error.message);
        let error = document.remove_definition(definition).expect_err("a used definition stays");
        assert!(error.message.contains("still used by object `crate`"), "{}", error.message);
        document.remove_clip("hop").expect("drop the clip");
        let removed = document.remove_object(object).expect("the placement can leave");
        assert_eq!(removed.name, "crate");
        let error = document.remove_object(object).expect_err("a removed placement is gone");
        assert!(error.message.contains("does not exist"), "{}", error.message);
        let removed = document.remove_definition(definition).expect("the definition can leave");
        assert_eq!(removed.name, "crate");
        document.validate().expect("the emptied document is valid");
    }
}
