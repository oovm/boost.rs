//! Python 私有目标派发边界与显式目标计划。
//!
//! 残差程序（[`ResidualProgram`]）先降为 Python 私有、目标无关的显式计划
//! [`PythonTargetPlan`]：计划保留 Python 语义所有权（任意精度整数常量、
//! 真值运算、`and`/`or` 返回操作数、比较链、`print` 副作用序），只把结构化
//! 嵌套表达式线性化为显式槽位、标签与语义操作。随后由目标适配器消费该计划：
//! 当前闭合 OVM `.odin` 目标，动态语义通过语言 provider 符号 `py.*` 在宿主侧
//! 回到同一份 Python 运行时语义。
//!
//! 本模块不引入公共 God IR、Valkyrie 语义类型或跨语言值模型，也不要求其它
//! 语言伪造 Python 类型。计划或目标无法承载的构造一律结构化失败闭合：
//! 类/异常/属性、非 append/pop 方法、非 list/range/string 的 `for` 等残差构造
//! 在计划边界被点名拒绝；超出 OVM `i64` 载体的任意精度整数与 range 步进在目标
//! 适配边界被点名拒绝，不做截断或零值回退。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use compiler_emitter::emitter_backend_vm::{BytecodeEmitter, OvmProgramInput, assemble_ovm_module, encode_odin_function, sanitize_symbol};
use data_binary_odin::{Odin_VERSION, OdinConstant, OdinExport, OdinExportKind, OdinFunction, OdinHeadCode, OdinModuleData, encode_module};
use boost_math::numeric::bigint::BigInteger as BigInt;

use crate::compiler::{
    residual::{
        HirBinaryOp, HirBoolOp, HirCompareOp, HirUnaryOp, ResidualConst, ResidualExpr, ResidualFunction, ResidualProgram, ResidualStmt,
    },
    specialize::{SpecializeFailure, specialize_source},
};

/// Python 目标派发可选的现有目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonTarget {
    /// OVM `.odin` 字节码目标（动态语义走 `py.*` provider）。
    Ovm,
}

/// Python 目标派发产物。
#[derive(Debug, Clone)]
pub enum PythonTargetArtifact {
    /// OVM 模块产物（字节与已验证模块）。
    Ovm(PythonOvmArtifact),
}

/// Python 目标派发失败：结构化点名缺项，不做猜测回退。
#[derive(Debug, Clone, PartialEq)]
pub enum TargetDispatchFailure {
    /// 前端特化失败（解析、子集边界或特化框架约束）。
    Specialize(SpecializeFailure),
    /// 残差构造不在当前目标派发子集内。
    Unsupported {
        /// 构造类别。
        construct: String,
        /// 确切缺项。
        detail: String,
    },
    /// Python 值无法由目标载体精确承载（例如 BigInt 超出 `i64`）。
    Carrier {
        /// 构造类别。
        construct: String,
        /// 确切缺项。
        detail: String,
    },
    /// 残差副作用账本与计划降级产物不一致。
    EffectContract {
        /// 残差程序登记的效应身份（源码序）。
        expected: Vec<String>,
        /// 计划降级实际登记的效应身份（源码序）。
        actual: Vec<String>,
    },
    /// 目标私有输入装配失败。
    Assembly(String),
}

impl std::fmt::Display for TargetDispatchFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Specialize(error) => write!(formatter, "Python 目标派发前特化失败: {error}"),
            Self::Unsupported { construct, detail } => write!(formatter, "Python 目标派发不支持 `{construct}`: {detail}"),
            Self::Carrier { construct, detail } => write!(formatter, "Python 目标载体无法承载 `{construct}`: {detail}"),
            Self::EffectContract { expected, actual } => {
                write!(formatter, "Python 副作用契约不一致：残差账本 {expected:?}，计划账本 {actual:?}")
            }
            Self::Assembly(detail) => write!(formatter, "Python 目标装配失败: {detail}"),
        }
    }
}

impl std::error::Error for TargetDispatchFailure {}

impl From<SpecializeFailure> for TargetDispatchFailure {
    fn from(error: SpecializeFailure) -> Self {
        Self::Specialize(error)
    }
}

/// Python 目标计划常量：保留 Python 标量语义与任意精度整数。
#[derive(Debug, Clone, PartialEq)]
pub enum PythonTargetConst {
    /// `None`。
    None,
    /// 布尔。
    Bool(bool),
    /// 任意精度整数（由具体目标适配器检查载体范围）。
    Int(BigInt),
    /// 浮点。
    Float(f64),
    /// 字符串。
    Str(String),
}

/// Python 私有目标计划中的内建身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonTargetBuiltin {
    /// `len`
    Len,
    /// `bool`
    Bool,
    /// `int`
    Int,
    /// `str`
    Str,
    /// `abs`
    Abs,
    /// `min`
    Min,
    /// `max`
    Max,
}

impl PythonTargetBuiltin {
    pub(crate) fn builtin_name(self) -> &'static str {
        match self {
            Self::Len => "len",
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Str => "str",
            Self::Abs => "abs",
            Self::Min => "min",
            Self::Max => "max",
        }
    }

    fn provider_symbol(self) -> &'static str {
        match self {
            Self::Len => "py.len",
            Self::Bool => "py.bool",
            Self::Int => "py.int",
            Self::Str => "py.str",
            Self::Abs => "py.abs",
            Self::Min => "py.min",
            Self::Max => "py.max",
        }
    }
}

/// Python 私有目标指令：显式槽位、标签与 Python 语义操作。
#[derive(Debug, Clone, PartialEq)]
pub enum PythonTargetOp {
    /// 压入 Python 常量。
    Const(PythonTargetConst),
    /// 读取局部槽。
    Load(u32),
    /// 写入局部槽（弹出栈顶）。
    Store(u32),
    /// 丢弃栈顶值。
    Pop,
    /// Python 二元运算（语义由 python provider 裁决）。
    Binary(HirBinaryOp),
    /// Python 一元运算。
    Unary(HirUnaryOp),
    /// Python 真值判定（返回布尔）。
    Truthy,
    /// Python 比较（返回布尔）。
    Compare(HirCompareOp),
    /// 校验并规范化 `range` 实参为 Python 整数（bool 按整数语义，非整数失败闭合）。
    RangeArgument,
    /// 校验并规范化 `range` 步长：必须为整数且非零。
    RangeStepArgument,
    /// `range` 迭代条件：栈 `[current, stop, step]` → 布尔。
    RangeHasNext,
    /// `range` 步进：栈 `[current, step]` → 下一 `current`（载体溢出失败闭合）。
    RangeNext,
    /// `range(...)` 对象构造：实参已按源码序压栈（1 到 3 个），压入不可变 range 对象。
    RangeNew {
        /// 实参个数（1 到 3）。
        arity: u32,
    },
    /// Python 内建调用：实参已按源码序压栈，结果压栈。
    Builtin {
        /// 内建身份。
        builtin: PythonTargetBuiltin,
        /// 实参个数。
        arity: u32,
    },
    /// 列表字面量：实参已按源码序压栈，构造新列表对象并压栈。
    ListNew {
        /// 元素个数。
        arity: u32,
    },
    /// 列表/字符串下标读取：栈 `[container, index]` → 元素。
    ListLoad,
    /// 列表/字符串切片：栈 `[container, lower, upper, step]`（省略边界为 `None`）→ 新容器。
    ListSlice,
    /// 列表下标写入：栈 `[container, index, value]` → `None`。
    ListStore,
    /// 列表 `append`：栈 `[list, value]` → `None`。
    ListAppend,
    /// 列表 `pop`：栈 `[list]`（默认末位）或 `[list, index]` → 弹出元素。
    ListPop {
        /// 实参个数（1 或 2）。
        arity: u32,
    },
    /// `for` 可迭代对象长度检查：栈 `[iterable]` → 当前长度（list/range/string）；
    /// 其它对象或载体溢出失败闭合。
    ListIterLen,
    /// `for` 迭代项读取：栈 `[iterable, index]` → 当前项（list 按当前槽、range 按
    /// start+index*step、string 按 Unicode 码点）。
    IterItem,
    /// `print` 副作用：实参已按源码序压栈，按空格连接后写入宿主输出。
    Print {
        /// 实参个数。
        arity: u32,
    },
    /// 构造异常实例：栈 `[kind, arg0..argN-1]`（`kind` 为类型名字符串，消息实参按
    /// display 以空格连接）→ 异常实例。
    ExceptionNew {
        /// 消息实参个数（不含类型名）。
        arity: u32,
    },
    /// 异常处理器类型匹配：栈 `[exception, kind]` → bool。
    ExceptionMatch,
    /// 抛出栈顶异常值：写入语言异常通道并置活动标志。
    Throw,
    /// 取出异常通道中的异常值并清空通道。
    ExceptionTake,
    /// 未捕获异常终止：把通道中的异常值交给 `py.throw` 转为宿主错误。
    AbortThrow,
    /// 动态对象构造：栈 `[class_name]` → 新对象。
    ObjectNew,
    /// 动态对象类名：栈 `[object]` → 类名字符串。
    ObjectClass,
    /// 属性读取：栈 `[object, name]` → 属性值。
    AttrGet,
    /// 属性写入：栈 `[object, name, value]` → `None`。
    AttrSet,
    /// 属性缺失错误：栈 `[object, name]` → 宿主错误（不返回）。
    AttrError,
    /// 是否为动态对象：栈 `[value]` → bool。
    IsObject,
    /// 同模块静态函数调用：栈 `[args...]` → 返回值。
    Call {
        /// 计划函数名。
        function: String,
    },
    /// 标签定义。
    Label(u32),
    /// 无条件跳转。
    Jump(u32),
    /// 栈顶为假时跳转。
    JumpIfFalse(u32),
    /// 栈顶为真时跳转。
    JumpIfTrue(u32),
    /// 返回栈顶值。
    Return,
}

/// Python 私有目标函数计划。
#[derive(Debug, Clone, PartialEq)]
pub struct PythonTargetFunction {
    /// 函数名（目标导出身份）。
    pub name: String,
    /// 形参个数（占槽 `0..arity`）。
    pub arity: u32,
    /// 帧槽总数（形参槽 + 局部槽 + 临时槽）。
    pub slots: u32,
    /// 线性化目标指令。
    pub body: Vec<PythonTargetOp>,
}

/// Python 私有目标计划：残差程序到目标层之间的显式私有合同。
#[derive(Debug, Clone, PartialEq)]
pub struct PythonTargetPlan {
    /// 按残差函数表序排列的计划函数。
    pub functions: Vec<PythonTargetFunction>,
    /// 按源码序登记的副作用身份（当前为 `print:<arity>`）。
    pub effects: Vec<String>,
}

/// OVM 目标产物。
#[derive(Debug, Clone)]
pub struct PythonOvmArtifact {
    /// 可直接传给 `OdinVm::load` 的 `.odin` 字节。
    pub bytes: Vec<u8>,
    /// 已通过 OVM 目标装配自检的模块数据。
    pub module: OdinModuleData,
}

/// 语言 provider 必须注册的全部 `py.*` 符号（`odin.host` 下内核未收录，缺席即装载失败）。
pub const PYTHON_PROVIDER_SYMBOLS: &[&str] = &[
    "py.add",
    "py.sub",
    "py.mul",
    "py.div",
    "py.floor_div",
    "py.mod",
    "py.pow",
    "py.neg",
    "py.pos",
    "py.not",
    "py.invert",
    "py.truthy",
    "py.eq",
    "py.ne",
    "py.lt",
    "py.le",
    "py.gt",
    "py.ge",
    "py.is",
    "py.is_not",
    "py.in",
    "py.not_in",
    "py.range_arg",
    "py.range_step_arg",
    "py.range_has_next",
    "py.range_next",
    "py.range_new",
    "py.list_new",
    "py.list_load",
    "py.list_slice",
    "py.list_store",
    "py.list_append",
    "py.list_pop",
    "py.list_iter_len",
    "py.iter_item",
    "py.len",
    "py.bool",
    "py.int",
    "py.str",
    "py.abs",
    "py.min",
    "py.max",
    "py.print",
    "py.exception_new",
    "py.exception_match",
    "py.throw",
    "py.object_new",
    "py.object_class",
    "py.attr_get",
    "py.attr_set",
    "py.attr_error",
    "py.is_object",
];

/// 源码 → 特化 → 目标派发（OVM）。
pub fn specialize_to_ovm(source: &str, module_name: &str) -> Result<PythonOvmArtifact, TargetDispatchFailure> {
    let residual = specialize_source(source)?;
    dispatch_residual_to_ovm(&residual, module_name)
}

/// 残差程序 → Python 私有目标计划 → OVM 产物。
pub fn dispatch_residual_to_ovm(residual: &ResidualProgram, module_name: &str) -> Result<PythonOvmArtifact, TargetDispatchFailure> {
    match dispatch_residual(residual, PythonTarget::Ovm, module_name)? {
        PythonTargetArtifact::Ovm(artifact) => Ok(artifact),
    }
}

/// Python 私有目标派发入口：残差程序 → 显式计划 → 指定现有目标。
pub fn dispatch_residual(
    residual: &ResidualProgram,
    target: PythonTarget,
    module_name: &str,
) -> Result<PythonTargetArtifact, TargetDispatchFailure> {
    let plan = build_target_plan(residual)?;
    match target {
        PythonTarget::Ovm => lower_plan_to_ovm(&plan, module_name).map(PythonTargetArtifact::Ovm),
    }
}

/// 残差程序 → Python 私有目标计划（不触碰任何目标编码）。
pub fn build_target_plan(residual: &ResidualProgram) -> Result<PythonTargetPlan, TargetDispatchFailure> {
    let mut class_methods: BTreeMap<String, BTreeMap<String, (String, usize)>> = BTreeMap::new();
    for class in &residual.classes {
        let mut methods = BTreeMap::new();
        for method in &class.methods {
            methods.insert(method.name.clone(), (format!("{}.{}", class.name, method.name), method.params.len()));
        }
        class_methods.insert(class.name.clone(), methods);
    }
    let mut effects = Vec::new();
    let mut functions = Vec::with_capacity(residual.functions.len());
    for function in &residual.functions {
        functions.push(build_function_plan(function, &class_methods, &mut effects)?);
    }
    for class in &residual.classes {
        for method in &class.methods {
            let mut renamed = method.clone();
            renamed.name = format!("{}.{}", class.name, method.name);
            functions.push(build_function_plan(&renamed, &class_methods, &mut effects)?);
        }
    }
    if effects != residual.effects {
        return Err(TargetDispatchFailure::EffectContract { expected: residual.effects.clone(), actual: effects });
    }
    Ok(PythonTargetPlan { functions, effects })
}

/// Python 私有目标计划 → 现有 OVM 目标私有输入与 `.odin` 字节。
pub fn lower_plan_to_ovm(plan: &PythonTargetPlan, module_name: &str) -> Result<PythonOvmArtifact, TargetDispatchFailure> {
    if plan.functions.is_empty() {
        return Err(unsupported("module", "目标派发至少需要一个函数"));
    }
    let mut constants: Vec<OdinConstant> = Vec::new();
    let mut code: Vec<u8> = Vec::new();
    let mut functions: Vec<OdinFunction> = Vec::new();
    let mut imports: Vec<data_binary_odin::OdinImport> = Vec::new();
    let mut exports: Vec<OdinExport> = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut function_indices: HashMap<String, i32> = HashMap::new();
    for (index, function) in plan.functions.iter().enumerate() {
        let index = i32::try_from(index).map_err(|_| TargetDispatchFailure::Assembly("OVM 函数下标超出 i32".to_string()))?;
        function_indices.insert(function.name.clone(), index);
    }
    for (index, function) in plan.functions.iter().enumerate() {
        if !seen_names.insert(function.name.as_str()) {
            return Err(unsupported("function table", format!("重复函数名 `{}`", function.name)));
        }
        let constants_base =
            i32::try_from(constants.len()).map_err(|_| TargetDispatchFailure::Assembly("OVM 常量池下标超出 i32".to_string()))?;
        let mut emitter = BytecodeEmitter::new(constants_base, &mut imports);
        for operation in &function.body {
            emit_plan_operation(&mut emitter, operation, &function_indices)?;
        }
        let encoded = encode_odin_function(&emitter.instructions).map_err(TargetDispatchFailure::Assembly)?;
        let code_offset = i32::try_from(code.len()).map_err(|_| TargetDispatchFailure::Assembly("OVM 函数体偏移超出 i32".to_string()))?;
        let code_length = i32::try_from(encoded.len()).map_err(|_| TargetDispatchFailure::Assembly("OVM 函数体长度超出 i32".to_string()))?;
        let arity = i32::try_from(function.arity).map_err(|_| TargetDispatchFailure::Assembly("OVM 函数形参个数超出 i32".to_string()))?;
        let local_count = i32::try_from(function.slots.max(function.arity))
            .map_err(|_| TargetDispatchFailure::Assembly("OVM 函数帧槽数超出 i32".to_string()))?;
        code.extend_from_slice(&encoded);
        constants.extend(std::mem::take(&mut emitter.constants));
        let symbol = sanitize_symbol(&function.name);
        functions.push(OdinFunction { name: symbol.clone(), arity, local_count, code_offset, code_length });
        exports.push(OdinExport {
            kind: OdinExportKind::Function,
            symbol_name: symbol,
            function_index: i32::try_from(index).map_err(|_| TargetDispatchFailure::Assembly("OVM 函数下标超出 i32".to_string()))?,
        });
    }
    let module = OdinModuleData {
        version: Odin_VERSION,
        name: module_name.to_string(),
        constants,
        functions,
        imports,
        exports,
        witness_entries: Vec::new(),
        code_bytes: code,
        globals: vec![
            data_binary_odin::OdinGlobal { name: "py.exception.value".to_string(), type_name: "any".to_string() },
            data_binary_odin::OdinGlobal { name: "py.exception.active".to_string(), type_name: "any".to_string() },
        ],
        init_function_indices: Vec::new(),
        layouts: Vec::new(),
    };
    let (module, _abi) = assemble_ovm_module(&OvmProgramInput::new(module, None)).map_err(TargetDispatchFailure::Assembly)?;
    let bytes = encode_module(&module);
    Ok(PythonOvmArtifact { bytes, module })
}

fn emit_plan_operation(
    emitter: &mut BytecodeEmitter<'_>,
    operation: &PythonTargetOp,
    function_indices: &HashMap<String, i32>,
) -> Result<(), TargetDispatchFailure> {
    match operation {
        PythonTargetOp::Const(constant) => match constant {
            PythonTargetConst::None => emitter.emit_const_null(),
            PythonTargetConst::Bool(flag) => emitter.emit_const_bool(*flag),
            PythonTargetConst::Int(value) => {
                let value = value.to_i64().ok_or_else(|| TargetDispatchFailure::Carrier {
                    construct: "integer constant".to_string(),
                    detail: format!("Python 任意精度整数 {value} 超出 OVM i64 载体；拒绝截断、回绕或零值回退"),
                })?;
                emitter.emit_const_i64(value);
            }
            PythonTargetConst::Float(value) => emitter.emit_const_f64(value.to_bits()),
            PythonTargetConst::Str(value) => {
                let index = emitter.intern_string(value);
                emitter.emit_imm1(OdinHeadCode::Constant, index);
            }
        },
        PythonTargetOp::Load(slot) => {
            let slot = i32::try_from(*slot).map_err(|_| TargetDispatchFailure::Assembly("OVM 局部槽下标超出 i32".to_string()))?;
            emitter.emit_imm1(OdinHeadCode::LoadLocal, slot);
        }
        PythonTargetOp::Store(slot) => {
            let slot = i32::try_from(*slot).map_err(|_| TargetDispatchFailure::Assembly("OVM 局部槽下标超出 i32".to_string()))?;
            emitter.emit_imm1(OdinHeadCode::StoreLocal, slot);
        }
        PythonTargetOp::Pop => emitter.emit_plain(OdinHeadCode::Pop),
        PythonTargetOp::Binary(op) => emitter.emit_call_import(binary_symbol(*op), 2),
        PythonTargetOp::Unary(op) => emitter.emit_call_import(unary_symbol(*op), 1),
        PythonTargetOp::Truthy => emitter.emit_call_import("py.truthy", 1),
        PythonTargetOp::Compare(op) => emitter.emit_call_import(compare_symbol(*op), 2),
        PythonTargetOp::RangeArgument => emitter.emit_call_import("py.range_arg", 1),
        PythonTargetOp::RangeStepArgument => emitter.emit_call_import("py.range_step_arg", 1),
        PythonTargetOp::RangeHasNext => emitter.emit_call_import("py.range_has_next", 3),
        PythonTargetOp::RangeNext => emitter.emit_call_import("py.range_next", 2),
        PythonTargetOp::RangeNew { arity } => {
            let arity = i32::try_from(*arity).map_err(|_| TargetDispatchFailure::Assembly("OVM range 实参个数超出 i32".to_string()))?;
            emitter.emit_call_import("py.range_new", arity);
        }
        PythonTargetOp::ListNew { arity } => {
            let arity = i32::try_from(*arity).map_err(|_| TargetDispatchFailure::Assembly("OVM 列表元素个数超出 i32".to_string()))?;
            emitter.emit_call_import("py.list_new", arity);
        }
        PythonTargetOp::ListLoad => emitter.emit_call_import("py.list_load", 2),
        PythonTargetOp::ListSlice => emitter.emit_call_import("py.list_slice", 4),
        PythonTargetOp::ListStore => emitter.emit_call_import("py.list_store", 3),
        PythonTargetOp::ListAppend => emitter.emit_call_import("py.list_append", 2),
        PythonTargetOp::ListPop { arity } => {
            let arity = i32::try_from(*arity).map_err(|_| TargetDispatchFailure::Assembly("OVM list.pop 实参个数超出 i32".to_string()))?;
            emitter.emit_call_import("py.list_pop", arity);
        }
        PythonTargetOp::ListIterLen => emitter.emit_call_import("py.list_iter_len", 1),
        PythonTargetOp::IterItem => emitter.emit_call_import("py.iter_item", 2),
        PythonTargetOp::Builtin { builtin, arity } => {
            let arity = i32::try_from(*arity).map_err(|_| TargetDispatchFailure::Assembly("OVM 内建实参个数超出 i32".to_string()))?;
            emitter.emit_call_import(builtin.provider_symbol(), arity);
        }
        PythonTargetOp::Print { arity } => {
            let arity = i32::try_from(*arity).map_err(|_| TargetDispatchFailure::Assembly("OVM print 实参个数超出 i32".to_string()))?;
            emitter.emit_call_import("py.print", arity);
            emitter.emit_plain(OdinHeadCode::Pop);
        }
        PythonTargetOp::ExceptionNew { arity } => {
            let arity = i32::try_from(*arity)
                .ok()
                .and_then(|count| count.checked_add(1))
                .ok_or_else(|| TargetDispatchFailure::Assembly("OVM 异常实参个数超出 i32".to_string()))?;
            emitter.emit_call_import("py.exception_new", arity);
        }
        PythonTargetOp::ExceptionMatch => emitter.emit_call_import("py.exception_match", 2),
        PythonTargetOp::Throw => {
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_VALUE_GLOBAL);
            emitter.emit_const_bool(true);
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_ACTIVE_GLOBAL);
        }
        PythonTargetOp::ExceptionTake => {
            emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_VALUE_GLOBAL);
            emitter.emit_const_bool(false);
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_ACTIVE_GLOBAL);
            emitter.emit_const_null();
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_VALUE_GLOBAL);
        }
        PythonTargetOp::AbortThrow => {
            emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_VALUE_GLOBAL);
            emitter.emit_const_bool(false);
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_ACTIVE_GLOBAL);
            emitter.emit_const_null();
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_VALUE_GLOBAL);
            emitter.emit_call_import("py.throw", 1);
            emitter.emit_plain(OdinHeadCode::Pop);
            emitter.emit_const_null();
            emitter.emit_plain(OdinHeadCode::Return);
        }
        PythonTargetOp::ObjectNew => emitter.emit_call_import("py.object_new", 1),
        PythonTargetOp::ObjectClass => emitter.emit_call_import("py.object_class", 1),
        PythonTargetOp::AttrGet => emitter.emit_call_import("py.attr_get", 2),
        PythonTargetOp::AttrSet => emitter.emit_call_import("py.attr_set", 3),
        PythonTargetOp::AttrError => {
            emitter.emit_call_import("py.attr_error", 2);
            emitter.emit_plain(OdinHeadCode::Pop);
            emitter.emit_const_null();
            emitter.emit_plain(OdinHeadCode::Return);
        }
        PythonTargetOp::IsObject => emitter.emit_call_import("py.is_object", 1),
        PythonTargetOp::Call { function } => {
            let Some(index) = function_indices.get(function).copied()
            else {
                return Err(unsupported("function call", format!("被调函数 `{function}` 不在当前计划函数表")));
            };
            emitter.emit_imm1(OdinHeadCode::CallStatic, index);
        }
        PythonTargetOp::Label(label) => emitter.emit_label(*label),
        PythonTargetOp::Jump(label) => emitter.emit_jump_to_label(OdinHeadCode::Jump, *label),
        PythonTargetOp::JumpIfFalse(label) => emitter.emit_jump_to_label(OdinHeadCode::JumpIfFalse, *label),
        PythonTargetOp::JumpIfTrue(label) => emitter.emit_jump_to_label(OdinHeadCode::JumpIfTrue, *label),
        PythonTargetOp::Return => emitter.emit_plain(OdinHeadCode::Return),
    }
    Ok(())
}

fn binary_symbol(op: HirBinaryOp) -> &'static str {
    match op {
        HirBinaryOp::Add => "py.add",
        HirBinaryOp::Sub => "py.sub",
        HirBinaryOp::Mult => "py.mul",
        HirBinaryOp::Div => "py.div",
        HirBinaryOp::FloorDiv => "py.floor_div",
        HirBinaryOp::Mod => "py.mod",
        HirBinaryOp::Pow => "py.pow",
    }
}

fn unary_symbol(op: HirUnaryOp) -> &'static str {
    match op {
        HirUnaryOp::Neg => "py.neg",
        HirUnaryOp::Pos => "py.pos",
        HirUnaryOp::Not => "py.not",
        HirUnaryOp::Invert => "py.invert",
    }
}

fn compare_symbol(op: HirCompareOp) -> &'static str {
    match op {
        HirCompareOp::Eq => "py.eq",
        HirCompareOp::NotEq => "py.ne",
        HirCompareOp::Lt => "py.lt",
        HirCompareOp::LtE => "py.le",
        HirCompareOp::Gt => "py.gt",
        HirCompareOp::GtE => "py.ge",
        HirCompareOp::Is => "py.is",
        HirCompareOp::IsNot => "py.is_not",
        HirCompareOp::In => "py.in",
        HirCompareOp::NotIn => "py.not_in",
    }
}

fn unsupported(construct: impl Into<String>, detail: impl Into<String>) -> TargetDispatchFailure {
    TargetDispatchFailure::Unsupported { construct: construct.into(), detail: detail.into() }
}

/// 语言私有异常通道全局槽（值槽 + 活动标志槽）。
const EXCEPTION_VALUE_GLOBAL: i32 = 0;
const EXCEPTION_ACTIVE_GLOBAL: i32 = 1;

type ClassMethodTable = BTreeMap<String, BTreeMap<String, (String, usize)>>;

fn build_function_plan(
    function: &ResidualFunction,
    class_methods: &ClassMethodTable,
    effects: &mut Vec<String>,
) -> Result<PythonTargetFunction, TargetDispatchFailure> {
    if function.arity != function.params.len() {
        return Err(unsupported(
            "function signature",
            format!("函数 `{}` 声明 arity={}，但形参表有 {} 项", function.name, function.arity, function.params.len()),
        ));
    }
    let mut builder = PlanBuilder {
        slots: HashMap::new(),
        next_slot: 0,
        next_label: 0,
        operations: Vec::new(),
        loops: Vec::new(),
        try_frames: Vec::new(),
        current_exception_slots: Vec::new(),
        throw_exit_label: 0,
        class_methods,
        effects,
    };
    for parameter in &function.params {
        if builder.slots.contains_key(parameter) {
            return Err(unsupported("function signature", format!("函数 `{}` 形参 `{parameter}` 重名", function.name)));
        }
        builder.slots.insert(parameter.clone(), builder.next_slot);
        builder.next_slot = builder.next_slot.checked_add(1).ok_or_else(|| unsupported("frame slots", "形参槽数量溢出"))?;
    }
    builder.throw_exit_label = builder.new_label()?;
    builder.lower_statements(&function.body)?;
    builder.operations.push(PythonTargetOp::Const(PythonTargetConst::None));
    builder.operations.push(PythonTargetOp::Return);
    builder.operations.push(PythonTargetOp::Label(builder.throw_exit_label));
    builder.operations.push(PythonTargetOp::AbortThrow);
    Ok(PythonTargetFunction { name: function.name.clone(), arity: function.arity as u32, slots: builder.next_slot, body: builder.operations })
}

/// 当前循环帧：break/continue 标签与进入循环时的 try 帧深度。
#[derive(Debug, Clone, Copy)]
struct LoopFrame {
    break_label: u32,
    continue_label: u32,
    try_depth: usize,
}

/// 当前活动 try 帧：处理器分派、finally 出口与异常重抛槽。
#[derive(Debug, Clone, Copy)]
struct PlanTryFrame {
    dispatch_label: Option<u32>,
    catch_enabled: bool,
    finally_label: Option<u32>,
    rethrow_slot: Option<u32>,
}

struct PlanBuilder<'a> {
    slots: HashMap<String, u32>,
    next_slot: u32,
    next_label: u32,
    operations: Vec<PythonTargetOp>,
    /// 当前循环帧，内层在末尾。
    loops: Vec<LoopFrame>,
    /// 当前活动 try 帧，内层在末尾。
    try_frames: Vec<PlanTryFrame>,
    /// 处理器体内当前可被裸 `raise` 重抛的异常槽，内层在末尾。
    current_exception_slots: Vec<u32>,
    /// 未捕获异常统一出口标签。
    throw_exit_label: u32,
    /// 类名 → 方法名 → `(计划函数名, 形参个数)`（含 `self`）。
    class_methods: &'a ClassMethodTable,
    effects: &'a mut Vec<String>,
}

impl PlanBuilder<'_> {
    fn new_label(&mut self) -> Result<u32, TargetDispatchFailure> {
        let label = self.next_label;
        self.next_label = self.next_label.checked_add(1).ok_or_else(|| unsupported("target labels", "目标标签编号溢出"))?;
        Ok(label)
    }

    fn alloc_temp(&mut self) -> Result<u32, TargetDispatchFailure> {
        let slot = self.next_slot;
        self.next_slot = self.next_slot.checked_add(1).ok_or_else(|| unsupported("frame slots", "目标帧槽数量溢出"))?;
        Ok(slot)
    }

    fn local_slot(&mut self, name: &str) -> Result<u32, TargetDispatchFailure> {
        if let Some(slot) = self.slots.get(name) {
            return Ok(*slot);
        }
        let slot = self.alloc_temp()?;
        self.slots.insert(name.to_string(), slot);
        Ok(slot)
    }

    fn lower_statements(&mut self, statements: &[ResidualStmt]) -> Result<(), TargetDispatchFailure> {
        for statement in statements {
            self.lower_statement(statement)?;
        }
        Ok(())
    }

    fn lower_statement(&mut self, statement: &ResidualStmt) -> Result<(), TargetDispatchFailure> {
        match statement {
            ResidualStmt::Assign { name, value } => {
                self.lower_expr(value)?;
                let slot = self.local_slot(name)?;
                self.operations.push(PythonTargetOp::Store(slot));
                Ok(())
            }
            ResidualStmt::Expr(expression) => {
                self.lower_expr(expression)?;
                self.operations.push(PythonTargetOp::Pop);
                Ok(())
            }
            ResidualStmt::Print(args) => {
                for arg in args {
                    self.lower_expr(arg)?;
                }
                let arity = u32::try_from(args.len()).map_err(|_| unsupported("print", "print 实参个数溢出 u32"))?;
                self.operations.push(PythonTargetOp::Print { arity });
                self.effects.push(format!("print:{arity}"));
                Ok(())
            }
            ResidualStmt::If { test, body, orelse } => {
                let else_label = self.new_label()?;
                let end_label = self.new_label()?;
                self.lower_expr(test)?;
                self.operations.push(PythonTargetOp::Truthy);
                self.operations.push(PythonTargetOp::JumpIfFalse(else_label));
                self.lower_statements(body)?;
                self.operations.push(PythonTargetOp::Jump(end_label));
                self.operations.push(PythonTargetOp::Label(else_label));
                self.lower_statements(orelse)?;
                self.operations.push(PythonTargetOp::Label(end_label));
                Ok(())
            }
            ResidualStmt::While { test, body } => {
                let loop_label = self.new_label()?;
                let end_label = self.new_label()?;
                self.operations.push(PythonTargetOp::Label(loop_label));
                self.lower_expr(test)?;
                self.operations.push(PythonTargetOp::Truthy);
                self.operations.push(PythonTargetOp::JumpIfFalse(end_label));
                self.loops.push(LoopFrame { break_label: end_label, continue_label: loop_label, try_depth: self.try_frames.len() });
                let lowered = self.lower_statements(body);
                self.loops.pop();
                lowered?;
                self.operations.push(PythonTargetOp::Jump(loop_label));
                self.operations.push(PythonTargetOp::Label(end_label));
                Ok(())
            }
            ResidualStmt::Break => self.lower_loop_jump(true, "break"),
            ResidualStmt::Continue => self.lower_loop_jump(false, "continue"),
            ResidualStmt::Return(expression) => {
                if self.try_frames.iter().any(|frame| frame.finally_label.is_some()) {
                    return Err(unsupported("return", "`try`/`finally` 内的 `return` 尚未进入当前目标派发子集"));
                }
                match expression {
                    Some(expression) => self.lower_expr(expression)?,
                    None => self.operations.push(PythonTargetOp::Const(PythonTargetConst::None)),
                }
                self.operations.push(PythonTargetOp::Return);
                Ok(())
            }
            ResidualStmt::For { target, iter, body } => match iter {
                ResidualExpr::Builtin { name, .. } if name == "range" => self.lower_for_range(target, iter, body),
                ResidualExpr::Const(ResidualConst::Str(_)) => self.lower_for_list(target, iter, body),
                ResidualExpr::Const(_)
                | ResidualExpr::Builtin { .. }
                | ResidualExpr::Construct { .. }
                | ResidualExpr::Exception { .. }
                | ResidualExpr::ExceptionType(_) => {
                    Err(unsupported("for", "`for` 迭代当前支持 list、range 与 string；标量常量/其它内建不可迭代"))
                }
                _ => self.lower_for_list(target, iter, body),
            },
            ResidualStmt::Try { body, handlers, orelse, finalbody } => self.lower_try(body, handlers, orelse, finalbody),
            ResidualStmt::Raise(expression) => self.lower_raise(expression.as_ref()),
            ResidualStmt::SubscriptAssign { value, container, index } => {
                self.lower_expr(value)?;
                let temp = self.alloc_temp()?;
                self.operations.push(PythonTargetOp::Store(temp));
                self.lower_expr(container)?;
                self.lower_expr(index)?;
                self.operations.push(PythonTargetOp::Load(temp));
                self.operations.push(PythonTargetOp::ListStore);
                self.operations.push(PythonTargetOp::Pop);
                Ok(())
            }
            ResidualStmt::AttributeAssign { value, object, attr } => {
                self.lower_expr(object)?;
                let object_slot = self.alloc_temp()?;
                self.operations.push(PythonTargetOp::Store(object_slot));
                self.lower_expr(value)?;
                let value_slot = self.alloc_temp()?;
                self.operations.push(PythonTargetOp::Store(value_slot));
                self.operations.push(PythonTargetOp::Load(object_slot));
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(attr.clone())));
                self.operations.push(PythonTargetOp::Load(value_slot));
                self.operations.push(PythonTargetOp::AttrSet);
                self.operations.push(PythonTargetOp::Pop);
                Ok(())
            }
        }
    }

    fn lower_for_range(&mut self, target: &str, iter: &ResidualExpr, body: &[ResidualStmt]) -> Result<(), TargetDispatchFailure> {
        let ResidualExpr::Builtin { name, args } = iter
        else {
            return Err(unsupported("for", "`for` 迭代仅在当前目标派发子集中支持 `range(...)`"));
        };
        if name != "range" {
            return Err(unsupported("for", format!("`for` 迭代仅支持 `range(...)`，得到内建 `{name}`")));
        }
        if args.is_empty() || args.len() > 3 {
            return Err(unsupported("range", format!("`range` 期望 1 到 3 个实参，得到 {}", args.len())));
        }
        // Python 先按源码序求值全部 range 实参，再在调用内校验/规范化；
        // 这里先求值并存入隐藏槽，再做类型与步长检查，保持求值顺序与副作用顺序。
        let mut raw_slots = Vec::with_capacity(args.len());
        for arg in args {
            self.lower_expr(arg)?;
            let slot = self.alloc_temp()?;
            self.operations.push(PythonTargetOp::Store(slot));
            raw_slots.push(slot);
        }
        let current = self.alloc_temp()?;
        let stop = self.alloc_temp()?;
        let step = self.alloc_temp()?;
        match raw_slots.as_slice() {
            [only_stop] => {
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Int(BigInt::from(0u64))));
                self.operations.push(PythonTargetOp::Store(current));
                self.operations.push(PythonTargetOp::Load(*only_stop));
                self.operations.push(PythonTargetOp::RangeArgument);
                self.operations.push(PythonTargetOp::Store(stop));
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Int(BigInt::from(1u64))));
                self.operations.push(PythonTargetOp::Store(step));
            }
            [start, only_stop] => {
                self.operations.push(PythonTargetOp::Load(*start));
                self.operations.push(PythonTargetOp::RangeArgument);
                self.operations.push(PythonTargetOp::Store(current));
                self.operations.push(PythonTargetOp::Load(*only_stop));
                self.operations.push(PythonTargetOp::RangeArgument);
                self.operations.push(PythonTargetOp::Store(stop));
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Int(BigInt::from(1u64))));
                self.operations.push(PythonTargetOp::Store(step));
            }
            [start, only_stop, only_step] => {
                self.operations.push(PythonTargetOp::Load(*start));
                self.operations.push(PythonTargetOp::RangeArgument);
                self.operations.push(PythonTargetOp::Store(current));
                self.operations.push(PythonTargetOp::Load(*only_stop));
                self.operations.push(PythonTargetOp::RangeArgument);
                self.operations.push(PythonTargetOp::Store(stop));
                self.operations.push(PythonTargetOp::Load(*only_step));
                self.operations.push(PythonTargetOp::RangeStepArgument);
                self.operations.push(PythonTargetOp::Store(step));
            }
            _ => unreachable!("range 实参个数已校验为 1..=3"),
        }
        let target_slot = self.local_slot(target)?;
        let loop_label = self.new_label()?;
        let continue_label = self.new_label()?;
        let end_label = self.new_label()?;
        self.operations.push(PythonTargetOp::Label(loop_label));
        self.operations.push(PythonTargetOp::Load(current));
        self.operations.push(PythonTargetOp::Load(stop));
        self.operations.push(PythonTargetOp::Load(step));
        self.operations.push(PythonTargetOp::RangeHasNext);
        self.operations.push(PythonTargetOp::JumpIfFalse(end_label));
        self.operations.push(PythonTargetOp::Load(current));
        self.operations.push(PythonTargetOp::Store(target_slot));
        self.loops.push(LoopFrame { break_label: end_label, continue_label, try_depth: self.try_frames.len() });
        let lowered = self.lower_statements(body);
        self.loops.pop();
        lowered?;
        self.operations.push(PythonTargetOp::Label(continue_label));
        self.operations.push(PythonTargetOp::Load(current));
        self.operations.push(PythonTargetOp::Load(step));
        self.operations.push(PythonTargetOp::RangeNext);
        self.operations.push(PythonTargetOp::Store(current));
        self.operations.push(PythonTargetOp::Jump(loop_label));
        self.operations.push(PythonTargetOp::Label(end_label));
        Ok(())
    }

    fn lower_for_list(&mut self, target: &str, iter: &ResidualExpr, body: &[ResidualStmt]) -> Result<(), TargetDispatchFailure> {
        self.lower_expr(iter)?;
        let list_slot = self.alloc_temp()?;
        self.operations.push(PythonTargetOp::Store(list_slot));
        let index_slot = self.alloc_temp()?;
        self.operations.push(PythonTargetOp::Const(PythonTargetConst::Int(BigInt::from(0u64))));
        self.operations.push(PythonTargetOp::Store(index_slot));
        let target_slot = self.local_slot(target)?;
        let loop_label = self.new_label()?;
        let end_label = self.new_label()?;
        self.operations.push(PythonTargetOp::Label(loop_label));
        self.operations.push(PythonTargetOp::Load(index_slot));
        self.operations.push(PythonTargetOp::Load(list_slot));
        self.operations.push(PythonTargetOp::ListIterLen);
        self.operations.push(PythonTargetOp::Compare(HirCompareOp::Lt));
        self.operations.push(PythonTargetOp::JumpIfFalse(end_label));
        self.operations.push(PythonTargetOp::Load(list_slot));
        self.operations.push(PythonTargetOp::Load(index_slot));
        self.operations.push(PythonTargetOp::IterItem);
        self.operations.push(PythonTargetOp::Store(target_slot));
        // 与解释器 PythonIterator 一致：取到元素后先推进下标，再执行循环体，
        // 因而循环体对同一列表的增删/重绑在下一轮按解释器语义生效；range/string
        // 按索引惰性读取且按 Unicode 码点切分。
        self.operations.push(PythonTargetOp::Load(index_slot));
        self.operations.push(PythonTargetOp::Const(PythonTargetConst::Int(BigInt::from(1u64))));
        self.operations.push(PythonTargetOp::Binary(HirBinaryOp::Add));
        self.operations.push(PythonTargetOp::Store(index_slot));
        self.loops.push(LoopFrame { break_label: end_label, continue_label: loop_label, try_depth: self.try_frames.len() });
        let lowered = self.lower_statements(body);
        self.loops.pop();
        lowered?;
        self.operations.push(PythonTargetOp::Jump(loop_label));
        self.operations.push(PythonTargetOp::Label(end_label));
        Ok(())
    }

    fn lower_loop_jump(&mut self, is_break: bool, construct: &str) -> Result<(), TargetDispatchFailure> {
        let Some(loop_frame) = self.loops.last().copied()
        else {
            return Err(unsupported(construct, format!("`{construct}` 不在当前循环内")));
        };
        if self.try_frames[loop_frame.try_depth..].iter().any(|frame| frame.finally_label.is_some()) {
            return Err(unsupported(construct, format!("跨越 `finally` 的 `{construct}` 尚未进入当前目标派发子集")));
        }
        self.operations
            .push(PythonTargetOp::Jump(if is_break { loop_frame.break_label } else { loop_frame.continue_label }));
        Ok(())
    }

    /// 异常转移：异常已在语言异常通道中活动，按活动 try 帧决定处理器分派、finally 或函数出口。
    fn transfer_throw(&mut self) -> Result<(), TargetDispatchFailure> {
        for frame in self.try_frames.iter().rev().copied() {
            if frame.catch_enabled
                && let Some(label) = frame.dispatch_label
            {
                self.operations.push(PythonTargetOp::Jump(label));
                return Ok(());
            }
            if let Some(label) = frame.finally_label {
                let slot = frame.rethrow_slot.expect("finally 帧必有重抛槽");
                self.operations.push(PythonTargetOp::ExceptionTake);
                self.operations.push(PythonTargetOp::Store(slot));
                self.operations.push(PythonTargetOp::Jump(label));
                return Ok(());
            }
        }
        self.operations.push(PythonTargetOp::Jump(self.throw_exit_label));
        Ok(())
    }

    /// try 体/处理器/else 正常完成后的出口：经 finally 或直接跳到 after。
    fn emit_normal_exit(&mut self, finally_label: Option<u32>, rethrow_slot: Option<u32>, after_label: u32) {
        if let (Some(label), Some(slot)) = (finally_label, rethrow_slot) {
            self.operations.push(PythonTargetOp::Const(PythonTargetConst::None));
            self.operations.push(PythonTargetOp::Store(slot));
            self.operations.push(PythonTargetOp::Jump(label));
        }
        else {
            self.operations.push(PythonTargetOp::Jump(after_label));
        }
    }

    fn lower_raise(&mut self, expression: Option<&ResidualExpr>) -> Result<(), TargetDispatchFailure> {
        match expression {
            Some(ResidualExpr::Exception { kind, args }) => {
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(kind.clone())));
                for arg in args {
                    self.lower_expr(arg)?;
                }
                let arity = u32::try_from(args.len()).map_err(|_| unsupported("raise", "异常消息实参个数溢出 u32"))?;
                self.operations.push(PythonTargetOp::ExceptionNew { arity });
            }
            Some(ResidualExpr::ExceptionType(kind)) => {
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(kind.clone())));
                self.operations.push(PythonTargetOp::ExceptionNew { arity: 0 });
            }
            Some(expression) => self.lower_expr(expression)?,
            None => {
                let Some(slot) = self.current_exception_slots.last().copied()
                else {
                    return Err(unsupported("raise", "裸 `raise` 不在异常处理器内"));
                };
                self.operations.push(PythonTargetOp::Load(slot));
            }
        }
        self.operations.push(PythonTargetOp::Throw);
        self.transfer_throw()
    }

    /// try/except/else/finally 的目标控制流：显式 `raise` 经异常通道在处理器/finally/出口间转移。
    fn lower_try(
        &mut self,
        body: &[ResidualStmt],
        handlers: &[crate::compiler::residual::ResidualExcept],
        orelse: &[ResidualStmt],
        finalbody: &[ResidualStmt],
    ) -> Result<(), TargetDispatchFailure> {
        let has_finally = !finalbody.is_empty();
        let dispatch_label = if handlers.is_empty() { None } else { Some(self.new_label()?) };
        let finally_label = if has_finally { Some(self.new_label()?) } else { None };
        let after_label = self.new_label()?;
        let rethrow_slot = if has_finally { Some(self.alloc_temp()?) } else { None };
        let exc_slot = if handlers.is_empty() { None } else { Some(self.alloc_temp()?) };
        self.try_frames.push(PlanTryFrame {
            dispatch_label,
            catch_enabled: !handlers.is_empty(),
            finally_label,
            rethrow_slot,
        });
        self.lower_statements(body)?;
        // 进入 else 后本帧处理器不再捕获异常；else 内的异常仍需经过本帧 finally。
        if let Some(frame) = self.try_frames.last_mut() {
            frame.catch_enabled = false;
        }
        self.lower_statements(orelse)?;
        self.emit_normal_exit(finally_label, rethrow_slot, after_label);
        if let Some(dispatch_label) = dispatch_label {
            let exc_slot = exc_slot.expect("处理器分派必有异常槽");
            self.operations.push(PythonTargetOp::Label(dispatch_label));
            self.operations.push(PythonTargetOp::ExceptionTake);
            self.operations.push(PythonTargetOp::Store(exc_slot));
            for handler in handlers {
                let next_label = self.new_label()?;
                if let Some(type_name) = &handler.type_name {
                    self.operations.push(PythonTargetOp::Load(exc_slot));
                    self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(type_name.clone())));
                    self.operations.push(PythonTargetOp::ExceptionMatch);
                    self.operations.push(PythonTargetOp::JumpIfFalse(next_label));
                }
                if let Some(name) = &handler.name {
                    let slot = self.local_slot(name)?;
                    self.operations.push(PythonTargetOp::Load(exc_slot));
                    self.operations.push(PythonTargetOp::Store(slot));
                }
                self.current_exception_slots.push(exc_slot);
                let lowered = self.lower_statements(&handler.body);
                self.current_exception_slots.pop();
                lowered?;
                self.emit_normal_exit(finally_label, rethrow_slot, after_label);
                self.operations.push(PythonTargetOp::Label(next_label));
            }
            // 没有处理器匹配：异常重新进入通道（若有 finally 先经完成记录槽）。
            if let Some(finally_label) = finally_label {
                let slot = rethrow_slot.expect("finally 帧必有重抛槽");
                self.operations.push(PythonTargetOp::Load(exc_slot));
                self.operations.push(PythonTargetOp::Store(slot));
                self.operations.push(PythonTargetOp::Jump(finally_label));
            }
            else {
                self.operations.push(PythonTargetOp::Load(exc_slot));
                self.operations.push(PythonTargetOp::Throw);
                self.transfer_throw()?;
            }
        }
        self.try_frames.pop();
        if let Some(finally_label) = finally_label {
            let slot = rethrow_slot.expect("finally 帧必有重抛槽");
            self.operations.push(PythonTargetOp::Label(finally_label));
            self.lower_statements(finalbody)?;
            self.operations.push(PythonTargetOp::Load(slot));
            self.operations.push(PythonTargetOp::Const(PythonTargetConst::None));
            self.operations.push(PythonTargetOp::Compare(HirCompareOp::Eq));
            self.operations.push(PythonTargetOp::JumpIfTrue(after_label));
            self.operations.push(PythonTargetOp::Load(slot));
            self.operations.push(PythonTargetOp::Throw);
            self.transfer_throw()?;
        }
        self.operations.push(PythonTargetOp::Label(after_label));
        Ok(())
    }

    fn lower_expr(&mut self, expression: &ResidualExpr) -> Result<(), TargetDispatchFailure> {
        match expression {
            ResidualExpr::Const(constant) => {
                let constant = match constant {
                    ResidualConst::None => PythonTargetConst::None,
                    ResidualConst::Bool(flag) => PythonTargetConst::Bool(*flag),
                    ResidualConst::Int(value) => PythonTargetConst::Int(value.clone()),
                    ResidualConst::Float(value) => PythonTargetConst::Float(*value),
                    ResidualConst::Str(value) => PythonTargetConst::Str(value.clone()),
                };
                self.operations.push(PythonTargetOp::Const(constant));
                Ok(())
            }
            ResidualExpr::Load(name) => {
                let Some(slot) = self.slots.get(name).copied()
                else {
                    return Err(unsupported("identifier", format!("局部 `{name}` 未在目标计划中绑定")));
                };
                self.operations.push(PythonTargetOp::Load(slot));
                Ok(())
            }
            ResidualExpr::Binary { op, left, right } => {
                self.lower_expr(left)?;
                self.lower_expr(right)?;
                self.operations.push(PythonTargetOp::Binary(*op));
                Ok(())
            }
            ResidualExpr::Unary { op, operand } => {
                self.lower_expr(operand)?;
                self.operations.push(PythonTargetOp::Unary(*op));
                Ok(())
            }
            ResidualExpr::BoolOp { op, values } => self.lower_bool_op(*op, values),
            ResidualExpr::Compare { left, ops, comparators } => self.lower_compare(left, ops, comparators),
            ResidualExpr::List(elements) => {
                for element in elements {
                    self.lower_expr(element)?;
                }
                let arity = u32::try_from(elements.len()).map_err(|_| unsupported("list", "列表元素个数溢出 u32"))?;
                self.operations.push(PythonTargetOp::ListNew { arity });
                Ok(())
            }
            ResidualExpr::Subscript { value, index } => {
                self.lower_expr(value)?;
                self.lower_expr(index)?;
                self.operations.push(PythonTargetOp::ListLoad);
                Ok(())
            }
            ResidualExpr::SliceSubscript { value, lower, upper, step } => {
                self.lower_expr(value)?;
                for bound in [lower, upper, step] {
                    match bound {
                        Some(bound) => self.lower_expr(bound)?,
                        None => self.operations.push(PythonTargetOp::Const(PythonTargetConst::None)),
                    }
                }
                self.operations.push(PythonTargetOp::ListSlice);
                Ok(())
            }
            ResidualExpr::Builtin { name, args } => self.lower_builtin(name, args),
            ResidualExpr::MethodCall { receiver, method, args } => self.lower_method_call(receiver, method, args),
            ResidualExpr::Attribute { value, attr } => {
                self.lower_expr(value)?;
                self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(attr.clone())));
                self.operations.push(PythonTargetOp::AttrGet);
                Ok(())
            }
            ResidualExpr::Call { function, args } => {
                for arg in args {
                    self.lower_expr(arg)?;
                }
                self.operations.push(PythonTargetOp::Call { function: function.clone() });
                Ok(())
            }
            ResidualExpr::Construct { class, args } => self.lower_construct(class, args),
            ResidualExpr::Exception { kind, .. } => {
                Err(unsupported("exception construction", format!("异常 `{kind}` 构造尚未进入当前目标派发子集")))
            }
            ResidualExpr::ExceptionType(kind) => Err(unsupported("exception type", format!("异常类型 `{kind}` 尚未进入当前目标派发子集"))),
        }
    }

    /// 类构造：先按源码序求值实参，再分配对象并调用 `__init__`。
    fn lower_construct(&mut self, class: &str, args: &[ResidualExpr]) -> Result<(), TargetDispatchFailure> {
        let Some(methods) = self.class_methods.get(class)
        else {
            return Err(unsupported("class construction", format!("类 `{class}` 不在当前计划类表")));
        };
        let mut arg_slots = Vec::with_capacity(args.len());
        for arg in args {
            self.lower_expr(arg)?;
            let slot = self.alloc_temp()?;
            self.operations.push(PythonTargetOp::Store(slot));
            arg_slots.push(slot);
        }
        self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(class.to_string())));
        self.operations.push(PythonTargetOp::ObjectNew);
        let object_slot = self.alloc_temp()?;
        self.operations.push(PythonTargetOp::Store(object_slot));
        if let Some((init_name, arity)) = methods.get("__init__") {
            if *arity != args.len() + 1 {
                return Err(unsupported(
                    "class construction",
                    format!("`{class}.__init__` 声明 arity={arity}，与实参个数 {} 不符", args.len()),
                ));
            }
            self.operations.push(PythonTargetOp::Load(object_slot));
            for slot in &arg_slots {
                self.operations.push(PythonTargetOp::Load(*slot));
            }
            self.operations.push(PythonTargetOp::Call { function: init_name.clone() });
            self.operations.push(PythonTargetOp::Pop);
        }
        self.operations.push(PythonTargetOp::Load(object_slot));
        Ok(())
    }

    /// 方法调用：接收者与实参各求值一次；动态对象按类名分派到类方法，列表走语言私有列表操作。
    fn lower_method_call(&mut self, receiver: &ResidualExpr, method: &str, args: &[ResidualExpr]) -> Result<(), TargetDispatchFailure> {
        let mut candidates: Vec<(String, String, usize)> = Vec::new();
        for (class_name, methods) in self.class_methods {
            if let Some((function, arity)) = methods.get(method) {
                candidates.push((class_name.clone(), function.clone(), *arity));
            }
        }
        let list_append = method == "append" && args.len() == 1;
        let list_pop = method == "pop" && args.len() <= 1;
        if candidates.is_empty() && !list_append && !list_pop {
            return Err(unsupported("method call", format!("方法 `.{method}` 残差尚未进入当前目标派发子集")));
        }
        for (class_name, _, arity) in &candidates {
            if *arity != args.len() + 1 {
                return Err(unsupported(
                    "method call",
                    format!("方法 `{class_name}.{method}` 声明 arity={arity}，与实参个数 {} 不符", args.len()),
                ));
            }
        }
        self.lower_expr(receiver)?;
        let receiver_slot = self.alloc_temp()?;
        self.operations.push(PythonTargetOp::Store(receiver_slot));
        let mut arg_slots = Vec::with_capacity(args.len());
        for arg in args {
            self.lower_expr(arg)?;
            let slot = self.alloc_temp()?;
            self.operations.push(PythonTargetOp::Store(slot));
            arg_slots.push(slot);
        }
        let list_label = self.new_label()?;
        let end_label = self.new_label()?;
        self.operations.push(PythonTargetOp::Load(receiver_slot));
        self.operations.push(PythonTargetOp::IsObject);
        self.operations.push(PythonTargetOp::JumpIfFalse(list_label));
        for (class_name, function, _) in &candidates {
            let next_label = self.new_label()?;
            self.operations.push(PythonTargetOp::Load(receiver_slot));
            self.operations.push(PythonTargetOp::ObjectClass);
            self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(class_name.clone())));
            self.operations.push(PythonTargetOp::Compare(HirCompareOp::Eq));
            self.operations.push(PythonTargetOp::JumpIfFalse(next_label));
            self.operations.push(PythonTargetOp::Load(receiver_slot));
            for slot in &arg_slots {
                self.operations.push(PythonTargetOp::Load(*slot));
            }
            self.operations.push(PythonTargetOp::Call { function: function.clone() });
            self.operations.push(PythonTargetOp::Jump(end_label));
            self.operations.push(PythonTargetOp::Label(next_label));
        }
        // 动态对象没有声明该方法：交给 provider 以 AttributeError 失败闭合。
        self.operations.push(PythonTargetOp::Load(receiver_slot));
        self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(method.to_string())));
        self.operations.push(PythonTargetOp::AttrError);
        self.operations.push(PythonTargetOp::Label(list_label));
        if list_append {
            self.operations.push(PythonTargetOp::Load(receiver_slot));
            self.operations.push(PythonTargetOp::Load(arg_slots[0]));
            self.operations.push(PythonTargetOp::ListAppend);
        }
        else if list_pop {
            self.operations.push(PythonTargetOp::Load(receiver_slot));
            for slot in &arg_slots {
                self.operations.push(PythonTargetOp::Load(*slot));
            }
            let arity = u32::try_from(1 + args.len()).map_err(|_| unsupported("method call", "list.pop 实参个数溢出 u32"))?;
            self.operations.push(PythonTargetOp::ListPop { arity });
        }
        else {
            self.operations.push(PythonTargetOp::Load(receiver_slot));
            self.operations.push(PythonTargetOp::Const(PythonTargetConst::Str(method.to_string())));
            self.operations.push(PythonTargetOp::AttrError);
        }
        self.operations.push(PythonTargetOp::Label(end_label));
        Ok(())
    }

    fn lower_builtin(&mut self, name: &str, args: &[ResidualExpr]) -> Result<(), TargetDispatchFailure> {
        let (builtin, arity_ok) = match name {
            "len" => (PythonTargetBuiltin::Len, args.len() == 1),
            "bool" => (PythonTargetBuiltin::Bool, args.len() <= 1),
            "int" => (PythonTargetBuiltin::Int, args.len() <= 1),
            "str" => (PythonTargetBuiltin::Str, args.len() <= 1),
            "abs" => (PythonTargetBuiltin::Abs, args.len() == 1),
            "min" => (PythonTargetBuiltin::Min, args.len() >= 2),
            "max" => (PythonTargetBuiltin::Max, args.len() >= 2),
            "range" => {
                if args.is_empty() || args.len() > 3 {
                    return Err(unsupported("range", format!("`range` 期望 1 到 3 个实参，得到 {}", args.len())));
                }
                for arg in args {
                    self.lower_expr(arg)?;
                }
                let arity = u32::try_from(args.len()).map_err(|_| unsupported("range", "range 实参个数溢出 u32"))?;
                self.operations.push(PythonTargetOp::RangeNew { arity });
                return Ok(());
            }
            other => return Err(unsupported("builtin call", format!("内建 `{other}` 残差尚未进入当前目标派发子集"))),
        };
        if !arity_ok {
            return Err(unsupported("builtin call", format!("内建 `{name}` 实参个数 {} 不在当前目标派发子集", args.len())));
        }
        for arg in args {
            self.lower_expr(arg)?;
        }
        let arity = u32::try_from(args.len()).map_err(|_| unsupported("builtin call", "内建实参个数溢出 u32"))?;
        self.operations.push(PythonTargetOp::Builtin { builtin, arity });
        Ok(())
    }

    fn lower_bool_op(&mut self, op: HirBoolOp, values: &[ResidualExpr]) -> Result<(), TargetDispatchFailure> {
        let Some((first, rest)) = values.split_first()
        else {
            return Err(unsupported("bool op", "`and`/`or` 残差没有操作数"));
        };
        if rest.is_empty() {
            return self.lower_expr(first);
        }
        let temp = self.alloc_temp()?;
        self.lower_expr(first)?;
        self.operations.push(PythonTargetOp::Store(temp));
        let end_label = self.new_label()?;
        for value in rest {
            self.operations.push(PythonTargetOp::Load(temp));
            self.operations.push(PythonTargetOp::Truthy);
            self.operations.push(match op {
                HirBoolOp::And => PythonTargetOp::JumpIfFalse(end_label),
                HirBoolOp::Or => PythonTargetOp::JumpIfTrue(end_label),
            });
            self.lower_expr(value)?;
            self.operations.push(PythonTargetOp::Store(temp));
        }
        self.operations.push(PythonTargetOp::Label(end_label));
        self.operations.push(PythonTargetOp::Load(temp));
        Ok(())
    }

    fn lower_compare(&mut self, left: &ResidualExpr, ops: &[HirCompareOp], comparators: &[ResidualExpr]) -> Result<(), TargetDispatchFailure> {
        if ops.len() != comparators.len() {
            return Err(unsupported("compare", format!("比较链运算符 {} 个与比较对象 {} 个不一致", ops.len(), comparators.len())));
        }
        if ops.is_empty() {
            self.operations.push(PythonTargetOp::Const(PythonTargetConst::Bool(true)));
            return Ok(());
        }
        let previous = self.alloc_temp()?;
        let right = self.alloc_temp()?;
        let false_label = self.new_label()?;
        let end_label = self.new_label()?;
        self.lower_expr(left)?;
        self.operations.push(PythonTargetOp::Store(previous));
        for (op, comparator) in ops.iter().zip(comparators) {
            self.lower_expr(comparator)?;
            self.operations.push(PythonTargetOp::Store(right));
            self.operations.push(PythonTargetOp::Load(previous));
            self.operations.push(PythonTargetOp::Load(right));
            self.operations.push(PythonTargetOp::Compare(*op));
            self.operations.push(PythonTargetOp::JumpIfFalse(false_label));
            self.operations.push(PythonTargetOp::Load(right));
            self.operations.push(PythonTargetOp::Store(previous));
        }
        self.operations.push(PythonTargetOp::Const(PythonTargetConst::Bool(true)));
        self.operations.push(PythonTargetOp::Jump(end_label));
        self.operations.push(PythonTargetOp::Label(false_label));
        self.operations.push(PythonTargetOp::Const(PythonTargetConst::Bool(false)));
        self.operations.push(PythonTargetOp::Label(end_label));
        Ok(())
    }
}
