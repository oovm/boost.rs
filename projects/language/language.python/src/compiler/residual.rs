//! Python 私有残差 IR 与残差执行器。
//!
//! 残差 IR 是特化（Futamura 第一投影）的输出，只描述尚未在特化期结算的
//! Python 求值步骤；不含任何目标（OVM/Wasm/JVM/CLR/原生）形状或公共 IR。
//! 残差执行器与解释器共用 [`crate::compiler::runtime`] 的算术/比较语义，
//! 用于验证残差程序与解释器/CPython 输出一致。

use std::collections::HashMap;

use num_bigint::BigInt;

pub use crate::compiler::hir::{HirBinaryOp, HirBoolOp, HirCompareOp, HirUnaryOp};
use crate::compiler::runtime::{PythonError, PythonValue, apply_binary, apply_unary, compare};

/// 残差常量（只容纳可作为产物常量的 Python 标量）。
#[derive(Debug, Clone, PartialEq)]
pub enum ResidualConst {
    /// `None`。
    None,
    /// 布尔。
    Bool(bool),
    /// 任意精度整数。
    Int(BigInt),
    /// 浮点。
    Float(f64),
    /// 字符串。
    Str(String),
}

/// 残差表达式。
#[derive(Debug, Clone, PartialEq)]
pub enum ResidualExpr {
    /// 常量。
    Const(ResidualConst),
    /// 在特化期未知的局部变量。
    Load(String),
    /// 二元运算（运行时按 Python 语义裁决）。
    Binary {
        /// 运算符。
        op: HirBinaryOp,
        /// 左操作数。
        left: Box<Self>,
        /// 右操作数。
        right: Box<Self>,
    },
    /// 一元运算。
    Unary {
        /// 运算符。
        op: HirUnaryOp,
        /// 操作数。
        operand: Box<Self>,
    },
    /// 布尔短路运算，返回操作数本身。
    BoolOp {
        /// 运算符。
        op: HirBoolOp,
        /// 按序求值的操作数。
        values: Vec<Self>,
    },
    /// 比较链。
    Compare {
        /// 左操作数。
        left: Box<Self>,
        /// 运算符序列。
        ops: Vec<HirCompareOp>,
        /// 右操作数序列。
        comparators: Vec<Self>,
    },
}

/// 残差语句。
#[derive(Debug, Clone, PartialEq)]
pub enum ResidualStmt {
    /// 局部变量赋值。
    Assign {
        /// 局部名。
        name: String,
        /// 赋值表达式。
        value: ResidualExpr,
    },
    /// 表达式语句（求值后丢弃）。
    Expr(ResidualExpr),
    /// 宿主 `print` 效应（参数在运行时求值，副作用顺序由语句序保留）。
    Print(Vec<ResidualExpr>),
    /// 条件分支（仅未知条件保留，或已知条件选中分支后的嵌套残余）。
    If {
        /// 条件表达式。
        test: ResidualExpr,
        /// 真分支。
        body: Vec<Self>,
        /// 假分支。
        orelse: Vec<Self>,
    },
    /// 条件循环（条件与体均按剩余程序执行）。
    While {
        /// 条件表达式。
        test: ResidualExpr,
        /// 循环体。
        body: Vec<Self>,
    },
    /// 返回（无表达式等价于 `None`）。
    Return(Option<ResidualExpr>),
}

/// 残差函数。
#[derive(Debug, Clone, PartialEq)]
pub struct ResidualFunction {
    /// 函数名。
    pub name: String,
    /// 形参名（与 `arity` 等长）。
    pub params: Vec<String>,
    /// 形参个数。
    pub arity: usize,
    /// 残差语句。
    pub body: Vec<ResidualStmt>,
}

/// 残差程序。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResidualProgram {
    /// 函数残差。
    pub functions: Vec<ResidualFunction>,
    /// 已残差的副作用身份（按源码序，来自 `compiler.specialize` 账本）。
    pub effects: Vec<String>,
}

impl ResidualProgram {
    /// 按函数名查找残差函数。
    pub fn function(&self, name: &str) -> Option<&ResidualFunction> {
        self.functions.iter().find(|function| function.name == name)
    }
}

/// 执行残差函数：返回结果与 `print` 输出。
pub fn run_residual_function(program: &ResidualProgram, name: &str, args: Vec<PythonValue>) -> Result<(PythonValue, Vec<String>), PythonError> {
    let function = program.function(name).ok_or_else(|| PythonError::Runtime(format!("残差函数 `{name}` 不存在")))?;
    if args.len() != function.params.len() {
        return Err(PythonError::Runtime(format!(
            "函数 `{name}` 期望 {} 个实参，得到 {}",
            function.params.len(),
            args.len()
        )));
    }
    let mut locals = HashMap::new();
    for (index, param) in function.params.iter().enumerate() {
        locals.insert(param.clone(), args.get(index).cloned().unwrap_or(PythonValue::None));
    }
    let mut evaluator = ResidualEvaluator { output: Vec::new() };
    let flow = evaluator.run_block(&function.body, &mut locals)?;
    let value = match flow {
        ResidualFlow::Normal => PythonValue::None,
        ResidualFlow::Return(value) => value,
    };
    Ok((value, evaluator.output))
}

enum ResidualFlow {
    Normal,
    Return(PythonValue),
}

struct ResidualEvaluator {
    output: Vec<String>,
}

impl ResidualEvaluator {
    fn run_block(&mut self, statements: &[ResidualStmt], locals: &mut HashMap<String, PythonValue>) -> Result<ResidualFlow, PythonError> {
        for statement in statements {
            match self.run_statement(statement, locals)? {
                ResidualFlow::Normal => {}
                flow @ ResidualFlow::Return(_) => return Ok(flow),
            }
        }
        Ok(ResidualFlow::Normal)
    }

    fn run_statement(&mut self, statement: &ResidualStmt, locals: &mut HashMap<String, PythonValue>) -> Result<ResidualFlow, PythonError> {
        match statement {
            ResidualStmt::Assign { name, value } => {
                let value = self.eval(value, locals)?;
                locals.insert(name.clone(), value);
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::Expr(expression) => {
                let _ = self.eval(expression, locals)?;
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::Print(args) => {
                let values = args.iter().map(|arg| self.eval(arg, locals)).collect::<Result<Vec<_>, _>>()?;
                self.output.push(values.iter().map(PythonValue::display).collect::<Vec<_>>().join(" "));
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::If { test, body, orelse } => {
                if self.eval(test, locals)?.truthy() {
                    self.run_block(body, locals)
                }
                else {
                    self.run_block(orelse, locals)
                }
            }
            ResidualStmt::While { test, body } => {
                while self.eval(test, locals)?.truthy() {
                    match self.run_block(body, locals)? {
                        ResidualFlow::Normal => {}
                        flow @ ResidualFlow::Return(_) => return Ok(flow),
                    }
                }
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::Return(expression) => {
                let value = match expression {
                    Some(expression) => self.eval(expression, locals)?,
                    None => PythonValue::None,
                };
                Ok(ResidualFlow::Return(value))
            }
        }
    }

    fn eval(&self, expression: &ResidualExpr, locals: &HashMap<String, PythonValue>) -> Result<PythonValue, PythonError> {
        match expression {
            ResidualExpr::Const(constant) => Ok(constant_to_value(constant)),
            ResidualExpr::Load(name) => locals
                .get(name)
                .cloned()
                .ok_or_else(|| PythonError::Runtime(format!("残差变量 `{name}` 未定义"))),
            ResidualExpr::Binary { op, left, right } => {
                let left = self.eval(left, locals)?;
                let right = self.eval(right, locals)?;
                apply_binary(*op, left, right)
            }
            ResidualExpr::Unary { op, operand } => {
                let operand = self.eval(operand, locals)?;
                apply_unary(*op, operand)
            }
            ResidualExpr::BoolOp { op, values } => {
                let mut last = PythonValue::None;
                for value in values {
                    last = self.eval(value, locals)?;
                    match op {
                        HirBoolOp::And if !last.truthy() => return Ok(last),
                        HirBoolOp::Or if last.truthy() => return Ok(last),
                        _ => {}
                    }
                }
                Ok(last)
            }
            ResidualExpr::Compare { left, ops, comparators } => {
                let mut previous = self.eval(left, locals)?;
                for (op, comparator) in ops.iter().zip(comparators) {
                    let right = self.eval(comparator, locals)?;
                    if !compare(*op, &previous, &right)? {
                        return Ok(PythonValue::Bool(false));
                    }
                    previous = right;
                }
                Ok(PythonValue::Bool(true))
            }
        }
    }
}

fn constant_to_value(constant: &ResidualConst) -> PythonValue {
    match constant {
        ResidualConst::None => PythonValue::None,
        ResidualConst::Bool(flag) => PythonValue::Bool(*flag),
        ResidualConst::Int(value) => PythonValue::Int(value.clone()),
        ResidualConst::Float(value) => PythonValue::Float(*value),
        ResidualConst::Str(value) => PythonValue::Str(value.clone()),
    }
}
