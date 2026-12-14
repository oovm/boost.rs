//! Plotter Scene IR — GoG 绘图管线（`plotter.grammar` 编译产物）的后端无关渲染合同。
//!
//! Arena + 稳定 ID。不含 ggplot 语义，也不含设备 / GPU API。
//!
//! 作用域界定：本合同只覆盖数据绘图场景，由 CPU / GPU / SVG 后端消费。
//! 文档与示意图场景使用 `plotter-scene` 的 `DisplayScene`，两者是并列的
//! 场景模型；序列化层由 `plotter-renderer` 的 `svg` 写出内核统一，
//! 两条路线不再各自拼装 SVG。

#![warn(missing_docs)]

mod arena;
mod camera;
mod node;
mod pick;
mod scene;

pub use arena::SceneArena;
pub use camera::{CameraSpec, Ray, ScreenPoint, project_to_screen, screen_to_ray, try_project_to_screen};
pub use node::{
    AxisNode, Mesh3Node, MeshNode, Point2, Points3Node, PointsNode, PolylineNode, Rect2, SceneNode, SceneNodeKind, TextAnchor, TextNode,
};
pub use pick::pick_at;
pub use plotter_types::plot::NodeId as SceneNodeId;
pub use scene::{Scene, SceneMetadata, Viewport};
