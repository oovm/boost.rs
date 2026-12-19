//! TS × OVM 第一投影适配器：残差 IR → OVM LIR → `.odin` 字节。
//!
//! 本层只做**纯结构映射**：每个目标无关残差操作（[`crate::residual`]）映射到
//! 对应的 OVM 头码或 `odin.host` 宿主导入，不含任何已知值求解、TS 语义裁决
//! 或 AST 遍历。语义决策全部在语言侧完成：静态可判定的在特化期结算进残差，
//! 动态不可判定的走内核未收录的 `ts.*` provider 符号——provider 缺席即装载
//! 失败（失败闭合）。

use compiler_emitter::emitter_backend_vm::{assemble_ovm_module, encode_odin_function, sanitize_symbol, BytecodeEmitter, OvmProgramInput};
use data_binary_odin::{
    encode_module, OdinConstant, OdinExport, OdinExportKind, OdinFunction, OdinGlobal, OdinHeadCode, OdinImport, OdinLayout, OdinModuleData,
    Odin_VERSION,
};
use language_typescript_ir::Program;

use crate::hir;
use crate::mir;
use crate::residual::{ResidualConst, ResidualOp, ResidualProgram};
use crate::runtime::provider::{TS_FUNCTION_LAYOUT_ENV_FIELD, TS_FUNCTION_LAYOUT_FIELD, TS_UNDEFINED_LAYOUT_FIELD};
use crate::specialize::{self, SpecializeFailure};

/// 语言 provider 必须注册的全部 `ts.*` 符号（内核未收录，缺席即装载失败）。
pub const TS_PROVIDER_SYMBOLS: &[&str] = &[
    "ts.add",
    "ts.truthy",
    "ts.typeof",
    "ts.strictEqual",
    "ts.looseEqual",
    "ts.num_to_string",
    "ts.log",
    "ts.undefined",
    "ts.get",
    "ts.set",
    "ts.function",
    "ts.closure",
    "ts.closure_env",
    "ts.function_index",
    "ts.module_begin",
    "ts.module_get",
    "ts.module_set",
    "ts.throw",
];

/// OVM 模块保留全局槽：语言私有异常通道（值槽 + 活动标志槽）。
const EXCEPTION_VALUE_GLOBAL: i32 = 0;
const EXCEPTION_ACTIVE_GLOBAL: i32 = 1;

/// 第一投影产物。
#[derive(Debug, Clone)]
pub struct OvmArtifact {
    /// `.odin` 字节。
    pub bytes: Vec<u8>,
    /// 模块数据（验证入口）。
    pub module: OdinModuleData,
    /// 布局下标 → 冻结字段名（按名字排序）。宿主构造 guest 对象时使用。
    pub layout_fields: Vec<Vec<String>>,
}

/// 程序 → `.odin` 的第一投影管线：AST → HIR → MIR → 残差 → LIR。
pub fn specialize_to_odin(program: &Program, module_name: &str) -> Result<OvmArtifact, SpecializeFailure> {
    let hir = hir::lower(program);
    let mir = mir::lower(&hir);
    let residual = specialize::specialize(&mir)?;
    to_odin(&residual, module_name)
}

/// 残差程序 → `.odin` 产物：残差操作到 OVM LIR 的结构映射。
pub fn to_odin(residual: &ResidualProgram, module_name: &str) -> Result<OvmArtifact, SpecializeFailure> {
    let mut imports: Vec<OdinImport> = Vec::new();
    let mut constants: Vec<OdinConstant> = Vec::new();
    let mut code: Vec<u8> = Vec::new();
    let mut functions: Vec<OdinFunction> = Vec::new();
    let mut exports: Vec<OdinExport> = Vec::new();
    let mut exported_indices: Vec<(usize, String, u32, bool)> = Vec::new();
    let mut init_indices: Vec<(usize, String)> = Vec::new();
    for (index, function) in residual.functions.iter().enumerate() {
        let constants_base = constants.len() as i32;
        let mut emitter = BytecodeEmitter::new(constants_base, &mut imports);
        for operation in &function.body {
            emit_operation(&mut emitter, operation);
        }
        let encoded = encode_odin_function(&emitter.instructions)
            .map_err(|error| SpecializeFailure::Unsupported { construct: "OVM LIR 编码".to_string(), detail: error })?;
        debug_assert_eq!(functions.len(), index);
        let code_offset = code.len() as i32;
        code.extend_from_slice(&encoded);
        constants.extend(std::mem::take(&mut emitter.constants));
        // 闭包函数的隐藏环境形参计入目标 arity（可见实参末尾的闭包环境槽）。
        let frame_arity = function.arity + u32::from(function.closure);
        functions.push(OdinFunction {
            name: sanitize_symbol(&function.name),
            arity: frame_arity as i32,
            local_count: function.slots.max(frame_arity) as i32,
            code_offset,
            code_length: encoded.len() as i32,
        });
        if function.exported {
            exported_indices.push((index, function.name.clone(), function.arity, function.closure));
        }
        if function.init {
            init_indices.push((index, function.name.clone()));
        }
    }
    // 宿主边界包装：导出函数调用内部函数后检查语言异常通道，未处理异常在此转为宿主可见错误。
    for (index, name, arity, closure) in exported_indices {
        let constants_base = constants.len() as i32;
        let mut emitter = BytecodeEmitter::new(constants_base, &mut imports);
        let module_constant = (residual.module_globals > 0).then(|| emitter.intern_string(module_name));
        if let Some(module_constant) = module_constant {
            emit_module_globals_load(&mut emitter, module_constant, residual.module_globals);
        }
        for slot in 0..arity {
            emitter.emit_imm1(OdinHeadCode::LoadLocal, slot as i32);
        }
        if closure {
            emitter.emit_const_null();
        }
        emitter.emit_imm1(OdinHeadCode::CallStatic, index as i32);
        if let Some(module_constant) = module_constant {
            emit_module_globals_save(&mut emitter, module_constant, residual.module_globals);
        }
        emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_ACTIVE_GLOBAL);
        let ok_label = emitter.alloc_label();
        emitter.emit_jump_to_label(OdinHeadCode::JumpIfFalse, ok_label);
        emitter.emit_plain(OdinHeadCode::Pop);
        emit_abort_active_exception(&mut emitter);
        emitter.emit_label(ok_label);
        emitter.emit_plain(OdinHeadCode::Return);
        let encoded = encode_odin_function(&emitter.instructions)
            .map_err(|error| SpecializeFailure::Unsupported { construct: "OVM 导出边界编码".to_string(), detail: error })?;
        let wrapper_index = functions.len() as i32;
        let code_offset = code.len() as i32;
        code.extend_from_slice(&encoded);
        constants.extend(std::mem::take(&mut emitter.constants));
        functions.push(OdinFunction {
            name: sanitize_symbol(&format!("$export${name}")),
            arity: arity as i32,
            local_count: arity as i32,
            code_offset,
            code_length: encoded.len() as i32,
        });
        exports.push(OdinExport { kind: OdinExportKind::Function, symbol_name: sanitize_symbol(&name), function_index: wrapper_index });
    }
    // 模块初始化边界：每个 VM 实例按模块名只执行一次顶层投影，未捕获异常在初始化阶段 fail-closed。
    let mut init_function_indices: Vec<i32> = Vec::new();
    for (index, name) in init_indices {
        let constants_base = constants.len() as i32;
        let mut emitter = BytecodeEmitter::new(constants_base, &mut imports);
        let module_constant = emitter.intern_string(module_name);
        emitter.emit_imm1(OdinHeadCode::Constant, module_constant);
        emitter.emit_call_import("ts.module_begin", 1);
        let skip_label = emitter.alloc_label();
        emitter.emit_jump_to_label(OdinHeadCode::JumpIfFalse, skip_label);
        emit_module_globals_initialize(&mut emitter, residual.module_globals);
        emitter.emit_imm1(OdinHeadCode::CallStatic, index as i32);
        emit_module_globals_save(&mut emitter, module_constant, residual.module_globals);
        emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_ACTIVE_GLOBAL);
        let ok_label = emitter.alloc_label();
        emitter.emit_jump_to_label(OdinHeadCode::JumpIfFalse, ok_label);
        emitter.emit_plain(OdinHeadCode::Pop);
        emit_abort_active_exception(&mut emitter);
        emitter.emit_label(ok_label);
        emitter.emit_plain(OdinHeadCode::Return);
        emitter.emit_label(skip_label);
        emitter.emit_const_null();
        emitter.emit_plain(OdinHeadCode::Return);
        let encoded = encode_odin_function(&emitter.instructions)
            .map_err(|error| SpecializeFailure::Unsupported { construct: "OVM 模块初始化编码".to_string(), detail: error })?;
        let wrapper_index = functions.len() as i32;
        let code_offset = code.len() as i32;
        code.extend_from_slice(&encoded);
        constants.extend(std::mem::take(&mut emitter.constants));
        functions.push(OdinFunction {
            name: sanitize_symbol(&format!("$init${name}")),
            arity: 0,
            local_count: 0,
            code_offset,
            code_length: encoded.len() as i32,
        });
        init_function_indices.push(wrapper_index);
    }
    let mut layouts: Vec<OdinLayout> = vec![OdinLayout { field_count: 1 }, OdinLayout { field_count: 2 }];
    layouts.extend(residual.layouts.iter().map(|names| OdinLayout { field_count: names.len() as i32 }));
    let mut globals = vec![
        OdinGlobal { name: "ts.exception.value".to_string(), type_name: "any".to_string() },
        OdinGlobal { name: "ts.exception.active".to_string(), type_name: "any".to_string() },
    ];
    for slot in 0..residual.module_globals {
        globals.push(OdinGlobal { name: format!("ts.module.global.{slot}"), type_name: "any".to_string() });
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
        globals,
        init_function_indices,
        layouts,
    };
    let (module, _abi) = assemble_ovm_module(&OvmProgramInput::new(module, None))
        .map_err(|error| SpecializeFailure::Unsupported { construct: "OVM 装配".to_string(), detail: error })?;
    let mut layout_fields = vec![
        vec![TS_UNDEFINED_LAYOUT_FIELD.to_string()],
        vec![TS_FUNCTION_LAYOUT_FIELD.to_string(), TS_FUNCTION_LAYOUT_ENV_FIELD.to_string()],
    ];
    layout_fields.extend(residual.layouts.clone());
    Ok(OvmArtifact { bytes: encode_module(&module), module, layout_fields })
}

/// 残差操作 → OVM LIR 映射表。
fn emit_operation(emitter: &mut BytecodeEmitter<'_>, operation: &ResidualOp) {
    match operation {
        ResidualOp::Const(constant) => match constant {
            ResidualConst::Undefined => emitter.emit_call_import("ts.undefined", 0),
            ResidualConst::Null => emitter.emit_const_null(),
            ResidualConst::Bool(flag) => emitter.emit_const_bool(*flag),
            ResidualConst::Number(number) => emitter.emit_const_f64(number.to_bits()),
            ResidualConst::String(text) => {
                let index = emitter.intern_string(text);
                emitter.emit_imm1(OdinHeadCode::Constant, index);
            }
        },
        ResidualOp::Load(slot) => emitter.emit_imm1(OdinHeadCode::LoadLocal, *slot as i32),
        ResidualOp::Store(slot) => emitter.emit_imm1(OdinHeadCode::StoreLocal, *slot as i32),
        ResidualOp::ModuleLoad(slot) => emitter.emit_imm1(OdinHeadCode::LoadGlobal, (*slot as i32) + 2),
        ResidualOp::ModuleStore(slot) => emitter.emit_imm1(OdinHeadCode::StoreGlobal, (*slot as i32) + 2),
        ResidualOp::Pop => emitter.emit_plain(OdinHeadCode::Pop),
        ResidualOp::Dup => emitter.emit_plain(OdinHeadCode::Dup),
        ResidualOp::NumAdd => emitter.emit_call_import("f64_add", 2),
        ResidualOp::NumSub => emitter.emit_call_import("f64_sub", 2),
        ResidualOp::NumMul => emitter.emit_call_import("f64_mul", 2),
        ResidualOp::NumDiv => emitter.emit_call_import("f64_div", 2),
        ResidualOp::NumNeg => emitter.emit_call_import("f64_neg", 1),
        ResidualOp::StrConcat => emitter.emit_call_import("utf8.concat", 2),
        ResidualOp::NumToText => emitter.emit_call_import("ts.num_to_string", 1),
        ResidualOp::DynamicAdd => emitter.emit_call_import("ts.add", 2),
        ResidualOp::Truthy => emitter.emit_call_import("ts.truthy", 1),
        ResidualOp::TypeOf => emitter.emit_call_import("ts.typeof", 1),
        ResidualOp::BoolNot => emit_bool_flip(emitter),
        ResidualOp::NumLt => emitter.emit_call_import("f64_lt", 2),
        ResidualOp::NumLe => emitter.emit_call_import("f64_le", 2),
        ResidualOp::NumGt => emitter.emit_call_import("f64_gt", 2),
        ResidualOp::NumGe => emitter.emit_call_import("f64_ge", 2),
        ResidualOp::StrEq => emitter.emit_call_import("utf8.eq", 2),
        ResidualOp::NumEq => emitter.emit_call_import("f64_eq", 2),
        ResidualOp::DynamicStrictEq => emitter.emit_call_import("ts.strictEqual", 2),
        ResidualOp::DynamicLooseEq => emitter.emit_call_import("ts.looseEqual", 2),
        ResidualOp::Call(index) => emitter.emit_imm1(OdinHeadCode::CallStatic, *index as i32),
        ResidualOp::FunctionRef(index) => {
            emitter.emit_const_i32(*index as i32);
            emitter.emit_call_import("ts.function", 1);
        }
        ResidualOp::ClosureNew { function } => {
            // 栈顶已有环境对象；追加 code 下标后交给 provider 组装闭包载体。
            emitter.emit_const_i32(*function as i32);
            emitter.emit_call_import("ts.closure", 2);
        }
        ResidualOp::ClosureEnvironment => emitter.emit_call_import("ts.closure_env", 1),
        ResidualOp::ClosureCode => emitter.emit_call_import("ts.function_index", 1),
        ResidualOp::CallIndirect { arity } => {
            // 栈序 `[args..., environment, code]`：环境槽 + 可见实参一并计入 argc。
            emitter.emit_imm1(OdinHeadCode::CallIndirect, *arity as i32 + 1);
        }
        ResidualOp::ObjectNew(layout) => emitter.emit_imm1(OdinHeadCode::ObjectNew, (*layout + 2) as i32),
        // OVM 对象自带布局身份，字段槽按冻结名序定位；残差布局下标供校验与其它目标使用。
        ResidualOp::FieldSet(_, slot) => emitter.emit_imm1(OdinHeadCode::FieldSet, *slot as i32),
        ResidualOp::FieldGet(_, slot) => emitter.emit_imm1(OdinHeadCode::FieldGet, *slot as i32),
        ResidualOp::DynamicFieldGet => emitter.emit_call_import("ts.get", 2),
        ResidualOp::DynamicFieldSet => emitter.emit_call_import("ts.set", 3),
        ResidualOp::Throw => {
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_VALUE_GLOBAL);
            emitter.emit_const_bool(true);
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_ACTIVE_GLOBAL);
        }
        ResidualOp::ExceptionActive => emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_ACTIVE_GLOBAL),
        ResidualOp::ExceptionTake => {
            emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_VALUE_GLOBAL);
            emitter.emit_const_bool(false);
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_ACTIVE_GLOBAL);
            emitter.emit_const_null();
            emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_VALUE_GLOBAL);
        }
        ResidualOp::HostLog { arity } => emitter.emit_call_import("ts.log", *arity as i32),
        ResidualOp::Label(label) => emitter.emit_label(*label),
        ResidualOp::JumpIfFalse(label) => emitter.emit_jump_to_label(OdinHeadCode::JumpIfFalse, *label),
        ResidualOp::JumpIfTrue(label) => emitter.emit_jump_to_label(OdinHeadCode::JumpIfTrue, *label),
        ResidualOp::Jump(label) => emitter.emit_jump_to_label(OdinHeadCode::Jump, *label),
        ResidualOp::Return => emitter.emit_plain(OdinHeadCode::Return),
    }
}

/// 模块级运行时全局：以 TS `undefined` 标记初始化（对应未声明前的默认读值），随后由顶层初始化覆盖。
fn emit_module_globals_initialize(emitter: &mut BytecodeEmitter<'_>, module_globals: u32) {
    for slot in 0..module_globals {
        emitter.emit_call_import("ts.undefined", 0);
        emitter.emit_imm1(OdinHeadCode::StoreGlobal, slot as i32 + 2);
    }
}

/// 从 provider 宿主持久根恢复模块级运行时全局槽（跨 `run` 调用保持模块绑定值）。
fn emit_module_globals_load(emitter: &mut BytecodeEmitter<'_>, module_constant: i32, module_globals: u32) {
    for slot in 0..module_globals {
        emitter.emit_imm1(OdinHeadCode::Constant, module_constant);
        emitter.emit_const_i32(slot as i32);
        emitter.emit_call_import("ts.module_get", 2);
        emitter.emit_imm1(OdinHeadCode::StoreGlobal, slot as i32 + 2);
    }
}

/// 把模块级运行时全局槽写回 provider 宿主持久根（保持栈上既有值不变）。
fn emit_module_globals_save(emitter: &mut BytecodeEmitter<'_>, module_constant: i32, module_globals: u32) {
    for slot in 0..module_globals {
        emitter.emit_imm1(OdinHeadCode::Constant, module_constant);
        emitter.emit_const_i32(slot as i32);
        emitter.emit_imm1(OdinHeadCode::LoadGlobal, slot as i32 + 2);
        emitter.emit_call_import("ts.module_set", 3);
        emitter.emit_plain(OdinHeadCode::Pop);
    }
}

/// 取出活动异常通道并以宿主错误终止（栈顶异常值在进入前已由调用方弹净/保留在通道全局槽）。
fn emit_abort_active_exception(emitter: &mut BytecodeEmitter<'_>) {
    emitter.emit_imm1(OdinHeadCode::LoadGlobal, EXCEPTION_VALUE_GLOBAL);
    emitter.emit_const_bool(false);
    emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_ACTIVE_GLOBAL);
    emitter.emit_const_null();
    emitter.emit_imm1(OdinHeadCode::StoreGlobal, EXCEPTION_VALUE_GLOBAL);
    emitter.emit_call_import("ts.throw", 1);
    emitter.emit_plain(OdinHeadCode::Pop);
    emitter.emit_const_null();
    emitter.emit_plain(OdinHeadCode::Return);
}

/// 栈顶布尔取反（无 `Not` 头码，用条件跳转构造）。
fn emit_bool_flip(emitter: &mut BytecodeEmitter<'_>) {
    let true_label = emitter.alloc_label();
    let end_label = emitter.alloc_label();
    emitter.emit_jump_to_label(OdinHeadCode::JumpIfTrue, true_label);
    emitter.emit_const_bool(true);
    emitter.emit_jump_to_label(OdinHeadCode::Jump, end_label);
    emitter.emit_label(true_label);
    emitter.emit_const_bool(false);
    emitter.emit_label(end_label);
}
