//! 编译后的声明式 Widget 模板。

use crate::{
    binding::{UiViewModel, set_checked_by_key, set_disabled_by_key, set_text_by_key, set_value_by_key, set_visible_by_key},
    id::WidgetId,
    tree::WidgetTree,
    widgets::WidgetBuilder,
};

/// Widget 模板绑定目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetBindingKind {
    /// 文本内容。
    Text,
    /// 可见性。
    Visible,
    /// 禁用态。
    Disabled,
    /// 勾选态。
    Checked,
    /// 数值内容。
    Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextBinding {
    key: String,
    path: String,
    kind: WidgetBindingKind,
}

/// `.widget` 编译产物的运行时载体。
#[derive(Debug, Clone)]
pub struct WidgetTemplate {
    name: String,
    root: WidgetBuilder,
    bindings: Vec<TextBinding>,
}

impl WidgetTemplate {
    /// 使用模板名和根 Builder 构造模板。
    pub fn new(name: impl Into<String>, root: WidgetBuilder) -> Self {
        Self { name: name.into(), root, bindings: Vec::new() }
    }

    /// 使用文本绑定构造模板。
    pub fn with_bindings(name: impl Into<String>, root: WidgetBuilder, bindings: Vec<(String, String, WidgetBindingKind)>) -> Self {
        Self { name: name.into(), root, bindings: bindings.into_iter().map(|(key, path, kind)| TextBinding { key, path, kind }).collect() }
    }

    /// 模板声明名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 只读访问模板根 Builder。
    pub fn root(&self) -> &WidgetBuilder {
        &self.root
    }

    /// 将模板首次挂载到 WidgetTree。
    pub fn mount(&self, tree: &mut WidgetTree, parent: WidgetId) -> Option<WidgetId> {
        self.root.clone().mount(tree, parent)
    }

    /// 将模板按稳定 key 重协商到已有父节点。
    pub fn reconcile(&self, tree: &mut WidgetTree, parent: WidgetId) -> Option<WidgetId> {
        self.root.clone().reconcile(tree, parent)
    }

    /// 将 ViewModel 文本绑定同步到已挂载的模板根，并返回更新数量。
    pub fn sync_bindings(&self, tree: &mut WidgetTree, root: WidgetId, view_model: &dyn UiViewModel) -> usize {
        let mut updated = 0;
        for binding in &self.bindings {
            let changed = match binding.kind {
                WidgetBindingKind::Text => {
                    view_model.read_text(&binding.path).is_some_and(|value| set_text_by_key(tree, root, &binding.key, value))
                }
                WidgetBindingKind::Visible => {
                    view_model.read_bool(&binding.path).is_some_and(|value| set_visible_by_key(tree, root, &binding.key, value))
                }
                WidgetBindingKind::Disabled => {
                    view_model.read_bool(&binding.path).is_some_and(|value| set_disabled_by_key(tree, root, &binding.key, value))
                }
                WidgetBindingKind::Checked => {
                    view_model.read_bool(&binding.path).is_some_and(|value| set_checked_by_key(tree, root, &binding.key, value))
                }
                WidgetBindingKind::Value => {
                    view_model.read_number(&binding.path).is_some_and(|value| set_value_by_key(tree, root, &binding.key, value))
                }
            };
            if changed {
                updated += 1;
            }
        }
        updated
    }
}
