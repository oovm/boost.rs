//! 声明式控件构建。

mod list;
mod tabs;

pub use list::{content_height, sync_visible_rows, visible_row_range};
pub use tabs::{handle_tab_click, sync_tabs, tab_view};

use spark_types::Color;

use crate::{
    id::WidgetId,
    layout::{FlexDirection, LayoutSpec, Size},
    node::{WidgetContent, WidgetKind},
    style::Style,
    tree::WidgetTree,
};

/// 轻量 builder：往树里挂节点。
#[derive(Debug, Clone)]
pub struct WidgetBuilder {
    kind: WidgetKind,
    key: Option<String>,
    style: Style,
    layout: LayoutSpec,
    content: WidgetContent,
    focusable: Option<bool>,
    tab_index: Option<i32>,
    neighbors: Option<crate::focus::Neighbors>,
    layer: Option<crate::runtime::UiLayer>,
    /// 若设则写入 `state.disabled`（未设则 reconcile 时保留原值）。
    disabled: Option<bool>,
    /// 若设则写入 `state.visible`（未设则 reconcile 时保留原值）。
    visible: Option<bool>,
    children: Vec<WidgetBuilder>,
}

impl WidgetBuilder {
    /// 按控件种类构造；其余字段取默认（可链式覆盖）。
    pub fn new(kind: WidgetKind) -> Self {
        Self {
            kind,
            key: None,
            style: Style::default(),
            layout: LayoutSpec::default(),
            content: WidgetContent::default(),
            focusable: None,
            tab_index: None,
            neighbors: None,
            layer: None,
            disabled: None,
            visible: None,
            children: Vec::new(),
        }
    }

    /// 设置稳定键（供 reconcile / 焦点恢复）。
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// 覆盖样式（背景、字色等；未设字段走主题默认）。
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// 覆盖布局规格（方向、尺寸、间距）。
    pub fn layout(mut self, layout: LayoutSpec) -> Self {
        self.layout = layout;
        self
    }

    /// 设置显示文案（Label / Button / 勾选旁文字等）。
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.content.text = Some(text.into());
        self
    }

    /// 点击时入队的 [`UiCommand`]（由 runtime / ViewModel 消费）。
    pub fn on_click(mut self, command: crate::command::UiCommand) -> Self {
        self.content.click_command = Some(command);
        self
    }

    /// 点击派发无载荷的 [`UiCommand::Action`]。
    pub fn on_action(self, name: impl Into<String>) -> Self {
        self.on_click(crate::command::UiCommand::action(name))
    }

    /// 点击派发带数值载荷的 [`UiCommand::Action`]。
    pub fn on_action_with(self, name: impl Into<String>, payload: u64) -> Self {
        self.on_click(crate::command::UiCommand::action_with(name, payload))
    }

    /// 勾选态（Checkbox / Toggle / Radio）。
    pub fn checked(mut self, checked: bool) -> Self {
        self.content.checked = checked;
        self
    }

    /// 标量值（Slider / Progress 当前值）。
    pub fn value(mut self, value: f32) -> Self {
        self.content.value = value;
        self
    }

    /// 标量取值范围（Slider / Progress）。
    pub fn value_range(mut self, min: f32, max: f32) -> Self {
        self.content.value_min = min;
        self.content.value_max = max;
        self
    }

    /// 是否可聚焦；`None` 时按控件种类默认。
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = Some(focusable);
        self
    }

    /// Tab 序；同组内按数值排序。
    pub fn tab_index(mut self, tab_index: i32) -> Self {
        self.tab_index = Some(tab_index);
        self
    }

    /// 方向键邻居（手柄 / 电视焦点）。
    pub fn neighbors(mut self, neighbors: crate::focus::Neighbors) -> Self {
        self.neighbors = Some(neighbors);
        self
    }

    /// 一次设置 `focusable` / `tab_index` / `neighbors`。
    pub fn focus_policy(mut self, policy: crate::focus::FocusPolicy) -> Self {
        self.focusable = Some(policy.focusable);
        self.tab_index = Some(policy.tab_index);
        self.neighbors = Some(policy.neighbors);
        self
    }

    /// 是否可作为拖放源。
    pub fn drag_source(mut self, enabled: bool) -> Self {
        self.content.drag_source = enabled;
        self
    }

    /// 是否可作为拖放目标。
    pub fn drop_target(mut self, enabled: bool) -> Self {
        self.content.drop_target = enabled;
        self
    }

    /// 绑定图片源（`AssetId` + UV / tint）。
    pub fn image(mut self, image: crate::asset::UiImage) -> Self {
        self.content.image = Some(image);
        self
    }

    /// 点击后是否停止向祖先冒泡。
    pub fn stop_click_propagation(mut self, stop: bool) -> Self {
        self.content.stop_click_propagation = stop;
        self
    }

    /// 点击后是否抑制控件内置默认行为（如 Toggle 翻转）。
    pub fn prevent_click_default(mut self, prevent: bool) -> Self {
        self.content.prevent_click_default = prevent;
        self
    }

    /// 指定所属 [`UiLayer`]（挂载时写入节点）。
    pub fn layer(mut self, layer: crate::runtime::UiLayer) -> Self {
        self.layer = Some(layer);
        self
    }

    /// 禁用交互（不接收命中 / 焦点）。
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = Some(disabled);
        self
    }

    /// 可见性（隐藏则跳过布局命中与绘制）。
    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = Some(visible);
        self
    }

    /// 控件种类。
    pub fn kind(&self) -> WidgetKind {
        self.kind
    }

    /// 稳定键（若有）。
    pub fn key_str(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// 追加一个子 builder。
    pub fn child(mut self, child: WidgetBuilder) -> Self {
        self.children.push(child);
        self
    }

    /// 追加多个子 builder。
    pub fn children(mut self, children: impl IntoIterator<Item = WidgetBuilder>) -> Self {
        self.children.extend(children);
        self
    }

    /// 挂到 parent 下，返回本节点 ID。
    pub fn mount(self, tree: &mut WidgetTree, parent: WidgetId) -> Option<WidgetId> {
        let inherited = tree.node(parent).map(|n| n.layer);
        let id = tree.mount(parent, self.kind)?;
        self.apply_to(tree, id, inherited);
        for child in self.children {
            child.mount(tree, id);
        }
        Some(id)
    }

    /// 按 `key` + `kind` 复用 parent 下已有子节点；无匹配则 `mount`。
    ///
    /// 复用时保留 `WidgetId`、滚动偏移与文本光标（文案未变时），并递归 reconcile 子树。
    /// 无 key 的节点按「同 kind 且尚未占用」的文档序匹配。
    pub fn reconcile(self, tree: &mut WidgetTree, parent: WidgetId) -> Option<WidgetId> {
        self.reconcile_excluding(tree, parent, &std::collections::HashSet::new())
    }

    fn reconcile_excluding(
        self,
        tree: &mut WidgetTree,
        parent: WidgetId,
        parent_claimed: &std::collections::HashSet<WidgetId>,
    ) -> Option<WidgetId> {
        if tree.node(parent).is_none() {
            return None;
        }
        let inherited = tree.node(parent).map(|n| n.layer);
        let existing = find_reconcile_match(tree, parent, self.kind, self.key.as_deref(), parent_claimed);
        let id = if let Some(id) = existing {
            self.apply_to(tree, id, inherited);
            id
        }
        else {
            let id = tree.mount(parent, self.kind)?;
            self.apply_to(tree, id, inherited);
            id
        };

        let old_children = tree.node(id).map(|n| n.children.clone()).unwrap_or_default();
        let mut used = std::collections::HashSet::new();
        let mut order = Vec::with_capacity(self.children.len());
        for child in self.children {
            if let Some(cid) = child.reconcile_excluding(tree, id, &used) {
                used.insert(cid);
                order.push(cid);
            }
        }
        for old in old_children {
            if !used.contains(&old) {
                tree.unmount(old);
            }
        }
        tree.set_child_order(id, &order);
        Some(id)
    }

    fn apply_to(&self, tree: &mut WidgetTree, id: WidgetId, inherited: Option<crate::runtime::UiLayer>) {
        let Some(node) = tree.node_mut(id)
        else {
            return;
        };
        let prev_text = node.content.text.clone();
        let prev_cursor = node.content.cursor;
        let prev_sel = node.content.sel_anchor;
        let prev_composition = node.content.composition.clone();
        let prev_scroll = node.scroll.clone();

        node.key = self.key.clone();
        node.style = self.style.clone();
        node.layout = self.layout.clone();
        node.content = self.content.clone();
        // 文案未变时保留编辑态，避免 reconcile 打断输入。
        if node.content.text == prev_text {
            node.content.cursor = prev_cursor;
            node.content.sel_anchor = prev_sel;
            node.content.composition = prev_composition;
        }
        node.state.checked = node.content.checked;
        if let Some(focusable) = self.focusable {
            node.focusable = focusable;
        }
        if let Some(tab_index) = self.tab_index {
            node.tab_index = tab_index;
        }
        if let Some(neighbors) = self.neighbors.clone() {
            node.neighbors = neighbors;
        }
        if let Some(disabled) = self.disabled {
            node.state.disabled = disabled;
        }
        if let Some(visible) = self.visible {
            node.state.visible = visible;
        }
        node.layer = self.layer.or(inherited).unwrap_or(crate::runtime::UiLayer::Gui);
        // ScrollView 等：保留运行时滚动，不被声明式默认冲掉。
        node.scroll = prev_scroll;
    }
}

fn find_reconcile_match(
    tree: &WidgetTree,
    parent: WidgetId,
    kind: WidgetKind,
    key: Option<&str>,
    claimed: &std::collections::HashSet<WidgetId>,
) -> Option<WidgetId> {
    let children = tree.node(parent)?.children.clone();
    if let Some(key) = key {
        return children
            .into_iter()
            .find(|&id| !claimed.contains(&id) && tree.node(id).is_some_and(|n| n.kind == kind && n.key.as_deref() == Some(key)));
    }
    // 无 key：取第一个同 kind、也无 key、且尚未占用的子节点。
    children.into_iter().find(|&id| !claimed.contains(&id) && tree.node(id).is_some_and(|n| n.kind == kind && n.key.is_none()))
}

/// 纵向弹性容器（Column）。
pub fn column() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Container).layout(LayoutSpec::vertical())
}

/// 横向弹性容器（Row）。
pub fn row() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Container).layout(LayoutSpec { direction: FlexDirection::Row, ..LayoutSpec::horizontal() })
}

/// 面板容器：纵向布局，默认带面板语义（主题可画底）。
pub fn panel() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Panel).layout(LayoutSpec::vertical())
}

/// 纯文本标签。
pub fn label_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Label)
}

/// 图片控件；默认固有尺寸 32×32 逻辑像素。
pub fn image_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Image).layout(LayoutSpec { width: Size::Px(32.0), height: Size::Px(32.0), ..LayoutSpec::default() })
}

/// 按钮。
pub fn button_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Button)
}

/// 透明底菜单文字按钮：idle 用声明字色，hover / focus / pressed 走 [`crate::Theme::menu_item`]。
///
/// `font_size` 与 `foreground` 由调用方传入；宽默认 320，高为 `font_size + 14`。
pub fn menu_button(label: impl Into<String>, font_size: f32, foreground: Color) -> WidgetBuilder {
    button_widget()
        .text(label)
        .style(Style {
            background: Some(Color::rgba(0.0, 0.0, 0.0, 0.0)),
            foreground: Some(foreground),
            font_size: Some(font_size),
            corner_radius: Some(0.0),
            ..Style::default()
        })
        .layout(LayoutSpec { width: Size::Px(320.0), height: Size::Px(font_size + 14.0), ..LayoutSpec::default() })
}

/// 复选框；默认行高 24。
pub fn checkbox_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Checkbox).layout(LayoutSpec { height: Size::Px(24.0), ..LayoutSpec::horizontal() })
}

/// 开关；默认行高 24。
pub fn toggle_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Toggle).layout(LayoutSpec { height: Size::Px(24.0), ..LayoutSpec::horizontal() })
}

/// 单选项；默认行高 24。
pub fn radio_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Radio).layout(LayoutSpec { height: Size::Px(24.0), ..LayoutSpec::horizontal() })
}

/// 滑条；默认宽填满、高 24。
pub fn slider_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Slider).layout(LayoutSpec { width: Size::Fill, height: Size::Px(24.0), ..LayoutSpec::horizontal() })
}

/// 进度条；默认宽填满、高 12。
pub fn progress_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::ProgressBar).layout(LayoutSpec { width: Size::Fill, height: Size::Px(12.0), ..LayoutSpec::horizontal() })
}

/// 单行文本输入；默认宽填满、高 32。
pub fn text_field_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::TextField).layout(LayoutSpec { width: Size::Fill, height: Size::Px(32.0), ..LayoutSpec::horizontal() })
}

/// 分隔线；默认宽填满、高 1。
pub fn separator_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Separator).layout(LayoutSpec { width: Size::Fill, height: Size::Px(1.0), ..LayoutSpec::default() })
}

/// 弹性空白（`flex_grow = 1`），用于推开兄弟节点。
pub fn spacer_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Spacer).layout(LayoutSpec { flex_grow: 1.0, ..LayoutSpec::default() })
}

/// 网格容器；`columns` 列，默认间距 8。
pub fn grid(columns: u32) -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Container).layout(LayoutSpec::grid(columns).with_gap(8.0))
}

/// 可滚动视口；默认宽高填满、纵向排布子项。
pub fn scroll_view() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::ScrollView).layout(LayoutSpec { width: Size::Fill, height: Size::Fill, ..LayoutSpec::vertical() })
}

/// 虚拟列表容器：底层是 `ScrollView`，行实例化由调用方按 [`visible_row_range`] 同步。
pub fn list_view() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::ListView).layout(LayoutSpec { width: Size::Fill, height: Size::Fill, ..LayoutSpec::vertical() })
}

/// 居中全屏模态容器（overlay 布局）。
pub fn modal_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Modal).layout(LayoutSpec {
        width: Size::Fill,
        height: Size::Fill,
        kind: crate::layout::Layout::Overlay,
        align: crate::layout::Align::Center,
        ..LayoutSpec::default()
    })
}

/// Tooltip 内容壳；默认内边距 8。
pub fn tooltip_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Tooltip).layout(LayoutSpec {
        width: Size::Auto,
        height: Size::Auto,
        padding: crate::layout::Insets::all(8.0),
        ..LayoutSpec::vertical()
    })
}

/// Popup 内容壳；默认内边距 8。
pub fn popup_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Popup).layout(LayoutSpec {
        width: Size::Auto,
        height: Size::Auto,
        padding: crate::layout::Insets::all(8.0),
        ..LayoutSpec::vertical()
    })
}

/// Toast 内容壳；默认水平 16 / 竖直 10 内边距。
pub fn toast_widget() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Toast).layout(LayoutSpec {
        width: Size::Auto,
        height: Size::Auto,
        padding: crate::layout::Insets::symmetric(16.0, 10.0),
        ..LayoutSpec::vertical()
    })
}

/// Overlay 层根容器（`Layout::Overlay`）。
pub fn overlay_root() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Container).layout(LayoutSpec::overlay())
}

/// HUD 场景根：默认 `UiLayer::Hud`，全屏 overlay 布局。
pub fn hud_root() -> WidgetBuilder {
    WidgetBuilder::new(WidgetKind::Container).layer(crate::runtime::UiLayer::Hud).layout(LayoutSpec {
        width: Size::Fill,
        height: Size::Fill,
        kind: crate::layout::Layout::Overlay,
        ..LayoutSpec::default()
    })
}
