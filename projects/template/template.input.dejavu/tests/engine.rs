//! `template.input.dejavu` 合同用例：两个 profile、include 解析、依赖记录与 strict 码。

use data_model::DataValue;
use template::{MapTemplateLoader, RenderOptions, RenderRequest, TemplateEngine, TemplateError, TemplateId, TemplateRoot};
use template_input_dejavu::DejavuEngine;

fn loader() -> MapTemplateLoader {
    MapTemplateLoader::new().with_root(
        TemplateRoot::new("theme", 0)
            .with_file("page.doki", "{% if page.title %}<h1>{% page.title %}</h1>{% end if %}")
            .with_file("legacy.dejavu", "Hello, <% name %>!")
            .with_file("wrap.doki", "<main>{% include \"frag.doki\" %}</main>")
            .with_file("frag.doki", "<p>{% page.title %}</p>"),
    )
}

fn data(source: &str) -> DataValue {
    data_text_json::data::parse_data(source).expect("valid test data")
}

fn render(entry: Option<&TemplateId>, source: &str, data: &DataValue, strict: bool) -> Result<String, TemplateError> {
    let loader = loader();
    DejavuEngine
        .render(&RenderRequest {
            source,
            entry,
            loader: &loader,
            data,
            options: &RenderOptions { strict_undefined: strict, ..RenderOptions::default() },
        })
        .map(|output| output.text)
}

#[test]
fn doki_profile_renders_statements_with_curly_delimiters() {
    let entry = TemplateId::new("theme", "page.doki");
    let text = render(Some(&entry), "{% if page.title %}<h1>{% page.title %}</h1>{% end if %}", &data(r#"{"page":{"title":"Hello"}}"#), false)
        .expect("render");
    assert_eq!(text, "<h1>Hello</h1>");
}

#[test]
fn dejavu_profile_renders_with_angle_delimiters() {
    let entry = TemplateId::new("theme", "legacy.dejavu");
    let text = render(Some(&entry), "Hello, <% name %>!", &data(r#"{"name":"Ada"}"#), false).expect("render");
    assert_eq!(text, "Hello, Ada!");
}

#[test]
fn includes_resolve_through_the_shared_loader() {
    let payload = data(r#"{"page":{"title":"Hi"}}"#);
    let output = DejavuEngine
        .render(&RenderRequest {
            source: "<main><% include \"frag.doki\" %></main>",
            entry: None,
            loader: &loader(),
            data: &payload,
            options: &RenderOptions::default(),
        })
        .expect("render");
    assert_eq!(output.text, "<main><p>Hi</p></main>");
    assert_eq!(output.dependencies, vec![TemplateId::new("theme", "frag.doki")]);
}

#[test]
fn strict_undefined_keeps_the_frozen_dejavu_code() {
    let entry = TemplateId::new("theme", "page.doki");
    let error = render(Some(&entry), "{% page.title %}", &data(r#"{"page":{}}"#), true).expect_err("strict should fail");
    assert_eq!(error.code(), "dejavu.template.undefined-member");
}

#[test]
fn capability_declares_the_input_namespace() {
    let capability = DejavuEngine.capability();
    assert_eq!(capability.id, "dejavu");
    assert_eq!(capability.contract, "dejavu/v0");
    assert_eq!(capability.extensions, &["", ".doki", ".dejavu", ".html"]);
}

#[test]
fn slug_filter_folds_marks_from_the_whole_mark_class() {
    // `U+064B` 与 `U+0483` 不在旧手写 combining 区间内：旧实现把它们当普通非 ASCII 字符压成 `-`，
    // 改用完整 Mark 类后应当直接丢弃，不产生分隔符。
    let entry = TemplateId::new("theme", "page.doki");
    let payload = data("{\"title\":\"a\u{064B}b\u{0483}c\"}");
    let text = render(Some(&entry), "{% title |> slug %}", &payload, false).expect("render");
    assert_eq!(text, "abc");
}

#[test]
fn slug_filter_still_folds_decomposed_accented_latin() {
    let entry = TemplateId::new("theme", "page.doki");
    let payload = data("{\"title\":\"Café Ⅻ 東京\"}");
    let text = render(Some(&entry), "{% title |> slug %}", &payload, false).expect("render");
    assert_eq!(text, "cafe-xii");
}
