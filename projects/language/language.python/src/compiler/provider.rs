//! Python OVM 目标 provider：`py.*` 宿主导入的唯一语义实现。
//!
//! 目标产物只携带 OVM 载体值（`Null`/`Bool`/`I64`/`F64`/`String` 与
//! 布局 0 的 Python 列表堆对象、布局 1 的 Python range 不可变对象）和显式
//! `py.*` 导入；Python 真值、地板除、模、比较、布尔取反、列表引用语义、
//! range 对象/迭代状态、字符串码点迭代与 `print` 的格式化全部在这里回到
//! [`crate::compiler::runtime`] 的同一套语义。超出 OVM 标量载体的 Python 值
//! （例如超出 `i64` 的任意精度整数与 range 步进）与宿主缺失 provider 都结构化
//! 失败闭合，绝不截断、回绕或伪造零值。

use std::sync::{Arc, Mutex};

use interpreter_vm_ovm::{
    ObjectHeap, ObjectId, ObjectPayload, Value as VmValue,
    error::OdinRuntimeError,
    host::{HostImport, HostProvider},
};
use boost_math::numeric::bigint::BigInteger as BigInt;

use crate::compiler::{
    residual::{HirBinaryOp, HirCompareOp, HirUnaryOp},
    runtime::{PythonError, PythonValue, apply_binary, apply_builtin, apply_unary, compare, slice_indices},
    target::PythonTargetBuiltin,
};

/// OVM 布局 0 保留给 Python 列表对象；对象槽位按元素顺序连续存放，支持
/// `append_field` 原地增长与 `set_field` 原地写入，对象 ID 即 Python 列表身份。
pub const PYTHON_LIST_LAYOUT_ID: u32 = 0;
/// OVM 布局 1 保留给 Python `range` 不可变对象；槽位固定为
/// `[start, stop, step]` 三个 `i64`，对象创建后不再修改。
pub const PYTHON_RANGE_LAYOUT_ID: u32 = 1;
/// OVM 布局 2 保留给 Python 异常实例；槽位固定为 `[kind, message]` 两个字符串。
pub const PYTHON_EXCEPTION_LAYOUT_ID: u32 = 2;
/// OVM 布局 3 保留给 Python 动态对象；槽位为 `[class_name, key0, value0, key1, value1, ...]`，
/// 属性按名线性查找并原地追加/更新。
pub const PYTHON_OBJECT_LAYOUT_ID: u32 = 3;

const MAX_LIST_DEPTH: usize = 64;
const MAX_LIST_REPEAT_ELEMENTS: usize = 1_000_000;

/// `print` 行的可取 trace（按调用序记录）。
pub type PythonTrace = Arc<Mutex<Vec<String>>>;

/// Python OVM provider：只认领 `odin.host` 下的 `py.*` 符号。
#[derive(Debug, Clone)]
pub struct PythonOvmProvider {
    trace: PythonTrace,
}

impl PythonOvmProvider {
    /// 以宿主提供的 trace 槽构造 provider。
    pub fn new(trace: PythonTrace) -> Self {
        Self { trace }
    }
}

impl HostProvider for PythonOvmProvider {
    fn resolve(&self, module: &str, symbol: &str) -> Option<Arc<dyn HostImport>> {
        if module != "odin.host" {
            return None;
        }
        let operation = match symbol {
            "py.add" => PythonImportOp::Binary(HirBinaryOp::Add),
            "py.sub" => PythonImportOp::Binary(HirBinaryOp::Sub),
            "py.mul" => PythonImportOp::Binary(HirBinaryOp::Mult),
            "py.div" => PythonImportOp::Binary(HirBinaryOp::Div),
            "py.floor_div" => PythonImportOp::Binary(HirBinaryOp::FloorDiv),
            "py.mod" => PythonImportOp::Binary(HirBinaryOp::Mod),
            "py.pow" => PythonImportOp::Binary(HirBinaryOp::Pow),
            "py.neg" => PythonImportOp::Unary(HirUnaryOp::Neg),
            "py.pos" => PythonImportOp::Unary(HirUnaryOp::Pos),
            "py.not" => PythonImportOp::Unary(HirUnaryOp::Not),
            "py.invert" => PythonImportOp::Unary(HirUnaryOp::Invert),
            "py.truthy" => PythonImportOp::Truthy,
            "py.eq" => PythonImportOp::Compare(HirCompareOp::Eq),
            "py.ne" => PythonImportOp::Compare(HirCompareOp::NotEq),
            "py.lt" => PythonImportOp::Compare(HirCompareOp::Lt),
            "py.le" => PythonImportOp::Compare(HirCompareOp::LtE),
            "py.gt" => PythonImportOp::Compare(HirCompareOp::Gt),
            "py.ge" => PythonImportOp::Compare(HirCompareOp::GtE),
            "py.is" => PythonImportOp::Compare(HirCompareOp::Is),
            "py.is_not" => PythonImportOp::Compare(HirCompareOp::IsNot),
            "py.in" => PythonImportOp::Compare(HirCompareOp::In),
            "py.not_in" => PythonImportOp::Compare(HirCompareOp::NotIn),
            "py.range_arg" => PythonImportOp::RangeArgument,
            "py.range_step_arg" => PythonImportOp::RangeStepArgument,
            "py.range_has_next" => PythonImportOp::RangeHasNext,
            "py.range_next" => PythonImportOp::RangeNext,
            "py.range_new" => PythonImportOp::RangeNew,
            "py.list_new" => PythonImportOp::ListNew,
            "py.list_load" => PythonImportOp::ListLoad,
            "py.list_slice" => PythonImportOp::ListSlice,
            "py.list_store" => PythonImportOp::ListStore,
            "py.list_append" => PythonImportOp::ListAppend,
            "py.list_pop" => PythonImportOp::ListPop,
            "py.list_iter_len" => PythonImportOp::ListIterLen,
            "py.iter_item" => PythonImportOp::IterItem,
            "py.len" => PythonImportOp::Builtin(PythonTargetBuiltin::Len),
            "py.bool" => PythonImportOp::Builtin(PythonTargetBuiltin::Bool),
            "py.int" => PythonImportOp::Builtin(PythonTargetBuiltin::Int),
            "py.str" => PythonImportOp::Builtin(PythonTargetBuiltin::Str),
            "py.abs" => PythonImportOp::Builtin(PythonTargetBuiltin::Abs),
            "py.min" => PythonImportOp::Builtin(PythonTargetBuiltin::Min),
            "py.max" => PythonImportOp::Builtin(PythonTargetBuiltin::Max),
            "py.print" => PythonImportOp::Print,
            "py.exception_new" => PythonImportOp::ExceptionNew,
            "py.exception_match" => PythonImportOp::ExceptionMatch,
            "py.throw" => PythonImportOp::Throw,
            "py.object_new" => PythonImportOp::ObjectNew,
            "py.object_class" => PythonImportOp::ObjectClass,
            "py.attr_get" => PythonImportOp::AttrGet,
            "py.attr_set" => PythonImportOp::AttrSet,
            "py.attr_error" => PythonImportOp::AttrError,
            "py.is_object" => PythonImportOp::IsObject,
            _ => return None,
        };
        Some(Arc::new(PythonImport { operation, trace: self.trace.clone() }))
    }
}

#[derive(Debug, Clone, Copy)]
enum PythonImportOp {
    Binary(HirBinaryOp),
    Unary(HirUnaryOp),
    Compare(HirCompareOp),
    Truthy,
    RangeArgument,
    RangeStepArgument,
    RangeHasNext,
    RangeNext,
    RangeNew,
    ListNew,
    ListLoad,
    ListSlice,
    ListStore,
    ListAppend,
    ListPop,
    ListIterLen,
    IterItem,
    Builtin(PythonTargetBuiltin),
    Print,
    ExceptionNew,
    ExceptionMatch,
    Throw,
    ObjectNew,
    ObjectClass,
    AttrGet,
    AttrSet,
    AttrError,
    IsObject,
}

#[derive(Debug)]
struct PythonImport {
    operation: PythonImportOp,
    trace: PythonTrace,
}

impl PythonImport {
    fn symbol(&self) -> &'static str {
        match self.operation {
            PythonImportOp::Binary(HirBinaryOp::Add) => "py.add",
            PythonImportOp::Binary(HirBinaryOp::Sub) => "py.sub",
            PythonImportOp::Binary(HirBinaryOp::Mult) => "py.mul",
            PythonImportOp::Binary(HirBinaryOp::Div) => "py.div",
            PythonImportOp::Binary(HirBinaryOp::FloorDiv) => "py.floor_div",
            PythonImportOp::Binary(HirBinaryOp::Mod) => "py.mod",
            PythonImportOp::Binary(HirBinaryOp::Pow) => "py.pow",
            PythonImportOp::Unary(HirUnaryOp::Neg) => "py.neg",
            PythonImportOp::Unary(HirUnaryOp::Pos) => "py.pos",
            PythonImportOp::Unary(HirUnaryOp::Not) => "py.not",
            PythonImportOp::Unary(HirUnaryOp::Invert) => "py.invert",
            PythonImportOp::Compare(HirCompareOp::Eq) => "py.eq",
            PythonImportOp::Compare(HirCompareOp::NotEq) => "py.ne",
            PythonImportOp::Compare(HirCompareOp::Lt) => "py.lt",
            PythonImportOp::Compare(HirCompareOp::LtE) => "py.le",
            PythonImportOp::Compare(HirCompareOp::Gt) => "py.gt",
            PythonImportOp::Compare(HirCompareOp::GtE) => "py.ge",
            PythonImportOp::Compare(HirCompareOp::Is) => "py.is",
            PythonImportOp::Compare(HirCompareOp::IsNot) => "py.is_not",
            PythonImportOp::Compare(HirCompareOp::In) => "py.in",
            PythonImportOp::Compare(HirCompareOp::NotIn) => "py.not_in",
            PythonImportOp::Truthy => "py.truthy",
            PythonImportOp::RangeArgument => "py.range_arg",
            PythonImportOp::RangeStepArgument => "py.range_step_arg",
            PythonImportOp::RangeHasNext => "py.range_has_next",
            PythonImportOp::RangeNext => "py.range_next",
            PythonImportOp::RangeNew => "py.range_new",
            PythonImportOp::ListNew => "py.list_new",
            PythonImportOp::ListLoad => "py.list_load",
            PythonImportOp::ListSlice => "py.list_slice",
            PythonImportOp::ListStore => "py.list_store",
            PythonImportOp::ListAppend => "py.list_append",
            PythonImportOp::ListPop => "py.list_pop",
            PythonImportOp::ListIterLen => "py.list_iter_len",
            PythonImportOp::IterItem => "py.iter_item",
            PythonImportOp::Builtin(PythonTargetBuiltin::Len) => "py.len",
            PythonImportOp::Builtin(PythonTargetBuiltin::Bool) => "py.bool",
            PythonImportOp::Builtin(PythonTargetBuiltin::Int) => "py.int",
            PythonImportOp::Builtin(PythonTargetBuiltin::Str) => "py.str",
            PythonImportOp::Builtin(PythonTargetBuiltin::Abs) => "py.abs",
            PythonImportOp::Builtin(PythonTargetBuiltin::Min) => "py.min",
            PythonImportOp::Builtin(PythonTargetBuiltin::Max) => "py.max",
            PythonImportOp::Print => "py.print",
            PythonImportOp::ExceptionNew => "py.exception_new",
            PythonImportOp::ExceptionMatch => "py.exception_match",
            PythonImportOp::Throw => "py.throw",
            PythonImportOp::ObjectNew => "py.object_new",
            PythonImportOp::ObjectClass => "py.object_class",
            PythonImportOp::AttrGet => "py.attr_get",
            PythonImportOp::AttrSet => "py.attr_set",
            PythonImportOp::AttrError => "py.attr_error",
            PythonImportOp::IsObject => "py.is_object",
        }
    }

    fn require_arity(&self, args: &[VmValue], expected: usize) -> Result<(), OdinRuntimeError> {
        if args.len() == expected {
            return Ok(());
        }
        Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{}` 期望 {expected} 个实参，收到 {}", self.symbol(), args.len())))
    }
}

impl HostImport for PythonImport {
    fn call(&self, args: &[VmValue], heap: &mut ObjectHeap) -> Result<VmValue, OdinRuntimeError> {
        let symbol = self.symbol();
        match self.operation {
            PythonImportOp::Binary(op) => {
                self.require_arity(args, 2)?;
                binary_operation(heap, op, &args[0], &args[1], symbol)
            }
            PythonImportOp::Unary(op) => {
                self.require_arity(args, 1)?;
                if matches!(op, HirUnaryOp::Not) {
                    return Ok(VmValue::Bool(!vm_truthy(heap, &args[0], symbol)?));
                }
                let operand = value_from_vm(&args[0], symbol)?;
                let result = apply_unary(op, operand).map_err(|error| provider_failure(symbol, error))?;
                value_to_vm(result, symbol)
            }
            PythonImportOp::Compare(op) => {
                self.require_arity(args, 2)?;
                match op {
                    HirCompareOp::Eq | HirCompareOp::NotEq => {
                        let equal = vm_eq(heap, &args[0], &args[1], symbol, 0)?;
                        Ok(VmValue::Bool(if op == HirCompareOp::Eq { equal } else { !equal }))
                    }
                    HirCompareOp::Is | HirCompareOp::IsNot => {
                        let same = vm_identity(heap, &args[0], &args[1], symbol)?;
                        Ok(VmValue::Bool(if op == HirCompareOp::Is { same } else { !same }))
                    }
                    HirCompareOp::In | HirCompareOp::NotIn => {
                        let contained = vm_contains(heap, &args[0], &args[1], symbol, 0)?;
                        Ok(VmValue::Bool(if op == HirCompareOp::In { contained } else { !contained }))
                    }
                    _ => {
                        let left = value_from_vm(&args[0], symbol)?;
                        let right = value_from_vm(&args[1], symbol)?;
                        let result = compare(op, &left, &right).map_err(|error| provider_failure(symbol, error))?;
                        Ok(VmValue::Bool(result))
                    }
                }
            }
            PythonImportOp::Truthy => {
                self.require_arity(args, 1)?;
                Ok(VmValue::Bool(vm_truthy(heap, &args[0], symbol)?))
            }
            PythonImportOp::RangeArgument => {
                self.require_arity(args, 1)?;
                Ok(VmValue::I64(range_int_from_vm(&args[0], symbol)?))
            }
            PythonImportOp::RangeStepArgument => {
                self.require_arity(args, 1)?;
                let step = range_int_from_vm(&args[0], symbol)?;
                if step == 0 {
                    return Err(range_step_zero(symbol));
                }
                Ok(VmValue::I64(step))
            }
            PythonImportOp::RangeHasNext => {
                self.require_arity(args, 3)?;
                let current = range_int_from_vm(&args[0], symbol)?;
                let stop = range_int_from_vm(&args[1], symbol)?;
                let step = range_int_from_vm(&args[2], symbol)?;
                if step == 0 {
                    return Err(range_step_zero(symbol));
                }
                let has_next = if step > 0 { current < stop } else { current > stop };
                Ok(VmValue::Bool(has_next))
            }
            PythonImportOp::RangeNext => {
                self.require_arity(args, 2)?;
                let current = range_int_from_vm(&args[0], symbol)?;
                let step = range_int_from_vm(&args[1], symbol)?;
                if step == 0 {
                    return Err(range_step_zero(symbol));
                }
                let next = current.checked_add(step).ok_or_else(|| OdinRuntimeError::TypeMismatch {
                    expected: "Python range 步进结果在 OVM i64 载体范围内",
                    actual: format!("{symbol}: {current} + {step} 超出 i64 载体"),
                })?;
                Ok(VmValue::I64(next))
            }
            PythonImportOp::RangeNew => {
                if args.is_empty() || args.len() > 3 {
                    return Err(OdinRuntimeError::ModuleLoad(format!(
                        "Python 目标 provider `{symbol}` 期望 1 到 3 个实参，收到 {}",
                        args.len()
                    )));
                }
                range_new(heap, args, symbol)
            }
            PythonImportOp::ListNew => list_new(heap, args, symbol),
            PythonImportOp::ListLoad => {
                self.require_arity(args, 2)?;
                list_load(heap, &args[0], &args[1], symbol)
            }
            PythonImportOp::ListSlice => {
                self.require_arity(args, 4)?;
                list_slice(heap, args, symbol)
            }
            PythonImportOp::ListStore => {
                self.require_arity(args, 3)?;
                list_store(heap, &args[0], &args[1], &args[2], symbol)
            }
            PythonImportOp::ListAppend => {
                self.require_arity(args, 2)?;
                list_append(heap, &args[0], &args[1], symbol)
            }
            PythonImportOp::ListPop => {
                if args.is_empty() || args.len() > 2 {
                    return Err(OdinRuntimeError::ModuleLoad(format!(
                        "Python 目标 provider `{symbol}` 期望 1 或 2 个实参，收到 {}",
                        args.len()
                    )));
                }
                list_pop(heap, args, symbol)
            }
            PythonImportOp::ListIterLen => {
                self.require_arity(args, 1)?;
                iter_len(heap, &args[0], symbol)
            }
            PythonImportOp::IterItem => {
                self.require_arity(args, 2)?;
                iter_item(heap, &args[0], &args[1], symbol)
            }
            PythonImportOp::Builtin(builtin) => builtin_operation(heap, builtin, args, symbol),
            PythonImportOp::Print => {
                let mut parts = Vec::with_capacity(args.len());
                for argument in args {
                    parts.push(vm_display(heap, argument, symbol)?);
                }
                let line = parts.join(" ");
                let mut trace = self.trace.lock().map_err(|_| OdinRuntimeError::ModuleLoad("Python 目标 provider trace 锁中毒".to_string()))?;
                trace.push(line);
                Ok(VmValue::Null)
            }
            PythonImportOp::ExceptionNew => {
                if args.is_empty() {
                    return Err(OdinRuntimeError::ModuleLoad(format!(
                        "Python 目标 provider `{symbol}` 期望至少 1 个实参（异常类型名）"
                    )));
                }
                exception_new(heap, args, symbol)
            }
            PythonImportOp::ExceptionMatch => {
                self.require_arity(args, 2)?;
                exception_match(heap, &args[0], &args[1], symbol)
            }
            PythonImportOp::Throw => {
                self.require_arity(args, 1)?;
                throw_exception(heap, &args[0], symbol)
            }
            PythonImportOp::ObjectNew => {
                self.require_arity(args, 1)?;
                object_new(heap, &args[0], symbol)
            }
            PythonImportOp::ObjectClass => {
                self.require_arity(args, 1)?;
                Ok(VmValue::String(object_class(heap, &args[0], symbol)?))
            }
            PythonImportOp::AttrGet => {
                self.require_arity(args, 2)?;
                attr_get(heap, &args[0], &args[1], symbol)
            }
            PythonImportOp::AttrSet => {
                self.require_arity(args, 3)?;
                attr_set(heap, &args[0], &args[1], &args[2], symbol)
            }
            PythonImportOp::AttrError => {
                self.require_arity(args, 2)?;
                attr_error(heap, &args[0], &args[1], symbol)
            }
            PythonImportOp::IsObject => {
                self.require_arity(args, 1)?;
                Ok(VmValue::Bool(matches!(heap_object_id(heap, &args[0], symbol)?, Some((_, PYTHON_OBJECT_LAYOUT_ID)))))
            }
        }
    }
}

fn provider_failure(symbol: &str, error: PythonError) -> OdinRuntimeError {
    OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 求值失败: {error}"))
}

fn range_step_zero(symbol: &str) -> OdinRuntimeError {
    OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: range() arg 3 must not be zero"))
}

fn list_type_error(symbol: &str, detail: impl Into<String>) -> OdinRuntimeError {
    OdinRuntimeError::TypeMismatch { expected: "Python list object", actual: format!("{symbol}: {}", detail.into()) }
}

/// range 实参/迭代状态 → 有符号 `i64`；bool 按 Python 整数语义，其余类型失败闭合。
fn range_int_from_vm(value: &VmValue, symbol: &str) -> Result<i64, OdinRuntimeError> {
    match value {
        VmValue::Bool(flag) => Ok(i64::from(*flag)),
        VmValue::I32(number) => Ok(i64::from(*number)),
        VmValue::I64(number) => Ok(*number),
        other => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python range 整数实参（int/bool）",
            actual: format!("{symbol}: {}", other.type_name()),
        }),
    }
}

fn list_index_from_vm(value: &VmValue, symbol: &str) -> Result<i64, OdinRuntimeError> {
    match value {
        VmValue::Bool(flag) => Ok(i64::from(*flag)),
        VmValue::I32(number) => Ok(i64::from(*number)),
        VmValue::I64(number) => Ok(*number),
        other => {
            Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: 列表下标必须是整数（得到 {}）", other.type_name())))
        }
    }
}

fn list_like_int_from_vm(value: &VmValue, symbol: &str, expected: &'static str) -> Result<i64, OdinRuntimeError> {
    match value {
        VmValue::Bool(flag) => Ok(i64::from(*flag)),
        VmValue::I32(number) => Ok(i64::from(*number)),
        VmValue::I64(number) => Ok(*number),
        other => Err(OdinRuntimeError::TypeMismatch { expected, actual: format!("{symbol}: {}", other.type_name()) }),
    }
}

fn normalize_list_index(index: i64, length: usize, symbol: &str) -> Result<usize, OdinRuntimeError> {
    let length = length as i128;
    let mut normalized = index as i128;
    if normalized < 0 {
        normalized += length;
    }
    if normalized < 0 || normalized >= length {
        return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: 列表下标越界: {index}")));
    }
    Ok(normalized as usize)
}

fn heap_object_id(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<Option<(ObjectId, u32)>, OdinRuntimeError> {
    match value {
        VmValue::Object(id) => match heap.get(*id) {
            Some(ObjectPayload::LayoutObject { layout_id, .. }) => Ok(Some((*id, *layout_id))),
            Some(_) => {
                Err(OdinRuntimeError::TypeMismatch { expected: "Python list/range 对象", actual: format!("{symbol}: 非布局堆对象") })
            }
            None => Err(OdinRuntimeError::TypeMismatch { expected: "Python list/range 对象", actual: format!("{symbol}: 悬空堆对象") }),
        },
        _ => Ok(None),
    }
}

fn list_object_id(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<Option<ObjectId>, OdinRuntimeError> {
    match heap_object_id(heap, value, symbol)? {
        Some((id, layout_id)) if layout_id == PYTHON_LIST_LAYOUT_ID => Ok(Some(id)),
        Some(_) => Err(list_type_error(symbol, "非 Python 列表布局对象")),
        None => Ok(None),
    }
}

fn range_type_error(symbol: &str, detail: impl Into<String>) -> OdinRuntimeError {
    OdinRuntimeError::TypeMismatch { expected: "Python range object", actual: format!("{symbol}: {}", detail.into()) }
}

fn slot_i64(value: &VmValue) -> Option<i64> {
    match value {
        VmValue::I64(number) => Some(*number),
        VmValue::I32(number) => Some(i64::from(*number)),
        _ => None,
    }
}

fn range_slots(heap: &ObjectHeap, id: ObjectId, symbol: &str) -> Result<(i64, i64, i64), OdinRuntimeError> {
    match heap.get(id) {
        Some(ObjectPayload::LayoutObject { layout_id, slots }) if *layout_id == PYTHON_RANGE_LAYOUT_ID && slots.len() == 3 => {
            let Some(start) = slot_i64(&slots[0])
            else {
                return Err(range_type_error(symbol, "range 起始槽位不是整数"));
            };
            let Some(stop) = slot_i64(&slots[1])
            else {
                return Err(range_type_error(symbol, "range 结束槽位不是整数"));
            };
            let Some(step) = slot_i64(&slots[2])
            else {
                return Err(range_type_error(symbol, "range 步长槽位不是整数"));
            };
            Ok((start, stop, step))
        }
        _ => Err(range_type_error(symbol, "非 Python range 布局对象")),
    }
}

fn range_len_i128(start: i64, stop: i64, step: i64) -> i128 {
    if step > 0 {
        if start >= stop { 0 } else { ((stop as i128 - start as i128 - 1) / step as i128) + 1 }
    }
    else if start <= stop {
        0
    }
    else {
        let magnitude = -(step as i128);
        ((start as i128 - stop as i128 - 1) / magnitude) + 1
    }
}

fn range_has_next(start: i64, stop: i64, step: i64) -> bool {
    if step > 0 { start < stop } else { start > stop }
}

fn range_slot_value(start: i64, stop: i64, step: i64) -> String {
    if step == 1 { format!("range({start}, {stop})") } else { format!("range({start}, {stop}, {step})") }
}

fn require_list_id(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<ObjectId, OdinRuntimeError> {
    list_object_id(heap, value, symbol)?
        .ok_or_else(|| OdinRuntimeError::TypeMismatch { expected: "Python list object", actual: format!("{symbol}: {}", value.type_name()) })
}

fn list_slots<'a>(heap: &'a ObjectHeap, id: ObjectId, symbol: &str) -> Result<&'a [VmValue], OdinRuntimeError> {
    match heap.get(id) {
        Some(ObjectPayload::LayoutObject { layout_id, slots }) if *layout_id == PYTHON_LIST_LAYOUT_ID => Ok(slots.as_slice()),
        _ => Err(list_type_error(symbol, "非 Python 列表布局对象")),
    }
}

fn validate_value(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<(), OdinRuntimeError> {
    match value {
        VmValue::Null | VmValue::Bool(_) | VmValue::I32(_) | VmValue::I64(_) | VmValue::F64(_) | VmValue::String(_) => Ok(()),
        VmValue::Object(_) => match heap_object_id(heap, value, symbol)? {
            Some((_, PYTHON_LIST_LAYOUT_ID)) | Some((_, PYTHON_RANGE_LAYOUT_ID)) | Some((_, PYTHON_EXCEPTION_LAYOUT_ID)) | Some((_, PYTHON_OBJECT_LAYOUT_ID)) => Ok(()),
            Some((_, layout_id)) => Err(OdinRuntimeError::TypeMismatch {
                expected: "Python 标量、list 或 range 对象",
                actual: format!("{symbol}: 未知布局对象 {layout_id}"),
            }),
            None => unreachable!("Object 必为堆对象"),
        },
        VmValue::F32(_) | VmValue::Coroutine(_) => {
            Err(OdinRuntimeError::TypeMismatch { expected: "Python 标量或列表对象", actual: format!("{symbol}: {}", value.type_name()) })
        }
    }
}

/// 异常对象槽位：`[kind, message]` 两个字符串。
fn exception_parts(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<(String, String), OdinRuntimeError> {
    let Some((id, layout_id)) = heap_object_id(heap, value, symbol)?
    else {
        return Err(OdinRuntimeError::TypeMismatch {
            expected: "Python exception object",
            actual: format!("{symbol}: {}", value.type_name()),
        });
    };
    if layout_id != PYTHON_EXCEPTION_LAYOUT_ID {
        return Err(OdinRuntimeError::TypeMismatch {
            expected: "Python exception object",
            actual: format!("{symbol}: 布局对象 {layout_id} 不是异常实例"),
        });
    }
    match heap.get(id) {
        Some(ObjectPayload::LayoutObject { layout_id, slots }) if *layout_id == PYTHON_EXCEPTION_LAYOUT_ID && slots.len() == 2 => {
            let kind = match &slots[0] {
                VmValue::String(text) => text.clone(),
                other => {
                    return Err(OdinRuntimeError::TypeMismatch {
                        expected: "Python exception kind string",
                        actual: format!("{symbol}: {}", other.type_name()),
                    })
                }
            };
            let message = match &slots[1] {
                VmValue::String(text) => text.clone(),
                other => {
                    return Err(OdinRuntimeError::TypeMismatch {
                        expected: "Python exception message string",
                        actual: format!("{symbol}: {}", other.type_name()),
                    })
                }
            };
            Ok((kind, message))
        }
        _ => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python exception object",
            actual: format!("{symbol}: 异常槽位损坏"),
        }),
    }
}

fn exception_new(heap: &mut ObjectHeap, args: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let kind = match &args[0] {
        VmValue::String(text) => text.clone(),
        other => {
            return Err(OdinRuntimeError::TypeMismatch {
                expected: "Python exception kind string",
                actual: format!("{symbol}: {}", other.type_name()),
            })
        }
    };
    let mut parts = Vec::with_capacity(args.len().saturating_sub(1));
    for argument in &args[1..] {
        parts.push(vm_display(heap, argument, symbol)?);
    }
    let message = parts.join(" ");
    let id = heap.alloc_layout_object(PYTHON_EXCEPTION_LAYOUT_ID, 2);
    heap.set_field(id, 0, VmValue::String(kind))
        .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 异常初始化失败: {error}")))?;
    heap.set_field(id, 1, VmValue::String(message))
        .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 异常初始化失败: {error}")))?;
    Ok(VmValue::Object(id))
}

fn exception_match(heap: &ObjectHeap, value: &VmValue, kind: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let (actual_kind, _) = exception_parts(heap, value, symbol)?;
    let expected = match kind {
        VmValue::String(text) => text.as_str(),
        other => {
            return Err(OdinRuntimeError::TypeMismatch {
                expected: "Python exception handler type string",
                actual: format!("{symbol}: {}", other.type_name()),
            })
        }
    };
    Ok(VmValue::Bool(actual_kind == expected))
}

fn throw_exception(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let (kind, message) = exception_parts(heap, value, symbol)?;
    Err(OdinRuntimeError::ModuleLoad(format!("uncaught exception: {kind}: {message}")))
}

/// 动态对象槽位校验：返回 `(object_id, class_name)`。
fn object_identity(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<(ObjectId, String), OdinRuntimeError> {
    let Some((id, layout_id)) = heap_object_id(heap, value, symbol)?
    else {
        return Err(OdinRuntimeError::TypeMismatch {
            expected: "Python object",
            actual: format!("{symbol}: {}", value.type_name()),
        });
    };
    if layout_id != PYTHON_OBJECT_LAYOUT_ID {
        return Err(OdinRuntimeError::TypeMismatch {
            expected: "Python object",
            actual: format!("{symbol}: 布局对象 {layout_id} 不是动态对象"),
        });
    }
    match heap.get(id) {
        Some(ObjectPayload::LayoutObject { layout_id, slots }) if *layout_id == PYTHON_OBJECT_LAYOUT_ID && !slots.is_empty() => {
            match &slots[0] {
                VmValue::String(class_name) => Ok((id, class_name.clone())),
                other => Err(OdinRuntimeError::TypeMismatch {
                    expected: "Python object class name string",
                    actual: format!("{symbol}: {}", other.type_name()),
                }),
            }
        }
        _ => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python object",
            actual: format!("{symbol}: 对象槽位损坏"),
        }),
    }
}

fn object_name_from_vm(value: &VmValue, symbol: &str) -> Result<String, OdinRuntimeError> {
    match value {
        VmValue::String(text) => Ok(text.clone()),
        other => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python attribute name string",
            actual: format!("{symbol}: {}", other.type_name()),
        }),
    }
}

fn object_new(heap: &mut ObjectHeap, class: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let class_name = match class {
        VmValue::String(text) => text.clone(),
        other => {
            return Err(OdinRuntimeError::TypeMismatch {
                expected: "Python class name string",
                actual: format!("{symbol}: {}", other.type_name()),
            })
        }
    };
    let id = heap.alloc_layout_object(PYTHON_OBJECT_LAYOUT_ID, 1);
    heap.set_field(id, 0, VmValue::String(class_name))
        .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 对象初始化失败: {error}")))?;
    Ok(VmValue::Object(id))
}

fn object_class(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<String, OdinRuntimeError> {
    Ok(object_identity(heap, value, symbol)?.1)
}

fn object_attribute_position(heap: &ObjectHeap, id: ObjectId, name: &str, symbol: &str) -> Result<Option<usize>, OdinRuntimeError> {
    match heap.get(id) {
        Some(ObjectPayload::LayoutObject { layout_id, slots }) if *layout_id == PYTHON_OBJECT_LAYOUT_ID => {
            let mut index = 1;
            while index + 1 < slots.len() {
                if let VmValue::String(key) = &slots[index]
                    && key == name
                {
                    return Ok(Some(index + 1));
                }
                index += 2;
            }
            Ok(None)
        }
        _ => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python object",
            actual: format!("{symbol}: 非动态对象布局"),
        }),
    }
}

fn attr_get(heap: &ObjectHeap, object: &VmValue, name: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let (id, class_name) = object_identity(heap, object, symbol)?;
    let name = object_name_from_vm(name, symbol)?;
    let Some(position) = object_attribute_position(heap, id, &name, symbol)?
    else {
        return Err(OdinRuntimeError::ModuleLoad(format!(
            "uncaught exception: AttributeError: `{class_name}` object has no attribute `{name}`"
        )));
    };
    match heap.get(id) {
        Some(ObjectPayload::LayoutObject { slots, .. }) => Ok(slots[position].clone()),
        _ => Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 属性槽位损坏"))),
    }
}

fn attr_set(heap: &mut ObjectHeap, object: &VmValue, name: &VmValue, value: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let (id, _) = object_identity(heap, object, symbol)?;
    let name = object_name_from_vm(name, symbol)?;
    validate_value(heap, value, symbol)?;
    match object_attribute_position(heap, id, &name, symbol)? {
        Some(position) => heap
            .set_field(id, position, value.clone())
            .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 属性写入失败: {error}")))?,
        None => {
            heap.append_field(id, VmValue::String(name))
                .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 属性追加失败: {error}")))?;
            heap.append_field(id, value.clone())
                .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 属性追加失败: {error}")))?;
        }
    }
    Ok(VmValue::Null)
}

fn attr_error(heap: &ObjectHeap, object: &VmValue, name: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let class_name = object_class(heap, object, symbol)?;
    let name = object_name_from_vm(name, symbol)?;
    Err(OdinRuntimeError::ModuleLoad(format!(
        "uncaught exception: AttributeError: `{class_name}` object has no attribute `{name}`"
    )))
}

fn alloc_list(heap: &mut ObjectHeap, elements: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    for element in elements {
        validate_value(heap, element, symbol)?;
    }
    let id = heap.alloc_layout_object(PYTHON_LIST_LAYOUT_ID, elements.len());
    for (index, element) in elements.iter().enumerate() {
        heap.set_field(id, index, element.clone())
            .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 列表初始化失败: {error}")))?;
    }
    Ok(VmValue::Object(id))
}

fn list_new(heap: &mut ObjectHeap, args: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    alloc_list(heap, args, symbol)
}

fn list_load(heap: &ObjectHeap, container: &VmValue, index: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let index = list_index_from_vm(index, symbol)?;
    match container {
        VmValue::Object(_) => {
            let id = require_list_id(heap, container, symbol)?;
            let slots = list_slots(heap, id, symbol)?;
            let normalized = normalize_list_index(index, slots.len(), symbol)?;
            Ok(slots[normalized].clone())
        }
        VmValue::String(text) => {
            let chars: Vec<char> = text.chars().collect();
            let normalized = normalize_list_index(index, chars.len(), symbol)?;
            Ok(VmValue::String(chars[normalized].to_string()))
        }
        other => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python list 或 string 容器",
            actual: format!("{symbol}: {}", other.type_name()),
        }),
    }
}

fn slice_bound_from_vm(value: &VmValue, symbol: &str) -> Result<Option<PythonValue>, OdinRuntimeError> {
    match value {
        VmValue::Null => Ok(None),
        other => Ok(Some(value_from_vm(other, symbol)?)),
    }
}

fn list_slice(heap: &mut ObjectHeap, args: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let lower = slice_bound_from_vm(&args[1], symbol)?;
    let upper = slice_bound_from_vm(&args[2], symbol)?;
    let step = slice_bound_from_vm(&args[3], symbol)?;
    match &args[0] {
        VmValue::Object(_) => {
            let id = require_list_id(heap, &args[0], symbol)?;
            let slots = list_slots(heap, id, symbol)?;
            let indices = slice_indices(slots.len(), lower.as_ref(), upper.as_ref(), step.as_ref())
                .map_err(|error| provider_failure(symbol, error))?;
            let sliced: Vec<VmValue> = indices.into_iter().map(|index| slots[index].clone()).collect();
            alloc_list(heap, &sliced, symbol)
        }
        VmValue::String(text) => {
            let chars: Vec<char> = text.chars().collect();
            let indices = slice_indices(chars.len(), lower.as_ref(), upper.as_ref(), step.as_ref())
                .map_err(|error| provider_failure(symbol, error))?;
            let sliced: String = indices.into_iter().map(|index| chars[index]).collect();
            Ok(VmValue::String(sliced))
        }
        other => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python list 或 string 容器",
            actual: format!("{symbol}: {}", other.type_name()),
        }),
    }
}

fn list_store(heap: &mut ObjectHeap, container: &VmValue, index: &VmValue, value: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let id = require_list_id(heap, container, symbol)?;
    let index = list_index_from_vm(index, symbol)?;
    validate_value(heap, value, symbol)?;
    let normalized = {
        let slots = list_slots(heap, id, symbol)?;
        normalize_list_index(index, slots.len(), symbol)?
    };
    heap.set_field(id, normalized, value.clone())
        .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 列表写入失败: {error}")))?;
    Ok(VmValue::Null)
}

fn list_append(heap: &mut ObjectHeap, container: &VmValue, value: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let id = require_list_id(heap, container, symbol)?;
    validate_value(heap, value, symbol)?;
    heap.append_field(id, value.clone())
        .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` append 失败: {error}")))?;
    Ok(VmValue::Null)
}

fn alloc_range(heap: &mut ObjectHeap, start: i64, stop: i64, step: i64, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let id = heap.alloc_layout_object(PYTHON_RANGE_LAYOUT_ID, 3);
    for (index, value) in [start, stop, step].into_iter().enumerate() {
        heap.set_field(id, index, VmValue::I64(value))
            .map_err(|error| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` range 初始化失败: {error}")))?;
    }
    Ok(VmValue::Object(id))
}

fn range_new(heap: &mut ObjectHeap, args: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let (start, stop, step) = match args {
        [stop] => (0, range_int_from_vm(stop, symbol)?, 1),
        [start, stop] => {
            let start = range_int_from_vm(start, symbol)?;
            let stop = range_int_from_vm(stop, symbol)?;
            (start, stop, 1)
        }
        [start, stop, step] => {
            let start = range_int_from_vm(start, symbol)?;
            let stop = range_int_from_vm(stop, symbol)?;
            let step = range_int_from_vm(step, symbol)?;
            (start, stop, step)
        }
        _ => return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 期望 1 到 3 个实参"))),
    };
    if step == 0 {
        return Err(range_step_zero(symbol));
    }
    alloc_range(heap, start, stop, step, symbol)
}

fn range_len_value(heap: &ObjectHeap, id: ObjectId, symbol: &str) -> Result<i64, OdinRuntimeError> {
    let (start, stop, step) = range_slots(heap, id, symbol)?;
    if step == 0 {
        return Err(range_step_zero(symbol));
    }
    let length = range_len_i128(start, stop, step);
    i64::try_from(length).map_err(|_| OdinRuntimeError::TypeMismatch {
        expected: "Python range 长度在 OVM i64 载体范围内",
        actual: format!("{symbol}: range({start}, {stop}, {step}) 长度 {length} 超出 i64"),
    })
}

fn range_iter_len(heap: &ObjectHeap, id: ObjectId, symbol: &str) -> Result<i64, OdinRuntimeError> {
    let (start, stop, step) = range_slots(heap, id, symbol)?;
    if step == 0 {
        return Err(range_step_zero(symbol));
    }
    let length = range_len_i128(start, stop, step);
    let length_i64 = i64::try_from(length).map_err(|_| OdinRuntimeError::TypeMismatch {
        expected: "Python range 迭代长度在 OVM i64 载体范围内",
        actual: format!("{symbol}: range({start}, {stop}, {step}) 长度 {length} 超出 i64"),
    })?;
    // 对齐直接 for range 路径：末次产出后的 current += step 若越过 i64 载体，
    // 在进入迭代前就结构化失败，而不是静默停在下界或回绕。
    let one_past = start as i128 + length * step as i128;
    if length > 0 && (one_past < i64::MIN as i128 || one_past > i64::MAX as i128) {
        return Err(OdinRuntimeError::TypeMismatch {
            expected: "Python range 迭代步进在 OVM i64 载体范围内",
            actual: format!("{symbol}: range({start}, {stop}, {step}) 末次步进 {one_past} 超出 i64"),
        });
    }
    Ok(length_i64)
}

fn range_item(heap: &ObjectHeap, id: ObjectId, index: i64, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let (start, stop, step) = range_slots(heap, id, symbol)?;
    if step == 0 {
        return Err(range_step_zero(symbol));
    }
    let length = range_len_i128(start, stop, step);
    if index < 0 || index as i128 >= length {
        return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: range 迭代下标越界: {index}")));
    }
    let value = start as i128 + (index as i128) * (step as i128);
    let value = i64::try_from(value).map_err(|_| OdinRuntimeError::TypeMismatch {
        expected: "Python range 元素在 OVM i64 载体范围内",
        actual: format!("{symbol}: range({start}, {stop}, {step}) 第 {index} 项 {value} 超出 i64"),
    })?;
    Ok(VmValue::I64(value))
}

fn iter_len(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    if let Some((id, layout_id)) = heap_object_id(heap, value, symbol)? {
        match layout_id {
            PYTHON_LIST_LAYOUT_ID => {
                let length = i64::try_from(list_slots(heap, id, symbol)?.len())
                    .map_err(|_| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 列表长度超出 i64")))?;
                return Ok(VmValue::I64(length));
            }
            PYTHON_RANGE_LAYOUT_ID => return range_iter_len(heap, id, symbol).map(VmValue::I64),
            other => {
                return Err(OdinRuntimeError::TypeMismatch {
                    expected: "Python iterable（list/range/string）",
                    actual: format!("{symbol}: 未知布局对象 {other}"),
                });
            }
        }
    }
    if let VmValue::String(text) = value {
        let length = i64::try_from(text.chars().count())
            .map_err(|_| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 字符串长度超出 i64")))?;
        return Ok(VmValue::I64(length));
    }
    Err(OdinRuntimeError::TypeMismatch {
        expected: "Python iterable（list/range/string）", actual: format!("{symbol}: {}", value.type_name())
    })
}

fn iter_item(heap: &ObjectHeap, value: &VmValue, index: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let index = list_index_from_vm(index, symbol)?;
    if let Some((id, layout_id)) = heap_object_id(heap, value, symbol)? {
        return match layout_id {
            PYTHON_LIST_LAYOUT_ID => {
                let slots = list_slots(heap, id, symbol)?;
                let normalized = normalize_list_index(index, slots.len(), symbol)?;
                Ok(slots[normalized].clone())
            }
            PYTHON_RANGE_LAYOUT_ID => range_item(heap, id, index, symbol),
            other => Err(OdinRuntimeError::TypeMismatch {
                expected: "Python iterable（list/range/string）",
                actual: format!("{symbol}: 未知布局对象 {other}"),
            }),
        };
    }
    if let VmValue::String(text) = value {
        let chars: Vec<char> = text.chars().collect();
        let normalized = normalize_list_index(index, chars.len(), symbol)?;
        return Ok(VmValue::String(chars[normalized].to_string()));
    }
    Err(OdinRuntimeError::TypeMismatch {
        expected: "Python iterable（list/range/string）", actual: format!("{symbol}: {}", value.type_name())
    })
}

fn list_pop(heap: &mut ObjectHeap, args: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let id = require_list_id(heap, &args[0], symbol)?;
    let index = {
        let slots = list_slots(heap, id, symbol)?;
        if args.len() == 1 {
            if slots.is_empty() {
                return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: pop from empty list")));
            }
            slots.len() - 1
        }
        else {
            let index = list_index_from_vm(&args[1], symbol)?;
            normalize_list_index(index, slots.len(), symbol)?
        }
    };
    match heap.get_mut(id) {
        Some(ObjectPayload::LayoutObject { layout_id, slots }) if *layout_id == PYTHON_LIST_LAYOUT_ID => {
            if index >= slots.len() {
                return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: 列表下标越界: {index}")));
            }
            Ok(slots.remove(index))
        }
        _ => Err(list_type_error(symbol, "非 Python 列表布局对象")),
    }
}

fn vm_truthy(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<bool, OdinRuntimeError> {
    if let Some((id, layout_id)) = heap_object_id(heap, value, symbol)? {
        return match layout_id {
            PYTHON_LIST_LAYOUT_ID => Ok(!list_slots(heap, id, symbol)?.is_empty()),
            PYTHON_RANGE_LAYOUT_ID => {
                let (start, stop, step) = range_slots(heap, id, symbol)?;
                if step == 0 {
                    return Err(range_step_zero(symbol));
                }
                Ok(range_has_next(start, stop, step))
            }
            PYTHON_EXCEPTION_LAYOUT_ID | PYTHON_OBJECT_LAYOUT_ID => Ok(true),
            other => Err(OdinRuntimeError::TypeMismatch {
                expected: "Python list/range/exception/object 对象",
                actual: format!("{symbol}: 未知布局对象 {other}"),
            }),
        };
    }
    Ok(value_from_vm(value, symbol)?.truthy())
}

fn vm_display(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<String, OdinRuntimeError> {
    if let Some((id, layout_id)) = heap_object_id(heap, value, symbol)? {
        return match layout_id {
            PYTHON_LIST_LAYOUT_ID => vm_list_repr(heap, id, symbol, 0),
            PYTHON_RANGE_LAYOUT_ID => {
                let (start, stop, step) = range_slots(heap, id, symbol)?;
                Ok(range_slot_value(start, stop, step))
            }
            PYTHON_EXCEPTION_LAYOUT_ID => Ok(exception_parts(heap, value, symbol)?.1),
            PYTHON_OBJECT_LAYOUT_ID => Ok(format!("<__main__.{class_name} object>", class_name = object_class(heap, value, symbol)?)),
            other => Err(OdinRuntimeError::TypeMismatch {
                expected: "Python list/range/exception/object 对象",
                actual: format!("{symbol}: 未知布局对象 {other}"),
            }),
        };
    }
    Ok(value_from_vm(value, symbol)?.display())
}

fn vm_repr(heap: &ObjectHeap, value: &VmValue, symbol: &str, depth: usize) -> Result<String, OdinRuntimeError> {
    if let Some((id, layout_id)) = heap_object_id(heap, value, symbol)? {
        return match layout_id {
            PYTHON_LIST_LAYOUT_ID => vm_list_repr(heap, id, symbol, depth),
            PYTHON_RANGE_LAYOUT_ID => {
                let (start, stop, step) = range_slots(heap, id, symbol)?;
                Ok(range_slot_value(start, stop, step))
            }
            PYTHON_EXCEPTION_LAYOUT_ID => {
                let (kind, message) = exception_parts(heap, value, symbol)?;
                Ok(format!("{kind}('{message}')"))
            }
            PYTHON_OBJECT_LAYOUT_ID => Ok(format!("<__main__.{class_name} object>", class_name = object_class(heap, value, symbol)?)),
            other => Err(OdinRuntimeError::TypeMismatch {
                expected: "Python list/range/exception/object 对象",
                actual: format!("{symbol}: 未知布局对象 {other}"),
            }),
        };
    }
    Ok(value_from_vm(value, symbol)?.repr())
}

fn vm_list_repr(heap: &ObjectHeap, id: ObjectId, symbol: &str, depth: usize) -> Result<String, OdinRuntimeError> {
    if depth >= MAX_LIST_DEPTH {
        return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: 列表表示递归超过 {MAX_LIST_DEPTH} 层")));
    }
    let slots = list_slots(heap, id, symbol)?;
    let mut parts = Vec::with_capacity(slots.len());
    for slot in slots {
        parts.push(vm_repr(heap, slot, symbol, depth + 1)?);
    }
    Ok(format!("[{}]", parts.join(", ")))
}

fn vm_eq(heap: &ObjectHeap, left: &VmValue, right: &VmValue, symbol: &str, depth: usize) -> Result<bool, OdinRuntimeError> {
    if depth >= MAX_LIST_DEPTH {
        return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 失败: 列表比较递归超过 {MAX_LIST_DEPTH} 层")));
    }
    let left_object = heap_object_id(heap, left, symbol)?;
    let right_object = heap_object_id(heap, right, symbol)?;
    match (left_object, right_object) {
        (Some((left_id, PYTHON_LIST_LAYOUT_ID)), Some((right_id, PYTHON_LIST_LAYOUT_ID))) => {
            if left_id == right_id {
                return Ok(true);
            }
            let left_slots = list_slots(heap, left_id, symbol)?;
            let right_slots = list_slots(heap, right_id, symbol)?;
            if left_slots.len() != right_slots.len() {
                return Ok(false);
            }
            for (left_item, right_item) in left_slots.iter().zip(right_slots) {
                if !vm_eq(heap, left_item, right_item, symbol, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        // 异常实例按对象身份比较；与解释器现有 py_eq 对齐：range 不参与相等判定。
        (Some((left_id, PYTHON_EXCEPTION_LAYOUT_ID)), Some((right_id, PYTHON_EXCEPTION_LAYOUT_ID))) => {
            Ok(left_id == right_id)
        }
        // 与解释器现有 py_eq 对齐：range 不参与相等判定，list 与 range/标量不等。
        (Some(_), Some(_)) => Ok(false),
        (Some(_), None) | (None, Some(_)) => Ok(false),
        (None, None) => {
            let left = value_from_vm(left, symbol)?;
            let right = value_from_vm(right, symbol)?;
            compare(HirCompareOp::Eq, &left, &right).map_err(|error| provider_failure(symbol, error))
        }
    }
}

fn vm_identity(heap: &ObjectHeap, left: &VmValue, right: &VmValue, symbol: &str) -> Result<bool, OdinRuntimeError> {
    let left_object = heap_object_id(heap, left, symbol)?;
    let right_object = heap_object_id(heap, right, symbol)?;
    match (left_object, right_object) {
        (Some((left_id, PYTHON_LIST_LAYOUT_ID)), Some((right_id, PYTHON_LIST_LAYOUT_ID))) => Ok(left_id == right_id),
        (Some((left_id, PYTHON_EXCEPTION_LAYOUT_ID)), Some((right_id, PYTHON_EXCEPTION_LAYOUT_ID))) => Ok(left_id == right_id),
        // 与解释器现有 same_identity 对齐：range 恒为 false，其它对象与标量不恒等。
        (Some(_), _) | (_, Some(_)) => Ok(false),
        (None, None) => {
            let left = value_from_vm(left, symbol)?;
            let right = value_from_vm(right, symbol)?;
            compare(HirCompareOp::Is, &left, &right).map_err(|error| provider_failure(symbol, error))
        }
    }
}

fn vm_contains(heap: &ObjectHeap, left: &VmValue, right: &VmValue, symbol: &str, depth: usize) -> Result<bool, OdinRuntimeError> {
    if let Some((right_id, layout_id)) = heap_object_id(heap, right, symbol)? {
        if layout_id != PYTHON_LIST_LAYOUT_ID {
            return Err(OdinRuntimeError::TypeMismatch {
                expected: "Python list/string 容器",
                actual: format!("{symbol}: 布局对象 {layout_id} 不支持 `in`"),
            });
        }
        let slots = list_slots(heap, right_id, symbol)?;
        for item in slots {
            if vm_eq(heap, left, item, symbol, depth + 1)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let left = value_from_vm(left, symbol)?;
    let right = value_from_vm(right, symbol)?;
    compare(HirCompareOp::In, &left, &right).map_err(|error| provider_failure(symbol, error))
}

fn binary_operation(
    heap: &mut ObjectHeap,
    op: HirBinaryOp,
    left: &VmValue,
    right: &VmValue,
    symbol: &str,
) -> Result<VmValue, OdinRuntimeError> {
    let left_object = heap_object_id(heap, left, symbol)?;
    let right_object = heap_object_id(heap, right, symbol)?;
    for (value, detail) in [(left_object, "左操作数"), (right_object, "右操作数")] {
        if let Some((_, layout_id)) = value {
            if layout_id != PYTHON_LIST_LAYOUT_ID {
                return Err(OdinRuntimeError::TypeMismatch {
                    expected: "Python 标量或 list 二元运算",
                    actual: format!("{symbol}: {detail}为布局对象 {layout_id}（range 不支持二元运算）"),
                });
            }
        }
    }
    let left_list = match left_object {
        Some((id, _)) => Some(id),
        None => None,
    };
    let right_list = match right_object {
        Some((id, _)) => Some(id),
        None => None,
    };
    match (left_list, right_list) {
        (None, None) => {
            let left = value_from_vm(left, symbol)?;
            let right = value_from_vm(right, symbol)?;
            let result = apply_binary(op, left, right).map_err(|error| provider_failure(symbol, error))?;
            value_to_vm(result, symbol)
        }
        (Some(left_id), Some(right_id)) if matches!(op, HirBinaryOp::Add) => {
            let mut elements = list_slots(heap, left_id, symbol)?.to_vec();
            elements.extend_from_slice(list_slots(heap, right_id, symbol)?);
            alloc_list(heap, &elements, symbol)
        }
        (Some(list_id), None) if matches!(op, HirBinaryOp::Mult) => repeat_list(heap, list_id, right, symbol),
        (None, Some(list_id)) if matches!(op, HirBinaryOp::Mult) => repeat_list(heap, list_id, left, symbol),
        _ => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python 列表支持的二元运算（list + list 或 list * int）",
            actual: format!("{symbol}: 列表与 {} 不支持该运算", if left_list.is_some() { "右操作数" } else { "左操作数" }),
        }),
    }
}

fn repeat_list(heap: &mut ObjectHeap, list_id: ObjectId, count: &VmValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let count = list_like_int_from_vm(count, symbol, "Python 列表重复次数（int/bool）")?;
    let slots = list_slots(heap, list_id, symbol)?;
    if count <= 0 || slots.is_empty() {
        return alloc_list(heap, &[], symbol);
    }
    let count = usize::try_from(count)
        .map_err(|_| OdinRuntimeError::TypeMismatch {
            expected: "Python 列表重复次数在 usize 范围", actual: format!("{symbol}: {count}")
        })?;
    let total =
        slots.len().checked_mul(count).filter(|total| *total <= MAX_LIST_REPEAT_ELEMENTS).ok_or_else(|| OdinRuntimeError::TypeMismatch {
            expected: "Python 列表重复结果在目标预算内",
            actual: format!("{symbol}: {} x {count} 超出 {MAX_LIST_REPEAT_ELEMENTS} 元素预算", slots.len()),
        })?;
    let mut elements = Vec::with_capacity(total);
    for _ in 0..count {
        elements.extend_from_slice(slots);
    }
    alloc_list(heap, &elements, symbol)
}

fn builtin_operation(heap: &mut ObjectHeap, builtin: PythonTargetBuiltin, args: &[VmValue], symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let arity_ok = match builtin {
        PythonTargetBuiltin::Len | PythonTargetBuiltin::Bool | PythonTargetBuiltin::Int | PythonTargetBuiltin::Abs => args.len() == 1,
        PythonTargetBuiltin::Str => args.len() <= 1,
        PythonTargetBuiltin::Min | PythonTargetBuiltin::Max => args.len() >= 2,
    };
    if !arity_ok {
        return Err(OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 实参个数 {} 不在当前内建闭包", args.len())));
    }
    match builtin {
        PythonTargetBuiltin::Len => {
            if let Some((id, layout_id)) = heap_object_id(heap, &args[0], symbol)? {
                return match layout_id {
                    PYTHON_LIST_LAYOUT_ID => {
                        let length = i64::try_from(list_slots(heap, id, symbol)?.len())
                            .map_err(|_| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 列表长度超出 i64")))?;
                        Ok(VmValue::I64(length))
                    }
                    PYTHON_RANGE_LAYOUT_ID => range_len_value(heap, id, symbol).map(VmValue::I64),
                    other => Err(OdinRuntimeError::TypeMismatch {
                        expected: "Python list/range 对象",
                        actual: format!("{symbol}: 未知布局对象 {other}"),
                    }),
                };
            }
            scalar_builtin(args, builtin, symbol)
        }
        PythonTargetBuiltin::Bool => match args {
            [] => Ok(VmValue::Bool(false)),
            [value] => Ok(VmValue::Bool(vm_truthy(heap, value, symbol)?)),
            _ => unreachable!("arity 已校验"),
        },
        PythonTargetBuiltin::Str => match args {
            [] => Ok(VmValue::String(String::new())),
            [value] => Ok(VmValue::String(vm_display(heap, value, symbol)?)),
            _ => unreachable!("arity 已校验"),
        },
        PythonTargetBuiltin::Int => {
            if let [VmValue::Object(_)] = args {
                let type_name = object_type_name(heap, &args[0], symbol)?;
                return Err(provider_failure(
                    symbol,
                    PythonError::Raised {
                        kind: "TypeError".to_string(),
                        message: format!("int() argument must be a string or a number, not '{type_name}'"),
                    },
                ));
            }
            scalar_builtin(args, builtin, symbol)
        }
        PythonTargetBuiltin::Abs => {
            if let [VmValue::Object(_)] = args {
                let type_name = object_type_name(heap, &args[0], symbol)?;
                return Err(provider_failure(
                    symbol,
                    PythonError::Raised { kind: "TypeError".to_string(), message: format!("bad operand type for abs(): '{type_name}'") },
                ));
            }
            scalar_builtin(args, builtin, symbol)
        }
        PythonTargetBuiltin::Min | PythonTargetBuiltin::Max => {
            if args.iter().any(|argument| matches!(argument, VmValue::Object(_))) {
                for argument in args {
                    heap_object_id(heap, argument, symbol)?;
                }
                return Err(OdinRuntimeError::TypeMismatch {
                    expected: "Python 标量实参",
                    actual: format!("{symbol}: list/range 对象不在标量 min/max 子集"),
                });
            }
            scalar_builtin(args, builtin, symbol)
        }
    }
}

fn object_type_name(heap: &ObjectHeap, value: &VmValue, symbol: &str) -> Result<&'static str, OdinRuntimeError> {
    match heap_object_id(heap, value, symbol)? {
        Some((_, PYTHON_LIST_LAYOUT_ID)) => Ok("list"),
        Some((_, PYTHON_RANGE_LAYOUT_ID)) => Ok("range"),
        Some((_, _)) => Ok("object"),
        None => Ok(value.type_name()),
    }
}

fn scalar_builtin(args: &[VmValue], builtin: PythonTargetBuiltin, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    let values = args.iter().map(|argument| value_from_vm(argument, symbol)).collect::<Result<Vec<_>, _>>()?;
    let result = apply_builtin(builtin.builtin_name(), values)
        .ok_or_else(|| OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 未注册内建语义")))?
        .map_err(|error| provider_failure(symbol, error))?;
    value_to_vm(result, symbol)
}

/// OVM 载体值 → Python 标量。
///
/// F32、对象和协程不是标量转换的载体；列表对象走独立的堆对象 helper。
fn value_from_vm(value: &VmValue, symbol: &str) -> Result<PythonValue, OdinRuntimeError> {
    Ok(match value {
        VmValue::Null => PythonValue::None,
        VmValue::Bool(flag) => PythonValue::Bool(*flag),
        VmValue::I32(number) => PythonValue::Int(BigInt::from(i64::from(*number))),
        VmValue::I64(number) => PythonValue::Int(BigInt::from(*number)),
        VmValue::F64(number) => PythonValue::Float(*number),
        VmValue::String(text) => PythonValue::Str(text.clone()),
        VmValue::F32(_) | VmValue::Object(_) | VmValue::Coroutine(_) => {
            return Err(OdinRuntimeError::TypeMismatch {
                expected: "Python 标量载体（null/bool/i64/f64/string）",
                actual: format!("{symbol}: {}", value.type_name()),
            });
        }
    })
}

/// Python 值 → OVM 载体值；任意精度整数超出 `i64` 时结构化失败闭合，不截断。
fn value_to_vm(value: PythonValue, symbol: &str) -> Result<VmValue, OdinRuntimeError> {
    match value {
        PythonValue::None => Ok(VmValue::Null),
        PythonValue::Bool(flag) => Ok(VmValue::Bool(flag)),
        PythonValue::Int(number) => number.to_i64().map(VmValue::I64).ok_or_else(|| OdinRuntimeError::TypeMismatch {
            expected: "Python 整数在 OVM i64 载体范围内的结果",
            actual: format!("{symbol}: BigInt {number} 超出 i64 载体"),
        }),
        PythonValue::Float(number) => Ok(VmValue::F64(number)),
        PythonValue::Str(text) => Ok(VmValue::String(text)),
        other => Err(OdinRuntimeError::TypeMismatch {
            expected: "Python 标量目标载体",
            actual: format!("{symbol}: {} 不在当前目标载体闭包", other.repr()),
        }),
    }
}
