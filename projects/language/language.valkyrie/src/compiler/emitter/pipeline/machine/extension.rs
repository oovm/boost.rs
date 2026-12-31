//! 机器码 lane 宿主扩展入口：宿主边界合同 → 目标私有扩展输入。
//!
//! 宿主扩展的交付合同是「已冻结导出面 → 类型化宿主方法」：公开名投影由
//! `compiler_target` 宿主合同（[`HostExportNaming`]）完成，语言侧只提交源码名与
//! 注解事实；碰撞拒绝、载体闭合与镜像符号在这里完成；编组包装体、编码与容器
//! 仍由 emitter 的装配服务完成。

use std::collections::{BTreeMap, VecDeque};

use compiler_emitter::{
    Result,
    emitter_backend_machine::{
        HostMethod, HostModule, HostParameterKind, HostValueKind, LayoutPolicy, MachineHostExport, MachineTextCarrier, NativeRuntimeLink, ArrayObjectLayout, X64ExtensionProgramInput,
        X64Platform, X64ProductTarget, is_c_identifier, resolve_physical_layouts, sanitize_symbol,
    },
};
use compiler_target::{HostExportNameFact, HostExportNaming, ResolvedTarget};
use compiler_types::{ItemInstanceId, StorageKind};
use crate::compiler::valkyrie_mir::linked::CanonicalPrimitiveType;
use crate::compiler::valkyrie_mir::types::SemanticType;
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirConstant, ValkyrieMirOperation};

use super::super::lane::LaneContext;
use super::lowerer;

/// 一条已投影的宿主导出：实例身份 + 源码名 + 宿主合同公开名 + 类型化宿主方法。
///
/// 镜像符号（产物）与执行清单（`MachineHostExport`）都从这一份导出表派生，
/// 不再各自重新投影公开名。
#[derive(Debug)]
pub(crate) struct ProjectedHostExport {
    /// 可调用实例身份。
    pub(crate) instance: ItemInstanceId,
    /// 冻结源码声明名。
    pub(crate) source_name: String,
    /// 宿主合同投影后的公开名。
    pub(crate) public_name: String,
    /// 类型化宿主方法（镜像符号与载体签名）。
    pub(crate) method: HostMethod,
}

/// 一条导出的宿主方法投影输入：实例身份、源码名、注解与冻结签名。
pub(crate) struct HostMethodFacts {
    /// 可调用实例身份。
    pub(crate) instance: ItemInstanceId,
    /// 冻结源码名。
    pub(crate) source_name: String,
    /// `[export(name=...)]` 注解名事实；是否生效由宿主命名合同决定。
    pub(crate) annotation: Option<String>,
    /// 冻结形参类型；`None` 表示缺少函数体。
    pub(crate) param_types: Option<Vec<SemanticType>>,
    /// 冻结返回类型。
    pub(crate) return_type: Option<SemanticType>,
}

/// 单个导出 → 类型化宿主方法事实；未闭合的载体在写出前拒绝。
pub(crate) fn host_method_of(target: &X64ProductTarget, export_name: &str, param_types: &[SemanticType], return_type: &SemanticType) -> Result<HostMethod> {
    let limit = target.method_parameter_limit();
    if param_types.len() > limit {
        return Err(format!(
            "宿主扩展方法 `{export_name}` 有 {} 个形参，超出 `{}` 的整数实参上限 {limit}",
            param_types.len(),
            target.name()
        ));
    }
    // 实参载体：完整 `i64`、宿主序列投影的 `[i64]` 堆数组，或 `utf8` 文本。
    // 数组按本 lane 的冻结表示逐元素编组，集合语义仍留在 std。
    let mut parameter_kinds = Vec::with_capacity(param_types.len());
    for parameter in param_types {
        parameter_kinds.push(match parameter {
            SemanticType::Integer64 { signed: true } => HostParameterKind::Int64,
            SemanticType::Boolean => HostParameterKind::Bool,
            SemanticType::Array(element) if matches!(element.as_ref(), SemanticType::Integer64 { signed: true }) => HostParameterKind::Int64Array,
            SemanticType::Utf8 => HostParameterKind::Utf8,
            other => {
                return Err(format!(
                    "宿主边界只闭合完整 `i64`、`[i64]` 与 `utf8` 实参：`{export_name}` 的形参类型 `{other}` 没有无损宿主载体，拒绝写出"
                ));
            }
        });
    }
    // CPython 边界的 `PyArg_ParseTuple` 闭合 64 位整数与 UTF-8 字符串：数组投影
    // 只在 Node-API 的序列编组里实现，不能把同一个导出悄悄降级成不完整的宿主载体。
    if target.host_module() == Some(HostModule::Python)
        && parameter_kinds.iter().any(|kind| matches!(kind, HostParameterKind::Int64Array))
    {
        return Err(format!("CPython 宿主边界只闭合 `i64` 与 `utf8` 实参：`{export_name}` 的导出面需要 Node-API 序列编组，拒绝写出"));
    }
    if target.host_module() == Some(HostModule::Python)
        && parameter_kinds.iter().any(|kind| matches!(kind, HostParameterKind::Bool))
    {
        return Err(format!("CPython 宿主边界尚未闭合 `bool` 实参：`{export_name}` 当前只由 Node-API 编组，拒绝写出"));
    }
    // 返回与实参共用同一符号合同：`u64` 的 `2^63..2^64-1` 段没有有符号
    // `i64` 载体可无损承载，在 BigInt 载体接入前与窄整数一样写出前拒绝。
    let returns = match return_type {
        SemanticType::Integer64 { signed: true } => HostValueKind::Int64,
        SemanticType::Boolean => HostValueKind::Bool,
        SemanticType::Utf8 => HostValueKind::Utf8,
        SemanticType::Array(element) if matches!(element.as_ref(), SemanticType::Integer64 { signed: true }) => {
            // 序列返回只在 Node-API 侧物化；CPython 的列表载体尚未定案，显式拒绝。
            if target.host_module() == Some(HostModule::Python) {
                return Err(format!("CPython 宿主边界尚未闭合 `[i64]` 返回：`{export_name}` 的序列载体只在 Node-API 侧实现，拒绝写出"));
            }
            HostValueKind::Int64Array
        }
        SemanticType::Unit => {
            if target.host_module() == Some(HostModule::Python) {
                return Err(format!("CPython 宿主边界尚未闭合 `unit` 返回：`{export_name}` 拒绝写出"));
            }
            HostValueKind::Unit
        }
        other => {
            return Err(format!(
                "宿主边界尚未闭合返回载体 `{other}`：`{export_name}` 只接受有符号 `i64`、`bool`、`utf8`、`[i64]` 或 `unit` 返回（其余嵌套序列与无符号 `u64` 尚无无损载体），拒绝写出"
            ));
        }
    };
    Ok(HostMethod {
        name: export_name.to_string(),
        symbol: sanitize_symbol(export_name),
        parameters: parameter_kinds,
        returns,
    })
}

/// 从冻结导出面构造宿主合同的最终导出表 + 类型化宿主方法事实。
///
/// 语言侧只提交源码名 + 注解事实；公开名由 [`HostExportNaming`] 一次投影
/// （Node 注解优先、CPython snake_case 忽略注解）。投影后两个不同源码名得到
/// 同一公开名（如 `foo_bar` 与 `fooBar` 都落到 `fooBar`）在发射前由合同拒绝，
/// 诊断同时列出两处源码名与实例身份。
pub(crate) fn project_host_methods(
    facts: &[HostMethodFacts],
    target: &X64ProductTarget,
    naming: HostExportNaming,
    reachable: &[ItemInstanceId],
) -> Result<Vec<ProjectedHostExport>> {
    let name_facts = facts
        .iter()
        .map(|fact| HostExportNameFact { identity: fact.instance, source_name: fact.source_name.clone(), annotation: fact.annotation.clone() })
        .collect::<Vec<_>>();
    let table = naming.project(&name_facts).map_err(|collision| format!("{collision}：拒绝产出互相覆盖的导出面"))?;
    let mut exports = Vec::with_capacity(table.len());
    for entry in table {
        if !reachable.contains(&entry.identity) {
            return Err(format!("宿主扩展：导出实例 `{}`（`{}`）不在可达函数集中", entry.identity, entry.public_name));
        }
        let fact = facts.iter().find(|fact| fact.instance == entry.identity).expect("投影表条目来自导出事实");
        let (param_types, return_type) = match (&fact.param_types, &fact.return_type) {
            (Some(params), Some(ret)) => (params.clone(), ret.clone()),
            _ => {
                return Err(format!("宿主扩展：导出实例 `{}`（`{}`）缺少函数体", entry.identity, entry.public_name));
            }
        };
        let method = host_method_of(target, &entry.public_name, &param_types, &return_type)?;
        exports.push(ProjectedHostExport { instance: entry.identity, source_name: entry.source_name, public_name: entry.public_name, method });
    }
    exports.sort_by(|left, right| left.method.name.cmp(&right.method.name));
    Ok(exports)
}

/// 冻结导出面 → 方法事实（真实链接路径），交宿主合同一次投影并闭合载体。
fn frozen_host_methods(
    ctx: &LaneContext,
    target: &X64ProductTarget,
    naming: HostExportNaming,
    reachable: &[ItemInstanceId],
) -> Result<Vec<ProjectedHostExport>> {
    let facts = ctx
        .fragment()
        .export_names
        .iter()
        .map(|(instance, source_name)| {
            let view = ctx.view(instance);
            HostMethodFacts {
                instance: *instance,
                source_name: source_name.clone(),
                annotation: ctx.fragment().export_annotations.get(instance).cloned(),
                param_types: view.map(|view| view.param_types.clone()),
                return_type: view.map(|view| view.return_type.clone()),
            }
        })
        .collect::<Vec<_>>();
    project_host_methods(&facts, target, naming, reachable)
}

/// 镜像符号名表：导出函数取最终导出表里公开名规约的符号，内部函数按实例身份。
fn extension_symbol_names(
    ctx: &LaneContext,
    reachable: &[ItemInstanceId],
    exports: &[ProjectedHostExport],
) -> Result<BTreeMap<ItemInstanceId, String>> {
    let mut names = BTreeMap::new();
    let mut used: BTreeMap<&str, &str> = BTreeMap::new();
    for export in exports {
        if let Some(previous) = used.insert(export.method.symbol.as_str(), export.public_name.as_str()) {
            return Err(format!("宿主扩展导出名 `{}` 与 `{previous}` 规约成同一镜像符号：拒绝产出互相覆盖的导出面", export.public_name));
        }
    }
    for instance in reachable {
        let name = match exports.iter().find(|export| export.instance == *instance) {
            Some(export) => export.method.symbol.clone(),
            None => format!("__nyar_fn_{}", instance.index()),
        };
        if names.insert(*instance, name).is_some() {
            return Err(format!("宿主扩展：可达操作 `{instance:?}` 被重复登记"));
        }
    }
    Ok(names)
}

/// Windows 宿主导入模块名；Linux 的 `CallImport` 模块名必须为空。
fn host_import_library(target: &X64ProductTarget, platform: X64Platform) -> Result<String> {
    let Some(module) = target.host_module() else {
        return Err("目标不是宿主扩展合同".to_string());
    };
    if !platform.is_windows() {
        return Ok(String::new());
    }
    match module {
        HostModule::Node => Ok("node.exe".to_string()),
        HostModule::Python => target
            .cpython_import_library()
            .map(str::to_string)
            .ok_or_else(|| "Windows CPython 扩展必须提供宿主导入 DLL 名（例如 `python312.dll`）：版本相关名不能由编译器猜".to_string()),
    }
}

/// CPython 的模块名由构建计划冻结一次：文件名、`PyInit_`、清单与 `import`
/// 共用这一个事实，任何消费端不得再按工程名推导。
pub(crate) fn frozen_python_module_name(target: &X64ProductTarget, host: HostModule) -> Result<Option<String>> {
    Ok(match host {
        HostModule::Python => Some(
            target
                .cpython_module_name()
                .ok_or("CPython 目标计划未冻结模块名：构建计划必须经 `freeze_cpython_module_name` 装配后再 lowering")?
                .to_string(),
        ),
        HostModule::Node => None,
    })
}

fn verify_managed_text_constructor(ctx: &LaneContext, instance: ItemInstanceId, exports: &[ProjectedHostExport]) -> Result<(compiler_types::LayoutId, super::byte_window::VerifiedWindowOperations)> {
    let function = ctx.function(&instance).ok_or("managed UTF-8 input constructor has no guest body")?;
    let bindings = &ctx.linked().text_encoding_types;
    // A folded encoding is not a physical representation. Resolve the result
    // and each destination from its own bound type and compare those layouts.
    if bindings.get(&function.return_type) != Some(&CanonicalPrimitiveType::Utf8) {
        return Err("managed UTF-8 input constructor result lacks the frozen UTF-8 carrier identity".into());
    }
    let result_layout = ctx.layout_for_type(function.return_type).ok_or("managed UTF-8 input constructor result lacks a frozen layout")?;
    if !ctx.aggregate_layouts().layout(result_layout).is_some_and(|layout| layout.storage == StorageKind::Reference) {
        return Err(format!("managed UTF-8 input constructor result layout {result_layout:?} is not a reference layout"));
    }
    for export in exports {
        let body = ctx.function(&export.instance).ok_or("managed Node-API export has no guest body")?;
        for (index, (&carrier, &(_, ty))) in export.method.parameters.iter().zip(&body.parameters).enumerate() {
            if carrier != HostParameterKind::Utf8 {
                continue;
            }
            let destination_layout = ctx.layout_for_type(ty);
            if bindings.get(&ty) != Some(&CanonicalPrimitiveType::Utf8) || destination_layout != Some(result_layout) {
                return Err(format!("managed UTF-8 input constructor result layout {result_layout:?} cannot enter export '{}' parameter {index}: frozen layout {destination_layout:?}", export.public_name));
            }
        }
    }
    Ok((result_layout, super::byte_window::verify_input_operations(ctx, instance)?))
}

fn verify_literal_constructor_closure(ctx: &LaneContext, constructor: ItemInstanceId) -> Result<()> {
    let mut parents = BTreeMap::from([(constructor, None)]);
    let mut pending = VecDeque::from([constructor]);
    while let Some(instance) = pending.pop_front() {
        let Some(body) = ctx.function(&instance) else { continue };
        let describe_path = |parents: &BTreeMap<ItemInstanceId, Option<ItemInstanceId>>| {
            let mut path = Vec::new();
            let mut next = Some(instance);
            while let Some(id) = next {
                path.push(ctx.view(&id).map_or_else(|| format!("{id:?}"), |view| view.symbol.clone()));
                next = parents[&id];
            }
            path.reverse();
            path.join(" -> ")
        };
        for instruction in body.blocks.values().flat_map(|block| &block.instructions) {
            match &instruction.operation {
                ValkyrieMirOperation::LoadConstant { constant: ValkyrieMirConstant::Utf8(_) } => {
                    return Err(format!("managed UTF-8 constructor depends on a literal that would invoke the constructor again: {} at {:?}", describe_path(&parents), instruction.id));
                }
                ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), .. }
                | ValkyrieMirOperation::ArrayFromElements { constructor: Some(callee), .. } => {
                    if let std::collections::btree_map::Entry::Vacant(parent) = parents.entry(*callee) {
                        parent.insert(Some(instance));
                        pending.push_back(*callee);
                    }
                }
                ValkyrieMirOperation::Invoke { .. } => {
                    return Err(format!("managed UTF-8 constructor used by literals requires a closed direct call graph: {} at {:?}", describe_path(&parents), instruction.id));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn verified_storage_operations(
    ctx: &LaneContext<'_>, utf8: Option<compiler_types::LayoutId>,
) -> std::result::Result<(super::plain_storage::VerifiedOperations, super::typed_storage::VerifiedOperations), String> {
    let mut plain = super::plain_storage::verify(ctx, utf8)?;
    let mut typed = super::typed_storage::verify(ctx, utf8)?;
    typed.retain(|&instance, operation| {
        if let Some(direct) = operation.direct_window_access() {
            plain.insert(instance, direct);
            false
        } else {
            true
        }
    });
    Ok((plain, typed))
}

/// 冻结导出面 → 目标私有宿主扩展输入（不编组宿主包装体、不编码、不写容器）。
pub(crate) fn build_extension_input(
    ctx: &LaneContext, resolved: &ResolvedTarget, managed: bool, utf8_input_constructor: Option<ItemInstanceId>,
) -> Result<X64ExtensionProgramInput> {
    let product = X64ProductTarget::from_resolved(resolved).map_err(|error| format!("宿主扩展目标不合法：{error}"))?;
    let (platform, host) = match &product {
        X64ProductTarget::Extension { platform, module, .. } => (*platform, *module),
        X64ProductTarget::Library(_) => return Err("目标不是宿主扩展合同；普通共享库交付尚未接线".to_string()),
    };
    let python_module = frozen_python_module_name(&product, host)?;

    // 宿主扩展不接受进程入口：入口是应用交付事实，与导出面互相独立。
    if let Some(entry) = ctx.fragment().entry_operation {
        return Err(format!("宿主扩展不接受进程入口（`{entry:?}`）；导出面与入口是两个独立事实，应用交付请改用 native 可执行目标"));
    }

    let reachable = ctx.reachable();
    if reachable.is_empty() {
        return Err(format!("宿主扩展 `{}` 没有可达函数：冻结导出面为空，拒绝产出无导出的扩展", product.name()));
    }

    // 命名策略来自宿主合同：语言侧只提交源码名 + 注解事实，不在此投影。
    let naming = resolved
        .contract
        .export_naming()
        .ok_or_else(|| "宿主扩展缺少宿主导出命名合同：Node/Python 公开名必须由 `compiler_target` 宿主合同投影".to_string())?;

    // 冻结导出面 → 宿主合同一次投影的最终导出表 + 类型化宿主边界事实。
    let exports = frozen_host_methods(ctx, &product, naming, reachable)?;
    if exports.is_empty() {
        return Err(format!("宿主扩展 `{}` 的导出面为空：宿主扩展必须至少公开一个已冻结的导出函数", product.name()));
    }
    let methods: Vec<HostMethod> = exports.iter().map(|export| export.method.clone()).collect();
    let mut text_window_operations = super::byte_window::VerifiedWindowOperations::default();
    let mut text_constructor = None;
    if managed {
        let first_text_input = methods.iter().find(|method| method.parameters.contains(&HostParameterKind::Utf8));
        let has_text_literals = reachable.iter().any(|instance| ctx.function(instance).is_some_and(|body| {
            body.blocks.values().any(|block| block.instructions.iter().any(|instruction| matches!(&instruction.operation,
                ValkyrieMirOperation::LoadConstant { constant: ValkyrieMirConstant::Utf8(_) })))
        }));
        if let Some(method) = methods.iter().find(|method| method.returns == HostValueKind::Utf8) {
            return Err(format!("managed Node-API export '{}' has no verified UTF-8 return ABI", method.name));
        }
        match (first_text_input, utf8_input_constructor) {
            (Some(method), None) => return Err(format!("managed Node-API export '{}' needs a verified guest text boundary binding", method.name)),
            (None, None) if has_text_literals => return Err("managed UTF-8 literals need a verified guest text constructor binding".into()),
            // Source demand is deliberately conservative (e.g. a quote can
            // settle to char). Still verify the selected private body; publish
            // no host text conversion when the boundary does not need it.
            (_, Some(instance)) => {
                let (layout, operations) = verify_managed_text_constructor(ctx, instance, &exports)?;
                if has_text_literals { verify_literal_constructor_closure(ctx, instance)?; }
                text_window_operations = operations;
                text_constructor = Some((instance, layout));
            }
            (None, None) => {}
        }
        for method in &methods {
            if method.returns == HostValueKind::Int64Array || method.parameters.contains(&HostParameterKind::Int64Array) {
                return Err(format!("managed Node-API export '{}' needs a verified guest array boundary binding", method.name));
            }
        }
    }

    // 符号名：导出函数取最终导出表里公开名规约的符号，内部闭包函数取实例身份名。
    let mut names = extension_symbol_names(ctx, reachable, &exports)?;
    // 与可执行 lane 使用同一物理布局策略：宿主扩展的对象字段偏移不得另算一套。
    let physical_plan = crate::compiler::emitter::pipeline::layout_shapes::machine_physical_layout_plan(&ctx.linked().aggregate_layouts);
    let layouts = resolve_physical_layouts(&physical_plan, LayoutPolicy::X64)
        .map_err(|reason| format!("宿主扩展降低：物理布局解析失败：{reason}"))?;
    let (plain_operations, typed_operations) = if managed {
        verified_storage_operations(ctx, text_constructor.map(|(_, layout)| layout))?
    } else {
        Default::default()
    };
    let non_collecting = if managed {
        lowerer::NonCollectingBodies::prove(ctx, &text_window_operations, &plain_operations, &typed_operations)
    } else {
        Default::default()
    };
    let mut functions = super::runtime::link_with_guest_operations(ctx, &mut names, |id| {
        text_window_operations.get(&id).is_some() || plain_operations.contains_key(&id) || typed_operations.contains_key(&id)
    })?;
    let mut refusals = Vec::new();
    for instance in reachable {
        let view = ctx.view(instance).ok_or_else(|| format!("missing frozen callable view: {instance:?}"))?;
        match lowerer::lower_function_with_collection_plan(
            ctx, instance, reachable, &names, platform, &layouts, managed.then_some(NativeRuntimeLink::InImage),
            &text_window_operations, &plain_operations, &typed_operations, text_constructor, &non_collecting,
        ) {
            Ok(function) if refusals.is_empty() => functions.push(function),
            Ok(_) => {},
            Err(error) => {
                // The rest of the reachable bodies can be checked independently.
                // No partial image may reach assembly or artifact publication.
                if refusals.is_empty() { functions.clear(); }
                refusals.push(format!("{} ({instance:?}): {error}", view.symbol));
            },
        }
    }
    if !refusals.is_empty() {
        return Err(format!("{} reachable callable projections refused (first refusal per body):\n{}", refusals.len(), refusals.join("\n")));
    }

    let host_library = host_import_library(&product, platform)?;
    // `ELF` 没有 IAT：宿主库以 `DT_NEEDED` 显式声明（名字来自冻结的宿主 ABI 配置）。
    let host_dependencies: Vec<String> = match product.cpython_import_library() {
        Some(library) if !platform.is_windows() && matches!(product.host_module(), Some(HostModule::Python)) => vec![library.to_string()],
        _ => Vec::new(),
    };
    if let Some(module) = &python_module {
        if !is_c_identifier(module) {
            return Err(format!("CPython 扩展模块名 `{module}` 不是合法 C 标识符：`PyInit_<module>` 必须能在 C 中声明"));
        }
    }
    // 扩展后缀优先取解析服务冻结/探测的宿主 ABI 事实；无配置时才按平台规范名
    // 回落（`.pyd` / `.so`），产物身份差异由 ResolvedTarget::identity 承载。
    let artifact_extension = match host {
        HostModule::Node => ".node".to_string(),
        HostModule::Python => product
            .cpython_module_suffix()
            .map(|suffix| if suffix.starts_with('.') { suffix.to_string() } else { format!(".{suffix}") })
            .unwrap_or_else(|| if platform.is_windows() { ".pyd".to_string() } else { ".so".to_string() }),
    };

    // 导出表单一来源：清单条目（`MachineHostExport`）与镜像方法从同一份投影表
    // 派生，不再各自重新投影公开名。清单按冻结顺序（与 methods 一致按公开名
    // 排序）携带源码名 + 公开名 + 载体签名 + 形参声明名：签名只来自上面已闭合的
    // `HostMethod`，参数名来自入口参数的 canonical 身份，消费侧不在清单之外重新
    // 推导或依赖 JSON 键序。
    // 每个宿主导出都必须同时拿到源码名与形参声明名：清单里 `parameters` 与
    // `parameter_names` 按合同等长，缺身份时结构化失败，不写空名冒充无参数。
    let mut host_exports = Vec::with_capacity(exports.len());
    for export in &exports {
        let view = ctx
            .view(&export.instance)
            .ok_or_else(|| format!("宿主扩展导出 `{}` 缺少冻结函数体，无法派生形参声明名", export.public_name))?;
        let parameter_names = super::library::canonical_parameter_names(&export.source_name, view)?;
        let parameters: Vec<String> = export.method.parameters.iter().map(|kind| kind.tag().to_string()).collect();
        if parameter_names.len() != parameters.len() {
            return Err(format!(
                "宿主扩展导出 `{}` 的形参声明名 {} 个与载体 {} 个不一致",
                export.public_name,
                parameter_names.len(),
                parameters.len()
            ));
        }
        host_exports.push(MachineHostExport {
            source_name: export.source_name.clone(),
            public_name: export.public_name.clone(),
            parameters,
            parameter_names,
            returns: export.method.returns.tag().to_string(),
        });
    }

    // Only the legacy host ABI consumes the legacy machine array layout.
    let array_carrier_layout = |element: &SemanticType| -> Result<ArrayObjectLayout> {
        let array_layout = ctx.array_layout_for_element(element)
            .ok_or_else(|| format!("宿主桥数组元素 `{element}` 缺少冻结类布局"))?;
        let (element_size, element_alignment) = lowerer::host_array_element_shape(ctx, element)?;
        super::legacy_array::object_layout(ctx, &layouts, array_layout, element_size, element_alignment)
    };
    let uses_int64_array = methods.iter().any(|method| {
        method.returns == HostValueKind::Int64Array || method.parameters.iter().any(|kind| matches!(kind, HostParameterKind::Int64Array))
    });
    let int64_array = if uses_int64_array {
        Some(array_carrier_layout(&SemanticType::Integer64 { signed: true })?)
    } else {
        None
    };
    // 文本载体描述按需提交：只有导出面实际编组 utf8 时，语言侧结算的布局事实
    // 才进入桥输入；不含 utf8 载体的扩展不携带，桥也不默认构造或读回。
    let text_carrier = if !managed && methods.iter().any(HostMethod::uses_text_carrier) {
        let layout = crate::compiler::valkyrie_mir::UTF8_TEXT_CARRIER_LAYOUT;
        Some(MachineTextCarrier {
            repr_field_byte_offset: layout.repr_field_byte_offset,
            object_field_slots: layout.object_field_slots,
            u8_array: array_carrier_layout(&SemanticType::Integer8 { signed: false })?,
        })
    } else {
        None
    };

    let input = X64ExtensionProgramInput::new(
        platform,
        host,
        host_library,
        host_dependencies,
        functions,
        methods,
        host_exports,
        python_module,
        artifact_extension,
        text_carrier,
        int64_array,
    );
    match (managed, text_constructor) {
        (true, Some((instance, _))) if exports.iter().any(|export| export.method.parameters.contains(&HostParameterKind::Utf8)) =>
            input.with_managed_text_input(names.get(&instance).ok_or("managed text constructor has no local symbol")?.clone()),
        (true, _) => input.with_managed_runtime(),
        (false, _) => Ok(input),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use compiler_emitter::emitter_backend_machine::X64Platform;

    #[test]
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[ignore = "requires the Win64 static runtime archive, MSVC tools and Node"]
    fn managed_text_window_operations_are_bound_to_the_constructor_input() {
        use crate::compiler::emitter::pipeline::lane::build_lane_context_with_private_callables;
        use crate::compiler::hir::{ValkyrieCompiler, lowering::{CompilerSourceFile, CompilerSourceGroup}};
        use compiler_emitter::emitter_backend_machine::{Win64ManagedExtensionTools, Win64ManagedRuntimeArchive, X64TextInstruction as Lir, assemble_win64_managed_extension_image};
        use compiler_target::{ArtifactContract, TargetRequest};
        use crate::compiler::semantic::closure::source_group_closure_for_delivery;
        use data_checksum::sha2::Sha256;

        let primitives = ["i64", "u64", "u32", "u8", "f32", "f64"].map(|ty| format!("[primitive(std::primitive::{ty})] structure {ty} {{}}"));
        let source = r#"namespace std.text;
using std.primitive;
[primitive(std::text::utf8)] class Utf8Text { count: u64, byte: u64 }
type utf8 = Utf8Text;
class Window {}
class Escape { captured: Window }
[x86_64_operator("long.compare_equal")] private micro is_zero_count(left: i64, right: i64) -> bool
[runtime("readonly-byte-window/v0", "length")] private micro length(input: Window) -> u64
[runtime("readonly-byte-window/v0", "read_byte")] private micro byte_at(input: Window, index: u64) -> u8
[win64_node_utf8_input(std::text::Utf8Text)]
private micro convert(input: Window) -> Utf8Text {
    let n: u64 = length(input)
    if is_zero_count(n as i64, 0_i64) { return Utf8Text { count: 0_u64, byte: 0_u64 } }
    let mut index: u64 = 0_u64
    if is_zero_count(n as i64, 1_i64) { index = n }
    if is_zero_count(n as i64, 2_i64) {
        let _second: u8 = byte_at(input, 1_u64)
    }
    let first: u8 = byte_at(input, index)
    return Utf8Text { count: n, byte: first as u64 }
}
[export] micro count(input: Utf8Text) -> i64 { return input.count as i64 }
[export] micro first(input: Utf8Text) -> i64 { return input.byte as i64 }
structure TextRecord { text: Utf8Text, marker: i64 }
unite TextChoice {
    [constructor]
    Present { value: TextRecord }
    [constructor]
    Text { value: Utf8Text }
    [constructor]
    Marker { value: i64 }
}
private micro wrap_text(input: Utf8Text) -> TextChoice {
    let owned: Utf8Text = Utf8Text { count: input.count, byte: input.byte }
    return TextChoice::Present { value: TextRecord { text: owned, marker: 73_i64 } }
}
private micro other_text(input: Utf8Text) -> TextChoice {
    let owned: Utf8Text = Utf8Text { count: input.count, byte: 41_u64 }
    return TextChoice::Text { value: owned }
}
private micro pair_text(input: TextChoice, marker: Utf8Text) -> (TextChoice, Utf8Text) {
    let owned: Utf8Text = Utf8Text { count: marker.count, byte: 59_u64 }
    return (input, owned)
}
private micro make_garbage(marker: i64) -> (i64, i64) { return (marker, 17_i64) }
[export] micro after_collection(input: Utf8Text, stress: bool) -> i64 {
    let pair: (TextChoice, Utf8Text) = pair_text(wrap_text(input), input)
    let other: TextChoice = other_text(input)
    if stress { churn_15(29_i64) }
    let extra: i64 = match other {
        case Present(_): 333_i64
        case Text(text): text.byte as i64
        case Marker(marker): marker
    }
    match pair.0 {
        case Present(record):
            let mut copy: TextRecord = record
            copy.marker = 97_i64
            if is_zero_count(record.marker, 73_i64) {
                if is_zero_count(extra, 41_i64) {
                    if is_zero_count(pair.1.byte as i64, 59_i64) { return copy.text.byte as i64 }
                }
            }
            return 111_i64
        case Text(text): return text.count as i64
        case Marker(marker): return marker
    }
}
"#;
        let mut source = String::from(source);
        // At least 32,768 tuple allocations before reading the nested text:
        // the host heap crosses its collection threshold inside the call.
        source.push_str("private micro churn_0(marker: i64) { let unused = make_garbage(marker) }\n");
        for depth in 1..=15 {
            let child = depth - 1;
            source.push_str(&format!("private micro churn_{depth}(marker: i64) {{ churn_{child}(marker); churn_{child}(marker) }}\n"));
        }
        let build = |source: &str, expected_codegen: Option<(usize, usize, usize, usize, usize)>| {
            let group = CompilerSourceGroup::from_source_files("app", "app", vec![
                CompilerSourceFile { path: "primitive.v".into(), source: format!("namespace std.primitive;\n{}", primitives.join("\n")) },
                CompilerSourceFile { path: "text.v".into(), source: source.into() },
            ], Vec::new()).as_entry();
            let groups = [group];
            let closure = source_group_closure_for_delivery(&groups, &[], &[], "x86_64", true).map_err(|err| err.to_string())?;
            let role = closure.win64_node_utf8_input.clone().ok_or("missing source-owned UTF-8 role")?;
            let (program, instances, _) = ValkyrieCompiler::default()
                .compile_source_group_closure(&groups, &[], &[], &[role], "x86_64", closure)
                .map_err(|err| err.to_string())?;
            let canonical = program.mir_program();
            let fragment = canonical.linked.fragments.keys().next().unwrap();
            let roots = canonical.linked.fragments[fragment].export_names.keys().copied().collect::<Vec<_>>();
            let ctx = build_lane_context_with_private_callables(&program, fragment, &roots, &instances).map_err(|err| err.to_string())?;
            let target = ResolvedTarget { request: TargetRequest::Node, platform: "x86_64-pc-windows-msvc".parse().unwrap(), contract: ArtifactContract::NodeApi };
            if let Some((borrows, scalar_loads, copies, transfers, safepoints)) = expected_codegen {
                let product = X64ProductTarget::from_resolved(&target).map_err(|error| error.to_string())?;
                let X64ProductTarget::Extension { platform, .. } = product else { unreachable!() };
                let exports = frozen_host_methods(&ctx, &product, target.contract.export_naming().unwrap(), ctx.reachable())?;
                let (layout, reads) = verify_managed_text_constructor(&ctx, instances[0], &exports)?;
                let names = extension_symbol_names(&ctx, ctx.reachable(), &exports)?;
                let plan = crate::compiler::emitter::pipeline::layout_shapes::machine_physical_layout_plan(&ctx.linked().aggregate_layouts);
                let layouts = resolve_physical_layouts(&plan, LayoutPolicy::X64).unwrap();
                let body = lowerer::lower_function_for_extension(&ctx, &instances[0], ctx.reachable(), &names,
                    platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &Default::default(), &Default::default(), Some((instances[0], layout)))?;
                let count_call = |symbol: &str| body.instructions.iter().filter(|op| **op == NativeRuntimeLink::InImage.call(symbol)).count();
                assert_eq!(count_call("nyar_gc_v0_borrow_byte_window"), borrows);
                assert_eq!(count_call("nyar_gc_v0_read_window_byte"), 0);
                assert_eq!(count_call("nyar_gc_v0_byte_window_len"), 0);
                assert_eq!(count_call("nyar_gc_v0_copy_byte_window_to_storage"), copies);
                assert_eq!(count_call("nyar_gc_v0_transfer_byte_window_to_storage"), transfers);
                assert_eq!(count_call("nyar_gc_v0_safepoint"), safepoints);
                if copies == 1 {
                    let position = |symbol: &str| body.instructions.iter().position(|op| *op == NativeRuntimeLink::InImage.call(symbol)).unwrap();
                    assert!(position("nyar_gc_v0_safepoint") < position("nyar_gc_v0_copy_byte_window_to_storage"));
                }
                assert_eq!(body.instructions.iter().filter(|op| matches!(op, Lir::LoadMemoryAtRax { width: 1, signed: false })).count(), scalar_loads);
                let (plain, typed) = super::verified_storage_operations(&ctx, Some(layout))?;
                if !plain.is_empty() {
                    let instance = ctx.reachable().iter().find(|id| ctx.view(id).is_some_and(|view| view.symbol.ends_with("inspect"))).unwrap();
                    let inspect = lowerer::lower_function_for_extension(&ctx, instance, ctx.reachable(), &names,
                        platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &plain, &Default::default(), Some((instances[0], layout)))?;
                    for symbol in ["nyar_gc_v0_storage_read", "nyar_gc_v0_storage_write", "nyar_gc_v0_read_window_byte"] {
                        assert!(!inspect.instructions.contains(&NativeRuntimeLink::InImage.call(symbol)));
                    }
                    assert_eq!(inspect.instructions.iter().filter(|op| matches!(op, Lir::LoadMemoryAtRax { width: 1, signed: false })).count(), 2);
                    assert_eq!(inspect.instructions.iter().filter(|op| matches!(op, Lir::StoreMemoryAtRaxFromRdx { width: 1 })).count(), 1);
                    let instance = ctx.reachable().iter().find(|id| ctx.view(id).is_some_and(|view| view.symbol.ends_with("inspect_words"))).unwrap();
                    let words = lowerer::lower_function_for_extension(&ctx, instance, ctx.reachable(), &names,
                        platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &plain, &Default::default(), Some((instances[0], layout)))?;
                    for symbol in ["nyar_gc_v0_storage_read", "nyar_gc_v0_storage_write"] {
                        assert!(!words.instructions.contains(&NativeRuntimeLink::InImage.call(symbol)));
                    }
                    assert_eq!(words.instructions.iter().filter(|op| matches!(op, Lir::LoadMemoryAtRax { width: 8, signed: true })).count(), 3);
                    assert_eq!(words.instructions.iter().filter(|op| matches!(op, Lir::StoreMemoryAtRaxFromRdx { width: 8 })).count(), 1);
                    let instance = ctx.reachable().iter().find(|id| ctx.view(id).is_some_and(|view| view.symbol.ends_with("copy_word_ranges"))).unwrap();
                    let copy = lowerer::lower_function_for_extension(&ctx, instance, ctx.reachable(), &names,
                        platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &plain, &Default::default(), Some((instances[0], layout)))?;
                    assert_eq!(copy.instructions.iter().filter(|op| **op == Lir::CopyBytes).count(), 1);
                    let calls = |symbol| copy.instructions.iter().filter(|op| **op == NativeRuntimeLink::InImage.call(symbol)).count();
                    assert_eq!(calls("nyar_gc_v0_borrow_plain_storage_view"), 2);
                    for symbol in ["nyar_gc_v0_storage_read", "nyar_gc_v0_storage_write", "nyar_gc_v0_safepoint"] {
                        assert_eq!(calls(symbol), 0);
                    }
                    for (function, plain_word) in [("read_kept_word", true), ("get_text", false)] {
                        let instance = ctx.reachable().iter().find(|id| ctx.view(id).is_some_and(|view| view.symbol.ends_with(function))).expect(function);
                        let body = lowerer::lower_function_for_extension(&ctx, instance, ctx.reachable(), &names,
                            platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &plain, &typed, Some((instances[0], layout)))?;
                        let calls = |symbol| body.instructions.iter().filter(|op| **op == NativeRuntimeLink::InImage.call(symbol)).count();
                        assert_eq!(calls("nyar_gc_v0_borrow_plain_storage_view"), usize::from(plain_word));
                        assert_eq!(calls("nyar_gc_v0_storage_read_view"), usize::from(!plain_word));
                        assert_eq!(calls("nyar_gc_v0_storage_read"), 0);
                        assert_eq!(calls("nyar_gc_v0_safepoint"), 0);
                        assert_eq!(body.instructions.iter().filter(|op| matches!(op, Lir::LoadMemoryAtRax { width: 8, signed: true })).count(),
                            usize::from(plain_word));
                    }
                    let instance = ctx.reachable().iter().find(|id| ctx.view(id).is_some_and(|view| view.symbol.ends_with("append_entry_batch"))).unwrap();
                    let batch = lowerer::lower_function_for_extension(&ctx, instance, ctx.reachable(), &names,
                        platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &plain, &typed, Some((instances[0], layout)))?;
                    let calls = |symbol| batch.instructions.iter().filter(|op| **op == NativeRuntimeLink::InImage.call(symbol)).count();
                    assert_eq!(calls("nyar_gc_v0_storage_append_range"), 1);
                    for symbol in ["nyar_gc_v0_storage_append", "nyar_gc_v0_storage_read", "nyar_gc_v0_safepoint"] {
                        assert_eq!(calls(symbol), 0);
                    }
                    for (function, materializes) in [("load_fixup", true), ("store_fixup", false), ("copy_adjacent", false)] {
                        let instance = ctx.reachable().iter().find(|id| ctx.view(id).is_some_and(|view| view.symbol.ends_with(function))).expect(function);
                        let body = lowerer::lower_function_for_extension(&ctx, instance, ctx.reachable(), &names,
                            platform, &layouts, Some(NativeRuntimeLink::InImage), &reads, &plain, &Default::default(), Some((instances[0], layout)))?;
                        assert_eq!(body.instructions.iter().filter(|op| **op == Lir::CopyBytes).count(), 1);
                        let calls = |symbol| body.instructions.iter().filter(|op| **op == NativeRuntimeLink::InImage.call(symbol)).count();
                        assert_eq!(calls("nyar_gc_v0_borrow_plain_storage_view"), if function == "copy_adjacent" { 2 } else { 1 });
                        assert_eq!(calls("nyar_gc_v0_storage_read"), 0);
                        assert_eq!(calls("nyar_gc_v0_storage_write"), 0);
                        assert_eq!(calls("nyar_gc_v0_safepoint"), usize::from(materializes));
                    }
                }
            }
            build_extension_input(&ctx, &target, true, Some(instances[0]))
        };

        // Two record constructions; the scalar window reads add no safepoints.
        let input = build(&source, Some((1, 2, 0, 0, 2))).expect("verified text constructor");
        let marker = "[win64_node_utf8_input(std::text::Utf8Text)]\n";
        let missing = source.replace(marker, "");
        assert!(build(&missing, None).err().unwrap().contains("missing source-owned UTF-8 role"));
        let duplicate = source.replace(marker, &marker.repeat(2));
        assert!(build(&duplicate, None).err().unwrap().contains("competing constructors"));
        let bad = source.replace("win64_node_utf8_input(std::text::Utf8Text)", "win64_node_utf8_input(Utf8Text)");
        assert!(build(&bad, None).err().unwrap().contains("expected one qualified representation reference"));
        for (changed, expected) in [
            (source.replace("length(input)", "length(Window {})"), "constructor's rooted input"),
            (source.replace("let n: u64 = length(input)", "let escaped: Escape = Escape { captured: input }\n    let n: u64 = length(input)"), "cannot be stored"),
            (source.replace("return input.count as i64", "return convert(Window {}).count as i64"), "cannot call or capture"),
            (source.replace("input: Window) -> u64", "input: Window) -> i64").replace("length(input)", "length(input) as u64"), "invalid rooted byte window operation signature"),
        ] {
            let Err(error) = build(&changed, None) else { panic!("accepted {changed}") };
            assert!(error.contains(expected), "expected {expected}: {error}");
        }
        let path = |name: &str| std::path::PathBuf::from(std::env::var_os(name).expect(name));
        let bytes = std::fs::read(path("NYAR_GC_STATIC_ARCHIVE")).unwrap();
        let digest = Sha256::digest(&bytes).into();
        let archive = Win64ManagedRuntimeArchive::verify(bytes, digest).unwrap();
        let folder = boost_fs::temp::create_folder().unwrap();
        let (linker, librarian, kernel32) = (path("NYAR_WIN64_LINK"), path("NYAR_WIN64_LIB"), path("NYAR_WIN64_KERNEL32"));
        let link_tools = || Win64ManagedExtensionTools {
            linker: &linker, librarian: &librarian, kernel32: &kernel32,
        };
        let image = assemble_win64_managed_extension_image(&input, &archive, link_tools(), &folder.path().join("link")).expect("build managed image");
        let addon = folder.path().join("text.node");
        std::fs::write(&addon, image.executable).unwrap();
        let output = std::process::Command::new("node.exe").args(["-e", r#"
const assert = require('node:assert/strict');
const addon = require(process.argv[1]);
assert.deepEqual(Object.keys(addon).sort(), ['afterCollection', 'count', 'first']);
for (let turn = 0; turn < 256; turn++) {
    assert.throws(() => addon.first('x'), /native runtime .* failed/);
    for (const text of ['', 'ab', '中🌱', '\0x']) {
        const oracle = Buffer.from(text);
        assert.equal(addon.count(text), BigInt(oracle.length));
        assert.equal(addon.first(text), BigInt(oracle[0] ?? 0));
    }
}
for (const text of ['', 'ab', '中🌱', '\0x']) {
    const oracle = Buffer.from(text);
    assert.equal(addon.afterCollection(text, true), BigInt(oracle[0] ?? 0));
}
console.log('Managed source byte window: 2048 successful calls, 256 checked failures, and four nested text reads after collection');
"#]).arg(addon).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        eprint!("{}", String::from_utf8_lossy(&output.stdout));

        let bulk_source = r#"namespace std.text;
[primitive(std::text::char)] structure char {}
using std.primitive;
[primitive(std::text::utf8)] class Utf8Text { storage: OwnedBytes }
type utf8 = Utf8Text;
class Window {}
class FixedBytes<T> {}
type OwnedBytes = FixedBytes<u8>;
type OwnedWords = FixedBytes<i64>;
[x86_64_operator("long.compare_equal")] private micro equal_word(left: i64, right: i64) -> bool
[x86_64_operator("long.compare_less_than")] private micro less_word(left: i64, right: i64) -> bool
[x86_64_operator("long.add")] private micro add_word(left: i64, right: i64) -> i64
[runtime("readonly-byte-window/v0", "copy_to_fresh_storage")]
private micro copy_window(input: Window, start: u64, end: u64) -> OwnedBytes
[runtime("readonly-byte-window/v0", "length")]
private micro window_length(input: Window) -> u64
[runtime("fixed-plain-storage/v0", "length")]
private micro view_length(view: OwnedBytes) -> u64
[runtime("fixed-plain-storage/v0", "load")]
private micro load_byte(view: OwnedBytes, index: u64) -> u8
[runtime("fixed-plain-storage/v0", "store")]
private micro store_byte(mut view: OwnedBytes, index: u64, value: u8) -> unit
[runtime("fixed-plain-storage/v0", "allocate_zeroed")]
private micro allocate_words(count: u64) -> OwnedWords
[runtime("fixed-plain-storage/v0", "load")]
private micro load_word(view: OwnedWords, index: u64) -> i64
[runtime("fixed-plain-storage/v0", "store")]
private micro store_word(mut view: OwnedWords, index: u64, value: i64) -> unit
[runtime("fixed-plain-storage/v0", "copy_disjoint")]
private micro copy_words(mut destination: OwnedWords, offset: u64, source: OwnedWords, start: u64, count: u64) -> unit
private micro copy_owned_bytes(start: u64, input: Window, end: u64) -> OwnedBytes {
    let count: u64 = window_length(input)
    if less_word(count as i64, end as i64) { return copy_window(input, end, start) }
    return copy_window(input, start, end)
}
[win64_node_utf8_input(std::text::Utf8Text)]
private micro convert(input: Window) -> Utf8Text {
    let storage: OwnedBytes = copy_owned_bytes(1_u64, input, 4_u64)
    return Utf8Text { storage: storage }
}
private micro inspect(mut view: OwnedBytes, index: u64, stress: bool) -> i64 {
    let count: u64 = view_length(view)
    let first: u8 = load_byte(view, index)
    if stress { churn_15(41_i64) }
    store_byte(view, index, 99_u8)
    let last: u8 = load_byte(view, index)
    if equal_word(last as i64, 99_i64) && equal_word(count as i64, 3_i64) { return first as i64 }
    return 987_i64
}
[export] micro accept(input: Utf8Text, index: i64, stress: bool) -> i64 { return inspect(input.storage, index as u64, stress) }
private micro fixed_length(view: OwnedBytes) -> i64 { return view_length(view) as i64 }
[export] micro copied_length(input: Utf8Text) -> i64 { return fixed_length(input.storage) }
[export] micro just_constructed(input: Utf8Text) -> i64 { return 123_i64 }
private micro checked_index(index: i64) -> u64 {
    if less_word(index, 0_i64) { raise "negative storage index" }
    return index as u64
}
[export] micro checked_byte(input: Utf8Text, index: i64) -> i64 {
    return inspect(input.storage, checked_index(index), false)
}
[export] micro empty_literal() -> i64 {
    let text: Utf8Text = ""
    return fixed_length(text.storage)
}
[export] micro literal_bytes(index: i64, stress: bool) -> i64 {
    let text: Utf8Text = "!中"
    return inspect(text.storage, index as u64, stress)
}
[export] micro literal_with_live_input(input: Utf8Text, index: i64) -> i64 {
    let text: Utf8Text = "!中"
    let from_literal: i64 = inspect(text.storage, index as u64, true)
    let from_input: i64 = inspect(input.storage, index as u64, false)
    return add_word(from_literal, from_input)
}
private micro inspect_words(mut view: OwnedWords, value: i64, count: i64, stress: bool) -> i64 {
    let before: i64 = load_word(view, 0_u64)
    let mut index: i64 = 0_i64
    let mut checksum: i64 = 0_i64
    while less_word(index, count) {
        let offset: u64 = index as u64
        let old: i64 = load_word(view, offset)
        store_word(view, offset, add_word(value, index))
        if stress { churn_15(41_i64) }
        checksum = add_word(checksum, add_word(old, load_word(view, offset)))
        index = add_word(index, 1_i64)
    }
    return add_word(checksum, before)
}
[export] micro words(value: i64, count: i64, stress: bool) -> i64 {
    let view: OwnedWords = allocate_words(count as u64)
    return inspect_words(view, value, count, stress)
}
private micro copy_word_ranges(mut destination: OwnedWords, offset: u64, source: OwnedWords, start: u64, count: u64) {
    copy_words(destination, offset, source, start, count)
}
private micro read_word(view: OwnedWords, index: u64) -> i64 { return load_word(view, index) }
private micro copy_range(offset: i64, start: i64, count: i64, same: bool, index: i64) -> i64 {
    let mut source: OwnedWords = allocate_words(6_u64)
    let seed: i64 = 6000000000_i64
    let initialized: i64 = inspect_words(source, seed, 6_i64, false)
    if same {
        copy_word_ranges(source, offset as u64, source, start as u64, count as u64)
        return read_word(source, index as u64)
    }
    let mut destination: OwnedWords = allocate_words(6_u64)
    copy_word_ranges(destination, offset as u64, source, start as u64, count as u64)
    return read_word(destination, index as u64)
}
[export] micro copy_separate(offset: i64, start: i64, count: i64, index: i64) -> i64 {
    return copy_range(offset, start, count, false, index)
}
[export] micro copy_same(offset: i64, start: i64, count: i64, index: i64) -> i64 {
    return copy_range(offset, start, count, true, index)
}
private micro make_garbage(marker: i64) -> (i64, i64) { return (marker, 17_i64) }
"#;
        let mut bulk_source = String::from(bulk_source);
        bulk_source.push_str("private micro churn_0(marker: i64) { let unused = make_garbage(marker) }\n");
        for depth in 1..=15 {
            let child = depth - 1;
            bulk_source.push_str(&format!("private micro churn_{depth}(marker: i64) {{ churn_{child}(marker); churn_{child}(marker) }}\n"));
        }
        bulk_source.push_str(r#"
class Reservation<T> {}
class RetainedView<T> {}
class CapturedValue { value: i64 }
[runtime("typed-storage/v0", "reserve")]
private micro reserve_typed<T>(capacity: u64) -> Reservation<T>
[runtime("typed-storage/v0", "append")]
private micro append_typed<T>(mut owner: Reservation<T>, index: u64, value: T) -> unit
[runtime("typed-storage/v0", "view")]
private micro keep_typed<T>(owner: Reservation<T>, start: u64, end: u64) -> RetainedView<T>
[runtime("typed-storage/v0", "length")]
private micro typed_length<T>(view: RetainedView<T>) -> u64
[runtime("typed-storage/v0", "truncate")]
private micro truncate_typed<T>(mut owner: Reservation<T>, size: u64) -> unit
[runtime("typed-storage/v0", "load_view")]
private micro read_retained<T>(view: RetainedView<T>, index: u64) -> T
[runtime("typed-storage/v0", "replace_view")]
private micro replace_retained<T>(mut view: RetainedView<T>, index: u64, value: T) -> unit
[runtime("typed-storage/v0", "view_mut")]
private micro keep_writable<T>(mut owner: Reservation<T>, start: u64, end: u64) -> RetainedView<T>
private micro add_typed<T>(mut owner: Reservation<T>, index: u64, value: T) { append_typed(owner, index, value) }
private micro keep_second<T>(owner: Reservation<T>) -> RetainedView<T> { return keep_typed(owner, 1_u64, 2_u64) }
private micro clear_typed<T>(mut owner: Reservation<T>) { truncate_typed(owner, 0_u64) }
private micro retained_count<T>(view: RetainedView<T>) -> i64 { return typed_length(view) as i64 }
private micro keep_words(value: i64) -> RetainedView<i64> {
    let mut owner: Reservation<i64> = reserve_typed::<i64>(9_u64)
    add_typed(owner, 0_u64, 10_i64)
    add_typed(owner, 1_u64, value)
    let view: RetainedView<i64> = second_writable_word(owner)
    clear_typed(owner)
    return view
}
private micro second_writable_word(mut owner: Reservation<i64>) -> RetainedView<i64> { return keep_writable(owner, 1_u64, 2_u64) }
private micro read_kept_word(view: RetainedView<i64>) -> i64 { return read_retained(view, 0_u64) }
private micro replace_kept_word(mut view: RetainedView<i64>, value: i64) { replace_retained(view, 0_u64, value) }
[export] micro retained_word(value: i64, stress: bool) -> i64 {
    let mut view: RetainedView<i64> = keep_words(value)
    let earlier: i64 = read_kept_word(view)
    replace_kept_word(view, add_word(earlier, 6_i64))
    if stress { churn_15(41_i64) }
    return add_word(read_kept_word(view), retained_count(view))
}
private micro get_text(view: RetainedView<utf8>) -> utf8 { return read_retained(view, 0_u64) }
private micro hold_text(text: utf8) -> RetainedView<utf8> {
    let mut reservation: Reservation<utf8> = reserve_typed::<utf8>(2_u64)
    add_typed(reservation, 0_u64, text)
    add_typed(reservation, 1_u64, text)
    return keep_second(reservation)
}
private micro literal_text_view() -> RetainedView<utf8> {
    let text: utf8 = "!中"
    return hold_text(text)
}
[export] micro retained_text(index: i64) -> i64 {
    let view: RetainedView<utf8> = literal_text_view()
    churn_15(41_i64)
    let kept: utf8 = get_text(view)
    return inspect(kept.storage, index as u64, false)
}
structure TextPair { first: utf8, second: utf8 }
[runtime("typed-storage/v0", "reserve")]
private micro reserve_text_pairs(capacity: u64) -> Reservation<TextPair>
[runtime("typed-storage/v0", "append")]
private micro append_text_pair(mut reservation: Reservation<TextPair>, index: u64, value: TextPair) -> unit
[runtime("typed-storage/v0", "view")]
private micro text_pair_view(reservation: Reservation<TextPair>, start: u64, end: u64) -> RetainedView<TextPair>
[runtime("typed-storage/v0", "load")]
private micro load_text_pair(view: RetainedView<TextPair>, index: u64) -> TextPair
private micro add_text_pair(mut owner: Reservation<TextPair>, first: utf8, second: utf8) {
    append_text_pair(owner, 0_u64, TextPair { first: second, second: first })
    append_text_pair(owner, 1_u64, TextPair { first: first, second: second })
}
private micro keep_text_pair(owner: Reservation<TextPair>) -> RetainedView<TextPair> { return text_pair_view(owner, 1_u64, 2_u64) }
private micro get_text_pair(view: RetainedView<TextPair>) -> TextPair { return load_text_pair(view, 0_u64) }
private micro hold_text_pair(first: utf8) -> RetainedView<TextPair> {
    let mut owner: Reservation<TextPair> = reserve_text_pairs(2_u64)
    add_text_pair(owner, first, "!中")
    return keep_text_pair(owner)
}
[export] micro retained_text_pair(input: utf8, index: i64, first: bool) -> i64 {
    let view: RetainedView<TextPair> = hold_text_pair(input)
    churn_15(41_i64)
    let pair: TextPair = get_text_pair(view)
    if first { return inspect(pair.first.storage, index as u64, false) }
    return inspect(pair.second.storage, index as u64, false)
}
structure StoredEntry { cell: CapturedValue, marker: i64 }
[runtime("typed-storage/v0", "reserve")]
private micro reserve_entries(capacity: u64) -> Reservation<StoredEntry>
[runtime("typed-storage/v0", "capacity")]
private micro entry_capacity(reservation: Reservation<StoredEntry>) -> u64
[runtime("typed-storage/v0", "capacity")]
private micro entry_view_capacity(view: RetainedView<StoredEntry>) -> u64
private micro reserved_entries(reservation: Reservation<StoredEntry>) -> u64 { return entry_capacity(reservation) }
private micro reserved_view(view: RetainedView<StoredEntry>) -> u64 { return entry_view_capacity(view) }
[export] micro entry_reservation(count: i64) -> i64 {
    let owner: Reservation<StoredEntry> = reserve_entries(count as u64)
    return reserved_entries(owner) as i64
}
[export] micro invalid_view_capacity() -> i64 {
    return reserved_view(hold_entry(0_i64)) as i64
}
[runtime("typed-storage/v0", "append")]
private micro append_entry(mut reservation: Reservation<StoredEntry>, index: u64, entry: StoredEntry) -> unit
[runtime("typed-storage/v0", "replace")]
private micro replace_entry(mut view: RetainedView<StoredEntry>, index: u64, entry: StoredEntry) -> unit
[runtime("typed-storage/v0", "view_mut")]
private micro view_entries(mut reservation: Reservation<StoredEntry>, start: u64, end: u64) -> RetainedView<StoredEntry>
[runtime("typed-storage/v0", "truncate")]
private micro truncate_entries(mut reservation: Reservation<StoredEntry>, count: u64) -> unit
[runtime("typed-storage/v0", "load")]
private micro load_entry(view: RetainedView<StoredEntry>, index: u64) -> StoredEntry
private micro add_entry(mut reservation: Reservation<StoredEntry>, index: u64, entry: StoredEntry) { append_entry(reservation, index, entry) }
private micro set_entry(mut view: RetainedView<StoredEntry>, entry: StoredEntry) { replace_entry(view, 0_u64, entry) }
private micro keep_entries(mut reservation: Reservation<StoredEntry>) -> RetainedView<StoredEntry> { return view_entries(reservation, 1_u64, 2_u64) }
private micro truncate_all_entries(mut reservation: Reservation<StoredEntry>) { truncate_entries(reservation, 0_u64) }
private micro get_entry(view: RetainedView<StoredEntry>) -> StoredEntry { return load_entry(view, 0_u64) }
[runtime("typed-storage/v0", "append_range")]
private micro append_entries(mut destination: Reservation<StoredEntry>, offset: u64, source: RetainedView<StoredEntry>, start: u64, count: u64) -> unit
private micro append_entry_batch(mut destination: Reservation<StoredEntry>, source: RetainedView<StoredEntry>, count: u64) {
    append_entries(destination, 0_u64, source, 0_u64, count)
}
private micro keep_copied_entries(mut destination: Reservation<StoredEntry>, count: u64) -> RetainedView<StoredEntry> {
    return view_entries(destination, 0_u64, count)
}
private micro copy_entry_window(seed: i64, count: u64) -> RetainedView<StoredEntry> {
    let source: RetainedView<StoredEntry> = hold_entry(seed)
    let mut destination: Reservation<StoredEntry> = reserve_entries(2_u64)
    append_entry_batch(destination, source, count)
    return keep_copied_entries(destination, count)
}
[export] micro copied_entry(seed: i64, count: i64) -> i64 {
    let kept: RetainedView<StoredEntry> = copy_entry_window(seed, count as u64)
    churn_15(41_i64)
    let copy: StoredEntry = get_entry(kept)
    return add_word(copy.marker, copy.cell.value)
}
private micro hold_entry(seed: i64) -> RetainedView<StoredEntry> {
    let cell: CapturedValue = CapturedValue { value: seed }
    let mut item: StoredEntry = StoredEntry { cell: cell, marker: 17_i64 }
    let mut reservation: Reservation<StoredEntry> = reserve_entries(2_u64)
    add_entry(reservation, 0_u64, item)
    add_entry(reservation, 1_u64, item)
    item.marker = 91_i64
    let view: RetainedView<StoredEntry> = keep_entries(reservation)
    truncate_all_entries(reservation)
    return view
}
private micro change_cell(mut cell: CapturedValue, seed: i64) { cell.value = seed }
[export] micro retained_entry(seed: i64, stress: bool) -> i64 {
    let mut view: RetainedView<StoredEntry> = hold_entry(seed)
    if stress { churn_15(41_i64) }
    let mut original: StoredEntry = get_entry(view)
    if equal_word(original.marker, 17_i64) {
        original.marker = 19_i64
        let mut cell: CapturedValue = original.cell
        change_cell(cell, add_word(seed, 1_i64))
        let read: StoredEntry = get_entry(view)
        if equal_word(read.marker, 17_i64) {
            if equal_word(read.cell.value, add_word(seed, 1_i64)) {
                set_entry(view, original)
                original.marker = 93_i64
                if stress { churn_15(39_i64) }
                let stored: StoredEntry = get_entry(view)
                return add_word(stored.marker, stored.cell.value)
            }
        }
    }
    return 0_i64
}
unite StoredChoice {
    [constructor]
    Cell { value: CapturedValue }
    [constructor]
    Marker { value: i64 }
    Absent
}
[runtime("typed-storage/v0", "reserve")]
private micro reserve_choices(capacity: u64) -> Reservation<StoredChoice>
[runtime("typed-storage/v0", "append")]
private micro append_choice(mut owner: Reservation<StoredChoice>, index: u64, value: StoredChoice) -> unit
[runtime("typed-storage/v0", "view_mut")]
private micro view_choices(mut owner: Reservation<StoredChoice>, start: u64, end: u64) -> RetainedView<StoredChoice>
[runtime("typed-storage/v0", "replace")]
private micro replace_choice(mut view: RetainedView<StoredChoice>, index: u64, value: StoredChoice) -> unit
[runtime("typed-storage/v0", "load")]
private micro load_choice(view: RetainedView<StoredChoice>, index: u64) -> StoredChoice
private micro add_choice(mut owner: Reservation<StoredChoice>, index: u64, value: StoredChoice) { append_choice(owner, index, value) }
private micro set_choice(mut view: RetainedView<StoredChoice>, value: StoredChoice) { replace_choice(view, 0_u64, value) }
private micro keep_choice(mut owner: Reservation<StoredChoice>) -> RetainedView<StoredChoice> { return view_choices(owner, 1_u64, 2_u64) }
private micro get_choice(view: RetainedView<StoredChoice>) -> StoredChoice { return load_choice(view, 0_u64) }
private micro hold_choice(seed: i64) -> RetainedView<StoredChoice> {
    let mut owner: Reservation<StoredChoice> = reserve_choices(2_u64)
    add_choice(owner, 0_u64, StoredChoice::Marker { value: 99_i64 })
    let cell: CapturedValue = CapturedValue { value: seed }
    add_choice(owner, 1_u64, StoredChoice::Cell { value: cell })
    return keep_choice(owner)
}
private micro inspect_choice(choice: StoredChoice) -> i64 {
    match choice {
        case Cell(cell): return cell.value
        case Marker(value): return value
        case Absent: return 3_i64
    }
}
[export] micro retained_choice(seed: i64, stress: bool) -> i64 {
    let mut view: RetainedView<StoredChoice> = hold_choice(seed)
    if stress { churn_15(41_i64) }
    let original: StoredChoice = get_choice(view)
    set_choice(view, StoredChoice::Marker { value: 31337_i64 })
    if stress { churn_15(43_i64) }
    let marker: i64 = inspect_choice(get_choice(view))
    if equal_word(marker, 31337_i64) {
        set_choice(view, StoredChoice::Absent)
        if stress { churn_15(47_i64) }
        let absent: i64 = inspect_choice(get_choice(view))
        return add_word(inspect_choice(original), absent)
    }
    return 0_i64
}
unite NestedChoice {
    [constructor]
    Entry { value: StoredEntry }
    [constructor]
    Number { value: i64 }
    Empty
}
structure NestedRecord { choice: NestedChoice, marker: i64 }
[runtime("typed-storage/v0", "insert")]
private micro insert_nested_slot(mut owner: Reservation<NestedRecord>, index: u64, length: u64, value: NestedRecord) -> unit
private micro prepend_nested(mut owner: Reservation<NestedRecord>, value: NestedRecord) {
    insert_nested_slot(owner, 0_u64, 1_u64, value)
}
private micro nested_window(mut owner: Reservation<NestedRecord>) -> RetainedView<NestedRecord> {
    return keep_writable(owner, 0_u64, 1_u64)
}
private micro nested_value(view: RetainedView<NestedRecord>) -> NestedRecord {
    return read_retained(view, 0_u64)
}
private micro replace_nested_record(mut view: RetainedView<NestedRecord>, value: NestedRecord) {
    replace_retained(view, 0_u64, value)
}
private micro remember_nested(seed: i64) -> RetainedView<NestedRecord> {
    let cell: CapturedValue = CapturedValue { value: seed }
    let mut entry: StoredEntry = StoredEntry { cell: cell, marker: 17_i64 }
    let choice: NestedChoice = NestedChoice::Entry { value: entry }
    let original: NestedRecord = NestedRecord { choice: choice, marker: 4_i64 }
    let mut owner: Reservation<NestedRecord> = reserve_typed::<NestedRecord>(2_u64)
    add_typed(owner, 0_u64, NestedRecord { choice: NestedChoice::Number { value: 10_i64 }, marker: 1_i64 })
    prepend_nested(owner, original)
    entry.marker = 99_i64
    return nested_window(owner)
}
private micro nested_score(value: NestedRecord) -> i64 {
    match value.choice {
        case Entry(item): return add_word(add_word(item.marker, item.cell.value), value.marker)
        case Number(number): return add_word(number, value.marker)
        case Empty: return value.marker
    }
}
private micro mutate_nested(value: NestedRecord, seed: i64) {
    match value.choice {
        case Entry(item):
            let mut cell: CapturedValue = item.cell
            change_cell(cell, seed)
        case Number(_): return
        case Empty: return
    }
}
[export] micro retained_nested(seed: i64, stress: bool) -> i64 {
    let mut view: RetainedView<NestedRecord> = remember_nested(seed)
    if stress { churn_15(61_i64) }
    let original: NestedRecord = nested_value(view)
    if equal_word(nested_score(original), add_word(seed, 21_i64)) {
        mutate_nested(original, add_word(seed, 1_i64))
        if equal_word(nested_score(nested_value(view)), add_word(seed, 22_i64)) {
            replace_nested_record(view, NestedRecord { choice: NestedChoice::Number { value: 37_i64 }, marker: 5_i64 })
            if stress { churn_15(67_i64) }
            return add_word(nested_score(original), nested_score(nested_value(view)))
        }
    }
    return 0_i64
}
type Callback = micro() -> i64;
[runtime("typed-storage/v0", "reserve")]
private micro reserve_callbacks(capacity: u64) -> Reservation<Callback>
[runtime("typed-storage/v0", "append")]
private micro append_callback(mut owner: Reservation<Callback>, index: u64, item: Callback) -> unit
[runtime("typed-storage/v0", "truncate")]
private micro truncate_callbacks(mut owner: Reservation<Callback>, count: u64) -> unit
[runtime("typed-storage/v0", "view")]
private micro readonly_callbacks(owner: Reservation<Callback>, start: u64, end: u64) -> RetainedView<Callback>
[runtime("typed-storage/v0", "view_mut")]
private micro writable_callbacks(mut owner: Reservation<Callback>, start: u64, end: u64) -> RetainedView<Callback>
private micro captured(value: i64) -> Callback {
    let cell: CapturedValue = CapturedValue { value: value }
    return micro() -> i64 { return cell.value }
}
private micro append_item(mut owner: Reservation<Callback>, index: u64, value: i64) { append_callback(owner, index, captured(value)) }
private micro truncate_items(mut owner: Reservation<Callback>) { truncate_callbacks(owner, 0_u64) }
private micro left_items(owner: Reservation<Callback>, end: u64) -> RetainedView<Callback> { return readonly_callbacks(owner, 1_u64, end) }
private micro right_items(mut owner: Reservation<Callback>) -> RetainedView<Callback> { return writable_callbacks(owner, 3_u64, 4_u64) }
private micro read_item(view: RetainedView<Callback>) -> i64 {
    let call: Callback = read_retained(view, 0_u64)
    return call()
}
private micro replace_item(mut view: RetainedView<Callback>, value: i64) { replace_retained(view, 0_u64, captured(value)) }
private micro old_items(seed: i64, end: u64) -> (RetainedView<Callback>, RetainedView<Callback>) {
    let mut owner: Reservation<Callback> = reserve_callbacks(4_u64)
    append_item(owner, 0_u64, 101_i64)
    append_item(owner, 1_u64, seed)
    append_item(owner, 2_u64, 103_i64)
    append_item(owner, 3_u64, 104_i64)
    let left: RetainedView<Callback> = left_items(owner, end)
    let right: RetainedView<Callback> = right_items(owner)
    truncate_items(owner)
    owner = reserve_callbacks(10_u64)
    append_item(owner, 0_u64, 105_i64)
    return (left, right)
}
[export] micro retained_callbacks(seed: i64, bad: bool) -> i64 {
    let pair: (RetainedView<Callback>, RetainedView<Callback>) = old_items(seed, 2_u64)
    let mut left: RetainedView<Callback> = pair.0
    let mut right: RetainedView<Callback> = pair.1
    if bad { replace_item(left, 500_i64) }
    churn_15(83_i64)
    if equal_word(read_item(right), 104_i64) {
        replace_item(right, 209_i64)
        return add_word(read_item(left), read_item(right))
    }
    return 901_i64
}
[export] micro invalid_callback_view() -> i64 {
    let pair: (RetainedView<Callback>, RetainedView<Callback>) = old_items(0_i64, 5_u64)
    return read_item(pair.0)
}
"#);
        bulk_source.push_str(r#"
[runtime("fixed-plain-storage/v0", "allocate_zeroed")]
private micro allocate_scalar<T>(count: u64) -> FixedBytes<T>
[runtime("fixed-plain-storage/v0", "load")]
private micro load_scalar<T>(view: FixedBytes<T>, index: u64) -> T
[runtime("fixed-plain-storage/v0", "store")]
private micro store_scalar<T>(mut view: FixedBytes<T>, index: u64, value: T) -> unit
private micro roundtrip_scalar<T>(mut view: FixedBytes<T>, value: T, stress: bool) -> T {
    store_scalar(view, 1_u64, value)
    if stress { churn_15(41_i64) }
    return load_scalar(view, 1_u64)
}
private micro first_scalar<T>(view: FixedBytes<T>) -> T { return load_scalar(view, 0_u64) }
[export] micro scalar_case(kind: i64, stress: bool) -> i64 {
    if equal_word(kind, 0_i64) {
        let flags: FixedBytes<bool> = allocate_scalar::<bool>(2_u64)
        if first_scalar(flags) { return 101_i64 }
        if roundtrip_scalar(flags, true, stress) { return 1_i64 }
        return 102_i64
    }
    if equal_word(kind, 1_i64) {
        let characters: FixedBytes<char> = allocate_scalar::<char>(2_u64)
        if equal_word(first_scalar(characters) as i64, 0_i64) {
            return roundtrip_scalar(characters, 127793_i64 as char, stress) as i64
        }
        return 103_i64
    }
    if equal_word(kind, 2_i64) {
        let scalars: FixedBytes<f32> = allocate_scalar::<f32>(2_u64)
        if equal_word(first_scalar(scalars) as i64, 0_i64) {
            return roundtrip_scalar(scalars, 13_i64 as f32, stress) as i64
        }
        return 104_i64
    }
    let scalars: FixedBytes<f64> = allocate_scalar::<f64>(2_u64)
    if equal_word(first_scalar(scalars) as i64, 0_i64) {
        return roundtrip_scalar(scalars, 4294967297_i64 as f64, stress) as i64
    }
    return 105_i64
}
"#);
        bulk_source.push_str(r#"
structure Fixup { address: u32, length: u32, section: u32 }
[runtime("fixed-plain-storage/v0", "allocate_filled")]
private micro filled_fixups(count: u64, initial: Fixup) -> FixedBytes<Fixup>
private micro load_fixup(view: FixedBytes<Fixup>, index: u64) -> Fixup { return load_scalar(view, index) }
private micro store_fixup(mut view: FixedBytes<Fixup>, index: u64, value: Fixup) { store_scalar(view, index, value) }
[runtime("fixed-plain-storage/v0", "copy_disjoint")]
private micro copy_fixups(mut destination: FixedBytes<Fixup>, offset: u64, source: FixedBytes<Fixup>, start: u64, count: u64) -> unit
private micro copy_adjacent(mut destination: FixedBytes<Fixup>, source: FixedBytes<Fixup>) {
    copy_fixups(destination, 1_u64, source, 0_u64, 2_u64)
}
[export] micro checked_fixup(count: i64, index: i64) -> i64 {
    let initial: Fixup = Fixup { address: 31_u32, length: 17_u32, section: 23_u32 }
    let storage: FixedBytes<Fixup> = filled_fixups(count as u64, initial)
    return load_fixup(storage, index as u64).section as i64
}
[export] micro adjacent_fixups(seed: i64, stress: bool) -> i64 {
    let initial: Fixup = Fixup { address: 31_u32, length: 17_u32, section: 23_u32 }
    let source: FixedBytes<Fixup> = filled_fixups(2_u64, initial)
    let destination: FixedBytes<Fixup> = filled_fixups(3_u64, initial)
    store_fixup(source, 0_u64, Fixup { address: seed as u32, length: 19_u32, section: 4_u32 })
    store_fixup(source, 1_u64, Fixup { address: 11_u32, length: 29_u32, section: 7_u32 })
    copy_adjacent(destination, source)
    let mut copy: Fixup = load_fixup(destination, 1_u64)
    copy.length = 99_u32
    if stress { churn_15(91_i64) }
    if equal_word(copy.length as i64, 99_i64) {} else { return 102_i64 }
    let untouched: Fixup = load_fixup(destination, 0_u64)
    let first: Fixup = load_fixup(destination, 1_u64)
    let second: Fixup = load_fixup(destination, 2_u64)
    if equal_word(untouched.section as i64, 23_i64) {
        if equal_word(first.section as i64, 4_i64) {
            if equal_word(second.section as i64, 7_i64) {
                if equal_word(second.address as i64, 11_i64) {
                    return add_word(first.address as i64, add_word(first.length as i64, second.length as i64))
                }
            }
        }
    }
    return 101_i64
}
"#);
        // One for the call to the allocating copy helper and one for the resulting record.
        let bulk = build(&bulk_source, Some((0, 0, 0, 0, 2))).expect("verified bulk copy to fresh storage");
        let wrong_element = bulk_source.replace(
            "source: RetainedView<StoredEntry>, start: u64, count: u64) -> unit",
            "source: RetainedView<StoredChoice>, start: u64, count: u64) -> unit",
        ).replace("source: RetainedView<StoredEntry>, count: u64)", "source: RetainedView<StoredChoice>, count: u64)")
          .replace("let source: RetainedView<StoredEntry> = hold_entry(seed)", "let source: RetainedView<StoredChoice> = hold_choice(seed)");
        let Err(error) = build(&wrong_element, None) else { panic!("accepted mixed closed element identities") };
        assert!(error.contains("invalid typed storage operation signature"), "{error}");
        let old_body = "let storage: OwnedBytes = copy_owned_bytes(1_u64, input, 4_u64)";
        let handoff = "let storage: OwnedBytes = copy_window(input, 1_u64, 4_u64)";
        let transfer_source = bulk_source.replace("copy_to_fresh_storage", "transfer_to_fresh_storage");
        let transfer = transfer_source.replace(old_body, handoff);
        for (rejected, expected) in [
            (transfer_source, "must consume the constructor's own input grant"),
            (transfer.replace(handoff, &format!("{handoff}\n    let remaining: u64 = window_length(input)")),
                "requires the final use of the input grant"),
            (transfer.replace(handoff, &format!("{handoff}\n    let again: OwnedBytes = copy_window(input, 1_u64, 4_u64)")),
                "requires the final use of the input grant"),
            (transfer.replace(handoff, "let mut storage: OwnedBytes = FixedBytes::<u8> {}\n    let mut step: i64 = 0_i64\n    while less_word(step, 1_i64) {\n        storage = copy_window(input, 1_u64, 4_u64)\n        step = add_word(step, 1_i64)\n    }"),
                "requires the final use of the input grant"),
        ] {
            let Err(error) = build(&rejected, None) else { panic!("accepted a nonexclusive handoff") };
            assert!(error.contains(expected), "expected {expected}: {error}");
        }
        let transfer = build(&transfer, Some((0, 0, 0, 1, 2))).expect("verified final-use transfer to fresh storage");
        for (rejected, reason) in [
            (bulk_source.replace("store_byte(mut view:", "store_byte(view:"), "invalid fixed storage operation signature"),
            (bulk_source.replace("inspect(mut view:", "inspect(view:"), "fixed storage write requires a mutable entry view"),
            (bulk_source.replace("copy_word_ranges(mut destination:", "copy_word_ranges(destination:"), "fixed storage write requires a mutable entry view"),
            (bulk_source.replace("copy_words(destination, offset, source, start, count)", "copy_words(destination, offset, FixedBytes::<i64> {}, start, count)"), "requires the exact entry view"),
            (bulk_source.replace("let call: Callback = read_retained(view, 0_u64)", "let call: Callback = read_retained(RetainedView::<Callback> {}, 0_u64)"), "requires the exact entry holder"),
            (bulk_source.replace("private micro replace_retained<T>(mut view:", "private micro replace_retained<T>(view:"), "invalid typed storage operation signature"),
            (bulk_source.replace("private micro read_retained<T>(view:", "private micro read_retained<T>(mut view:"),
                "invalid typed storage operation signature"),
            (bulk_source.replace("filled_fixups(2_u64, initial)", "allocate_scalar::<Fixup>(2_u64)"), "invalid fixed storage operation signature"),
            (bulk_source.replace("section: u32 }", "section: u32, cell: CapturedValue }")
                .replace("section: 23_u32 }", "section: 23_u32, cell: CapturedValue { value: 0_i64 } }")
                .replace("section: 4_u32 }", "section: 4_u32, cell: CapturedValue { value: 0_i64 } }")
                .replace("section: 7_u32 }", "section: 7_u32, cell: CapturedValue { value: 0_i64 } }"), "fixed storage has no reference-free element binding"),
            (bulk_source.replace("private micro load_entry(view: RetainedView<StoredEntry>, index: u64) -> StoredEntry", "private micro load_entry(view: RetainedView<StoredEntry>, index: u64) -> i64").replace("return load_entry(view, 0_u64)", "return StoredEntry { cell: CapturedValue { value: 0_i64 }, marker: load_entry(view, 0_u64) }"), "invalid typed storage operation signature"),
        ] {
            let Err(error) = build(&rejected, None) else { panic!("accepted {rejected}") };
            assert!(error.contains(reason), "{error}");
        }
        for rejected in [
            bulk_source.replace("copy_window(input,", "copy_window(Window {},"),
            bulk_source.replace("class FixedBytes<T> {}", "class FixedBytes<T> { value: i64 }"),
            bulk_source.replace("load_byte(view, index)", "load_byte(FixedBytes::<u8> {}, index)"),
        ] {
            let Err(error) = build(&rejected, None) else { panic!("accepted {rejected}") };
            assert!(error.contains("constructor's rooted input") || error.contains("invalid rooted byte window operation signature")
            || error.contains("requires the exact entry view"), "{error}");
        }
        for (rejected, expected) in [
            (bulk_source.replace("copy_owned_bytes(start: u64, input: Window", "copy_owned_bytes(start: u64, mut input: Window"), "requires a read-only entry parameter"),
            (bulk_source.replace("window_length(input: Window", "window_length(mut input: Window"), "requires a read-only receiver"),
            (bulk_source.replace("return 123_i64", "let forged = copy_owned_bytes(0_u64, Window {}, 0_u64)\n    return 123_i64"), "requires the caller's exact rooted input"),
        ] {
            let Err(error) = build(&rejected, None) else { panic!("accepted {rejected}") };
            assert!(error.contains(expected), "expected {expected}: {error}");
        }
        let recursive = bulk_source.replace("let storage: OwnedBytes = copy_owned_bytes", "let _unused = empty_literal()\n    let storage: OwnedBytes = copy_owned_bytes");
        let Err(error) = build(&recursive, None) else { panic!("accepted a recursive literal constructor") };
        assert!(error.contains("would invoke the constructor again"), "{error}");
        assert!(error.contains("std::text::convert -> std::text::empty_literal"), "{error}");
        let probe = r#"
const assert = require('node:assert/strict');
const addon = require(process.argv[1]);
for (const [count, index] of [[0n, 0n], [5n, 5n], [5n, -1n], [-1n, 0n]]) {
    assert.throws(() => addon.checkedFixup(count, index), /native runtime .* failed/);
    assert.equal(addon.checkedFixup(5n, 4n), 23n);
}
for (const stress of [false, true]) {
    assert.equal(addon.retainedWord(4294967307n, stress), 4294967314n);
    for (const seed of [73n, 4294967307n, -1n]) {
        assert.equal(addon.adjacentFixups(seed, stress), BigInt.asUintN(32, seed) + 48n);
    }
    for (const seed of [133n, -5000000000n]) {
        assert.equal(addon.retainedEntry(seed, stress), seed + 20n);
        assert.equal(addon.retainedChoice(seed, stress), seed + 3n);
        assert.equal(addon.retainedNested(seed, stress), seed + 64n);
    }
}
for (const capacity of [0n, 1n, 47n]) {
    assert.equal(addon.entryReservation(capacity), capacity);
}
assert.throws(() => addon.invalidViewCapacity(), /native runtime .* failed/);
assert.throws(() => addon.copiedEntry(11n, 2n), /native runtime .* failed/);
assert.equal(addon.copiedEntry(4294967307n, 1n), 4294967324n);
assert.equal(addon.justConstructed('\0中'), 123n);
for (const [index, byte] of Buffer.from('中').entries()) {
    assert.equal(addon.retainedText(BigInt(index)), BigInt(byte));
}
for (const [index, byte] of Buffer.from('\0中').subarray(0, 3).entries()) {
    assert.equal(addon.retainedTextPair('!\0中', BigInt(index), true), BigInt(byte));
}
for (const [index, byte] of Buffer.from('中').entries()) {
    assert.equal(addon.retainedTextPair('!\0中', BigInt(index), false), BigInt(byte));
}
assert.equal(addon.copiedLength('\0中'), 3n);
for (let turn = 0; turn < 256; turn++) {
    assert.throws(() => addon.checkedByte('!中', -1n), /native runtime .* failed/);
    assert.equal(addon.checkedByte('!中', 0n), BigInt(Buffer.from('中')[0]));
}
assert.throws(() => addon.emptyLiteral(), /native runtime .* failed/);
const expectedCombined = BigInt(Buffer.from('🌱')[1]) + BigInt(Buffer.from('中')[0]);
assert.equal(addon.literalWithLiveInput('🌱', 0n), expectedCombined);
for (const seed of [-11000000007n, 41000000009n]) {
    assert.throws(() => addon.invalidCallbackView(), /native runtime .* failed/);
    assert.throws(() => addon.retainedCallbacks(seed, true), /native runtime .* failed/);
    assert.equal(addon.retainedCallbacks(seed, false), seed + 209n);
}
for (const stress of [false, true]) {
    for (const [kind, expected] of [1n, BigInt('🌱'.codePointAt(0)), 13n, 4294967297n].entries()) {
        assert.equal(addon.scalarCase(BigInt(kind), stress), expected);
    }
}
assert.throws(() => addon.words(17n, 0n, false), /native runtime .* failed/);
assert.throws(() => addon.words(17n, -1n, false), /native runtime .* failed/);
for (const value of [-6000000000n, 3000000000n]) {
    assert.equal(addon.words(value, 1000n, false), 1000n * value + 499500n);
    assert.equal(addon.words(value, 3n, true), 3n * value + 3n);
}
for (const same of [false, true]) {
    const copy = same ? addon.copySame : addon.copySeparate;
    for (let i = 0n; i < 6n; i++) {
        const expected = i >= 3n && i < 5n ? 6000000000n + (i - 3n) : same ? 6000000000n + i : 0n;
        assert.equal(copy(3n, 0n, 2n, i), expected);
    }
    assert.equal(copy(6n, 6n, 0n, 4n), same ? 6000000004n : 0n);
    for (const [dest, source, count] of [[5n, 0n, 2n], [0n, 6n, 1n], [-1n, 0n, 0n], [0n, 0n, -1n]]) {
        assert.throws(() => copy(dest, source, count, 0n), /native runtime .* failed/);
    }
}
for (const [dest, source] of [[1n, 0n], [1n, 1n], [0n, 1n]]) {
    assert.throws(() => addon.copySame(dest, source, 2n, 0n), /native runtime .* failed/);
}
for (let turn = 0; turn < 256; turn++) {
    assert.throws(() => addon.accept('', 0n, false), /native runtime .* failed/);
    assert.throws(() => addon.accept('abc', 0n, false), /native runtime .* failed/);
    assert.throws(() => addon.accept('\0中', 3n, false), /native runtime .* failed/);
    for (let index = 0; index < 3; index++) {
        const expected = BigInt(Buffer.from('中')[index]);
        assert.equal(addon.accept('\0中', BigInt(index), false), expected, 'without collection');
        assert.equal(addon.literalBytes(BigInt(index), false), expected, 'a distinct value for each literal evaluation');
        if (turn === 0) {
            assert.equal(addon.accept('\0中', BigInt(index), true), expected, 'with collection');
            assert.equal(addon.literalBytes(BigInt(index), true), expected, 'literal data live across collection');
        }
    }
}
console.log('Fixed 12-byte records: bounded direct copies, adjacent slots and value isolation after collection');
console.log('Managed source storage: host input and literals, checked native reads and writes, live across collection');
"#;
        for (kind, program) in [("bulk-copy", bulk), ("exclusive-transfer", transfer)] {
            let image = assemble_win64_managed_extension_image(&program, &archive, link_tools(), &folder.path().join(kind))
                .expect("build managed byte window image");
            let addon = folder.path().join(format!("{kind}.node"));
            std::fs::write(&addon, image.executable).unwrap();
            let output = std::process::Command::new("node.exe").args(["-e", probe]).arg(addon).output().unwrap();
            assert!(output.status.success(), "{kind}: {}", String::from_utf8_lossy(&output.stderr));
            eprint!("{kind}: {}", String::from_utf8_lossy(&output.stdout));
        }
    }

    #[test]
    fn projection_reports_independent_reachable_refusals_without_an_image() {
        use crate::compiler::emitter::pipeline::lane::build_lane_context_with_private_callables;
        use crate::compiler::hir::{ValkyrieCompiler, lowering::{CompilerSourceFile, CompilerSourceGroup}};
        use crate::compiler::semantic::closure::source_group_closure_for_delivery;
        use compiler_target::{ArtifactContract, TargetRequest};

        let source = r#"namespace app;
using std.primitive;
[c("kernel32", "GetTickCount")] private micro tick() -> i64
[c("kernel32", "GetTickCount64")] private micro tick64() -> i64
[c("kernel32", "GetThreadLocale")] private micro locale() -> i64
private micro unreachable_body() -> i64 { return locale() }
[export] micro first() -> i64 { return tick() }
[export] micro valid() -> i64 { return 42_i64 }
[export] micro second() -> i64 { return tick64() }
"#;
        let groups = [CompilerSourceGroup::from_source_files("app", "app", vec![
            CompilerSourceFile { path: "primitive.v".into(), source: "namespace std.primitive; [primitive(std::primitive::i64)] structure i64 {}".into() },
            CompilerSourceFile { path: "app.v".into(), source: source.into() },
        ], Vec::new()).as_entry()];
        let closure = source_group_closure_for_delivery(&groups, &[], &[], "x86_64", true).unwrap();
        let (program, private, _) = ValkyrieCompiler::default()
            .compile_source_group_closure(&groups, &[], &[], &[], "x86_64", closure).unwrap();
        let (fragment, data) = program.mir_program().linked.fragments.iter().next().unwrap();
        let roots = data.export_names.keys().copied().collect::<Vec<_>>();
        let ctx = build_lane_context_with_private_callables(&program, fragment, &roots, &private).unwrap();
        let target = ResolvedTarget { request: TargetRequest::Node, platform: "x86_64-pc-windows-msvc".parse().unwrap(), contract: ArtifactContract::NodeApi };
        let result = build_extension_input(&ctx, &target, true, None);
        let Err(error) = result else { panic!("rejected bodies must prevent image construction") };
        assert!(error.starts_with("2 reachable callable projections refused"), "{error}");
        let refuses = |field: &str, caller: &str| error.lines().any(|line| line.contains(field) && line.contains(caller));
        assert!(refuses("kernel32::GetTickCount ", "first"), "{error}");
        assert!(refuses("kernel32::GetTickCount64 ", "second"), "{error}");
        assert!(!error.contains("GetThreadLocale"), "{error}");
    }

    fn instance(index: u32) -> ItemInstanceId {
        ItemInstanceId::from_index(index).expect("测试实例身份")
    }

    fn i64_ty() -> SemanticType {
        SemanticType::Integer64 { signed: true }
    }

    fn facts(
        entries: &[(&str, Option<&str>, Vec<SemanticType>, SemanticType)],
    ) -> Vec<HostMethodFacts> {
        entries
            .iter()
            .enumerate()
            .map(|(index, (source, annotation, params, ret))| HostMethodFacts {
                instance: instance(index as u32 + 1),
                source_name: (*source).to_string(),
                annotation: annotation.map(|value| value.to_string()),
                param_types: Some(params.clone()),
                return_type: Some(ret.clone()),
            })
            .collect()
    }

    fn reachable_of(facts: &[HostMethodFacts]) -> Vec<ItemInstanceId> {
        facts.iter().map(|fact| fact.instance).collect()
    }

    fn node_target(platform: X64Platform) -> X64ProductTarget {
        X64ProductTarget::extension(platform, HostModule::Node)
    }

    /// Node 命名合同（宿主合同策略）：无注解时 snake_case 源码名自动 camelCase 投影。
    #[test]
    fn node_extension_projects_snake_case_source_name() {
        let target = node_target(X64Platform::linux_x64());
        let facts = facts(&[("move_zeroes", None, vec![i64_ty()], i64_ty())]);
        let exports =
            project_host_methods(&facts, &target, HostExportNaming::NodeAnnotationFirst, &reachable_of(&facts)).expect("Node 导出面必须闭合");
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].method.name, "moveZeroes", "Node 命名合同 = snake_case 源码名自动 camelCase 投影");
        assert_eq!(exports[0].source_name, "move_zeroes", "导出表必须保留源码名事实");
    }

    /// Node 命名合同：显式 `[export(name=...)]` 注解名优先于自动投影。
    #[test]
    fn node_extension_honors_explicit_export_annotation() {
        let target = node_target(X64Platform::linux_x64());
        let facts = facts(&[("move_zeroes", Some("customRun"), vec![i64_ty()], i64_ty())]);
        let exports =
            project_host_methods(&facts, &target, HostExportNaming::NodeAnnotationFirst, &reachable_of(&facts)).expect("Node 注解导出面必须闭合");
        assert_eq!(exports[0].public_name, "customRun", "Node 命名合同 = 注解名优先");
    }

    /// CPython 命名合同：camelCase 源码名自动 snake_case 投影，显式注解改名被忽略。
    #[test]
    fn cpython_projects_camel_case_source_name_to_snake_case_and_ignores_annotation() {
        let target = X64ProductTarget::cpython_extension(X64Platform::linux_x64(), "math_utils");
        let facts = facts(&[("twoSum", Some("customRun"), vec![i64_ty()], i64_ty())]);
        let exports = project_host_methods(&facts, &target, HostExportNaming::CpythonSnakeCase, &reachable_of(&facts))
            .expect("CPython 导出面必须闭合");
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].method.name, "two_sum", "CPython 命名合同 = camelCase 源码名自动 snake_case 投影");
    }

    /// 投影碰撞（`two_sum` 与 `twoSum` 同落 `two_sum`）在写出前拒绝，不静默覆盖。
    #[test]
    fn cpython_export_projection_collision_is_rejected_before_image() {
        let target = X64ProductTarget::cpython_extension(X64Platform::linux_x64(), "math_utils");
        let facts = facts(&[("two_sum", None, vec![i64_ty()], i64_ty()), ("twoSum", None, vec![i64_ty()], i64_ty())]);
        let error =
            project_host_methods(&facts, &target, HostExportNaming::CpythonSnakeCase, &reachable_of(&facts)).expect_err("投影碰撞必须拒绝");
        assert!(error.contains("two_sum") && error.contains("twoSum"), "错误必须同时列出两处源码名，got: {error}");
    }

    /// Node camelCase 投影碰撞（`foo_bar` 与 `fooBar` 同落 `fooBar`）在写出前拒绝。
    #[test]
    fn node_projection_collision_is_rejected_with_both_source_names() {
        let target = node_target(X64Platform::linux_x64());
        let facts = facts(&[("foo_bar", None, vec![i64_ty()], i64_ty()), ("fooBar", None, vec![i64_ty()], i64_ty())]);
        let error = project_host_methods(&facts, &target, HostExportNaming::NodeAnnotationFirst, &reachable_of(&facts))
            .expect_err("投影碰撞必须写出前拒绝");
        assert!(error.contains("foo_bar") && error.contains("fooBar"), "诊断应同时列出两处源码名，got: {error}");
    }

    /// CPython 的模块名是构建计划已冻结事实：未冻结时 lowering 拒绝，不接收工程名。
    #[test]
    fn cpython_extension_rejects_unfrozen_module_name() {
        // 未冻结 `Cpython(module)` 的 CPython 目标：lowering 只消费冻结事实。
        let target = X64ProductTarget::extension(X64Platform::linux_x64(), HostModule::Python);
        let error = frozen_python_module_name(&target, HostModule::Python).expect_err("未冻结模块名必须拒绝");
        assert!(error.contains("未冻结"), "错误必须指名模块名未冻结，got: {error}");
    }

    /// Node-API 整数参数窗口固定：混合 int/float 签名超出合同，写出前拒绝。
    #[test]
    fn node_extension_rejects_mixed_int_float_parameter() {
        let target = node_target(X64Platform::linux_x64());
        let facts = facts(&[("mix_args", None, vec![i64_ty(), SemanticType::Float64], i64_ty())]);
        let error = project_host_methods(&facts, &target, HostExportNaming::NodeAnnotationFirst, &reachable_of(&facts))
            .expect_err("混合 int/float 签名必须拒绝");
        assert!(error.contains("没有无损宿主载体"), "错误必须指名宿主载体合同，got: {error}");
    }

    /// Windows Node 扩展同样拒绝混合 int/float 签名（Win64 与 SysV64 共用合同）。
    #[test]
    fn windows_node_extension_rejects_mixed_int_float_parameter() {
        let target = node_target(X64Platform::windows_x64());
        let facts = facts(&[("mix_args", None, vec![i64_ty(), SemanticType::Float64], i64_ty())]);
        let error = project_host_methods(&facts, &target, HostExportNaming::NodeAnnotationFirst, &reachable_of(&facts))
            .expect_err("混合 int/float 签名必须拒绝");
        assert!(error.contains("没有无损宿主载体"), "错误必须指名宿主载体合同，got: {error}");
    }

    /// 导出表单一来源：镜像方法名、公开名与源码名同行携带，符号由公开名规约。
    #[test]
    fn projected_export_carries_symbol_with_public_name() {
        let target = node_target(X64Platform::linux_x64());
        let facts = facts(&[("move_zeroes", None, vec![i64_ty()], i64_ty())]);
        let exports = project_host_methods(&facts, &target, HostExportNaming::NodeAnnotationFirst, &reachable_of(&facts)).expect("导出面必须闭合");
        assert_eq!(exports[0].method.symbol, sanitize_symbol(&exports[0].public_name), "镜像符号必须从同一公开名派生");
        assert_eq!(exports[0].instance, instance(1), "导出表条目保留调用方身份");
    }
}
