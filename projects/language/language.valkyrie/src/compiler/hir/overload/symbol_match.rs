//! 符号匹配：symbol_matches_unqualified_free_call / candidate_*_matches 等。

use crate::compiler::types::{Identifier, NamePath};

use super::diagnostics::{OverloadCandidate, OverloadDomain};

/// 无限定自由函数调用：按当前模块结构化路径硬匹配完整 identity，禁止末段字符串兜底。
pub fn symbol_matches_unqualified_free_call(symbol: &NamePath, callee_name: &Identifier, enclosing_module: &NamePath) -> bool {
    let mut expected = enclosing_module.parts().to_vec();
    expected.push(callee_name.clone());
    symbol.parts() == expected.as_slice()
}

/// 依赖语义导出中的顶层函数：consumer 内无限定调用按导出名匹配。
pub fn symbol_matches_imported_dependency_export(candidate: &OverloadCandidate, callee_name: &Identifier) -> bool {
    if !candidate.imported_dependency_export {
        return false;
    }
    candidate.symbol.parts().last() == Some(callee_name)
}

/// 自有/静态成员候选：符号为单段成员名，由 `owner` / `trait_owner` 携带归属。
pub fn candidate_owned_method_name(candidate: &OverloadCandidate) -> Option<&Identifier> {
    match candidate.symbol.parts() {
        [name] => Some(name),
        _ => None,
    }
}

pub fn candidate_owned_method_matches(candidate: &OverloadCandidate, method_name: &Identifier) -> bool {
    candidate_owned_method_name(candidate) == Some(method_name)
}

/// 候选是否被调用点选择条件选中：声明侧结构化选择条件优先，缺失时按符号末段普通名匹配。
///
/// 比较只借用声明侧字段，不为每个候选物化并克隆选择条件。
fn candidate_selected_by(candidate: &OverloadCandidate, request: &crate::compiler::semantic::operator_members::MemberSelector) -> bool {
    match &candidate.member_selector {
        Some(declared) => request.selects(declared),
        None => request.selects_fallback_name(candidate.symbol.parts().last().map(|name| name.as_str()).unwrap_or("")),
    }
}

/// 结构化成员选择条件匹配（自有/静态成员）。
pub fn candidate_owned_method_matches_selector(
    candidate: &OverloadCandidate,
    request: &crate::compiler::semantic::operator_members::MemberSelector,
) -> bool {
    candidate_owned_method_name(candidate).is_some() && candidate_selected_by(candidate, request)
}

/// 结构化成员选择条件匹配（trait 方法槽）。
pub fn candidate_trait_method_matches_selector(
    candidate: &OverloadCandidate,
    request: &crate::compiler::semantic::operator_members::MemberSelector,
) -> bool {
    match candidate.symbol.parts() {
        [_] => candidate_selected_by(candidate, request),
        [_, _] if candidate.trait_owner.is_some() => candidate_selected_by(candidate, request),
        _ => false,
    }
}

/// trait 默认/声明方法：符号为 `[Trait, method]` 或单段 `method`（`trait_owner` 已冻结）。
pub fn candidate_trait_method_matches(candidate: &OverloadCandidate, method_name: &Identifier) -> bool {
    match candidate.symbol.parts() {
        [name] => name == method_name,
        [_, name] if candidate.trait_owner.is_some() => name == method_name,
        _ => false,
    }
}

pub fn candidate_instance_method_matches(candidate: &OverloadCandidate, method_name: &Identifier) -> bool {
    if candidate.trait_owner.is_some() {
        candidate_trait_method_matches(candidate, method_name)
    }
    else {
        candidate_owned_method_matches(candidate, method_name)
    }
}

/// 变体构造候选：`owner` 为枚举短名，符号为单段变体名。
pub fn candidate_variant_constructor_matches(candidate: &OverloadCandidate, variant_name: &Identifier) -> bool {
    candidate.domain == OverloadDomain::Constructor
        && candidate.owner.is_some()
        && matches!(candidate.symbol.parts(), [name] if name == variant_name)
}

/// 聚合构造候选：限定路径按完整 identity 对齐，未限定短名按已冻结的声明归属对齐。
pub fn aggregate_constructor_matches_name(candidate: &OverloadCandidate, path: &NamePath) -> bool {
    if candidate.domain != OverloadDomain::Constructor {
        return false;
    }
    let path_parts = path.parts();
    if let Some(expected_owner) = candidate.owner.as_ref() {
        let Some(variant_name) = candidate.symbol.parts().first()
        else {
            return false;
        };
        match path_parts {
            [owner, variant] => owner == expected_owner && variant == variant_name,
            [variant] => variant == variant_name,
            _ => false,
        }
    }
    else {
        candidate.symbol.parts() == path_parts || (path_parts.len() == 1 && candidate.symbol.parts().last() == path_parts.last())
    }
}

/// 模式 extractors：`Owner.member` 与候选 `owner` + 单段符号精确对齐。
pub fn candidate_owned_member_path_matches(candidate: &OverloadCandidate, owner: &Identifier, member: &Identifier) -> bool {
    candidate.owner.as_ref() == Some(owner) && matches!(candidate.symbol.parts(), [name] if name == member)
}

pub fn candidate_extractor_path_matches(canonical_callee: &NamePath, candidate: &OverloadCandidate) -> bool {
    match canonical_callee.parts() {
        [owner, member] => candidate_owned_member_path_matches(candidate, owner, member),
        _ => false,
    }
}
