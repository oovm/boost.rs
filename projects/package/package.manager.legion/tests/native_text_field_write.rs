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
