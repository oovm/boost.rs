//! Scene IR: the whole film is one serializable data structure.
//!
//! The TypeScript authoring surface compiles to this shape and the renderer
//! consumes nothing else. Frame counts are the unit of time inside the IR;
//! seconds belong to the authoring layer.

use media_image::Fit;
use media_types::{Error, TimeBase};
use data_model::{FromData, ToData};
use serde::{Deserialize, Serialize};

// Camera keyframes, easing and sampling live in the geometry library: a camera
// is a geometry pose plus a curve, and both are shared with downstream hosts.
pub use geometry::{CameraKey, CameraPose, Ease, camera_at};
// Animation evaluation (identity, tracks, time windows, path following) is the
// neutral `media.motion` core; the scene IR only carries the authored shape.
pub use media_motion::{Animated, Follow, Key, LoopMode, NodeId, TimeWindow, Track};

/// A complete renderable project.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Project {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_frames: u32,
    pub scenes: Vec<Scene>,
    /// Reusable element definitions. Instances reference these by id, so one
    /// revision updates every placement instead of every copy.
    #[serde(default)]
    pub components: Vec<Component>,
    #[serde(default)]
    pub audio: Option<AudioSpec>,
    /// One camera curve for the whole film. When present it drives every frame
    /// continuously, which is what makes a one-take move possible.
    #[serde(default)]
    pub camera: Vec<CameraKey>,
    /// Visual output controls the author declares explicitly. Every field is
    /// opt-in: an omitted effect means "off", never a hidden house default.
    #[serde(default)]
    pub post: PostSpec,
    /// Explicit font files. When absent the host discovers fonts itself and
    /// must report the exact paths it resolved.
    #[serde(default)]
    pub fonts: Option<FontsSpec>,
    /// Semantic color card. Color fields may then reference a role as
    /// `$role`; [`crate::design::resolve_design`] rewrites them to concrete
    /// values and reports which scene and node used them.
    #[serde(default)]
    pub design: Option<crate::design::DesignSpec>,
    /// Extra raster resolution before the frame is downsampled, `1.0..=2.0`.
    /// Camera moves already force a supersampled world buffer; this lets a film
    /// ask for the same treatment when it has no camera, which is what keeps
    /// type and thin strokes smooth instead of stepped.
    #[serde(default)]
    pub supersample: Option<f32>,
    /// 全片合成颜色空间。整片声明一次，不允许逐层混用——同一工程里
    /// 一半线性一半存储会让隔离组和直接绘制出现两种亮度。
    #[serde(default)]
    pub compositing: Compositing,
    /// 工程级方向光。声明后带 `material` 的形状在线性光下着色。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light: Option<LightSpec>,
    /// 有理帧率（如 NTSC `[30000, 1001]`）。声明后覆盖 `fps` 的整数解释，
    /// 帧→秒→样本全部走精确有理算术；`fps` 保留为兼容回退。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rational_fps: Option<RationalFps>,
}

/// 精确的有理帧率。分母不为 1 时表达 29.97/23.976 这类电视时基。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RationalFps {
    pub numerator: u32,
    pub denominator: u32,
}

/// 合成颜色空间（与 `media_raster::CompositeSpace` 同义，落在场景 IR）。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Compositing {
    /// 历史行为：存储值直接参与混合。
    #[default]
    Stored,
    /// 线性 sRGB 光下合成，输出编码回存储值。
    LinearSrgb,
}

/// Film-level visual output controls.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct PostSpec {
    /// Corner darkening strength, `0.0..=1.0`. `None` draws none.
    #[serde(default)]
    pub vignette: Option<f32>,
    /// Ordered effect chain applied to the finished frame.
    #[serde(default)]
    pub stack: Option<media_post_processing::StackSpec>,
    /// Colour work applied after the effect chain.
    #[serde(default)]
    pub grade: Option<GradeSpec>,
    /// What the look is allowed to touch.
    #[serde(default)]
    pub scope: PostScope,
}

/// What a film-level look is allowed to touch.
///
/// A HUD, a caption or a logo pinned to the screen is usually meant to stay
/// crisp and ungraded while the world behind it gets the treatment.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PostScope {
    /// Grade the world only; screen-space nodes are drawn after the look.
    #[default]
    World,
    /// Grade the finished output frame, screen-space nodes included.
    Output,
}

/// Colour work applied after the effect chain.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct GradeSpec {
    /// Gradient map to blend in.
    #[serde(default)]
    pub map: Option<GradeMapSpec>,
    /// How far the gradient map is blended, `0.0..=1.0`.
    #[serde(default)]
    pub mix: f32,
    /// Deterministic develop recipe.
    #[serde(default)]
    pub adjustments: Option<media_post_processing::Adjustments>,
}

/// Where a gradient map comes from.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum GradeMapSpec {
    /// Luma passes through unchanged.
    Identity,
    /// A stop table interpolated into the lookup table.
    Stops {
        /// Stops in ascending position order.
        stops: Vec<GradeStop>,
    },
    /// An image strip; its middle row is resampled into the lookup table.
    Strip {
        /// Path to the strip image.
        src: String,
    },
}

/// One stop of a gradient map.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct GradeStop {
    /// Position along luma, `0.0..=1.0`.
    pub at: f32,
    /// Colour at that position, as a `#rrggbb` string.
    pub color: String,
}

/// Explicit font file paths, one per face.
///
/// Declaring this removes system-font discovery from the render: a missing or
/// undecodable file is an error, not a silent fallback to another face.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct FontsSpec {
    pub regular: String,
    pub bold: String,
    pub mono: String,
}

impl FontsSpec {
    /// The three faces as `(role, path)` pairs, in declaration order.
    #[must_use]
    pub fn faces(&self) -> [(&'static str, &str); 3] {
        [("regular", self.regular.as_str()), ("bold", self.bold.as_str()), ("mono", self.mono.as_str())]
    }
}

impl Project {
    /// 用本工程的组件表实例化某个组件，支持 `badge/mask` 形式的嵌套寻址。
    ///
    /// 宿主只需要组件 id 和覆盖，不必自己拿注册表配对；定义、其他实例与
    /// 其他组件都不受影响。
    ///
    /// # Errors
    /// 组件不存在，或覆盖本身不合法（见 [`Component::instantiate`]）。
    pub fn instantiate(&self, component: &NodeId, overrides: &[InstanceOverride]) -> Result<Vec<Node>, Error> {
        let definition = self
            .components
            .iter()
            .find(|definition| &definition.id == component)
            .ok_or_else(|| Error::invalid_input(format!("unknown component `{component}`")))?;
        definition.instantiate(&self.components, overrides)
    }

    /// The project's rational time base, derived from the declared fps.
    /// Seconds and sample offsets must be computed through this single source
    /// instead of re-dividing the bare fields.
    #[must_use]
    pub fn time_base(&self) -> TimeBase {
        match self.rational_fps {
            Some(r) => TimeBase::rational(r.numerator, r.denominator).unwrap_or_else(|| TimeBase::from_fps(self.fps)),
            None => TimeBase::from_fps(self.fps),
        }
    }
}

/// Which space a node is painted in.
///
/// A `World` node belongs to the drawing: it is painted into the scene buffer
/// and then moved by the lens. A `Screen` node skips that transform and is
/// painted onto the output frame after the camera, at the same scene-local
/// time, so an annotation keeps its size and screen position while the camera
/// pushes in. Screen space applies to top-level scene nodes; nodes inside a
/// component still paint into the component's own buffer.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Space {
    #[default]
    World,
    Screen,
}

impl Space {
    fn is_world(&self) -> bool {
        *self == Space::World
    }
}

/// One node: an item plus the identity and motion authored on it.
///
/// The item is flattened, so wire JSON keeps the historical shape
/// (`{ "kind": "text", … }`) and only gains optional `id`, `anim` and `space`
/// keys. That keeps existing films valid while giving every node a stable name
/// a revision or a lock can point at.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Node {
    /// Stable identity. Optional for legacy wire data, required by anything
    /// that references the node (instances, locks, review notes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<NodeId>,
    /// Motion declared on this node, in the node's local frames.
    #[serde(default, skip_serializing_if = "Animated::is_empty")]
    pub anim: Animated,
    /// Space the node is painted in; defaults to the camera's world.
    #[serde(default, skip_serializing_if = "Space::is_world")]
    pub space: Space,
    #[serde(flatten)]
    pub item: Item,
}

impl Node {
    /// Wraps an item as a node with no identity or motion.
    pub fn plain(item: Item) -> Self {
        Self { id: None, anim: Animated::default(), space: Space::World, item }
    }
}

/// A reusable element: a named list of nodes that instances place by id.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Component {
    pub id: NodeId,
    /// Nodes in paint order, timed in the component's own local frames.
    pub items: Vec<Node>,
    /// Theme version this definition was authored against.
    ///
    /// Design resolution refuses a label that no longer matches the project
    /// card, so an approved definition never repaints itself silently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_version: Option<String>,
}

/// 一个实例对组件内某个节点的覆盖。
///
/// 支持三件事：把 `text` 节点的文案换掉、改写某个节点的主色、在这个实例里
/// 隐藏某个节点。三者都只影响本实例，组件定义和其他实例保持原样；目标不
/// 存在、没有对应的颜色槽，或颜色不可读，都是显式错误而不是静默忽略。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct InstanceOverride {
    /// 组件定义里的节点 id。
    pub node: NodeId,
    /// 替换 `text` 节点的文案。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// 仅在本实例中改写该节点的主色（路径与形变是描边色）。
    ///
    /// 设计角色在覆盖之前就已解析，所以这里只接受具体颜色；写 `$role`
    /// 会得到一个永远画不出来的值，按不可读颜色报错。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// 仅在本实例中隐藏该节点。
    #[serde(default)]
    pub hidden: bool,
}

impl Component {
    /// 应用实例覆盖，返回一份可绘制的节点表；定义本身不被修改。
    ///
    /// `registry` 是同一工程的组件表。一条覆盖先按节点名精确匹配本层声明的
    /// 节点（含图层与遮罩内部）；匹配不到又含有 `/` 时，按路由解释：
    /// 前几段必须是本层声明的实例节点，最后一段落在被引用组件的节点表里，
    /// 例如 `badge/mask` 只改 `badge` 这个实例内部的 `mask`。覆盖写进该实例
    /// 自己的 `overrides`，不展开也不复制组件定义，所以另一处实例保持原样。
    ///
    /// # Errors
    /// 重复目标、未知目标、把文案覆盖到非文本节点、给没有颜色槽的节点
    /// 上色、不可读颜色、隐藏遮罩槽、路由指向未知组件或非实例节点、
    /// 组件循环引用，都是 `invalid_input`。
    pub fn instantiate(&self, registry: &[Component], overrides: &[InstanceOverride]) -> Result<Vec<Node>, Error> {
        let mut path = vec![self.id.clone()];
        self.instantiate_with(registry, overrides, &mut path)
    }

    /// 带祖先链的实例化：`path` 只用于识别组件循环引用。
    fn instantiate_with(&self, registry: &[Component], overrides: &[InstanceOverride], path: &mut Vec<NodeId>) -> Result<Vec<Node>, Error> {
        let mut seen = std::collections::BTreeSet::new();
        for rule in overrides {
            if !seen.insert(rule.node.clone()) {
                return Err(Error::invalid_input(format!("instance overrides node `{}` more than once", rule.node)));
            }
        }
        let declared = declared_ids(&self.items);
        let mut local = Vec::new();
        let mut routes: Vec<(NodeId, Vec<InstanceOverride>)> = Vec::new();
        for rule in overrides {
            if declared.contains(&rule.node) {
                local.push(rule.clone());
                continue;
            }
            let Some((head, rest)) = rule.node.as_str().split_once('/') else {
                return Err(Error::invalid_input(format!(
                    "instance override targets `{}`, which the component `{}` does not declare",
                    rule.node, self.id
                )));
            };
            if head.is_empty() || rest.is_empty() || rest.split('/').any(str::is_empty) {
                return Err(Error::invalid_input(format!("instance override route `{}` has an empty segment", rule.node)));
            }
            let head = NodeId::new(head)?;
            let nested = InstanceOverride {
                node: NodeId::new(rest)?,
                content: rule.content.clone(),
                color: rule.color.clone(),
                hidden: rule.hidden,
            };
            match routes.iter_mut().find(|(declared, _)| *declared == head) {
                Some((_, rules)) => rules.push(nested),
                None => routes.push((head, vec![nested])),
            }
        }
        let mut items = self.items.clone();
        for (head, rules) in &routes {
            route_into(&mut items, registry, head, rules, &self.id, path)?;
        }
        let mut applied = std::collections::BTreeSet::new();
        let items = apply_overrides(items, &local, &mut applied)?;
        if let Some(missing) = local.iter().find(|rule| !applied.contains(&rule.node)) {
            return Err(Error::invalid_input(format!(
                "instance override targets `{}`, which the component `{}` does not declare",
                missing.node, self.id
            )));
        }
        Ok(items)
    }
}

/// 本层声明的全部节点名，含图层与遮罩内部。
///
/// 覆盖先按精确名字判定，只有精确匹配失败时才按路由解释，所以一个真的叫
/// `a/b` 的节点不会被误读成路径。
fn declared_ids(nodes: &[Node]) -> std::collections::BTreeSet<NodeId> {
    fn walk(nodes: &[Node], ids: &mut std::collections::BTreeSet<NodeId>) {
        for node in nodes {
            if let Some(id) = &node.id {
                ids.insert(id.clone());
            }
            match &node.item {
                Item::Layer { items, .. } => walk(items, ids),
                Item::Matte { items, matte, .. } => {
                    walk(items, ids);
                    walk(std::slice::from_ref(matte.as_ref()), ids);
                }
                _ => {}
            }
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    walk(nodes, &mut ids);
    ids
}

/// 把一条路由覆盖写进被点名实例自己的覆盖表，并递归校验下一层。
///
/// 只改实例节点携带的覆盖，不展开被引用组件：实例仍然是实例，另一处同名
/// 实例、组件定义以及其他组件都不受影响。
fn route_into(
    items: &mut [Node],
    registry: &[Component],
    head: &NodeId,
    rules: &[InstanceOverride],
    owner: &NodeId,
    path: &mut Vec<NodeId>,
) -> Result<(), Error> {
    let Some(node) = items.iter_mut().find(|node| node.id.as_ref() == Some(head)) else {
        return Err(Error::invalid_input(format!(
            "instance override route `{head}/…` targets a node the component `{owner}` does not declare"
        )));
    };
    let Item::Instance { component, overrides: own, .. } = &mut node.item else {
        return Err(Error::invalid_input(format!(
            "instance override route `{head}/…` targets `{head}`, which is not an instance node"
        )));
    };
    let component = component.clone();
    if path.contains(&component) {
        let chain = path.iter().map(NodeId::to_string).collect::<Vec<_>>().join(" -> ");
        return Err(Error::invalid_input(format!("component `{component}` instantiates itself: {chain} -> {component}")));
    }
    let definition = registry
        .iter()
        .find(|definition| definition.id == component)
        .ok_or_else(|| Error::invalid_input(format!("instance `{head}` references unknown component `{component}`")))?;
    for rule in rules {
        if own.iter().any(|existing| existing.node == rule.node) {
            return Err(Error::invalid_input(format!(
                "instance `{head}` already overrides `{}`, and a routed override repeats it",
                rule.node
            )));
        }
    }
    path.push(component);
    definition.instantiate_with(registry, rules, path)?;
    path.pop();
    own.extend(rules.iter().cloned());
    Ok(())
}

fn apply_overrides(nodes: Vec<Node>, overrides: &[InstanceOverride], applied: &mut std::collections::BTreeSet<NodeId>) -> Result<Vec<Node>, Error> {
    let mut out = Vec::with_capacity(nodes.len());
    for mut node in nodes {
        let mut keep = true;
        if let Some(id) = node.id.clone() {
            for rule in overrides.iter().filter(|rule| rule.node == id) {
                if let Some(content) = &rule.content {
                    match &mut node.item {
                        Item::Text { content: slot, .. } => *slot = content.clone(),
                        _ => {
                            return Err(Error::invalid_input(format!(
                                "instance override writes text to `{id}`, which is not a text node"
                            )))
                        }
                    }
                }
                if let Some(color) = &rule.color {
                    if geometry::parse(color).is_none() {
                        return Err(Error::invalid_input(format!(
                            "instance override gives `{id}` an unreadable colour `{color}`"
                        )));
                    }
                    match &mut node.item {
                        Item::Text { color: slot, .. }
                        | Item::Counter { color: slot, .. }
                        | Item::Shape { color: slot, .. }
                        | Item::Bands { color: slot, .. }
                        | Item::Path { color: slot, .. }
                        | Item::Morph { color: slot, .. }
                        | Item::Glow { color: slot, .. }
                        | Item::Footnote { color: slot, .. } => *slot = color.clone(),
                        // 可选颜色槽：卡片强调色、标注引线色、进度条填充色。
                        Item::Card { accent, .. } => *accent = Some(color.clone()),
                        Item::Callout { color: slot, .. } => *slot = Some(color.clone()),
                        Item::Progress { fill: slot, .. } => *slot = Some(color.clone()),
                        _ => {
                            return Err(Error::invalid_input(format!(
                                "instance override recolours `{id}`, which has no single colour slot"
                            )))
                        }
                    }
                }
                applied.insert(id.clone());
                if rule.hidden {
                    keep = false;
                }
            }
        }
        if !keep {
            continue;
        }
        match &mut node.item {
            Item::Layer { items, .. } => {
                *items = apply_overrides(std::mem::take(items), overrides, applied)?;
            }
            Item::Matte { items, matte, .. } => {
                *items = apply_overrides(std::mem::take(items), overrides, applied)?;
                if let Some(id) = &matte.id
                    && overrides.iter().any(|rule| &rule.node == id && rule.hidden)
                {
                    return Err(Error::invalid_input(format!("instance override cannot hide matte mask `{id}`")));
                }
                let mask = std::mem::replace(matte.as_mut(), Node::plain(Item::Layer {
                    at: 0,
                    dur: 0,
                    zoom_from: 1.0,
                    zoom_to: 1.0,
                    edge: 0.0,
                    items: Vec::new(),
                }));
                let mut mask = apply_overrides(vec![mask], overrides, applied)?;
                if let Some(mask) = mask.pop() {
                    **matte = mask;
                }
            }
            _ => {}
        }
        out.push(node);
    }
    Ok(out)
}

/// One temporal block with a background and its items.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Scene {
    /// Stable identity for storyboard mapping, revision notes and locks.
    /// Optional for legacy wire data, but unique and non-empty when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub start: u32,
    pub duration: u32,
    #[serde(default)]
    pub background: Background,
    #[serde(default)]
    pub items: Vec<Node>,
    /// Camera move for this scene: content renders off-screen, then this
    /// transform pushes/pulls and pans it into the output frame.
    #[serde(default)]
    pub camera: Option<Camera>,
    /// Scene-level design overrides. A project entry marked `locked` cannot be
    /// overridden here; a different value is an explicit `invalid_scene`.
    #[serde(default)]
    pub design: Option<crate::design::DesignSpec>,
    /// Theme version this scene was authored against.
    ///
    /// Design resolution refuses a label that no longer matches the project
    /// card, so a moved theme is reported instead of repainting the shot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_version: Option<String>,
    /// How this scene arrives, overlapping the one before it.
    ///
    /// Declaring it here rather than on the predecessor is what makes the
    /// semantics unambiguous: the incoming shot owns the transition window and
    /// the outgoing shot is simply still running underneath it.
    #[serde(default)]
    pub transition: Option<Transition>,
}

/// How a scene arrives over the one before it.
///
/// A transition is a real time overlap, not an effect painted over a cut: the
/// incoming scene's `start` is `frames` earlier than a hard cut, so both scenes
/// are evaluated inside their declared windows and the output frames are mixed.
/// The overlap does not add `frames` to the total duration a second time.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    /// Which mix to use.
    pub kind: TransitionKind,
    /// Length of the overlap, in frames.
    pub frames: u32,
    /// Curve across the overlap.
    #[serde(default)]
    pub ease: Ease,
}

/// The mixes the renderer knows how to blend two shots with.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TransitionKind {
    /// Straight dissolve between the two frames.
    Crossfade,
    /// Circular reveal of the incoming shot.
    IrisWipe,
    /// Sliced reveal of the incoming shot.
    SlicesWipe,
    /// Dissolve through a bright flash at the midpoint.
    Flash,
}

/// A scene-local camera move, layered over the project camera.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Camera {
    /// Shot-local frame keys. When present, they replace the endpoint move.
    /// The first and last poses hold outside the keyed interval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<CameraKey>,
    #[serde(default = "default_one")]
    pub zoom_from: f32,
    #[serde(default = "default_one")]
    pub zoom_to: f32,
    /// Focus point at the start and end, in normalized frame coordinates.
    #[serde(default = "default_center")]
    pub focus_from: [f32; 2],
    #[serde(default = "default_center")]
    pub focus_to: [f32; 2],
    #[serde(default)]
    pub ease: Ease,
    /// Extra rotation in degrees at the end of the move.
    #[serde(default)]
    pub rotate_to: f32,
}

impl Camera {
    /// Sample this shot's camera using its local frame clock.
    #[must_use]
    pub fn pose_at(&self, local: u32, duration: u32) -> CameraPose {
        if !self.keys.is_empty() {
            return camera_at(&self.keys, local);
        }
        let t = if duration > 1 { (local as f32 / (duration - 1) as f32).clamp(0.0, 1.0) } else { 1.0 };
        let eased = geometry::apply(self.ease, t);
        CameraPose {
            zoom: self.zoom_from + (self.zoom_to - self.zoom_from) * eased,
            focus: [
                self.focus_from[0] + (self.focus_to[0] - self.focus_from[0]) * eased,
                self.focus_from[1] + (self.focus_to[1] - self.focus_from[1]) * eased,
            ],
            rotate: self.rotate_to * eased,
        }
    }
}

fn default_center() -> [f32; 2] {
    [0.5, 0.5]
}

/// Painted behind the items for the life of the scene.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Background {
    Solid {
        color: String,
    },
    VGradient {
        colors: Vec<String>,
    },
    Radial {
        center: String,
        edge: String,
    },
    Starfield {
        base: Vec<String>,
        #[serde(default = "default_stars")]
        stars: u32,
        #[serde(default)]
        tint: Option<String>,
        /// Horizontal drift in pixels per second.
        #[serde(default)]
        drift: f32,
        /// Twinkle depth 0..=1.
        #[serde(default = "default_twinkle")]
        twinkle: f32,
    },
}

impl Default for Background {
    /// A scene that declares no background paints opaque black. The previous
    /// starfield default made every film inherit one house look.
    fn default() -> Self {
        Self::Solid { color: "#000000".to_string() }
    }
}

fn default_stars() -> u32 {
    140
}

fn default_twinkle() -> f32 {
    0.6
}

fn default_fade() -> u32 {
    10
}

fn default_stagger() -> u32 {
    1
}

fn default_one_f32() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

/// Horizontal anchor of a text-anchored item.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

/// How a shape is composited onto the frame.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Blend {
    #[default]
    Normal,
    Add,
}

fn default_band_count() -> u32 {
    3
}
fn default_band_angle() -> f32 {
    -18.0
}
fn default_band_speed() -> f32 {
    26.0
}
fn default_band_alpha() -> f32 {
    0.08
}
fn default_band_thickness() -> f32 {
    90.0
}
fn default_grain() -> f32 {
    0.05
}
fn default_grain_density() -> u32 {
    9_000
}

fn default_layer_edge() -> f32 {
    0.25
}

/// Primitive shape kinds.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ShapeKind {
    Rect,
    Circle,
    Ring,
    Line,
}

/// Syntax tone of a code line fragment.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Tone {
    Plain,
    Keyword,
    String,
    Comment,
    Number,
    Fn,
}

/// Progressive lyric highlighting tied to the project's global frame clock.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct KaraokeSpec {
    /// Color applied after a segment becomes active.
    pub color: String,
    /// Ranges and activation times in global project frames.
    pub segments: Vec<KaraokeSegment>,
}

/// One Unicode scalar range that lights up at `at_frame`.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct KaraokeSegment {
    pub start: usize,
    pub end: usize,
    pub at_frame: u32,
}

/// One style range over a text item's `content`.
///
/// `start`/`end` are half-open Unicode scalar indices. Omitted style fields
/// inherit the text item, so a span can highlight only a colour or weight.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TextSpan {
    /// Inclusive first scalar index.
    pub start: usize,
    /// Exclusive end scalar index; must be greater than `start`.
    pub end: usize,
    /// Override colour, including `$role` tokens.
    #[serde(default)]
    pub color: Option<String>,
    /// Override the face weight.
    #[serde(default)]
    pub bold: Option<bool>,
}

/// Color roles for the built-in code highlighter.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct CodeTheme {
    #[serde(default)]
    pub panel: Option<String>,
    #[serde(default = "default_plain")]
    pub plain: String,
    #[serde(default = "default_keyword")]
    pub keyword: String,
    #[serde(default = "default_string")]
    pub string: String,
    #[serde(default = "default_comment")]
    pub comment: String,
    #[serde(default = "default_number")]
    pub number: String,
    #[serde(default = "default_fn")]
    pub function: String,
}

impl Default for CodeTheme {
    fn default() -> Self {
        Self {
            panel: Some("#0d1526e0".to_string()),
            plain: default_plain(),
            keyword: default_keyword(),
            string: default_string(),
            comment: default_comment(),
            number: default_number(),
            function: default_fn(),
        }
    }
}

fn default_plain() -> String {
    "#d6e2f5".to_string()
}
fn default_keyword() -> String {
    "#7aa2ff".to_string()
}
fn default_string() -> String {
    "#6fd6a4".to_string()
}
fn default_comment() -> String {
    "#5d6f8c".to_string()
}
fn default_number() -> String {
    "#e8b86d".to_string()
}
fn default_fn() -> String {
    "#c792ea".to_string()
}

/// One animated element inside a scene. `at` and `dur` are scene-relative frames.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Item {
    Text {
        at: u32,
        dur: u32,
        content: String,
        #[serde(default)]
        sub: Option<String>,
        size: f32,
        #[serde(default)]
        bold: bool,
        color: String,
        #[serde(default)]
        sub_color: Option<String>,
        #[serde(default)]
        sub_size: Option<f32>,
        x: f32,
        y: f32,
        #[serde(default)]
        align: Align,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        #[serde(default)]
        drift_y: f32,
        #[serde(default)]
        max_width: Option<f32>,
        #[serde(default)]
        line_height: Option<f32>,
        #[serde(default)]
        typing: Option<f32>,
        #[serde(default)]
        glow: Option<String>,
        /// Extra advance between Unicode scalar characters, in design pixels.
        #[serde(default)]
        tracking: f32,
        /// Character-range style overrides over `content`; ranges use scalar
        /// indices and do not change the underlying text.
        #[serde(default)]
        spans: Vec<TextSpan>,
        /// Character entrance: each glyph rises and fades in on a stagger.
        #[serde(default = "default_stagger")]
        stagger: u32,
        /// Pixels each glyph rises from, when `stagger` > 0.
        #[serde(default)]
        rise: f32,
        /// Reveal rectangle in normalized coordinates: glyphs only paint inside
        /// it. Used for text that grows out of a shape.
        #[serde(default)]
        clip: Option<[f32; 4]>,
        /// Timed character ranges used for karaoke highlighting.
        #[serde(default)]
        karaoke: Option<KaraokeSpec>,
    },
    Code {
        at: u32,
        dur: u32,
        lines: Vec<String>,
        x: f32,
        y: f32,
        size: f32,
        #[serde(default)]
        theme: CodeTheme,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        #[serde(default)]
        typing: Option<f32>,
        #[serde(default)]
        line_height: Option<f32>,
    },
    Counter {
        at: u32,
        dur: u32,
        from: f64,
        to: f64,
        x: f32,
        y: f32,
        size: f32,
        color: String,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        suffix: Option<String>,
        #[serde(default)]
        decimals: u32,
        #[serde(default)]
        ease: Ease,
        /// Frames the count itself takes, independent of the visible window.
        ///
        /// Without it the count has to share `dur` with the fades, so a number
        /// that should roll quickly and then hold cannot be authored. `None`
        /// keeps the old behaviour: count across the window minus its fades.
        #[serde(default)]
        count_dur: Option<u32>,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    Card {
        at: u32,
        dur: u32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        title: String,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        accent: Option<String>,
        #[serde(default)]
        panel: Option<String>,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        #[serde(default)]
        drift_y: f32,
    },
    Shape {
        at: u32,
        dur: u32,
        shape: ShapeKind,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: String,
        /// Static opacity multiplier, 0..=1; combined with `anim.opacity`.
        #[serde(default = "default_one")]
        opacity: f32,
        #[serde(default)]
        radius: f32,
        #[serde(default)]
        stroke: Option<f32>,
        /// Fraction of the shape drawn, used for lines that draw themselves.
        #[serde(default = "default_one_f32")]
        progress: f32,
        /// `normal` or `add` (light-like overlays).
        #[serde(default)]
        blend: Blend,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        /// 表面材质：配合工程级 `Project::light` 在线性光下着色。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        material: Option<MaterialSpec>,
    },
    /// Soft diagonal light bands that drift across the frame.
    Bands {
        at: u32,
        dur: u32,
        #[serde(default = "default_band_count")]
        count: u32,
        #[serde(default = "default_band_angle")]
        angle: f32,
        /// Vertical drift in pixels per second.
        #[serde(default = "default_band_speed")]
        speed: f32,
        color: String,
        #[serde(default = "default_band_alpha")]
        alpha: f32,
        #[serde(default = "default_band_thickness")]
        thickness: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    /// Deterministic per-frame film grain.
    Grain {
        at: u32,
        dur: u32,
        #[serde(default = "default_grain")]
        strength: f32,
        #[serde(default = "default_grain_density")]
        density: u32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    /// A filled and/or stroked path. Points are normalized frame coordinates.
    Path {
        at: u32,
        dur: u32,
        points: Vec<[f32; 2]>,
        /// Treat the points as a smooth Catmull-Rom curve instead of a polyline.
        #[serde(default)]
        smooth: bool,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        fill: Option<String>,
        /// Stroke color.
        color: String,
        #[serde(default)]
        stroke: Option<f32>,
        /// Dash length in design pixels for a dashed stroke; `None` is solid.
        ///
        /// Dashes are measured along the path length by the rasteriser, so a
        /// dashed technical line keeps its rhythm through curves instead of
        /// being approximated by separate segments.
        #[serde(default)]
        dash: Option<f32>,
        /// Gap between dashes in design pixels; defaults to the dash length.
        #[serde(default)]
        gap: Option<f32>,
        /// Fraction of the outline drawn, for a path that draws itself.
        #[serde(default = "default_one_f32")]
        progress: f32,
        /// Rotation in degrees around the path centroid.
        #[serde(default)]
        rotate: f32,
        /// Scale around the path centroid.
        #[serde(default = "default_one_f32")]
        scale: f32,
        #[serde(default)]
        blend: Blend,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    /// 两条轮廓之间的形变。两侧按弧长重采样到同一批点再逐点插值，
    /// 所以三角形可以直接变成四边形，不需要作者手动补点。
    Morph {
        at: u32,
        dur: u32,
        /// 起始轮廓，归一化坐标。
        from: Vec<[f32; 2]>,
        /// 目标轮廓，归一化坐标。
        to: Vec<[f32; 2]>,
        /// 把重采样后的折线当作平滑曲线绘制。
        #[serde(default)]
        smooth: bool,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        fill: Option<String>,
        /// 描边颜色。
        color: String,
        #[serde(default)]
        stroke: Option<f32>,
        /// 形变比例 `0..=1`，`0` 是起始轮廓，`1` 是目标轮廓；可由 `anim.progress` 驱动。
        #[serde(default)]
        progress: f32,
        #[serde(default)]
        rotate: f32,
        #[serde(default = "default_one_f32")]
        scale: f32,
        #[serde(default)]
        blend: Blend,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    /// A nested layer whose opacity follows the camera zoom. Layers crossing at
    /// the same zoom fade into each other, so a one-take push never cuts.
    Layer {
        at: u32,
        dur: u32,
        /// Zoom window in which this layer is fully visible.
        zoom_from: f32,
        zoom_to: f32,
        /// Width of the fade at both ends of the window, in zoom ratio.
        #[serde(default = "default_layer_edge")]
        edge: f32,
        #[serde(default)]
        items: Vec<Node>,
    },
    /// An isolated group whose coverage is multiplied by a local alpha matte.
    Matte {
        at: u32,
        dur: u32,
        #[serde(default)]
        items: Vec<Node>,
        /// Painted separately from the content, in the same local time and space.
        matte: Box<Node>,
        #[serde(default)]
        inverted: bool,
    },
    /// One placement of a reusable component, drawn into a layout box.
    ///
    /// The component is painted on its own and then placed like an image, so an
    /// instance is a real reuse boundary instead of a copy of the definition.
    Instance {
        at: u32,
        dur: u32,
        /// Id of an entry in [`Project::components`].
        component: NodeId,
        /// Project frame at which component content starts. Placements that
        /// share this origin sample the same content clock across cuts.
        /// The placement window and fades still use the parent clock.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_origin: Option<u32>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        fit: Fit,
        #[serde(default = "default_one")]
        opacity: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        /// See [`Item::Image`]: required sources must decode, and a missing
        /// component is always an error.
        #[serde(default = "default_required")]
        required: bool,
        /// 逐实例覆盖：只改被点名的节点，不复制组件定义。
        ///
        /// 这是元件复用与“另存一份”之间的第三条路：同一份定义可以有两个实例，
        /// 一个显示默认文案，另一个只换标题或隐藏副标题。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        overrides: Vec<InstanceOverride>,
    },
    /// A soft additive light source. Additive falloff reads as light in air,
    /// which a flat disc never does.
    Glow {
        at: u32,
        dur: u32,
        x: f32,
        y: f32,
        /// Radius as a fraction of the frame width.
        radius: f32,
        #[serde(default = "default_glow_color")]
        color: String,
        /// Peak opacity at the center, 0..1.
        #[serde(default = "default_one")]
        intensity: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    Footnote {
        at: u32,
        dur: u32,
        text: String,
        #[serde(default = "default_note_size")]
        size: f32,
        x: f32,
        y: f32,
        #[serde(default)]
        align: Align,
        #[serde(default = "default_note_color")]
        color: String,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
    /// A still image decoded from disk and drawn into a layout box.
    Image {
        at: u32,
        dur: u32,
        src: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        fit: Fit,
        #[serde(default = "default_one")]
        opacity: f32,
        #[serde(default)]
        radius: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        /// A required source must decode; an optional one is a documented
        /// reserved slot and may stay absent.
        #[serde(default = "default_required")]
        required: bool,
        /// Optional normalized source rectangle used before fitting.
        #[serde(default)]
        crop: Option<SourceCrop>,
    },
    /// A video stream decoded on demand; `src_in` is the first source frame.
    Video {
        at: u32,
        dur: u32,
        src: String,
        #[serde(default)]
        src_in: u32,
        /// Playback multiplier: `1.0` advances one source frame per output
        /// frame, `0.5` is half speed and `2.0` is twice speed.
        #[serde(default = "default_one")]
        speed: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        fit: Fit,
        #[serde(default = "default_one")]
        opacity: f32,
        #[serde(default)]
        radius: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        /// See [`Item::Image`]: required sources must decode.
        #[serde(default = "default_required")]
        required: bool,
        /// Optional embedded-audio placement. `None` preserves the silent
        /// legacy video behavior; declaring it opts into the source track.
        #[serde(default)]
        audio: Option<VideoAudioSpec>,
        /// Optional normalized source rectangle used before fitting.
        #[serde(default)]
        crop: Option<SourceCrop>,
    },
    Progress {
        at: u32,
        dur: u32,
        #[serde(default)]
        track: Option<String>,
        #[serde(default)]
        fill: Option<String>,
        #[serde(default)]
        y: Option<f32>,
    },
    /// A data chart: bar and polyline series inside one plot box, revealed
    /// along the category axis by `progress`. `(x, y)` is the box center,
    /// `(w, h)` its size, all normalized. Colors accept `$role` tokens.
    Chart {
        at: u32,
        dur: u32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
        /// Value range mapped onto the box height.
        #[serde(default = "default_domain")]
        domain: [f32; 2],
        #[serde(default)]
        bars: Vec<BarSeries>,
        #[serde(default)]
        lines: Vec<LineSeries>,
        /// Axis line color; `None` paints no axes.
        #[serde(default)]
        axis: Option<String>,
        /// Horizontal grid line color; `None` paints no grid.
        #[serde(default)]
        grid: Option<String>,
        #[serde(default)]
        y_ticks: Vec<YTick>,
        #[serde(default)]
        x_labels: Vec<String>,
        #[serde(default = "default_label_size")]
        label_size: f32,
        /// Reveal fraction along the category axis, `0.0..=1.0`.
        #[serde(default = "default_one_f32")]
        progress: f32,
        /// Paint each bar's value above it.
        #[serde(default)]
        value_labels: bool,
        /// Fixed number of decimals for value labels; the default trims
        /// trailing zeros.
        #[serde(default)]
        value_decimals: Option<u32>,
    },
    /// An annotation: a leader line from an anchor point to a label box.
    /// `progress` draws the leader first, then fades the label in.
    Callout {
        at: u32,
        dur: u32,
        /// Anchor point the leader starts from, normalized.
        ax: f32,
        ay: f32,
        /// Label box center, normalized.
        x: f32,
        y: f32,
        /// Primary label line.
        text: String,
        /// Optional secondary line painted under `text`.
        #[serde(default)]
        note: Option<String>,
        #[serde(default = "default_note_size")]
        size: f32,
        /// Leader, dot and default text color.
        #[serde(default)]
        color: Option<String>,
        /// Label text color; defaults to `color` then a neutral ink.
        #[serde(default)]
        text_color: Option<String>,
        /// Label background panel; `None` paints bare text.
        #[serde(default)]
        panel: Option<String>,
        /// `true` bends the leader with an elbow, `false` draws it straight.
        #[serde(default = "default_true")]
        elbow: bool,
        #[serde(default = "default_one_f32")]
        progress: f32,
        #[serde(default = "default_fade")]
        fade_in: u32,
        #[serde(default = "default_fade")]
        fade_out: u32,
    },
}

impl Item {
    /// Half-open window `[at, at + dur)` this item occupies in its scene.
    pub fn window(&self) -> (u32, u32) {
        match self {
            Item::Text { at, dur, .. }
            | Item::Code { at, dur, .. }
            | Item::Counter { at, dur, .. }
            | Item::Card { at, dur, .. }
            | Item::Shape { at, dur, .. }
            | Item::Bands { at, dur, .. }
            | Item::Grain { at, dur, .. }
            | Item::Path { at, dur, .. }
            | Item::Morph { at, dur, .. }
            | Item::Layer { at, dur, .. }
            | Item::Matte { at, dur, .. }
            | Item::Instance { at, dur, .. }
            | Item::Glow { at, dur, .. }
            | Item::Footnote { at, dur, .. }
            | Item::Image { at, dur, .. }
            | Item::Video { at, dur, .. }
            | Item::Progress { at, dur, .. }
            | Item::Chart { at, dur, .. }
            | Item::Callout { at, dur, .. } => (*at, *at + *dur),
        }
    }

    /// The static anchor point this item paints around in normalized frame
    /// coordinates, when it has one. Full-frame effects, nested layers and
    /// items without a layout position report `None`, so a spatial check can
    /// skip them instead of inventing a position they never paint at.
    pub fn anchor(&self) -> Option<(f32, f32)> {
        match self {
            Item::Text { x, y, .. }
            | Item::Code { x, y, .. }
            | Item::Counter { x, y, .. }
            | Item::Card { x, y, .. }
            | Item::Shape { x, y, .. }
            | Item::Instance { x, y, .. }
            | Item::Glow { x, y, .. }
            | Item::Footnote { x, y, .. }
            | Item::Image { x, y, .. }
            | Item::Video { x, y, .. }
            | Item::Chart { x, y, .. }
            | Item::Callout { x, y, .. } => Some((*x, *y)),
            Item::Path { points, .. } => {
                if points.is_empty() {
                    return None;
                }
                let sum = points.iter().fold((0.0_f32, 0.0_f32), |acc, [x, y]| (acc.0 + x, acc.1 + y));
                Some((sum.0 / points.len() as f32, sum.1 / points.len() as f32))
            }
            Item::Morph { from, to, .. } => {
                let centre = |points: &[[f32; 2]]| {
                    if points.is_empty() {
                        return None;
                    }
                    let sum = points.iter().fold((0.0_f32, 0.0_f32), |acc, [x, y]| (acc.0 + x, acc.1 + y));
                    Some((sum.0 / points.len() as f32, sum.1 / points.len() as f32))
                };
                match (centre(from), centre(to)) {
                    (Some(a), Some(b)) => Some(((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)),
                    (a, b) => a.or(b),
                }
            }
            Item::Bands { .. } | Item::Grain { .. } | Item::Layer { .. } | Item::Matte { .. } | Item::Progress { .. } => None,
        }
    }

    /// 该元素声明出的实心绘制框，归一化坐标 `[x0, y0, x1, y1]`。
    ///
    /// 只有真正声明了 `(x, y, w, h)` 的元素才有框：文字、路径、光晕与整帧特效
    /// 没有可安全推断的外接矩形，返回 `None` 而不是编一个框。铺满画面的背景
    /// 不算遮挡，否则任何带底色的工程都会把字幕挤到无处可放。
    #[must_use]
    pub fn obstacle_box(&self) -> Option<[f32; 4]> {
        let (x, y, w, h) = match self {
            Item::Card { x, y, w, h, .. }
            | Item::Shape { x, y, w, h, .. }
            | Item::Instance { x, y, w, h, .. }
            | Item::Image { x, y, w, h, .. }
            | Item::Video { x, y, w, h, .. }
            | Item::Chart { x, y, w, h, .. } => (*x, *y, *w, *h),
            _ => return None,
        };
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return None;
        }
        if w >= 0.85 && h >= 0.85 {
            return None;
        }
        Some([x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0])
    }

    /// What the animation model is allowed to drive on this item.
    ///
    /// One table, read by both the validator and the painter. Without it
    /// "this kind ignores `follow`" is a silent no-op that only shows up as a
    /// node that never moves; with it the validator can reject the declaration
    /// and name the kinds that do support it.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        match self {
            Item::Shape { shape: ShapeKind::Line, .. }
            | Item::Path { .. }
            | Item::Morph { .. }
            | Item::Chart { .. }
            | Item::Callout { .. } => Capabilities { position: true, progress: true, transform: true, blur: true, crop: false },
            Item::Text { .. }
            | Item::Code { .. }
            | Item::Counter { .. }
            | Item::Card { .. }
            | Item::Shape { .. }
            | Item::Instance { .. }
            | Item::Glow { .. }
            | Item::Footnote { .. }
            | Item::Image { .. }
            | Item::Video { .. } => Capabilities { position: true, progress: false, transform: true, blur: true, crop: true },
            Item::Bands { .. } | Item::Grain { .. } | Item::Progress { .. } => {
                Capabilities { position: false, progress: false, transform: true, blur: true, crop: false }
            }
            // A layer is a container: its children carry their own motion.
            Item::Layer { .. } | Item::Matte { .. } => Capabilities { position: false, progress: false, transform: false, blur: false, crop: false },
        }
    }

    /// Direct children in declaration order, followed by the matte if present.
    pub fn children(&self) -> impl Iterator<Item = &Node> {
        let (items, matte): (&[Node], Option<&Node>) = match self {
            Self::Layer { items, .. } => (items, None),
            Self::Matte { items, matte, .. } => (items, Some(matte.as_ref())),
            _ => (&[], None),
        };
        items.iter().chain(matte)
    }
}

/// What the animation model may drive on one item kind.
///
/// The validator rejects a declaration the kind cannot honour, so an author
/// learns at build time instead of watching a node sit still.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// `x`, `y` and `follow` move the item.
    pub position: bool,
    /// `progress` reveals the item's own content.
    pub progress: bool,
    /// `scale` and `rotate` apply around the item's anchor.
    pub transform: bool,
    /// `blur` applies to the item.
    pub blur: bool,
    /// `crop_x`/`crop_y` can move a source crop rectangle.
    pub crop: bool,
}

/// One bar series of an [`Item::Chart`].
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct BarSeries {
    /// Values in category order; negative values grow below the baseline.
    pub values: Vec<f32>,
    /// Series color, or a `$role` design token.
    pub color: String,
}

/// One polyline series of an [`Item::Chart`].
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct LineSeries {
    /// Values in category order.
    pub points: Vec<f32>,
    /// Series color, or a `$role` design token.
    pub color: String,
    /// Stroke width in output pixels at scale 1.
    #[serde(default = "default_stroke")]
    pub stroke: f32,
}

/// One labeled tick on the value axis of an [`Item::Chart`].
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct YTick {
    /// The data value the tick marks.
    pub value: f32,
    /// Text painted beside the tick.
    pub label: String,
}

fn default_domain() -> [f32; 2] {
    [0.0, 1.0]
}

fn default_label_size() -> f32 {
    22.0
}

fn default_stroke() -> f32 {
    3.0
}

fn default_note_size() -> f32 {
    26.0
}

fn default_note_color() -> String {
    "#5d6f8c".to_string()
}

fn default_glow_color() -> String {
    "#f2c98a".to_string()
}

/// Audio bed specification; everything is synthesized in-process except the
/// reserved narration slot which mixes a PCM WAV file when provided.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug, Default)]
pub struct AudioSpec {
    /// Optional mixer. Omission keeps the original linear bed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix: Option<MixSpec>,
    #[serde(default)]
    pub bgm: Option<BgmSpec>,
    #[serde(default)]
    pub narration: Option<NarrationSpec>,
    #[serde(default)]
    pub sfx: Vec<SfxSpec>,
    /// Synthesized voice placed on the timeline (the singing half of the pair).
    #[serde(default)]
    pub voice: Vec<VoicePlacementSpec>,
    /// One-shot instrument notes placed on the timeline (drums, bass, pad, …).
    #[serde(default)]
    pub notes: Vec<NoteSpec>,
    /// Performed phrases placed on the timeline (cross-note legato).
    #[serde(default)]
    pub phrases: Vec<PhraseSpec>,
    /// Drum grooves placed on the timeline.
    #[serde(default)]
    pub patterns: Vec<PatternSpec>,
    /// Imported audio placed on the timeline, mixed over the synthesized bed.
    #[serde(default)]
    pub clips: Vec<AudioClipSpec>,
}

/// 形状表面材质（映射到 `media_raster::Material`）。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MaterialSpec {
    #[serde(default = "default_roughness")]
    pub roughness: f32,
    #[serde(default)]
    pub metallic: f32,
    #[serde(default)]
    pub emissive: f32,
    #[serde(default)]
    pub grain: f32,
    #[serde(default = "default_grain_scale")]
    pub scale: f32,
}

fn default_roughness() -> f32 {
    0.55
}

fn default_grain_scale() -> f32 {
    24.0
}

/// 工程级方向光（映射到 `media_raster::Light`）。缺省不启用着色。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LightSpec {
    /// 水平方位角（弧度）。
    #[serde(default)]
    pub azimuth: f32,
    /// 仰角（弧度）：0 掠射，π/2 正面。
    pub elevation: f32,
    /// 线性强度。
    #[serde(default = "default_one")]
    pub intensity: f32,
}

/// One stereo room shared by named sends.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct MixSpec {
    /// Relative room size, 0..1.
    pub size: f32,
    /// Nominal decay time in seconds.
    pub tail: f32,
    /// Each name can be assigned at most once.
    pub tracks: Vec<StripSpec>,
    /// 中间总线：轨道先归入总线，总线再归入父级（master 或另一总线），
    /// 每条总线可带自己的房间返回。缺省为空——所有轨道直连母带。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<BusSpec>,
}

/// 一条中间总线的声明。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct BusSpec {
    pub name: String,
    /// 父级总线名；`"master"` 为根。
    #[serde(default = "default_master")]
    pub parent: String,
    #[serde(default = "default_one")]
    pub gain: f32,
    /// 本总线独立房间的发送量。
    #[serde(default)]
    pub send: f32,
    #[serde(default = "half")]
    pub size: f32,
    #[serde(default = "default_bus_tail")]
    pub tail: f32,
}

fn default_master() -> String {
    "master".into()
}

fn default_bus_tail() -> f32 {
    1.2
}

fn half() -> f32 {
    0.5
}

/// Non-destructive track controls.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct StripSpec {
    /// Source track name.
    pub track: String,
    /// Linear fader.
    #[serde(default = "default_one")]
    pub gain: f32,
    /// Stereo balance, -1 (left) to 1 (right). Does not crossfeed channels.
    #[serde(default)]
    pub pan: f32,
    /// Absolute fader values at project picture frames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gain_points: Vec<(u32, f32)>,
    /// Absolute balance values at project picture frames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pan_points: Vec<(u32, f32)>,
    /// Room send gain; post-fader by default.
    #[serde(default)]
    pub send: f32,
    /// Send the balanced stem before fader gain and ducking.
    #[serde(default)]
    pub pre_fader: bool,
    /// Detector name and maximum attenuation in dB.
    #[serde(default)]
    pub duck: Option<(String, f32)>,
    /// 目标总线；缺省 `"master"`。
    #[serde(default = "default_master")]
    pub bus: String,
    /// 两架均衡 dB（低频架 220 Hz、高频架 4 kHz），±24 以内。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<(f32, f32)>,
    /// 延迟补偿毫秒，用于对齐近讲与并行链路。
    #[serde(default)]
    pub delay_ms: f32,
}

/// A normalized rectangle in the decoded source image.
///
/// `x`, `y`, `w` and `h` are fractions of the source dimensions, with the
/// origin at the top-left. Cropping happens before `fit`, so `cover` considers
/// the cropped rectangle's aspect ratio rather than the original frame.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug)]
pub struct SourceCrop {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Embedded audio for a video item.
///
/// The clip shares the video's placement, source offset and duration; these
/// fields only control level and edge ramps. `required` is inherited from the
/// video item, so a missing video/audio stream is not silently treated as a
/// successful import for required footage.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct VideoAudioSpec {
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default)]
    pub fade_in: u32,
    #[serde(default)]
    pub fade_out: u32,
}

/// One imported audio file placed at `at` frames, playing from `offset`.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct AudioClipSpec {
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub src: String,
    #[serde(default)]
    pub at: u32,
    /// Length in frames; omitted means "until the file ends".
    #[serde(default)]
    pub dur: Option<u32>,
    /// Source offset in frames skipped before playback starts.
    #[serde(default)]
    pub offset_frames: u32,
    #[serde(default = "default_one")]
    pub volume: f32,
    /// Linear fade-in at the start of the placed clip, in frames.
    #[serde(default)]
    pub fade_in: u32,
    /// Linear fade-out at the end of the placed clip, in frames.
    #[serde(default)]
    pub fade_out: u32,
    /// Imported audio is a required input unless the author declares it as an
    /// optional reserved slot.
    #[serde(default = "default_required")]
    pub required: bool,
}

#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct BgmSpec {
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default = "default_bgm_volume")]
    pub volume: f32,
    /// Reserved for future moods; only `pad` exists today.
    #[serde(default = "default_bgm_mood")]
    pub mood: String,
}

fn default_bgm_volume() -> f32 {
    0.16
}

fn default_bgm_mood() -> String {
    "pad".to_string()
}

/// Narration is a slot, not a generator: OpenCut mixes the file you provide.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct NarrationSpec {
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub wav: String,
    #[serde(default)]
    pub delay_frames: u32,
    #[serde(default = "default_one")]
    pub volume: f32,
}

fn default_one() -> f32 {
    1.0
}

fn default_required() -> bool {
    true
}

/// One synthesized effect placed on the bed.
///
/// Either `kind` (a canonical family name) or `preset` (a shared catalogue
/// name) selects the sound; both together is an input-contract violation, not
/// a silent priority rule. The optional parameter fields override the resolved
/// base spec, so authoring can start from a preset and adjust one control.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct SfxSpec {
    /// Trajectory relative to the start of this event.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<SoundPosition>,
    /// 声源所在房间的尺度与吸收；缺省关闭，不改变既有波形。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<RoomSpec>,
    /// Relative gains for the stylus family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<StylusLayers>,
    /// Contact surface name for a Foley hit. Only `impact` and `tick` accept
    /// it; the shared synthesis layer validates the pairing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    /// Exact performed onset in project seconds. When supplied, `at` is
    /// the picture anchor and no longer quantizes audio playback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onset: Option<f64>,
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub at: u32,
    #[serde(default = "default_sfx_volume")]
    pub volume: f32,
    /// Canonical family name (`whoosh` … `sparkle`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Named shared preset (`impact-deep`, `riser-tension`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Length in seconds; omitted means the family/preset default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f32>,
    /// Pitch multiplier, 1.0 is the base value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch: Option<f32>,
    /// 0 dark … 1 bright.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f32>,
    /// Output gain before the placement volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intensity: Option<f32>,
    /// Stereo position, -1 left … 1 right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f32>,
    /// Deterministic seed for the sound's noise streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
}

/// 声源所在房间的尺度与表面吸收，落在场景 IR。
///
/// 与 `media_synthesis::RoomSpec` 同形但独立声明：场景层不依赖合成层，转换由
/// `media.render` 的音频计划完成。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RoomSpec {
    /// 房间尺度 0..=1，1 是厅堂。
    #[serde(default = "half")]
    pub size: f32,
    /// 表面吸收 0..=1，1 是全吸声。
    #[serde(default = "half")]
    pub damp: f32,
}

/// Position in listener space at a time in seconds from onset.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct SoundPosition {
    pub at: f32,
    pub pan: f32,
    pub distance: f32,
}

/// Independent contact, bounce and groove levels.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct StylusLayers {
    #[serde(default = "default_one")]
    pub contact: f32,
    #[serde(default = "default_one")]
    pub rebound: f32,
    #[serde(default = "default_one")]
    pub surface: f32,
}

/// One synthesized song placed at `at` frames.
///
/// The song itself is the `media.voice` contract (syllables, tempo, vibrato,
/// breath, volume, seed), unchanged: the film IR carries the same snake_case
/// wire shape and rejects unknown fields.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct VoicePlacementSpec {
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub at: u32,
    /// Track gain applied on top of the song's own `volume`.
    #[serde(default = "default_one")]
    pub volume: f32,
    /// The song to synthesize.
    pub song: media_voice::VoiceSpec,
}

/// One instrument hit placed at `at` frames.
///
/// `instrument` is a canonical kebab-case name resolved by `media.audio`
/// through the shared instrument catalogue; unknown names are explicit errors.
/// `note` is a MIDI number (A4 = 69), `velocity` the hit gain.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct NoteSpec {
    /// Pitch and pressure targets relative to the performed onset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expression: Vec<NoteTarget>,
    /// Exact performed onset in project seconds. When supplied, `at` is
    /// the picture anchor and no longer quantizes audio playback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onset: Option<f64>,
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub at: u32,
    /// Canonical instrument name (`kick`, `snare`, `bass`, `pad`, …).
    pub instrument: String,
    /// MIDI note number, 21..108 (percusssion ignores it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<u8>,
    /// Length in seconds; omitted means the instrument's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f32>,
    /// Hit gain, 0..1.
    #[serde(default = "default_one")]
    pub velocity: f32,
    /// Brightness, 0..1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<f32>,
    /// Tail length, 0..1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decay: Option<f32>,
    /// Stereo position, -1..1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f32>,
    /// Deterministic seed for the instrument's noise streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
}

/// 一条放在音床上的演奏乐句：音符跨音头相连（连奏/换弓）。
///
/// 乐句合同住在 `media.synthesis`：首音符必须重触发，不支持延音的乐器
/// 拒绝连奏类 articulation，这里只承载声明形状。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PhraseSpec {
    /// 同一 stem 共享的稳定作者轨名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// 用于集体监听的可选分组。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// 乐句起点的工程帧。
    pub at: u32,
    /// `media.audio` 目录解析的 kebab-case 乐器名。
    pub instrument: String,
    /// 确定性噪声种子，缺省 1。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
    /// 音符时间是相对乐句起点的秒。
    pub notes: Vec<PhraseNoteSpec>,
    /// 叠加在每个音符力度上的轨增益。
    #[serde(default = "default_one")]
    pub volume: f32,
}

/// 乐句里的一个音符声明。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PhraseNoteSpec {
    /// 相对乐句起点的秒。
    pub at: f32,
    /// 时值（秒），释放尾巴另计。
    pub duration: f32,
    /// MIDI 音高。
    pub note: u8,
    /// 力度 0..=1，同时驱动亮度。
    #[serde(default = "default_one")]
    pub velocity: f32,
    /// `retrigger` | `legato` | `bow-change`，缺省重触发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub articulation: Option<String>,
    /// 连奏滑入秒数，仅非重触发时生效。
    #[serde(default)]
    pub glide: f32,
}

/// An absolute MIDI pitch and relative strength within a single stroke.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct NoteTarget {    /// Seconds from the performed onset.
    pub at: f32,
    /// MIDI pitch, including fractional semitones.
    pub note: f32,
    /// Relative pressure in 0..=1.
    #[serde(default = "default_one")]
    pub pressure: f32,
}

/// One drum groove placed at `at` frames.
///
/// Name either `preset` (a shipped groove) or `tracks` (a custom pattern) —
/// both together is an input-contract violation, resolved in `media.audio`.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PatternSpec {
    /// Stable authoring track shared by placements in the same stem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Optional group used for collective monitoring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub at: u32,
    /// Shipped groove name (`four-on-floor`, `breakbeat`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Tempo override in BPM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f32>,
    /// Bar count override (the pattern repeats).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bars: Option<u32>,
    /// Custom tracks, used when no preset is named.
    #[serde(default)]
    pub tracks: Vec<PatternTrackSpec>,
    /// Track gain on top of each step velocity.
    #[serde(default = "default_one")]
    pub volume: f32,
}

/// One custom groove track: a step-velocity list for one instrument.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PatternTrackSpec {
    pub instrument: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<u8>,
    /// Step velocities, 0 is a rest.
    pub steps: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decay: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f32>,
}

fn default_sfx_volume() -> f32 {
    0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_json<T: FromData>(json: &str) -> Result<T, data_model::DataError> {
        let value = data_text_json::data::parse_data(json).map_err(|error| data_model::DataError::new(error.to_string()))?;
        T::from_data(&value)
    }

    fn item(json: &str) -> Item {
        from_json(json).expect("item json")
    }

    #[test]
    fn progress_bearing_kinds_are_the_only_ones_that_take_follow() {
        let path = item(r##"{"kind":"path","at":0,"dur":30,"points":[[0.0,0.0],[1.0,1.0]],"color":"#ffffff","progress":0.5}"##);
        let text = item(r##"{"kind":"text","at":0,"dur":30,"content":"hi","size":0.1,"color":"#ffffff","x":0.5,"y":0.5}"##);
        assert!(path.capabilities().progress, "a path traces itself");
        assert!(!text.capabilities().progress, "text has no content progress");
        assert!(path.capabilities().position && text.capabilities().position);
    }

    #[test]
    fn a_line_shape_takes_progress_but_a_rectangle_does_not() {
        let line =
            item(r##"{"kind":"shape","shape":"line","at":0,"dur":30,"x":0.1,"y":0.5,"w":0.8,"h":0.0,"color":"#ffffff","progress":0.5}"##);
        let rect = item(r##"{"kind":"shape","shape":"rect","at":0,"dur":30,"x":0.1,"y":0.1,"w":0.8,"h":0.8,"color":"#ffffff"}"##);
        assert!(line.capabilities().progress);
        assert!(!rect.capabilities().progress);
    }

    /// 乐句放置的 wire 形状：默认值齐全，未知字段拒绝。
    #[test]
    fn a_placed_phrase_parses_with_defaults_and_refuses_unknown_fields() {
        let audio: AudioSpec = from_json(
            r##"{"phrases":[{"at":12,"instrument":"strings","notes":[{"at":0.0,"duration":0.2,"note":60},{"at":0.2,"duration":0.2,"note":62,"articulation":"legato","glide":0.04}]}]}"##,
        )
        .expect("audio json");
        let phrase = &audio.phrases[0];
        assert_eq!(phrase.at, 12);
        assert_eq!(phrase.notes.len(), 2);
        assert_eq!(phrase.notes[1].articulation.as_deref(), Some("legato"));
        assert_eq!(phrase.notes[0].velocity, 1.0, "velocity defaults to unity");
        assert_eq!(phrase.volume, 1.0, "placement volume defaults to unity");
        assert!(from_json::<AudioSpec>(r##"{"phrases":[{"at":0,"instrument":"pad","notes":[],"oops":1}]}"##).is_err());
    }

    #[test]
    fn full_frame_effects_take_no_position_and_a_layer_takes_no_transform() {
        let bands = item(r##"{"kind":"bands","at":0,"dur":30,"color":"#ffffff"}"##);
        let layer = item(r##"{"kind":"layer","at":0,"dur":30,"zoom_from":1.0,"zoom_to":2.0}"##);
        assert!(!bands.capabilities().position);
        assert!(bands.capabilities().transform, "a full-frame effect can still be blurred");
        assert!(!layer.capabilities().position);
        assert!(!layer.capabilities().transform, "a layer's children carry their own transform");
    }

    #[test]
    fn a_counter_can_declare_its_own_count_window() {
        let counter =
            item(r##"{"kind":"counter","at":0,"dur":90,"from":0,"to":100,"x":0.5,"y":0.5,"size":0.2,"color":"#ffffff","count_dur":24}"##);
        match counter {
            Item::Counter { count_dur, .. } => assert_eq!(count_dur, Some(24)),
            other => panic!("expected a counter, got {other:?}"),
        }
    }

    #[test]
    fn a_counter_without_count_dur_keeps_the_window_default() {
        let counter = item(r##"{"kind":"counter","at":0,"dur":90,"from":0,"to":100,"x":0.5,"y":0.5,"size":0.2,"color":"#ffffff"}"##);
        match counter {
            Item::Counter { count_dur, .. } => assert_eq!(count_dur, None),
            other => panic!("expected a counter, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod instance_override_tests {
    use super::*;
    use data_model::data_json as json;

    fn component() -> Component {
        Component::from_data(&json!({
            "id": "card",
            "items": [
                {"kind": "text", "id": "title", "at": 0, "dur": 10, "content": "A", "size": 0.2,
                 "x": 0.5, "y": 0.5, "color": "#ffffff"},
                {"kind": "shape", "id": "dot", "shape": "circle", "at": 0, "dur": 10,
                 "x": 0.2, "y": 0.2, "w": 0.1, "h": 0.1, "color": "#ff0000"},
                {"kind": "layer", "id": "group", "at": 0, "dur": 10, "zoom_from": 1.0, "zoom_to": 2.0,
                 "items": [{"kind": "shape", "id": "inner", "shape": "rect", "at": 0, "dur": 10,
                            "x": 0.8, "y": 0.8, "w": 0.1, "h": 0.1, "color": "#00ff00"}]}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn overrides_rewrite_text_and_hide_nodes_without_touching_the_definition() {
        let definition = component();
        let rules: Vec<InstanceOverride> = FromData::from_data(&json!([
            {"node": "title", "content": "B"},
            {"node": "inner", "hidden": true}
        ]))
        .unwrap();
        let items = definition.instantiate(&[], &rules).unwrap();
        match &items[0].item {
            Item::Text { content, .. } => assert_eq!(content, "B"),
            other => panic!("unexpected item: {other:?}"),
        }
        match &items[2].item {
            Item::Layer { items, .. } => assert!(items.is_empty(), "the nested node is hidden"),
            other => panic!("unexpected item: {other:?}"),
        }
        // 定义本身保持原样，另一个实例仍显示 A 和绿块。
        match &definition.items[0].item {
            Item::Text { content, .. } => assert_eq!(content, "A"),
            other => panic!("unexpected item: {other:?}"),
        }
        match &definition.items[2].item {
            Item::Layer { items, .. } => assert_eq!(items.len(), 1),
            other => panic!("unexpected item: {other:?}"),
        }
    }

    #[test]
    fn overrides_recolour_a_node_without_touching_the_definition() {
        let definition = component();
        let rules: Vec<InstanceOverride> = FromData::from_data(&json!([
            {"node": "title", "color": "#abcdef"},
            {"node": "dot", "color": "#00ffff"},
            {"node": "inner", "color": "#112233"}
        ]))
        .unwrap();
        let items = definition.instantiate(&[], &rules).unwrap();
        match &items[0].item {
            Item::Text { color, .. } => assert_eq!(color, "#abcdef"),
            other => panic!("unexpected item: {other:?}"),
        }
        match &items[1].item {
            Item::Shape { color, .. } => assert_eq!(color, "#00ffff"),
            other => panic!("unexpected item: {other:?}"),
        }
        // 嵌套图层里的节点同样可以上色，规则按 id 递归生效。
        match &items[2].item {
            Item::Layer { items, .. } => match &items[0].item {
                Item::Shape { color, .. } => assert_eq!(color, "#112233"),
                other => panic!("unexpected item: {other:?}"),
            },
            other => panic!("unexpected item: {other:?}"),
        }
        // 定义本身保持原色，另一个实例仍然是白字、红点、绿块。
        match (&definition.items[0].item, &definition.items[1].item) {
            (Item::Text { color: title, .. }, Item::Shape { color: dot, .. }) => {
                assert_eq!(title, "#ffffff");
                assert_eq!(dot, "#ff0000");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn overrides_fill_optional_colour_slots() {
        let definition: Component = FromData::from_data(&json!({
            "id": "panel",
            "items": [
                {"kind": "card", "id": "card", "at": 0, "dur": 10, "x": 0.5, "y": 0.5,
                 "w": 0.4, "h": 0.3, "title": "T"},
                {"kind": "callout", "id": "call", "at": 0, "dur": 10, "ax": 0.2, "ay": 0.2,
                 "x": 0.5, "y": 0.5, "text": "hi"},
                {"kind": "progress", "id": "bar", "at": 0, "dur": 10}
            ]
        }))
        .unwrap();
        let rules: Vec<InstanceOverride> = FromData::from_data(&json!([
            {"node": "card", "color": "#112233"},
            {"node": "call", "color": "#445566"},
            {"node": "bar", "color": "#778899"}
        ]))
        .unwrap();
        let items = definition.instantiate(&[], &rules).unwrap();
        match &items[0].item {
            Item::Card { accent, .. } => assert_eq!(accent.as_deref(), Some("#112233")),
            other => panic!("unexpected item: {other:?}"),
        }
        match &items[1].item {
            Item::Callout { color, .. } => assert_eq!(color.as_deref(), Some("#445566")),
            other => panic!("unexpected item: {other:?}"),
        }
        match &items[2].item {
            Item::Progress { fill, .. } => assert_eq!(fill.as_deref(), Some("#778899")),
            other => panic!("unexpected item: {other:?}"),
        }
        // 可选槽在定义里仍为空，只有覆盖后的实例带颜色。
        match (&definition.items[0].item, &definition.items[1].item, &definition.items[2].item) {
            (Item::Card { accent, .. }, Item::Callout { color, .. }, Item::Progress { fill, .. }) => {
                assert!(accent.is_none() && color.is_none() && fill.is_none());
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn invalid_overrides_are_explicit_errors() {
        let definition = component();
        let rules = |value: data_model::DataValue| -> Vec<InstanceOverride> { Vec::<InstanceOverride>::from_data(&value).unwrap() };
        let error = definition.instantiate(&[], &rules(json!([{"node": "title"}, {"node": "title"}]))).unwrap_err();
        assert!(error.message.contains("more than once"), "{error}");
        let error = definition.instantiate(&[], &rules(json!([{"node": "missing"}]))).unwrap_err();
        assert!(error.message.contains("does not declare"), "{error}");
        let error = definition.instantiate(&[], &rules(json!([{"node": "dot", "content": "x"}]))).unwrap_err();
        assert!(error.message.contains("not a text node"), "{error}");
        // 图层没有单一颜色槽；设计角色在覆盖阶段已无法解析。
        let error = definition.instantiate(&[], &rules(json!([{"node": "group", "color": "#ffffff"}]))).unwrap_err();
        assert!(error.message.contains("no single colour slot"), "{error}");
        let error = definition.instantiate(&[], &rules(json!([{"node": "dot", "color": "$accent"}]))).unwrap_err();
        assert!(error.message.contains("unreadable colour"), "{error}");
        let error = definition.instantiate(&[], &rules(json!([{"node": "dot", "color": "not a colour"}]))).unwrap_err();
        assert!(error.message.contains("unreadable colour"), "{error}");
        let masked: Component = FromData::from_data(&json!({
            "id": "masked",
            "items": [{
                "kind": "matte", "at": 0, "dur": 10,
                "items": [{"kind": "shape", "id": "body", "shape": "rect", "at": 0, "dur": 10,
                           "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "color": "#ffffff"}],
                "matte": {"kind": "shape", "id": "mask", "shape": "circle", "at": 0, "dur": 10,
                          "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "color": "#ffffff"}
            }]
        }))
        .unwrap();
        let error = masked.instantiate(&[], &rules(json!([{"node": "mask", "hidden": true}]))).unwrap_err();
        assert!(error.message.contains("cannot hide matte mask"), "{error}");
    }
}

#[cfg(test)]
mod nested_instance_tests {
    use super::*;
    use data_model::data_json as json;

    fn rules(value: data_model::DataValue) -> Vec<InstanceOverride> {
        Vec::<InstanceOverride>::from_data(&value).unwrap()
    }

    /// `badge` 是卡片里的一个实例节点，指向 `chip` 组件。
    fn card() -> Component {
        FromData::from_data(&json!({
            "id": "card",
            "items": [
                {"kind": "text", "id": "title", "at": 0, "dur": 10, "content": "A", "size": 0.2,
                 "x": 0.5, "y": 0.2, "color": "#ffffff"},
                {"kind": "instance", "id": "badge", "at": 0, "dur": 10, "component": "chip",
                 "x": 0.8, "y": 0.1, "w": 0.1, "h": 0.1}
            ]
        }))
        .unwrap()
    }

    fn chip() -> Component {
        FromData::from_data(&json!({
            "id": "chip",
            "items": [
                {"kind": "text", "id": "label", "at": 0, "dur": 10, "content": "N", "size": 0.1,
                 "x": 0.5, "y": 0.5, "color": "#ffffff"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn a_route_reaches_a_node_inside_a_nested_instance() {
        let badge = card();
        let registry = vec![badge.clone(), chip()];
        let items = badge.instantiate(&registry, &rules(json!([{"node": "badge/label", "content": "7"}]))).unwrap();
        // 覆盖写进实例自己的表里，外层节点本身不被改写。
        match &items[1].item {
            Item::Instance { component, overrides, .. } => {
                assert_eq!(component.as_str(), "chip");
                assert_eq!(overrides.len(), 1);
                assert_eq!(overrides[0].node.as_str(), "label");
                assert_eq!(overrides[0].content.as_deref(), Some("7"));
            }
            other => panic!("unexpected item: {other:?}"),
        }
        // 组件定义保持原样，另一个未点名的实例也保持原样。
        match &registry[1].items[0].item {
            Item::Text { content, .. } => assert_eq!(content, "N"),
            other => panic!("unexpected item: {other:?}"),
        }
        match &items[1].item {
            Item::Instance { overrides, .. } => assert_eq!(overrides.len(), 1, "only the routed rule is added"),
            other => panic!("unexpected item: {other:?}"),
        }
    }

    #[test]
    fn a_route_composes_through_two_levels() {
        let outer: Component = FromData::from_data(&json!({
            "id": "board",
            "items": [{"kind": "instance", "id": "card", "at": 0, "dur": 10, "component": "card",
                       "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5}]
        }))
        .unwrap();
        let card = card();
        let chip = chip();
        let registry = vec![outer.clone(), card, chip];
        let items = outer.instantiate(&registry, &rules(json!([{"node": "card/badge/label", "content": "42"}]))).unwrap();
        match &items[0].item {
            Item::Instance { overrides, .. } => assert_eq!(overrides[0].node.as_str(), "badge/label"),
            other => panic!("unexpected item: {other:?}"),
        }
    }

    #[test]
    fn an_exact_node_name_wins_over_reading_it_as_a_route() {
        // 一个真的叫 `a/b` 的节点按精确名字覆盖，不会被拆成路径。
        let definition: Component = FromData::from_data(&json!({
            "id": "odd",
            "items": [{"kind": "text", "id": "a/b", "at": 0, "dur": 10, "content": "A", "size": 0.2,
                       "x": 0.5, "y": 0.5, "color": "#ffffff"}]
        }))
        .unwrap();
        let items = definition.instantiate(&[], &rules(json!([{"node": "a/b", "content": "B"}]))).unwrap();
        match &items[0].item {
            Item::Text { content, .. } => assert_eq!(content, "B"),
            other => panic!("unexpected item: {other:?}"),
        }
    }

    #[test]
    fn a_broken_route_is_an_explicit_error() {
        let badge = card();
        let registry = vec![badge.clone(), chip()];
        let error = badge.instantiate(&registry, &rules(json!([{"node": "title/label"}]))).unwrap_err();
        assert!(error.message.contains("not an instance node"), "{error}");
        let error = badge.instantiate(&registry, &rules(json!([{"node": "badge/missing"}]))).unwrap_err();
        assert!(error.message.contains("does not declare"), "{error}");
        let error = badge.instantiate(&registry, &rules(json!([{"node": "badge/"}]))).unwrap_err();
        assert!(error.message.contains("empty segment"), "{error}");
        let error = badge.instantiate(&[], &rules(json!([{"node": "badge/label"}]))).unwrap_err();
        assert!(error.message.contains("unknown component"), "{error}");
    }

    #[test]
    fn a_routed_rule_cannot_repeat_an_existing_override() {
        let badge: Component = FromData::from_data(&json!({
            "id": "card",
            "items": [
                {"kind": "instance", "id": "badge", "at": 0, "dur": 10, "component": "chip",
                 "x": 0.8, "y": 0.1, "w": 0.1, "h": 0.1,
                 "overrides": [{"node": "label", "content": "!"}]}
            ]
        }))
        .unwrap();
        let registry = vec![badge.clone(), chip()];
        let error = badge.instantiate(&registry, &rules(json!([{"node": "badge/label", "content": "7"}]))).unwrap_err();
        assert!(error.message.contains("already overrides"), "{error}");
    }

    #[test]
    fn a_component_that_instantiates_itself_is_refused() {
        let looped: Component = FromData::from_data(&json!({
            "id": "loop",
            "items": [{"kind": "instance", "id": "self", "at": 0, "dur": 10, "component": "loop",
                       "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5}]
        }))
        .unwrap();
        let registry = vec![looped.clone()];
        let error = looped.instantiate(&registry, &rules(json!([{"node": "self/self"}]))).unwrap_err();
        assert!(error.message.contains("instantiates itself"), "{error}");
    }

    #[test]
    fn a_project_instantiates_by_component_id() {
        let project: Project = FromData::from_data(&json!({
            "width": 1920, "height": 1080, "fps": 24, "duration_frames": 10,
            "scenes": [],
            "components": [card(), chip()]
        }))
        .unwrap();
        let node = NodeId::new("card").unwrap();
        let items = project.instantiate(&node, &rules(json!([{"node": "badge/label", "content": "9"}]))).unwrap();
        assert_eq!(items.len(), 2);
        let error = project.instantiate(&NodeId::new("missing").unwrap(), &[]).unwrap_err();
        assert!(error.message.contains("unknown component"), "{error}");
    }
}
