use std::collections::{BTreeMap, BTreeSet};

use crate::compiler::{
    hir::{
        is_nullable_type, is_option_apply_type, is_result_apply_type,
        lowering::{
            HirError,
            errors::{ControlFlowOp, LoopJumpOperation, PropagateProtocol, RequiredContext},
        },
        nullable_payload_type,
    },
    semantic::control_flow::{ControlFlowContext, TryScopeData},
    types::{
        Identifier, NamePath,
        hir::{
            HirBlock, HirExpr, HirExprKind, HirFunction, HirLiteral, HirMatchArm, HirModule, HirPattern, HirStatement, HirStatementKind,
            HirTextEncoding, ValkyrieType,
        },
    },
};

use compiler_types::{DiagnosticSource, DiagnosticSpan};

use super::{control_flow_source, expr_diagnostic_span};

/// 局部绑定的声明面事实：类型 + 可变性 + 体内赋值是否应被拒绝。
///
/// mutability 只在 HIR 声明面（`let` / `let mut` / 形参 / pattern `mut`）登记一次，
/// 下游校验只消费这份事实，不得从名字或调用点重新推断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBinding {
    /// 绑定的静态类型事实。
    pub ty: ValkyrieType,
    /// 声明面是否可变（`let mut`、`mut` 形参、pattern `mut` / `pin mut`）。
    pub is_mutable: bool,
    /// 体内赋值是否应被拒绝：不可变 `let` 且带初始化时，赋值是对已绑定值的改值。
    /// 形参（规范对重绑定沉默）与无初始化 `let`（延迟初始化，首次赋值即绑定）为 false。
    pub rejects_assignment: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HirValidationState {
    pub current_function: Option<String>,
    pub in_guard: bool,
    pub self_type_stack: Vec<ValkyrieType>,
    pub return_type_stack: Vec<ValkyrieType>,
    pub local_scopes: Vec<BTreeMap<String, LocalBinding>>,
    /// Unified loop / try / case chain / catch / generator / async scope tracking.
    pub control_flow: ControlFlowContext,
    /// 本模块内已冻结为声明身份的数值 primitive（`std/primitive` 的 `structure`）。
    /// 只有这份声明事实能判定「期望类型是数值」；不得改成对调用点写的类型名做特判。
    pub numeric_declarations: BTreeSet<compiler_types::ItemId>,
    /// `std::primitive::bool` 的声明身份；字面量与注解 `bool` 的 `Boolean` 形态与之等价。
    pub boolean_declarations: BTreeSet<compiler_types::ItemId>,
    /// 本模块内已冻结为声明身份的文本 primitive（`std::text` 的 `utf8`/`utf16`/`text` 载体）。
    /// 值是该身份的编码家族；只有这份声明事实能判定「期望类型是文本」与「哪一族编码」。
    pub text_declarations: BTreeMap<compiler_types::ItemId, HirTextEncoding>,
    /// 本模块及导入声明中冻结的字段身份 → 声明类型；字段访问的静态类型只读这份事实。
    pub field_declarations: BTreeMap<compiler_types::FieldId, ValkyrieType>,
}

/// 模块内（含导入语义导出与子模块）已注册 `FieldId` 的字段类型表。
pub fn field_declarations_in_module(module: &HirModule) -> BTreeMap<compiler_types::FieldId, ValkyrieType> {
    fn collect(module: &HirModule, out: &mut BTreeMap<compiler_types::FieldId, ValkyrieType>) {
        let structs = module.structs.iter().chain(module.imported_semantic_exports.iter().flat_map(|export| export.structs.iter()));
        for item in structs {
            for field in &item.fields {
                if let Some(id) = field.id {
                    out.insert(id, field.ty.clone());
                }
            }
        }
        let enums = module.enums.iter().chain(module.imported_semantic_exports.iter().flat_map(|export| export.enums.iter()));
        for item in enums {
            for variant in &item.variants {
                for field in &variant.fields {
                    if let Some(id) = field.id {
                        out.insert(id, field.ty.clone());
                    }
                }
            }
        }
        for submodule in &module.submodules {
            collect(submodule, out);
        }
    }
    let mut declarations = BTreeMap::new();
    collect(module, &mut declarations);
    declarations
}

pub type LoopValidationContext = crate::compiler::semantic::control_flow::LoopScopeData;

/// 模块内数值 primitive 的声明身份集合（含子模块与导入语义导出的 `structure`）。
///
/// 判定口径复用 `type_relation` 既有的数值名集合，喂进去的是**声明名**；
/// 调用点写的类型名不参与判定。
pub fn numeric_declarations_in_module(module: &HirModule) -> BTreeSet<compiler_types::ItemId> {
    fn collect(module: &HirModule, out: &mut BTreeSet<compiler_types::ItemId>) {
        let structs = module.structs.iter().chain(module.imported_semantic_exports.iter().flat_map(|export| export.structs.iter()));
        for item in structs {
            // 数值身份只来自声明的 `[primitive]` 冻结身份，不按短名猜。
            if let Some(identity) = item.primitive_identity.as_deref()
                && identity.builtin_type().is_some_and(|ty| crate::compiler::hir::type_relation::is_numeric_type_name_of(&ty))
                && let Some(declaration) = item.constructor_declaration
            {
                out.insert(declaration);
            }
        }
        for submodule in &module.submodules {
            collect(submodule, out);
        }
    }
    let mut declarations = BTreeSet::new();
    collect(module, &mut declarations);
    declarations
}

/// 模块内 `bool` primitive 的声明身份集合。
pub fn boolean_declarations_in_module(module: &HirModule) -> BTreeSet<compiler_types::ItemId> {
    fn collect(module: &HirModule, out: &mut BTreeSet<compiler_types::ItemId>) {
        let structs = module.structs.iter().chain(module.imported_semantic_exports.iter().flat_map(|export| export.structs.iter()));
        for item in structs {
            if item.name.as_str() == "bool" {
                if let Some(declaration) = item.constructor_declaration {
                    out.insert(declaration);
                }
            }
        }
        for submodule in &module.submodules {
            collect(submodule, out);
        }
    }
    let mut declarations = BTreeSet::new();
    collect(module, &mut declarations);
    declarations
}

/// 模块内文本 primitive 的声明身份集合（`utf8`/`utf16`/`text` 载体）。
///
/// 编码身份只认声明携带的 `[primitive("std::text::…")]` 自举注解（声明级
/// `text_carrier_identity`，不进入类型身份），与 HIR `is_text_formal` 共用
/// `text_carrier` 映射，不按声明名或调用点拼写判定。
pub fn text_declarations_in_module(module: &HirModule) -> BTreeMap<compiler_types::ItemId, HirTextEncoding> {
    fn collect(module: &HirModule, out: &mut BTreeMap<compiler_types::ItemId, HirTextEncoding>) {
        let structs = module.structs.iter().chain(module.imported_semantic_exports.iter().flat_map(|export| export.structs.iter()));
        for item in structs {
            let Some(family) = item.text_carrier_identity.as_deref()
            else {
                continue;
            };
            if let Some(declaration) = item.constructor_declaration {
                out.insert(declaration, family.encoding());
            }
        }
        for submodule in &module.submodules {
            collect(submodule, out);
        }
    }
    let mut declarations = BTreeMap::new();
    collect(module, &mut declarations);
    declarations
}

pub fn validation_state(
    numeric_declarations: &BTreeSet<compiler_types::ItemId>,
    boolean_declarations: &BTreeSet<compiler_types::ItemId>,
    text_declarations: &BTreeMap<compiler_types::ItemId, HirTextEncoding>,
    field_declarations: &BTreeMap<compiler_types::FieldId, ValkyrieType>,
) -> HirValidationState {
    HirValidationState {
        numeric_declarations: numeric_declarations.clone(),
        boolean_declarations: boolean_declarations.clone(),
        text_declarations: text_declarations.clone(),
        field_declarations: field_declarations.clone(),
        ..Default::default()
    }
}
