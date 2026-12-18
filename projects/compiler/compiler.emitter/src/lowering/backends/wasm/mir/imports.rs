//! Host import collection / validation / index-building for Node + WASI.
//!
//! 源程序导入、物理签名与调用索引只从目标私有导入事实结算。

use std::collections::{BTreeMap, BTreeSet};

use crate::emitter_backend_wasi::WasiPreview;

use super::super::sections::wasm_function_type;
use super::*;

/// Wasm 宿主导入的模块/字段对。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WasmHostImportTarget<'a> {
    pub module: &'a str,
    pub field: &'a str,
}

/// WASI 宿主导入的模块/函数对。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WasiHostImportTarget<'a> {
    pub module: &'a str,
    pub function: &'a str,
}

/// `[wasm("module", "field")]` 声明的 wasm 宿主导入。
pub(crate) fn wasm_host_import_target(link: &WasmImportLinkFact) -> Option<WasmHostImportTarget<'_>> {
    if !link.matches_boundary("host") || !link.matches_platform_tag("wasm") {
        return None;
    }

    match link.locator_segments() {
        [module, field, ..] => Some(WasmHostImportTarget { module, field }),
        _ => None,
    }
}

/// `[js_builtin("wx.request")]` → browser/node wasm `env` 导入字段。
///
/// WasmJsGlue 轨在 MIR 阶段仍通过 wasm `call` 命中宿主导入；`.mjs` 启动壳按字段名提供实现。
pub(crate) fn js_glue_host_import_target(link: &WasmImportLinkFact) -> Option<WasmHostImportTarget<'_>> {
    if !link.matches_boundary("host") {
        return None;
    }
    if !link.matches_platform_tag("js_builtin") {
        return None;
    }

    match link.locator_segments() {
        [field] => Some(WasmHostImportTarget { module: "env", field }),
        [module, field, ..] => Some(WasmHostImportTarget { module, field }),
        _ => None,
    }
}

pub(crate) fn wasm_or_js_glue_host_import_target(link: &WasmImportLinkFact) -> Option<WasmHostImportTarget<'_>> {
    wasm_host_import_target(link).or_else(|| js_glue_host_import_target(link))
}

/// 源码 `[wasm_operator("i32.add")]` 声明的 wasm 目标 operator 助记符。
///
/// 只接受 platform tag `wasm-operator` 且 locator 恰好一段；其余形态返回 `None`，
/// 由调用方按「缺少可编码目标绑定」结构化失败。
pub(crate) fn wasm_operator_target(link: &WasmImportLinkFact) -> Option<&str> {
    if !link.matches_boundary("host") || !link.matches_platform_tag("wasm-operator") {
        return None;
    }

    match link.locator_segments() {
        [mnemonic] => Some(mnemonic.as_str()),
        _ => None,
    }
}

/// WASI 宿主合同只由显式 `wasi` 平台标签绑定：不凭 locator 的 `wasi:` 前缀
/// 猜测，否则 JS 目标里恰好叫 `wasi:*` 的模块会被误当成 WASI 宿主导入。
pub(crate) fn wasi_host_import_target(link: &WasmImportLinkFact) -> Option<WasiHostImportTarget<'_>> {
    if !link.matches_boundary("host") || !link.matches_platform_tag("wasi") {
        return None;
    }

    match link.locator_segments() {
        [module, function] => Some(WasiHostImportTarget { module, function }),
        _ => None,
    }
}

/// 候选唯一性裁决（wasm 私有版；错误文案与共享 `select_unique_target` 逐字一致）。
///
/// 同一 import 里若有多条候选同时被同一个裁决函数命中，声明本身有歧义：
/// 必须结构化失败，禁止按声明顺序 first-wins。
fn select_unique_target<'a, T>(
    links: &'a [WasmImportLinkFact],
    target: impl Fn(&'a WasmImportLinkFact) -> Option<T>,
) -> crate::Result<Option<(&'a WasmImportLinkFact, T)>> {
    let matched = links.iter().filter_map(|link| target(link).map(|value| (link, value))).collect::<Vec<_>>();
    if matched.len() <= 1 {
        return Ok(matched.into_iter().next());
    }
    let candidates = matched
        .iter()
        .map(|(link, _)| {
            let tag = link.platform_tag.as_ref().map(|tag| tag.as_str()).unwrap_or("<none>");
            format!("tag=`{tag}` locator=[{}]", link.locator_segments().join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!(
        "外部导入目标绑定歧义：{} 条候选同时命中同一 target 裁决，必须唯一（{candidates}）",
        matched.len()
    ))
}

type HostImportKey = (String, String);

/// The module import section and call instructions consume the same resolved binding.
/// Imports added by the host protocol itself do not own source callable identities.
pub(super) struct DeclaredHostImports {
    pub signatures: BTreeMap<HostImportKey, Vec<u8>>,
    callees: BTreeMap<WasmCallableKey, HostImportKey>,
}

impl DeclaredHostImports {
    pub fn resolve(
        input: &WasmModuleInput,
        wasi_preview: Option<WasiPreview>,
        js_glue_utf8_as_anyref: bool,
    ) -> crate::Result<Self> {
        let mut plan = Self { signatures: BTreeMap::new(), callees: BTreeMap::new() };
        for (callee, import) in &input.imports {
            let Some((link, target)) = select_unique_target(&import.links, |link| {
                if wasi_preview.is_some() {
                    wasi_host_import_target(link)
                        .map(|wasi| WasmHostImportTarget { module: wasi.module, field: wasi.function })
                        .or_else(|| wasm_host_import_target(link))
                }
                else {
                    wasm_or_js_glue_host_import_target(link)
                }
            })?
            else {
                continue;
            };
            let (key, signature) = if let Some(preview) = wasi_preview.filter(|_| link.matches_platform_tag("wasi")) {
                let (module, field) = crate::emitter_backend_wasi::wasi_adapt_import_for_preview(target.module, target.field, preview)
                    .ok_or_else(|| format!("WASI import `{}::{}` has no binding for {preview:?}", target.module, target.field))?;
                let module = crate::emitter_backend_wasi::wasi_versioned_import_module_for(&module, preview);
                let signature = wasi_import_type_for_field(&module, &field)
                    .ok_or_else(|| format!("WASI import `{module}::{field}` has no frozen ABI signature"))?;
                ((module, field), signature)
            }
            else {
                let signature = wasm_import_type_from_backend_import(input, import, wasi_preview.is_some(), js_glue_utf8_as_anyref)?;
                ((target.module.to_string(), target.field.to_string()), signature)
            };
            if let Some(previous) = plan.signatures.get(&key) {
                if previous != &signature {
                    return Err(format!("host import `{}::{}` has conflicting physical ABI signatures", key.0, key.1));
                }
            }
            else {
                plan.signatures.insert(key.clone(), signature);
            }
            plan.callees.insert(*callee, key);
        }
        Ok(plan)
    }

    pub fn module_imports(&self, wasi_mode: bool, synthesize_const_utf8: bool, input: &WasmModuleInput) -> Vec<HostImportKey> {
        let mut keys = self.signatures.keys().cloned().collect::<BTreeSet<_>>();
        if !wasi_mode {
            if synthesize_const_utf8 {
                keys.insert(("env".into(), "const_utf8".into()));
            }
            for field in crate::emitter_backend_wasm_js_glue::SYNTHETIC_NODE_IMPORT_FIELDS {
                keys.insert(("env".into(), (*field).into()));
            }
            for provider in &input.host_import_providers {
                keys.insert((provider.module.clone(), provider.field.clone()));
            }
        }
        let mut imports = keys.into_iter().collect::<Vec<_>>();
        if wasi_mode {
            crate::emitter_backend_wasi::expand_wasi_cli_stream_imports(&mut imports);
        }
        imports
    }

    pub fn callee_indices(&self, imports: &[HostImportKey]) -> crate::Result<BTreeMap<WasmCallableKey, u32>> {
        let indices = imports.iter().enumerate().map(|(index, key)| (key, index as u32)).collect::<BTreeMap<_, _>>();
        self.callees
            .iter()
            .map(|(callee, key)| {
                let index = indices.get(key).ok_or_else(|| format!("host import `{}::{}` is missing from the module", key.0, key.1))?;
                Ok((*callee, *index))
            })
            .collect()
    }
}

pub(super) fn collect_mir_string_literals(input: &WasmModuleInput, operations: &[WasmCallableKey]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut literals = Vec::new();
    for operation in operations {
        let Some(function) = input.function(operation)
        else {
            continue;
        };
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let WasmOperation::LoadConstant { constant: WasmConstant::Utf8(text), .. } = &instruction.kind {
                    if seen.insert(text.clone()) {
                        literals.push(text.clone());
                    }
                }
            }
        }
    }
    literals
}

pub(super) fn const_utf8_import_index(imports: &[(String, String)]) -> Option<u32> {
    imports.iter().position(|(module, field)| module == "env" && field == "const_utf8").map(|index| index as u32)
}

pub(super) fn validate_string_literal_payloads(
    input: &WasmModuleInput,
    operations: &[WasmCallableKey],
    string_literal_index: &BTreeMap<String, u32>,
    string_literal_offset: &BTreeMap<String, u32>,
    const_utf8_import: Option<u32>,
    wasi_mode: bool,
) -> crate::Result<()> {
    for operation in operations {
        let Some(function) = input.function(operation)
        else {
            continue;
        };
        for block in &function.blocks {
            for (index, instruction) in block.instructions.iter().enumerate() {
                let WasmOperation::LoadConstant { constant: WasmConstant::Utf8(text), .. } = &instruction.kind
                else {
                    continue;
                };
                let registered = if wasi_mode {
                    string_literal_offset.contains_key(text)
                }
                else {
                    const_utf8_import.is_some() && string_literal_index.contains_key(text)
                };
                if !registered {
                    return Err(format!(
                        "WASM pre-emission verifier: `{}` block {} instruction {index} 的 utf8 字面量缺少宿主载体（wasi={wasi_mode}, const_utf8={const_utf8_import:?}）；不得回落 `i32 0` 句柄",
                        function.symbol, block.id.0
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn build_string_literal_index(literals: &[String]) -> BTreeMap<String, u32> {
    literals.iter().enumerate().map(|(index, text)| (text.clone(), index as u32)).collect()
}

/// `env` 合成宿主导入的物理签名。
///
/// 签名事实由 JS glue 协议所有者（[`crate::emitter_backend_wasm_js_glue`]）声明；
/// 本层只做 wasm 指令类型编码，不自行维护字段名匹配表。
pub(super) fn wasm_import_type_for_field(field: &str) -> Option<Vec<u8>> {
    crate::emitter_backend_wasm_js_glue::glue_import_signature(field).map(|(params, results)| wasm_function_type(params, results))
}

/// WASI core 导入的物理签名，事实由 WASI 协议所有者（[`crate::emitter_backend_wasi`]）声明。
pub(super) fn wasi_import_type_for_field(module: &str, field: &str) -> Option<Vec<u8>> {
    crate::emitter_backend_wasi::wasi_import_signature(module, field).map(|(params, results)| wasm_function_type(params, results))
}

pub(super) fn wasm_import_type_from_backend_import(
    input: &WasmModuleInput,
    import: &WasmImportFact,
    wasi_mode: bool,
    js_glue_utf8_as_anyref: bool,
) -> crate::Result<Vec<u8>> {
    // `WasiComponent` 的宿主导入没有冻结的 `utf16` 载体，仍走严格表；
    // `WasmJsGlue` 边界才按 `declared_text_projection` 把 `utf16` 降为 i32 宿主句柄。
    // 导入签名不在 `validate_text_encoding_projection` 的覆盖范围内，所以这里必须
    // 自己区分边界，不能依赖 verifier 兜底。
    let abi_value_type = |ty: &WasmTypeFact| {
        if wasi_mode {
            wasm_param_value_type(input, ty, js_glue_utf8_as_anyref)
        }
        else {
            wasm_js_glue_abi_value_type(input, ty, js_glue_utf8_as_anyref)
        }
    };
    let params = import.parameter_types.iter().map(abi_value_type).collect::<crate::Result<Vec<_>>>()?;
    let results = match &import.return_type {
        WasmTypeFact::Unit | WasmTypeFact::Bottom => Vec::new(),
        ty => vec![abi_value_type(ty)?],
    };
    Ok(wasm_function_type(&params, &results))
}

pub(super) fn wasm_import_type_bytes_for_host(
    input: &WasmModuleInput,
    wasi_mode: bool,
    module: &str,
    field: &str,
    signature_index: &BTreeMap<(String, String), Vec<u8>>,
) -> crate::Result<Vec<u8>> {
    // 单一事实源：结算输入里已冻结的 `WasmImportFact` 声明优先。
    // 字段名表只是历史快照，不得越过 plan 改写已声明的导入签名。
    let key = (module.to_string(), field.to_string());
    if let Some(signature) = signature_index.get(&key) {
        return Ok(signature.clone());
    }
    // 适配器提交的 provider 物理签名：语言 std 宿主行为的签名事实由 provider
    // 声明，编码层只做载体到 valtype 的机械映射。
    if !wasi_mode {
        if let Some(bytes) = provider_import_type_bytes(input, module, field) {
            return Ok(bytes);
        }
    }
    // fallback 只服务 plan 不存在的合成宿主导入（`env::const_utf8`、JS 启动壳
    // 协议内建字段、WASI 预演化的 stream 内建等）；它不得覆盖 plan 已声明的事实。
    let fallback = if wasi_mode {
        wasi_import_type_for_field(module, field)
    }
    else if module == "env" {
        wasm_import_type_for_field(field)
    }
    else {
        None
    };
    fallback.ok_or_else(|| format!("host import `{module}::{field}` has no frozen ABI signature"))
}

/// 适配器提交的宿主导入 provider 的物理签名（`env` 文本 std 等语言行为）。
fn provider_import_type_bytes(input: &WasmModuleInput, module: &str, field: &str) -> Option<Vec<u8>> {
    let provider = input.host_import_providers.iter().find(|item| item.module == module && item.field == field)?;
    let params = provider.params.iter().copied().filter_map(super::wasm_host_provider_carrier_valtype).collect::<Vec<_>>();
    let results = provider.results.iter().copied().filter_map(super::wasm_host_provider_carrier_valtype).collect::<Vec<_>>();
    Some(wasm_function_type(&params, &results))
}

pub(super) fn wasi_core_import_name<'a>(module: &'a str, field: &'a str, preview: WasiPreview) -> (&'a str, &'a str) {
    if preview == WasiPreview::Preview2 {
        let bare = module.split('@').next().unwrap_or(module);
        let canonical = match bare {
            "wasi:clocks/monotonic-clock" => Some("cm32p2|wasi:clocks/monotonic-clock@0.2"),
            "wasi:io/streams" => Some("cm32p2|wasi:io/streams@0.2"),
            _ => None,
        };
        if let Some(canonical) = canonical {
            return (canonical, field);
        }
    }
    (module, field)
}

pub(super) fn build_callee_wasm_operator_index(input: &WasmModuleInput) -> crate::Result<BTreeMap<WasmCallableKey, (String, WasmOperatorBinding)>> {
    let mut callee_wasm_operator = BTreeMap::new();
    for (callee, import) in input.imports.iter() {
        let Some((_, mnemonic)) = select_unique_target(&import.links, wasm_operator_target)?
        else {
            continue;
        };
        // operator 导入是按构造没有 ABI 名的外部实例（目标计划在导入分支不写
        // `abi_names`）；这个标签只用于失败信息定位，不得写成空串冒充已冻结符号身份。
        let symbol = input
            .abi_labels
            .get(callee)
            .cloned()
            .unwrap_or_else(|| format!("<wasm-operator import {callee:?}>"));
        let binding = freeze_wasm_operator_binding(*callee, &symbol, mnemonic, &import.parameter_types, &import.return_type)?
            .ok_or_else(|| format!("Wasm operator 绑定 `{mnemonic}` 缺少冻结结果: callee={callee:?}"))?;
        callee_wasm_operator.insert(*callee, (mnemonic.to_string(), binding));
    }
    Ok(callee_wasm_operator)
}

#[cfg(test)]
mod host_import_signature_tests {
    use compiler_types::Identifier;

    use super::*;

    #[test]
    fn wasi_binding_resolves_preview_name_and_ignores_js_only_candidates() {
        let clock = WasmCallableKey(1);
        let mut input = WasmModuleInput::testing_empty();
        input.imports.insert(clock, WasmImportFact {
            links: vec![
                WasmImportLinkFact {
                    boundary: Identifier::new("host"),
                    platform_tag: Some(Identifier::new("wasi")),
                    locator_segments: vec!["wasi:clocks/monotonic-clock".into(), "now".into()],
                },
                WasmImportLinkFact {
                    boundary: Identifier::new("host"),
                    platform_tag: Some(Identifier::new("js_builtin")),
                    locator_segments: vec!["wasi:clocks/monotonic-clock".into(), "now".into()],
                },
            ],
            parameter_types: vec![],
            return_type: WasmTypeFact::Integer64 { signed: false },
        });
        let plan = DeclaredHostImports::resolve(&input, Some(WasiPreview::Preview2), false).unwrap();
        let imports = plan.module_imports(true, false, &input);
        let key = ("wasi:clocks/monotonic-clock@0.2.12".to_string(), "now".to_string());
        assert_eq!(imports, vec![key.clone()]);
        assert_eq!(plan.signatures[&key], wasm_function_type(&[], &[VALTYPE_I64]));
        assert_eq!(plan.callee_indices(&imports).unwrap(), BTreeMap::from([(clock, 0)]));
    }

    #[test]
    fn wasm_import_type_uses_backend_import_when_field_not_frozen() {
        let import_id = WasmCallableKey(1);
        let mut input = WasmModuleInput::testing_empty();
        input.imports.insert(
            import_id,
            WasmImportFact {
                links: vec![WasmImportLinkFact {
                    boundary: Identifier::new("host"),
                    platform_tag: Some(Identifier::new("js_builtin")),
                    locator_segments: vec!["fetch".into()],
                }],
                parameter_types: vec![WasmTypeFact::Integer32 { signed: true }, WasmTypeFact::Integer32 { signed: true }],
                return_type: WasmTypeFact::Integer32 { signed: true },
            },
        );
        let signatures = DeclaredHostImports::resolve(&input, None, false).expect("signature index").signatures;
        let type_bytes = wasm_import_type_bytes_for_host(&input, false, "env", "fetch", &signatures)
            .expect("js_builtin fetch must derive wasm signature from WasmImportFact");
        let params = super::super::strings::wasm_function_type_param_bytes(&type_bytes);
        assert_eq!(params, vec![VALTYPE_I32, VALTYPE_I32]);
        assert_eq!(super::super::strings::wasm_function_type_result_byte(&type_bytes), Some(VALTYPE_I32));
    }

    #[test]
    fn wasm_import_type_prefers_backend_import_over_field_name_table() {
        let import_id = WasmCallableKey(1);
        let mut input = WasmModuleInput::testing_empty();
        input.imports.insert(
            import_id,
            WasmImportFact {
                links: vec![WasmImportLinkFact {
                    boundary: Identifier::new("host"),
                    platform_tag: Some(Identifier::new("js_builtin")),
                    // `env::host_intern_utf8` 同时存在于字段名表（`[i32, i32] -> [i32]`），
                    // 这里由结算输入声明一个不同的签名，验证 plan 胜出。
                    locator_segments: vec!["host_intern_utf8".into()],
                }],
                parameter_types: vec![WasmTypeFact::Integer32 { signed: true }, WasmTypeFact::Integer32 { signed: true }],
                return_type: WasmTypeFact::Integer64 { signed: true },
            },
        );
        let signatures = DeclaredHostImports::resolve(&input, None, false).expect("signature index").signatures;
        assert!(signatures.contains_key(&("env".to_string(), "host_intern_utf8".to_string())), "plan import 必须解析到 env::host_intern_utf8");
        assert_eq!(
            wasm_import_type_for_field("host_intern_utf8"),
            Some(wasm_function_type(&[VALTYPE_I32, VALTYPE_I32], &[VALTYPE_I32])),
            "字段名表快照应保持 `[i32, i32] -> [i32]`"
        );
        let type_bytes =
            wasm_import_type_bytes_for_host(&input, false, "env", "host_intern_utf8", &signatures).expect("plan 声明的签名必须胜出");
        assert_eq!(super::super::strings::wasm_function_type_param_bytes(&type_bytes), vec![VALTYPE_I32, VALTYPE_I32]);
        assert_eq!(super::super::strings::wasm_function_type_result_byte(&type_bytes), Some(VALTYPE_I64));
    }
}
