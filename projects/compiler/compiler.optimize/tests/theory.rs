//! 重写理论数据形状门：理论合并、规则筛选与投影家族命名。

use compiler_optimize::{
    FutamuraProjectionFamily, Identifier, RewritePhase, RewriteRule, RewriteTheory, TheoryBundle,
};

#[test]
fn theory_bundle_merges_shared_and_fragment_rules_once() {
    let rule = RewriteRule {
        name: Identifier::new("fragment.rule"),
        phase: RewritePhase::Saturate,
        required_capabilities: Vec::new(),
        allowed_projection_families: Vec::new(),
    };
    let mut shared = RewriteTheory::default();
    shared.register(rule.clone());
    let mut fragment = RewriteTheory::default();
    fragment.register(rule);
    let merged = TheoryBundle { shared, fragment }.merged();
    assert_eq!(merged.rules.len(), 1);
    assert_eq!(merged.count_in_phase(RewritePhase::Saturate), 1);
}

#[test]
fn projection_family_names_are_stable() {
    assert_eq!(FutamuraProjectionFamily::MachineCode.as_str(), "futa_machine_code");
    assert_eq!(FutamuraProjectionFamily::Ovm.as_str(), "futa_vm");
}
