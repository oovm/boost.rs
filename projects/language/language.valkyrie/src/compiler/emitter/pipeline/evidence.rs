//! Compiler 成功路径的可复现证据（digest / provenance）。

use compiler_types::combined_content_hash;

use crate::compiler::valkyrie_mir::CompiledValkyrieProgram;

use crate::compiler::hir::lowering::{CompilerSourceGroup, GeneratedSourceGroup};
use crate::compiler::semantic::closure::{SemanticClosureError, source_group_closure_for_delivery};

use super::context::{CompilerHostProviderBinding, CompilerNativeGuestBindings};

/// 可序列化的 host provider 绑定明细（写入 compile evidence）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompilerHostProviderBindingEvidence {
    /// 契约声明身份编码。
    pub contract: String,
    /// 提供者声明身份编码。
    pub provider: String,
    /// capability 需求。
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    /// 外部绑定 attribute 原文。
    #[serde(default)]
    pub foreign_bindings: Vec<String>,
}

/// 从源码闭包到 Canonical 表面的稳定编译证据。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompilerCompileEvidence {
    /// Resolver 提交的语义源码闭包摘要。
    pub semantic_closure_hash: String,
    /// 已验证 `CompiledValkyrieProgram` 的导出 / 入口 / 函数表面摘要。
    pub canonical_surface_hash: String,
    /// Resolver 选定的 host provider 绑定摘要。
    pub host_provider_binding_hash: String,
    /// Resolver 选定的 host provider 绑定明细（含 capability / 外部绑定）。
    #[serde(default)]
    pub host_provider_bindings: Vec<CompilerHostProviderBindingEvidence>,
    /// 独立生成源码的 producer / 源码摘要；无生成输入时为空串。
    #[serde(default)]
    pub generated_source_hash: String,
    /// Identity of the in-image GC archive, empty in deliveries without it.
    #[serde(default)]
    pub win64_managed_runtime_sha256: String,
    /// Selected UTF-8 input constructor role, separate from its reachability evidence.
    #[serde(default)]
    pub native_guest_utf8_input_binding: String,
}

impl CompilerCompileEvidence {
    /// 从应用源码组、成功载荷与 host 绑定构造证据（无生成源码）。
    ///
    /// `arch` 必须与本次编译使用的模板展开键一致，否则闭包摘要无法与证据比对。
    pub fn from_success(
        groups: &[CompilerSourceGroup],
        arch: &str,
        program: &CompiledValkyrieProgram,
        host_bindings: &[CompilerHostProviderBinding],
    ) -> Self {
        Self::from_success_with_generated(groups, &[], arch, program, host_bindings)
    }

    /// 从已合成的源码组、独立生成源码、成功载荷与 host 绑定构造证据。
    ///
    /// `groups` 必须是 Compiler 实际编译的合成闭包；生成源码只作为独立 provenance
    /// 进入证据，不会被再次拼接或重解析。
    pub fn from_success_with_generated(
        groups: &[CompilerSourceGroup],
        generated: &[GeneratedSourceGroup],
        arch: &str,
        program: &CompiledValkyrieProgram,
        host_bindings: &[CompilerHostProviderBinding],
    ) -> Self {
        Self::from_compiled_closure(
            semantic_closure_hash_for_bindings(groups, host_bindings, arch), generated, program, host_bindings,
        )
    }

    pub(super) fn from_compiled_closure(
        semantic_closure_hash: String,
        generated: &[GeneratedSourceGroup],
        program: &CompiledValkyrieProgram,
        host_bindings: &[CompilerHostProviderBinding],
    ) -> Self {
        Self {
            semantic_closure_hash,
            canonical_surface_hash: program.surface_digest(),
            host_provider_binding_hash: host_provider_binding_hash(host_bindings),
            host_provider_bindings: host_provider_binding_evidence(host_bindings),
            generated_source_hash: generated_source_hash(generated),
            win64_managed_runtime_sha256: String::new(),
            native_guest_utf8_input_binding: String::new(),
        }
    }
}

/// 从 Resolver 提交的源码组计算语义闭包摘要（供 freshness 比对）；`arch` 与编译上下文一致。
pub fn semantic_closure_hash_for_groups(groups: &[CompilerSourceGroup], arch: &str) -> String {
    semantic_closure_hash_for_bindings(groups, &[], arch)
}

/// 从独立生成源码组计算来源摘要；无生成输入时为空串。
pub fn generated_source_hash(generated: &[GeneratedSourceGroup]) -> String {
    if generated.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    for generated in generated {
        parts.push(format!("producer:{}", generated.producer));
        parts.push(format!("group:{}", generated.group.dependency_key));
        for dependency in &generated.group.direct_dependencies {
            parts.push(format!("dependency:{dependency}"));
        }
        for file in &generated.group.sources {
            parts.push(format!("file:{}", file.path));
            parts.push(format!("content:{}", combined_content_hash(&[file.source.as_str()])));
        }
    }
    let borrowed = parts.iter().map(String::as_str).collect::<Vec<_>>();
    combined_content_hash(&borrowed)
}

/// 从 host provider 绑定计算摘要（供 freshness 比对）。
pub fn host_provider_binding_hash_for_bindings(host_bindings: &[CompilerHostProviderBinding]) -> String {
    host_provider_binding_hash(host_bindings)
}

/// Replan the source closure with the selected providers for artifact freshness.
pub fn semantic_closure_hash_for_bindings(
    groups: &[CompilerSourceGroup], bindings: &[CompilerHostProviderBinding], arch: &str,
) -> String {
    match source_group_closure_for_delivery(groups, bindings, &[], arch, false) {
        Ok(closure) => complete_semantic_closure_hash(groups, closure.digest),
        Err(error) => complete_semantic_closure_hash(groups, format!("closure-plan-error:{error}")),
    }
}

/// Recompute the closure and the separate constructor identity for a
/// checked Win64 Node runtime delivery, using current sources and providers.
pub fn win64_node_source_evidence(
    groups: &[CompilerSourceGroup], bindings: &[CompilerHostProviderBinding], arch: &str,
) -> Result<(String, String), SemanticClosureError> {
    let closure = source_group_closure_for_delivery(groups, bindings, &[], arch, true)?;
    let guest = CompilerNativeGuestBindings { utf8_input_constructor: closure.win64_node_utf8_input, ..Default::default() };
    Ok((complete_semantic_closure_hash(groups, closure.digest), guest.utf8_input_binding_digest()))
}

/// Recompute the compiler's source closure for a delivery with private guest
/// entry points. The requested declaration keys come from the current binding,
/// not the artifact under verification. Missing keys record a failed plan.
#[cfg(test)]
pub(crate) fn semantic_closure_hash_for_delivery(
    groups: &[CompilerSourceGroup], bindings: &[CompilerHostProviderBinding], guest_bindings: &CompilerNativeGuestBindings, arch: &str,
) -> String {
    // 闭包和摘要使用同一 Compiler 生产者，不能信任调用方提交的摘要。
    let digest = match source_group_closure_for_delivery(groups, bindings, &guest_bindings.roots(), arch, false) {
        Ok(closure) => closure.digest,
        // 不可规划的入口不是一次成功闭包：摘要显式记录失败事实，供 freshness 区分。
        Err(error) => format!("closure-plan-error:{error}"),
    };
    complete_semantic_closure_hash(groups, digest)
}

pub(crate) fn complete_semantic_closure_hash(groups: &[CompilerSourceGroup], digest: String) -> String {
    let mut parts = vec![digest];
    for group in groups {
        parts.push(group.dependency_key.clone());
        parts.push(group.name.clone());
        for dependency in &group.direct_dependencies {
            parts.push(dependency.clone());
        }
    }
    let borrowed = parts.iter().map(String::as_str).collect::<Vec<_>>();
    combined_content_hash(&borrowed)
}

fn host_provider_binding_hash(host_bindings: &[CompilerHostProviderBinding]) -> String {
    let mut parts = Vec::new();
    for binding in host_bindings {
        parts.push(binding.contract.encoded());
        parts.push(binding.provider.encoded());
        for capability in &binding.required_capabilities {
            parts.push(format!("capability:{capability}"));
        }
        for foreign in &binding.foreign_bindings {
            parts.push(format!("foreign:{foreign}"));
        }
    }
    let borrowed = parts.iter().map(String::as_str).collect::<Vec<_>>();
    combined_content_hash(&borrowed)
}

fn host_provider_binding_evidence(host_bindings: &[CompilerHostProviderBinding]) -> Vec<CompilerHostProviderBindingEvidence> {
    host_bindings
        .iter()
        .map(|binding| CompilerHostProviderBindingEvidence {
            contract: binding.contract.encoded(),
            provider: binding.provider.encoded(),
            required_capabilities: binding.required_capabilities.clone(),
            foreign_bindings: binding.foreign_bindings.clone(),
        })
        .collect()
}
