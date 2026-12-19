//! Python OVM 目标 provider：`py.*` 宿主导入的唯一语义实现。
//!
//! 目标产物只携带 OVM 载体值（`Null`/`Bool`/`I64`/`F64`/`String`）与显式
//! `py.*` 导入；Python 真值、地板除、模、比较、布尔取反和 `print` 的格式化
//! 全部在这里回到 [`crate::compiler::runtime`] 的同一套语义。超出 OVM
//! 标量载体的 Python 值（例如超出 `i64` 的任意精度整数）与宿主缺失 provider
//! 都结构化失败闭合，绝不截断、回绕或伪造零值。

use std::sync::{Arc, Mutex};

use interpreter_vm_ovm::{
    ObjectHeap, Value as VmValue,
    error::OdinRuntimeError,
    host::{HostImport, HostProvider},
};
use boost_math::numeric::bigint::BigInteger as BigInt;

use crate::compiler::{
    residual::{HirBinaryOp, HirCompareOp, HirUnaryOp},
    runtime::{PythonError, PythonValue, apply_binary, apply_unary, compare},
};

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
            "py.print" => PythonImportOp::Print,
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
    Print,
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
            PythonImportOp::Print => "py.print",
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
    fn call(&self, args: &[VmValue], _heap: &mut ObjectHeap) -> Result<VmValue, OdinRuntimeError> {
        match self.operation {
            PythonImportOp::Binary(op) => {
                self.require_arity(args, 2)?;
                let left = value_from_vm(&args[0], self.symbol())?;
                let right = value_from_vm(&args[1], self.symbol())?;
                let result = apply_binary(op, left, right).map_err(|error| provider_failure(self.symbol(), error))?;
                value_to_vm(result, self.symbol())
            }
            PythonImportOp::Unary(op) => {
                self.require_arity(args, 1)?;
                let operand = value_from_vm(&args[0], self.symbol())?;
                let result = apply_unary(op, operand).map_err(|error| provider_failure(self.symbol(), error))?;
                value_to_vm(result, self.symbol())
            }
            PythonImportOp::Compare(op) => {
                self.require_arity(args, 2)?;
                let left = value_from_vm(&args[0], self.symbol())?;
                let right = value_from_vm(&args[1], self.symbol())?;
                let result = compare(op, &left, &right).map_err(|error| provider_failure(self.symbol(), error))?;
                Ok(VmValue::Bool(result))
            }
            PythonImportOp::Truthy => {
                self.require_arity(args, 1)?;
                let value = value_from_vm(&args[0], self.symbol())?;
                Ok(VmValue::Bool(value.truthy()))
            }
            PythonImportOp::Print => {
                let values = args.iter().map(|argument| value_from_vm(argument, self.symbol())).collect::<Result<Vec<_>, _>>()?;
                let line = values.iter().map(PythonValue::display).collect::<Vec<_>>().join(" ");
                let mut trace = self.trace.lock().map_err(|_| OdinRuntimeError::ModuleLoad("Python 目标 provider trace 锁中毒".to_string()))?;
                trace.push(line);
                Ok(VmValue::Null)
            }
        }
    }
}

fn provider_failure(symbol: &str, error: PythonError) -> OdinRuntimeError {
    OdinRuntimeError::ModuleLoad(format!("Python 目标 provider `{symbol}` 求值失败: {error}"))
}

/// OVM 载体值 → Python 值。
///
/// F32、对象和协程不是当前 Python 目标闭包的标量载体，遇到即结构化失败。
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
