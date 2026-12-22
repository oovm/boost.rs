//! 需求闭包对匿名内联形式的引用收集（语义闭包完整性正例）。
//!
//! 依赖裁剪按 `demanded` 身份集合保留声明；一个声明只有当消费方沿需求闭包引用到它时
//! 才进入物化。若匿名 `micro` 的参数/返回类型没有被收集进所属声明的闭包，被依赖组里
//! 这些类型就会在裁剪时被丢弃，消费方降低该声明时即报「未知类型」。本夹具用纯自定义
//! 结构（不依赖 primitive）隔离出这条传递链，作为闭包收集的正例对照
//! （合同 §十：负例失败不足以证明约束生效）。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

/// 依赖组 `lib` 声明 `Leaf` 与 `make`，入口组 `app` 只调用 `make`；`Leaf` 必须随 `make`
/// 的需求闭包一起存活，否则裁剪后 `make` 降低失败。
fn compile_with_dependency(producer: &str) -> Result<(), String> {
    let lib_group = CompilerSourceGroup::from_source_files(
        "lib",
        "lib",
        vec![CompilerSourceFile { path: "lib.v".into(), source: producer.into() }],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile {
            path: "app.v".into(),
            source: "namespace app;\nusing lib.{make};\n\n[export(name: \"run\")]\nmicro run() { make() }\n".into(),
        }],
        vec!["lib".into()],
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[lib_group, app_group]).map(|_| ()).map_err(|error| error.to_string())
}

/// 匿名 `micro` 的参数与返回类型：`Leaf` 只出现在 `micro(w: Leaf) -> Leaf { w }` 的标注上。
/// 修复前 `Micro` 分支只收 body，`Leaf` 不进闭包会在裁剪时被丢弃，`make` 降低报未知类型。
#[test]
fn anonymous_micro_signature_types_survive_pruning() {
    let producer = "namespace lib;\n\nstructure Leaf { }\n\n[export(name: \"make\")]\nmicro make() { let f = micro(w: Leaf) -> Leaf { return w } }\n";
    let result = compile_with_dependency(producer);
    assert!(result.is_ok(), "匿名 micro 签名类型 Leaf 必须随 make 闭包存活: {:?}", result.err());
}
