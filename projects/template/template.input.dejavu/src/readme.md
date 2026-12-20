# template-input-dejavu

`template.input.dejavu`：Dejavu 模板语言，登记为 `template.input.dejavu`。

- 语法：`.doki` 用 `{% %}` / `{# #}`，`.dejavu` 与其它扩展名用 `<% %>` / `<# #>`；每个
  来源按自身扩展名解析，跨扩展名 include / extends / import 按被引用来源解析。
- 输出：HTML。`DejavuEngine` 实现共享 `TemplateEngine`（`id = "dejavu"`，
  `contract = "dejavu/v0"`，`extensions = ["", ".doki", ".dejavu", ".html"]`）。
- 诊断：引擎专有失败继续发 `dejavu.template.*` 冻结码，不改写成 `template.input.dejavu.*`；
  共享 loader / 预算失败仍走 `template.*`。
- 同时提供 IR 级入口（`parse` / `render_ir` 等），供 AOT codegen 与既有宿主复用。

## 模块

| 模块 | 内容 |
|------|------|
| `language` / `types` / `render` | 语法、IR 与渲染 |
| `codegen` | IR → ESM AOT codegen（`template_input_dejavu::codegen`） |
| `runtime` | AOT / 宿主运行时工具：转义、循环与 `Template` trait |
| `config` | 模板配置加载（feature `config`） |

AOT codegen、配置与运行时工具都属于本 crate，不再拆成并列的 `template.input.dejavu.*` crate。

```rust,ignore
use template::{MapTemplateLoader, RenderOptions, RenderRequest, TemplateRoot};
use template_input_dejavu::DejavuEngine;
use data_model::data_json as json;

let loader = MapTemplateLoader::new().with_root(
    TemplateRoot::new("theme", 0).with_file("page.doki", "{% page.title %}"),
);
let output = DejavuEngine.render(&RenderRequest {
    source: "{% include \"page.doki\" %}",
    entry: None,
    loader: &loader,
    data: &json!({ "page": { "title": "Hello" } }),
    options: &RenderOptions::default(),
})?;
```

数据统一是 `data_model::DataValue`；缺失与 `null` 在取值层面等价，strict 模式下缺失才报错。
