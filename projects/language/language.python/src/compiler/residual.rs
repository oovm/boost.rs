//! Python 私有残差 IR 与残差执行器。
//!
//! 残差 IR 是特化（Futamura 第一投影）的输出，只描述尚未在特化期结算的
//! Python 求值步骤；不含任何目标（OVM/Wasm/JVM/CLR/原生）形状或公共 IR。
//! 残差执行器与解释器共用 [`crate::compiler::runtime`] 的算术/比较语义，
//! 用于验证残差程序与解释器/CPython 输出一致。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::compiler::runtime::PythonError::Raised;

use boost_math::numeric::bigint::BigInteger as BigInt;

pub use crate::compiler::hir::{HirBinaryOp, HirBoolOp, HirCompareOp, HirUnaryOp};
use crate::compiler::runtime::{
    PythonError, PythonIterator, PythonValue, apply_binary, apply_builtin, apply_list_method, apply_unary, compare, list_get, list_set,
    list_slice,
};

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
    /// 引用语义列表字面量。
    List(Vec<Self>),
    /// 下标读取（列表或字符串）。
    Subscript {
        /// 容器。
        value: Box<Self>,
        /// 下标。
        index: Box<Self>,
    },
    /// 切片读取（`value[lower:upper:step]`），返回新容器。
    SliceSubscript {
        /// 容器。
        value: Box<Self>,
        /// 起始（含），省略为 `None`。
        lower: Option<Box<Self>>,
        /// 结束（不含），省略为 `None`。
        upper: Option<Box<Self>>,
        /// 步长，省略为 `None`。
        step: Option<Box<Self>>,
    },
    /// 通用内建调用（当前支持 `len`、`range`）。
    Builtin {
        /// 内建名。
        name: String,
        /// 实参。
        args: Vec<Self>,
    },
    /// 方法调用（按运行时接收者类型分派对象方法/列表方法）。
    MethodCall {
        /// 接收者。
        receiver: Box<Self>,
        /// 方法名。
        method: String,
        /// 实参。
        args: Vec<Self>,
    },
    /// 属性读取（动态对象）。
    Attribute {
        /// 对象。
        value: Box<Self>,
        /// 属性名。
        attr: String,
    },
    /// 模块内用户函数调用。
    Call {
        /// 函数名。
        function: String,
        /// 实参。
        args: Vec<Self>,
    },
    /// 类构造（创建对象并调用 `__init__`）。
    Construct {
        /// 类名。
        class: String,
        /// 构造实参。
        args: Vec<Self>,
    },
    /// 异常实例构造（`ValueError("boom")`）。
    Exception {
        /// 异常类型名。
        kind: String,
        /// 消息实参。
        args: Vec<Self>,
    },
    /// 异常类型对象（`ValueError`）。
    ExceptionType(String),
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
    /// 下标赋值（先求右值，再求容器与下标）。
    SubscriptAssign {
        /// 右值。
        value: ResidualExpr,
        /// 容器。
        container: ResidualExpr,
        /// 下标。
        index: ResidualExpr,
    },
    /// 属性赋值（先求右值，再求对象）。
    AttributeAssign {
        /// 右值。
        value: ResidualExpr,
        /// 对象。
        object: ResidualExpr,
        /// 属性名。
        attr: String,
    },
    /// 迭代循环（列表/字符串/`range`）。
    For {
        /// 每轮绑定的局部名。
        target: String,
        /// 可迭代表达式（循环前求值一次）。
        iter: ResidualExpr,
        /// 循环体。
        body: Vec<Self>,
    },
    /// `break`（仅循环体内）。
    Break,
    /// `continue`（仅循环体内）。
    Continue,
    /// try / except / else / finally。
    Try {
        /// 受保护语句。
        body: Vec<Self>,
        /// 异常处理器。
        handlers: Vec<ResidualExcept>,
        /// 无异常时执行的 else。
        orelse: Vec<Self>,
        /// 始终执行的 finally。
        finalbody: Vec<Self>,
    },
    /// `raise`（`None` 表示重抛当前异常）。
    Raise(Option<ResidualExpr>),
    /// 返回（无表达式等价于 `None`）。
    Return(Option<ResidualExpr>),
}

/// 残差异常处理器。
#[derive(Debug, Clone, PartialEq)]
pub struct ResidualExcept {
    /// 匹配的异常类型名（`None` 为捕获全部）。
    pub type_name: Option<String>,
    /// 捕获异常值的可选绑定名。
    pub name: Option<String>,
    /// 处理器语句。
    pub body: Vec<ResidualStmt>,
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

/// 残差类定义。
#[derive(Debug, Clone, PartialEq)]
pub struct ResidualClass {
    /// 类名。
    pub name: String,
    /// 方法残差（形参首项为接收者）。
    pub methods: Vec<ResidualFunction>,
}

/// 残差程序。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResidualProgram {
    /// 函数残差。
    pub functions: Vec<ResidualFunction>,
    /// 类方法残差。
    pub classes: Vec<ResidualClass>,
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
    let function = program.function(name).cloned().ok_or_else(|| PythonError::Runtime(format!("残差函数 `{name}` 不存在")))?;
    let mut evaluator = ResidualEvaluator { program, output: Vec::new(), exception_stack: Vec::new() };
    let value = evaluator.call_function(&function, args)?;
    Ok((value, evaluator.output))
}

enum ResidualFlow {
    Normal,
    Return(PythonValue),
    Break,
    Continue,
}

struct ResidualEvaluator<'a> {
    program: &'a ResidualProgram,
    output: Vec<String>,
    exception_stack: Vec<(String, String)>,
}

impl<'a> ResidualEvaluator<'a> {
    fn call_function(&mut self, function: &ResidualFunction, args: Vec<PythonValue>) -> Result<PythonValue, PythonError> {
        if args.len() != function.params.len() {
            return Err(PythonError::Runtime(format!(
                "函数 `{}` 期望 {} 个实参，得到 {}",
                function.name,
                function.params.len(),
                args.len()
            )));
        }
        let mut locals = HashMap::new();
        for (index, param) in function.params.iter().enumerate() {
            locals.insert(param.clone(), args.get(index).cloned().unwrap_or(PythonValue::None));
        }
        match self.run_block(&function.body, &mut locals)? {
            ResidualFlow::Return(value) => Ok(value),
            ResidualFlow::Normal => Ok(PythonValue::None),
            ResidualFlow::Break | ResidualFlow::Continue => {
                Err(PythonError::Runtime(format!("函数 `{}` 中 break/continue 越出循环", function.name)))
            }
        }
    }

    fn call_method(&mut self, receiver: PythonValue, method: &str, args: Vec<PythonValue>) -> Result<PythonValue, PythonError> {
        match &receiver {
            PythonValue::Object { class, .. } => {
                let method_function = self
                    .program
                    .classes
                    .iter()
                    .find(|candidate| candidate.name == *class)
                    .and_then(|class| class.methods.iter().find(|method_function| method_function.name == method))
                    .cloned()
                    .ok_or_else(|| Raised {
                        kind: "AttributeError".to_string(),
                        message: format!("`{class}` object has no attribute `{method}`"),
                    })?;
                let mut argv = Vec::with_capacity(args.len() + 1);
                argv.push(receiver);
                argv.extend(args);
                self.call_function(&method_function, argv)
            }
            _ => apply_list_method(receiver, method, args),
        }
    }

    fn run_block(&mut self, statements: &[ResidualStmt], locals: &mut HashMap<String, PythonValue>) -> Result<ResidualFlow, PythonError> {
        for statement in statements {
            match self.run_statement(statement, locals)? {
                ResidualFlow::Normal => {}
                flow @ (ResidualFlow::Return(_) | ResidualFlow::Break | ResidualFlow::Continue) => return Ok(flow),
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
                        ResidualFlow::Normal | ResidualFlow::Continue => {}
                        ResidualFlow::Break => break,
                        flow @ ResidualFlow::Return(_) => return Ok(flow),
                    }
                }
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::SubscriptAssign { value, container, index } => {
                let value = self.eval(value, locals)?;
                let container = self.eval(container, locals)?;
                let index = self.eval(index, locals)?;
                list_set(&container, &index, value)?;
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::AttributeAssign { value, object, attr } => {
                let value = self.eval(value, locals)?;
                let object = self.eval(object, locals)?;
                match object {
                    PythonValue::Object { attrs, .. } => {
                        attrs.borrow_mut().insert(attr.clone(), value);
                    }
                    other => {
                        return Err(Raised {
                            kind: "AttributeError".to_string(),
                            message: format!("`{}` object has no attribute `{attr}`", other.repr()),
                        });
                    }
                }
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::For { target, iter, body } => {
                let iterable = self.eval(iter, locals)?;
                let mut iterator = PythonIterator::for_value(&iterable)?;
                while let Some(item) = iterator.next() {
                    locals.insert(target.clone(), item);
                    match self.run_block(body, locals)? {
                        ResidualFlow::Normal | ResidualFlow::Continue => {}
                        ResidualFlow::Break => break,
                        flow @ ResidualFlow::Return(_) => return Ok(flow),
                    }
                }
                Ok(ResidualFlow::Normal)
            }
            ResidualStmt::Break => Ok(ResidualFlow::Break),
            ResidualStmt::Continue => Ok(ResidualFlow::Continue),
            ResidualStmt::Try { body, handlers, orelse, finalbody } => {
                let mut outcome = self.run_block(body, locals);
                if matches!(&outcome, Ok(ResidualFlow::Normal)) && !orelse.is_empty() {
                    outcome = self.run_block(orelse, locals);
                }
                let raised = match &outcome {
                    Err(Raised { kind, message }) => Some((kind.clone(), message.clone())),
                    _ => None,
                };
                if let Some((kind, message)) = raised {
                    for handler in handlers {
                        let matched = handler.type_name.as_ref().is_none_or(|expected| expected == &kind);
                        if matched {
                            if let Some(name) = &handler.name {
                                locals.insert(name.clone(), PythonValue::Exception { kind: kind.clone(), message: message.clone() });
                            }
                            self.exception_stack.push((kind.clone(), message.clone()));
                            outcome = self.run_block(&handler.body, locals);
                            self.exception_stack.pop();
                            break;
                        }
                    }
                }
                if !finalbody.is_empty() {
                    match self.run_block(finalbody, locals) {
                        Ok(ResidualFlow::Normal) => {}
                        Ok(flow) => return Ok(flow),
                        Err(error) => return Err(error),
                    }
                }
                outcome
            }
            ResidualStmt::Raise(expression) => {
                let (kind, message) = match expression {
                    Some(expression) => match self.eval(expression, locals)? {
                        PythonValue::Exception { kind, message } => (kind, message),
                        PythonValue::ExceptionType(kind) => (kind, String::new()),
                        other => {
                            ("TypeError".to_string(), format!("exceptions must derive from BaseException, got {}", other.repr()))
                        }
                    },
                    None => self
                        .exception_stack
                        .last()
                        .cloned()
                        .ok_or_else(|| PythonError::Runtime("No active exception to reraise".to_string()))?,
                };
                Err(Raised { kind, message })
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

    fn eval(&mut self, expression: &ResidualExpr, locals: &HashMap<String, PythonValue>) -> Result<PythonValue, PythonError> {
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
            ResidualExpr::List(elements) => {
                let values = elements.iter().map(|element| self.eval(element, locals)).collect::<Result<Vec<_>, _>>()?;
                Ok(PythonValue::List(Rc::new(RefCell::new(values))))
            }
            ResidualExpr::Subscript { value, index } => {
                let value = self.eval(value, locals)?;
                let index = self.eval(index, locals)?;
                list_get(&value, &index)
            }
            ResidualExpr::SliceSubscript { value, lower, upper, step } => {
                let value = self.eval(value, locals)?;
                let lower = lower.as_ref().map(|bound| self.eval(bound, locals)).transpose()?;
                let upper = upper.as_ref().map(|bound| self.eval(bound, locals)).transpose()?;
                let step = step.as_ref().map(|bound| self.eval(bound, locals)).transpose()?;
                list_slice(&value, lower.as_ref(), upper.as_ref(), step.as_ref())
            }
            ResidualExpr::Builtin { name, args } => {
                let values = args.iter().map(|arg| self.eval(arg, locals)).collect::<Result<Vec<_>, _>>()?;
                apply_builtin(name, values)
                    .unwrap_or_else(|| Err(PythonError::Runtime(format!("残差内建 `{name}` 不在当前子集"))))
            }
            ResidualExpr::MethodCall { receiver, method, args } => {
                let receiver = self.eval(receiver, locals)?;
                let values = args.iter().map(|arg| self.eval(arg, locals)).collect::<Result<Vec<_>, _>>()?;
                self.call_method(receiver, method, values)
            }
            ResidualExpr::Attribute { value, attr } => {
                let object = self.eval(value, locals)?;
                match object {
                    PythonValue::Object { class, attrs } => attrs.borrow().get(attr).cloned().ok_or_else(|| Raised {
                        kind: "AttributeError".to_string(),
                        message: format!("`{class}` object has no attribute `{attr}`"),
                    }),
                    other => Err(Raised {
                        kind: "AttributeError".to_string(),
                        message: format!("`{}` object has no attribute `{attr}`", other.repr()),
                    }),
                }
            }
            ResidualExpr::Call { function, args } => {
                let values = args.iter().map(|arg| self.eval(arg, locals)).collect::<Result<Vec<_>, _>>()?;
                let target = self
                    .program
                    .function(function)
                    .cloned()
                    .ok_or_else(|| PythonError::Runtime(format!("残差函数 `{function}` 不存在")))?;
                self.call_function(&target, values)
            }
            ResidualExpr::Construct { class, args } => {
                if !self.program.classes.iter().any(|candidate| candidate.name == *class) {
                    return Err(Raised {
                        kind: "NameError".to_string(),
                        message: format!("名称 `{class}` 未定义"),
                    });
                }
                let values = args.iter().map(|arg| self.eval(arg, locals)).collect::<Result<Vec<_>, _>>()?;
                let object = PythonValue::Object { class: class.clone(), attrs: Rc::new(RefCell::new(HashMap::new())) };
                let has_init = self
                    .program
                    .classes
                    .iter()
                    .find(|candidate| candidate.name == *class)
                    .is_some_and(|class| class.methods.iter().any(|method| method.name == "__init__"));
                if has_init {
                    let _ = self.call_method(object.clone(), "__init__", values)?;
                }
                Ok(object)
            }
            ResidualExpr::Exception { kind, args } => {
                let values = args.iter().map(|arg| self.eval(arg, locals)).collect::<Result<Vec<_>, _>>()?;
                let message = values.iter().map(PythonValue::display).collect::<Vec<_>>().join(" ");
                Ok(PythonValue::Exception { kind: kind.clone(), message })
            }
            ResidualExpr::ExceptionType(kind) => Ok(PythonValue::ExceptionType(kind.clone())),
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
