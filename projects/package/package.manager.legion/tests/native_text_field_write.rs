#![cfg(all(windows, target_arch = "x86_64"))]

use std::{fs, path::Path, process::Command};

use package_manager_legion::product::{BuildOptions, BuildOutcome, build_project};

const TARGET: &str = "x86_64-pc-windows-msvc";

fn package(root: &Path, name: &str, dependency: &str, source: &str) {
    let project = root.join(name);
    fs::create_dir_all(project.join("source")).unwrap();
    fs::write(
        project.join("legion.von"),
        format!(r#"{{ name: "{name}", version: "workspace", artifact: "library", {dependency} build: [{{ target: "{TARGET}" }}] }}"#,),
    )
    .unwrap();
    fs::write(project.join("source/main.v"), source).unwrap();
}

fn build(root: &Path, name: &str) -> BuildOutcome {
    build_project(&BuildOptions { project_dir: root.join(name), target: Some("node".into()), output_dir: Some(root.join("out").join(name)) })
}

#[test]
fn native_text_field_writes_keep_the_imported_carrier_identity() {
    let temp = boost_fs::temp::create_folder().unwrap();
    let root = temp.path();
    fs::write(root.join("legions.von"), r#"{ name: "fixture", version: "1", members: ["std", "reads", "rejected"] }"#).unwrap();
    package(
        root,
        "std",
        "",
        r#"
namespace! std.text;
type utf8 = Utf8Text;
[primitive("std::text::utf8")]
class Utf8Text { _repr: [u8] }
"#,
    );
    fs::write(root.join("std/source/u8.v"), "namespace std.primitive;\n[primitive(\"std::primitive::u8\")] structure u8 {}\n").unwrap();
    let dependency = r#"dependencies: { std: { version: "workspace" } },"#;
    package(
        root,
        "reads",
        dependency,
        r#"
namespace witness;
using std.text;
class Diagnostic { message: utf8 }
class Parser { diagnostic: Diagnostic }
[export]
micro direct() -> utf8 {
    let mut d = Diagnostic { message: "old" }
    d.message = "direct 中文 🌱"
    return d.message
}
[export]
micro nested() -> utf8 {
    let mut p = Parser { diagnostic: Diagnostic { message: "old" } }
    p.diagnostic.message = "nested 中文 🌱"
    return p.diagnostic.message
}
"#,
    );
    let outcome = build(root, "reads");
    assert!(outcome.ok, "{:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|path| Path::new(path).extension().is_some_and(|ext| ext == "node")).unwrap();
    let code = r#"
const a = require(process.argv[1]);
const assert = require('node:assert/strict');
assert.equal(a.direct(), 'direct 中文 🌱');
assert.equal(a.nested(), 'nested 中文 🌱');
"#;
    let run = Command::new("node").args(["-e", code, artifact]).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    for (declaration, value) in [("using std.text;", "true"), ("class Utf8Text {}\ntype utf8 = Utf8Text;", "\"new\"")] {
        let source = format!(
            "namespace witness;\n{declaration}\nclass Diagnostic {{ message: utf8 }}\n\
             [export]\nmicro reject(mut d: Diagnostic) -> unit {{ d.message = {value} }}\n",
        );
        package(root, "rejected", dependency, &source);
        let rejected = build(root, "rejected");
        assert!(!rejected.ok && rejected.artifacts.is_empty(), "{rejected:?}");
        assert!(rejected.error.as_deref().is_some_and(|message| message.contains("SMIR006")), "{rejected:?}");
    }
}

/// SMIR006 夹具形状回归：审计目录 `with-text-alias` 下的 bare-field、split-files、
/// direct、whole、typed-literal、direct-param 六个场景。形参接收者直写与跨文件声明
/// 只要求编译通过（接收者不是 JS 可构造值），其余形状在 node 里做值回读断言。
#[test]
fn native_text_field_write_fixture_shapes_compile() {
    let temp = boost_fs::temp::create_folder().unwrap();
    let root = temp.path();
    fs::write(root.join("legions.von"), r#"{ name: "fixture", version: "1", members: ["std", "shapes", "split"] }"#).unwrap();
    package(
        root,
        "std",
        "",
        r#"
namespace! std.text;
type utf8 = Utf8Text;
[primitive("std::text::utf8")]
class Utf8Text { _repr: [u8] }
"#,
    );
    fs::write(root.join("std/source/u8.v"), "namespace std.primitive;\n[primitive(\"std::primitive::u8\")] structure u8 {}\n").unwrap();
    let dependency = r#"dependencies: { std: { version: "workspace" } },"#;
    package(
        root,
        "shapes",
        dependency,
        r#"
namespace witness;
using std.text;
structure Diagnostic { message: utf8, keep: bool }
class Parser { _diagnostic: Diagnostic }
class Carrier { message: utf8 }
imply Parser {
    micro audit(mut self) -> unit {
        let mut diagnostic: Diagnostic = self._diagnostic
        diagnostic.message = "direct 中文 🌱"
        self._diagnostic = diagnostic
    }
    micro stamp(mut self, value: utf8) -> unit {
        self._diagnostic.message = value
    }
}
micro bare(mut carrier: Carrier) -> utf8 {
    carrier.message = "bare 中文 🌱"
    return carrier.message
}
[export]
micro barefield() -> utf8 {
    let mut c = Carrier { message: "old" }
    return bare(c)
}
[export]
micro direct() -> utf8 {
    let mut parser: Parser = Parser { _diagnostic: Diagnostic { message: "old", keep: true } }
    parser.audit()
    return parser._diagnostic.message
}
[export]
micro whole() -> utf8 {
    let mut parser: Parser = Parser { _diagnostic: Diagnostic { message: "old", keep: true } }
    parser._diagnostic = Diagnostic { message: "whole 中文 🌱", keep: parser._diagnostic.keep }
    return parser._diagnostic.message
}
[export]
micro typed() -> utf8 {
    let mut parser: Parser = Parser { _diagnostic: Diagnostic { message: "old", keep: true } }
    let next: utf8 = "typed 中文 🌱"
    parser._diagnostic.message = next
    return parser._diagnostic.message
}
[export]
micro param() -> utf8 {
    let mut parser: Parser = Parser { _diagnostic: Diagnostic { message: "old", keep: true } }
    parser.stamp("param 中文 🌱")
    return parser._diagnostic.message
}
"#,
    );
    let outcome = build(root, "shapes");
    assert!(outcome.ok, "{:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|path| Path::new(path).extension().is_some_and(|ext| ext == "node")).unwrap();
    let code = r#"
const a = require(process.argv[1]);
const assert = require('node:assert/strict');
assert.equal(a.barefield(), 'bare 中文 🌱');
assert.equal(a.direct(), 'direct 中文 🌱');
assert.equal(a.whole(), 'whole 中文 🌱');
assert.equal(a.typed(), 'typed 中文 🌱');
assert.equal(a.param(), 'param 中文 🌱');
"#;
    let run = Command::new("node").args(["-e", code, artifact]).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    package(
        root,
        "split",
        dependency,
        "namespace witness;\nusing std.text;\nmicro fill(mut parser: Parser) -> utf8 {\n    parser._diagnostic.message = \"split 中文 🌱\"\n    return parser._diagnostic.message\n}\n[export]\nmicro check() -> utf8 {\n    let mut p = Parser { _diagnostic: Diagnostic { message: \"old\" } }\n    return fill(p)\n}\n",
    );
    fs::write(
        root.join("split/source/diagnostic.v"),
        "namespace witness;\nusing std.text;\nstructure Diagnostic { message: utf8 }\nclass Parser { _diagnostic: Diagnostic }\n",
    )
    .unwrap();
    let split = build(root, "split");
    assert!(split.ok, "{:?}", split.error);
    let split_artifact = split.artifacts.iter().find(|path| Path::new(path).extension().is_some_and(|ext| ext == "node")).unwrap();
    let split_run = Command::new("node")
        .args([
            "-e",
            "const assert = require('node:assert/strict');assert.equal(require(process.argv[1]).check(), 'split 中文 🌱');",
            split_artifact,
        ])
        .output()
        .unwrap();
    assert!(split_run.status.success(), "{}", String::from_utf8_lossy(&split_run.stderr));
}
