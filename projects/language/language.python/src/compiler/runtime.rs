//! Python 独立解释器与语义。
//!
//! 作为 Boost 正则项，解释器刻意保留 Python 的任意精度整数、`//` 向下取整、
//! 引用列表共享、负索引、真值规则与 `and`/`or` 返回操作数语义。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use data_text_core::{Builder, parser::session::ParseSession, source::SourceText};
use data_text_python::{PythonBuilder, PythonLanguage};

use crate::compiler::hir::{self, HirBinaryOp, HirBoolOp, HirCompareOp, HirUnaryOp};
use crate::compiler::mir::{self, MirClass, MirExcept, MirExpr, MirFunction, MirProgram, MirStmt, MirTarget};

/// 公开的任意精度整数类型别名。
pub use boost_math::numeric::bigint::BigInteger as BigInt;

/// Python 值。
#[derive(Debug, Clone, PartialEq)]
pub enum PythonValue {
    /// 任意精度整数。
    Int(BigInt),
    /// 浮点数。
    Float(f64),
    /// 字符串。
    Str(String),
    /// 布尔值。
    Bool(bool),
    /// `None`。
    None,
    /// 引用语义列表（共享别名）。
    List(Rc<RefCell<Vec<PythonValue>>>),
    /// 内建异常类型对象（`ValueError` 等）。
    ExceptionType(String),
    /// 异常实例。
    Exception {
        /// 异常类型名。
        kind: String,
        /// 异常消息。
        message: String,
    },
    /// 类对象。
    Class(String),
    /// `range` 可迭代对象（不可变、可重复迭代）。
    Range {
        /// 起始（含）。
        start: BigInt,
        /// 结束（不含）。
        stop: BigInt,
        /// 步长（非零）。
        step: BigInt,
    },
    /// 动态属性对象（引用语义）。
    Object {
        /// 类名。
        class: String,
        /// 动态属性表。
        attrs: Rc<RefCell<HashMap<String, PythonValue>>>,
    },
}

impl PythonValue {
    /// 创建新的整数。
    pub fn int(value: i64) -> Self {
        Self::Int(BigInt::from(value))
    }

    /// Python `repr()` 文本。
    pub fn repr(&self) -> String {
        match self {
            Self::Int(value) => value.to_string(),
            Self::Float(value) => format!("{value}"),
            Self::Str(value) => format!("'{value}'"),
            Self::Bool(value) => if *value { "True" } else { "False" }.to_string(),
            Self::None => "None".to_string(),
            Self::List(items) => {
                let parts: Vec<String> = items.borrow().iter().map(Self::repr).collect();
                format!("[{}]", parts.join(", "))
            }
            Self::ExceptionType(name) => format!("<class '{name}'>"),
            Self::Exception { kind, message } => format!("{kind}('{message}')"),
            Self::Class(name) => format!("<class '__main__.{name}'>"),
            Self::Range { start, stop, step } => {
                if step == &BigInt::from(1u64) {
                    format!("range({start}, {stop})")
                }
                else {
                    format!("range({start}, {stop}, {step})")
                }
            }
            Self::Object { class, .. } => format!("<__main__.{class} object>"),
        }
    }

    /// Python `str()` 文本。
    pub fn display(&self) -> String {
        match self {
            Self::Str(value) => value.clone(),
            Self::Exception { message, .. } => message.clone(),
            Self::ExceptionType(name) => name.clone(),
            Self::Class(name) => format!("<class '__main__.{name}'>"),
            Self::Range { start, stop, step } => {
                if step == &BigInt::from(1u64) {
                    format!("range({start}, {stop})")
                }
                else {
                    format!("range({start}, {stop}, {step})")
                }
            }
            other => other.repr(),
        }
    }

    pub(crate) fn truthy(&self) -> bool {
        match self {
            Self::Int(value) => value != &BigInt::from(0u64),
            Self::Float(value) => *value != 0.0,
            Self::Str(value) => !value.is_empty(),
            Self::Bool(value) => *value,
            Self::None => false,
            Self::List(items) => !items.borrow().is_empty(),
            Self::Range { start, stop, step } => range_len(start, stop, step) != BigInt::from(0u64),
            Self::ExceptionType(_) | Self::Exception { .. } | Self::Class(_) | Self::Object { .. } => true,
        }
    }

    fn as_int_like(&self) -> Option<BigInt> {
        match self {
            Self::Int(value) => Some(value.clone()),
            Self::Bool(value) => Some(BigInt::from(i64::from(*value))),
            _ => None,
        }
    }
}

/// Python 编译/运行错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PythonError {
    /// 语法或子集边界错误。
    Syntax(String),
    /// 运行时错误。
    Runtime(String),
    /// 未捕获的 Python 异常。
    Raised {
        /// 异常类型名。
        kind: String,
        /// 异常消息。
        message: String,
    },
}

impl fmt::Display for PythonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(detail) => write!(formatter, "Python 语法错误: {detail}"),
            Self::Runtime(detail) => write!(formatter, "Python 运行时错误: {detail}"),
            Self::Raised { kind, message } => write!(formatter, "未捕获异常 {kind}: {message}"),
        }
    }
}

impl std::error::Error for PythonError {}

/// 解析、编译并执行 Python 子集；返回入口函数结果与 `print` 输出。
pub fn run_function(source: &str, entry: &str, args: Vec<PythonValue>) -> Result<(PythonValue, Vec<String>), PythonError> {
    let mut interpreter = PythonInterpreter::from_source(source)?;
    let value = interpreter.call(entry, args)?;
    Ok((value, interpreter.take_output()))
}

/// 解析 Python 源码并经 HIR 降为解释器/特化共用的私有 MIR。
pub(crate) fn compile_mir(source: &str) -> Result<MirProgram, PythonError> {
    let text = SourceText::new(source);
    let language = PythonLanguage::default();
    let builder = PythonBuilder::new(&language);
    let mut session = ParseSession::<PythonLanguage>::default();
    let output = builder.build(&text, &[], &mut session);
    let root = output.result.map_err(|error| PythonError::Syntax(error.to_string()))?;
    let hir = hir::lower_root(&root).map_err(|error| PythonError::Syntax(error.0))?;
    Ok(mir::lower_program(&hir))
}

/// Python 独立语言解释器。
pub struct PythonInterpreter {
    functions: HashMap<String, MirFunction>,
    classes: HashMap<String, MirClass>,
    globals: HashMap<String, PythonValue>,
    output: Vec<String>,
    initialized: bool,
    call_depth: usize,
    exception_stack: Vec<(String, String)>,
    program: MirProgram,
}

impl PythonInterpreter {
    /// 从 Python 源码建立解释器（先解析为 AST，再经 HIR/MIR 降级）。
    pub fn from_source(source: &str) -> Result<Self, PythonError> {
        let program = compile_mir(source)?;
        let functions = program.functions.iter().cloned().map(|function| (function.name.clone(), function)).collect();
        let classes = program.classes.iter().cloned().map(|class| (class.name.clone(), class)).collect();
        Ok(Self {
            functions,
            classes,
            globals: HashMap::new(),
            output: Vec::new(),
            initialized: false,
            call_depth: 0,
            exception_stack: Vec::new(),
            program,
        })
    }

    /// 调用已定义函数并按 Python 语义执行顶层语句。
    pub fn call(&mut self, entry: &str, args: Vec<PythonValue>) -> Result<PythonValue, PythonError> {
        self.ensure_initialized()?;
        let function = self
            .functions
            .get(entry)
            .cloned()
            .ok_or_else(|| PythonError::Runtime(format!("函数 `{entry}` 不存在")))?;
        self.call_function(&function, args)
    }

    /// 取走 `print` 捕获的输出。
    pub fn take_output(&mut self) -> Vec<String> {
        std::mem::take(&mut self.output)
    }

    fn ensure_initialized(&mut self) -> Result<(), PythonError> {
        if self.initialized {
            return Ok(());
        }
        self.initialized = true;
        let mut frame = Frame::global();
        let statements = self.program.top_level.clone();
        match self.execute_block(&statements, &mut frame)? {
            Flow::Return(_) => return Err(PythonError::Runtime("顶层不允许 return".to_string())),
            Flow::Break | Flow::Continue => return Err(PythonError::Runtime("顶层不允许 break/continue".to_string())),
            Flow::Normal => {}
        }
        Ok(())
    }

    fn call_function(&mut self, function: &MirFunction, args: Vec<PythonValue>) -> Result<PythonValue, PythonError> {
        if self.call_depth >= 512 {
            return Err(PythonError::Runtime("递归深度超过 512".to_string()));
        }
        if args.len() != function.params.len() {
            return Err(PythonError::Runtime(format!(
                "函数 `{}` 期望 {} 个实参，得到 {}",
                function.name,
                function.params.len(),
                args.len()
            )));
        }
        self.call_depth += 1;
        let mut frame = Frame::function();
        for (name, value) in function.params.iter().zip(args) {
            frame.locals.insert(name.clone(), value);
        }
        let result = match self.execute_block(&function.body, &mut frame) {
            Ok(Flow::Return(value)) => Ok(value),
            Ok(Flow::Normal) => Ok(PythonValue::None),
            Ok(Flow::Break | Flow::Continue) => Err(PythonError::Runtime(format!("函数 `{}` 中 break/continue 越出循环", function.name))),
            Err(error) => Err(error),
        };
        self.call_depth -= 1;
        result
    }

    fn execute_block(&mut self, statements: &[MirStmt], frame: &mut Frame) -> Result<Flow, PythonError> {
        for statement in statements {
            let flow = self.execute_statement(statement, frame)?;
            if !matches!(flow, Flow::Normal) {
                return Ok(flow);
            }
        }
        Ok(Flow::Normal)
    }

    fn execute_statement(&mut self, statement: &MirStmt, frame: &mut Frame) -> Result<Flow, PythonError> {
        match statement {
            MirStmt::Try { body, handlers, orelse, finalbody } => {
                self.execute_try(body, handlers, orelse, finalbody, frame)
            }
            MirStmt::Raise(expression) => {
                let (kind, message) = match expression {
                    Some(expression) => match self.eval(expression, frame)? {
                        PythonValue::Exception { kind, message } => (kind, message),
                        PythonValue::ExceptionType(kind) => (kind, String::new()),
                        other => (
                            "TypeError".to_string(),
                            format!("exceptions must derive from BaseException, got {}", other.repr()),
                        ),
                    },
                    None => self
                        .exception_stack
                        .last()
                        .cloned()
                        .ok_or_else(|| PythonError::Runtime("No active exception to reraise".to_string()))?,
                };
                Err(PythonError::Raised { kind, message })
            }
            MirStmt::Assign { target, value } => {
                let value = self.eval(value, frame)?;
                self.assign(target, value, frame)?;
                Ok(Flow::Normal)
            }
            MirStmt::AugAssign { target, op, value } => {
                let right = self.eval(value, frame)?;
                let current = self.read_target(target, frame)?;
                let result = apply_binary(*op, current, right)?;
                self.assign(target, result, frame)?;
                Ok(Flow::Normal)
            }
            MirStmt::Expr(expression) => {
                self.eval(expression, frame)?;
                Ok(Flow::Normal)
            }
            MirStmt::Return(expression) => {
                let value = match expression {
                    Some(expression) => self.eval(expression, frame)?,
                    None => PythonValue::None,
                };
                Ok(Flow::Return(value))
            }
            MirStmt::If { test, body, orelse } => {
                if self.eval(test, frame)?.truthy() {
                    self.execute_block(body, frame)
                } else {
                    self.execute_block(orelse, frame)
                }
            }
            MirStmt::While { test, body } => {
                loop {
                    if !self.eval(test, frame)?.truthy() {
                        break;
                    }
                    match self.execute_block(body, frame)? {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                }
                Ok(Flow::Normal)
            }
            MirStmt::For { target, iter, body } => {
                let iterable = self.eval(iter, frame)?;
                let mut iterator = PythonIterator::for_value(&iterable)?;
                while let Some(item) = iterator.next() {
                    self.assign(target, item, frame)?;
                    match self.execute_block(body, frame)? {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                }
                Ok(Flow::Normal)
            }
            MirStmt::Break => Ok(Flow::Break),
            MirStmt::Continue => Ok(Flow::Continue),
            MirStmt::Pass => Ok(Flow::Normal),
        }
    }

    fn execute_try(
        &mut self,
        body: &[MirStmt],
        handlers: &[MirExcept],
        orelse: &[MirStmt],
        finalbody: &[MirStmt],
        frame: &mut Frame,
    ) -> Result<Flow, PythonError> {
        let mut outcome = self.execute_block(body, frame);
        if matches!(&outcome, Ok(Flow::Normal)) && !orelse.is_empty() {
            outcome = self.execute_block(orelse, frame);
        }
        let raised = match &outcome {
            Err(PythonError::Raised { kind, message }) => Some((kind.clone(), message.clone())),
            _ => None,
        };
        if let Some((kind, message)) = raised {
            for handler in handlers {
                let matched = match &handler.type_expr {
                    None => true,
                    Some(expression) => match self.eval(expression, frame)? {
                        PythonValue::ExceptionType(name) => name == kind,
                        PythonValue::Exception { kind: handler_kind, .. } => handler_kind == kind,
                        _ => false,
                    },
                };
                if matched {
                    if let Some(name) = &handler.name {
                        let value = PythonValue::Exception { kind: kind.clone(), message: message.clone() };
                        if frame.global {
                            self.globals.insert(name.clone(), value);
                        } else {
                            frame.locals.insert(name.clone(), value);
                        }
                    }
                    self.exception_stack.push((kind.clone(), message.clone()));
                    outcome = self.execute_block(&handler.body, frame);
                    self.exception_stack.pop();
                    break;
                }
            }
        }
        if !finalbody.is_empty() {
            let final_flow = self.execute_block(finalbody, frame)?;
            if !matches!(final_flow, Flow::Normal) {
                return Ok(final_flow);
            }
        }
        outcome
    }

    fn read_target(&mut self, target: &MirTarget, frame: &mut Frame) -> Result<PythonValue, PythonError> {
        match target {
            MirTarget::Name(name) => self.get_name(name, frame),
            MirTarget::Attribute { value, attr } => {
                let object = self.eval(value, frame)?;
                get_attribute(&object, attr)
            }
            MirTarget::Subscript { value, index } => {
                let container = self.eval(value, frame)?;
                let index = self.eval(index, frame)?;
                list_get(&container, &index)
            }
        }
    }

    fn assign(&mut self, target: &MirTarget, value: PythonValue, frame: &mut Frame) -> Result<(), PythonError> {
        match target {
            MirTarget::Name(name) => {
                if frame.global {
                    self.globals.insert(name.clone(), value);
                } else {
                    frame.locals.insert(name.clone(), value);
                }
                Ok(())
            }
            MirTarget::Attribute { value: object_expr, attr } => {
                let object = self.eval(object_expr, frame)?;
                match object {
                    PythonValue::Object { attrs, .. } => {
                        attrs.borrow_mut().insert(attr.clone(), value);
                        Ok(())
                    }
                    other => Err(PythonError::Raised {
                        kind: "AttributeError".to_string(),
                        message: format!("`{}` object has no attribute `{attr}`", other.repr()),
                    }),
                }
            }
            MirTarget::Subscript { value: container_expr, index } => {
                let container = self.eval(container_expr, frame)?;
                let index = self.eval(index, frame)?;
                list_set(&container, &index, value)
            }
        }
    }

    fn get_name(&self, name: &str, frame: &Frame) -> Result<PythonValue, PythonError> {
        if !frame.global {
            if let Some(value) = frame.locals.get(name) {
                return Ok(value.clone());
            }
        }
        if is_exception_name(name) {
            return Ok(PythonValue::ExceptionType(name.to_string()));
        }
        if self.classes.contains_key(name) {
            return Ok(PythonValue::Class(name.to_string()));
        }
        self.globals
            .get(name)
            .cloned()
            .ok_or_else(|| PythonError::Runtime(format!("名称 `{name}` 未定义")))
    }

    fn eval(&mut self, expression: &MirExpr, frame: &mut Frame) -> Result<PythonValue, PythonError> {
        match expression {
            MirExpr::Int(value) => Ok(PythonValue::Int(value.clone())),
            MirExpr::Float(value) => Ok(PythonValue::Float(*value)),
            MirExpr::Str(value) => Ok(PythonValue::Str(value.clone())),
            MirExpr::Bool(value) => Ok(PythonValue::Bool(*value)),
            MirExpr::None => Ok(PythonValue::None),
            MirExpr::Name(name) => self.get_name(name, frame),
            MirExpr::Binary { op, left, right } => {
                let left = self.eval(left, frame)?;
                let right = self.eval(right, frame)?;
                apply_binary(*op, left, right)
            }
            MirExpr::Unary { op, operand } => {
                let operand = self.eval(operand, frame)?;
                apply_unary(*op, operand)
            }
            MirExpr::BoolOp { op, values } => {
                let mut last = PythonValue::None;
                for value in values {
                    last = self.eval(value, frame)?;
                    match op {
                        HirBoolOp::And if !last.truthy() => return Ok(last),
                        HirBoolOp::Or if last.truthy() => return Ok(last),
                        _ => {}
                    }
                }
                Ok(last)
            }
            MirExpr::Compare { left, ops, comparators } => {
                let mut previous = self.eval(left, frame)?;
                for (op, comparator) in ops.iter().zip(comparators) {
                    let right = self.eval(comparator, frame)?;
                    if !compare(*op, &previous, &right)? {
                        return Ok(PythonValue::Bool(false));
                    }
                    previous = right;
                }
                Ok(PythonValue::Bool(true))
            }
            MirExpr::Call { callee, args } => {
                let values = args.iter().map(|arg| self.eval(arg, frame)).collect::<Result<Vec<_>, _>>()?;
                self.call_callee(callee, values, frame)
            }
            MirExpr::Attribute { value, attr } => {
                let object = self.eval(value, frame)?;
                get_attribute(&object, attr)
            }
            MirExpr::Subscript { value, index } => {
                let container = self.eval(value, frame)?;
                let index = self.eval(index, frame)?;
                list_get(&container, &index)
            }
            MirExpr::SliceSubscript { value, lower, upper, step } => {
                let container = self.eval(value, frame)?;
                let lower = lower.as_ref().map(|bound| self.eval(bound, frame)).transpose()?;
                let upper = upper.as_ref().map(|bound| self.eval(bound, frame)).transpose()?;
                let step = step.as_ref().map(|bound| self.eval(bound, frame)).transpose()?;
                list_slice(&container, lower.as_ref(), upper.as_ref(), step.as_ref())
            }
            MirExpr::List(items) => {
                let values = items.iter().map(|item| self.eval(item, frame)).collect::<Result<Vec<_>, _>>()?;
                Ok(PythonValue::List(Rc::new(RefCell::new(values))))
            }
        }
    }

    fn call_callee(&mut self, callee: &MirExpr, args: Vec<PythonValue>, frame: &mut Frame) -> Result<PythonValue, PythonError> {
        match callee {
            MirExpr::Name(name) if name == "print" => {
                let line = args.iter().map(PythonValue::display).collect::<Vec<_>>().join(" ");
                self.output.push(line);
                Ok(PythonValue::None)
            }
            MirExpr::Name(name) if is_builtin_name(name) => apply_builtin(name, args).expect("内建名已匹配"),
            MirExpr::Name(name) if is_exception_name(name) => {
                let message = args.iter().map(PythonValue::display).collect::<Vec<_>>().join(" ");
                Ok(PythonValue::Exception { kind: name.clone(), message })
            }
            MirExpr::Name(name) if self.classes.contains_key(name) => {
                let class = self.classes.get(name).cloned().expect("类存在性已检查");
                let object = PythonValue::Object {
                    class: name.clone(),
                    attrs: Rc::new(RefCell::new(HashMap::new())),
                };
                if let Some(init) = class.methods.iter().find(|method| method.name == "__init__").cloned() {
                    let mut init_args = Vec::with_capacity(args.len() + 1);
                    init_args.push(object.clone());
                    init_args.extend(args);
                    self.call_function(&init, init_args)?;
                }
                Ok(object)
            }
            MirExpr::Name(name) => {
                let function = self
                    .functions
                    .get(name)
                    .cloned()
                    .ok_or_else(|| PythonError::Runtime(format!("函数 `{name}` 不存在")))?;
                self.call_function(&function, args)
            }
            MirExpr::Attribute { value, attr } => {
                let receiver = self.eval(value, frame)?;
                match &receiver {
                    PythonValue::Object { class, .. } => {
                        let method = self
                            .classes
                            .get(class)
                            .and_then(|class| class.methods.iter().find(|method| method.name == *attr).cloned())
                            .ok_or_else(|| PythonError::Raised {
                                kind: "AttributeError".to_string(),
                                message: format!("`{class}` object has no attribute `{attr}`"),
                            })?;
                        let mut method_args = Vec::with_capacity(args.len() + 1);
                        method_args.push(receiver.clone());
                        method_args.extend(args);
                        self.call_function(&method, method_args)
                    }
                    _ => apply_list_method(receiver, attr, args),
                }
            }
            other => Err(PythonError::Runtime(format!("不支持的调用目标 `{other:?}`"))),
        }
    }
}

/// `len` 内建语义（解释器与残差求值共用）。
pub(crate) fn builtin_len(value: &PythonValue) -> Result<BigInt, PythonError> {
    match value {
        PythonValue::List(items) => Ok(BigInt::from(items.borrow().len())),
        PythonValue::Str(value) => Ok(BigInt::from(value.chars().count())),
        PythonValue::Range { start, stop, step } => Ok(range_len(start, stop, step)),
        other => Err(PythonError::Runtime(format!("len 不支持 {}", other.repr()))),
    }
}

/// 当前 Python 子集支持的标量内建名（解释器、残差执行器、特化与目标 provider 共用）。
pub(crate) fn is_builtin_name(name: &str) -> bool {
    matches!(name, "len" | "range" | "bool" | "int" | "str" | "abs" | "min" | "max")
}

/// 内建调用语义的唯一入口；返回 `None` 表示名称不在当前内建表。
pub(crate) fn apply_builtin(name: &str, args: Vec<PythonValue>) -> Option<Result<PythonValue, PythonError>> {
    let result = match name {
        "len" => {
            if args.len() != 1 {
                Err(PythonError::Runtime("len 期望 1 个实参".to_string()))
            }
            else {
                builtin_len(&args[0]).map(PythonValue::Int)
            }
        }
        "range" => builtin_range(args),
        "bool" => match args.as_slice() {
            [] => Ok(PythonValue::Bool(false)),
            [value] => Ok(PythonValue::Bool(value.truthy())),
            _ => Err(PythonError::Runtime("bool 最多接受 1 个实参".to_string())),
        },
        "int" => match args.as_slice() {
            [] => Ok(PythonValue::Int(BigInt::from(0u64))),
            [value] => builtin_int(value),
            _ => Err(PythonError::Runtime("int 最多接受 1 个实参（不支持 base）".to_string())),
        },
        "str" => match args.as_slice() {
            [] => Ok(PythonValue::Str(String::new())),
            [value] => Ok(PythonValue::Str(value.display())),
            _ => Err(PythonError::Runtime("str 最多接受 1 个实参".to_string())),
        },
        "abs" => match args.as_slice() {
            [value] => builtin_abs(value),
            _ => Err(PythonError::Runtime("abs 期望 1 个实参".to_string())),
        },
        "min" => builtin_min_max(&args, false),
        "max" => builtin_min_max(&args, true),
        _ => return None,
    };
    Some(result)
}

fn builtin_int(value: &PythonValue) -> Result<PythonValue, PythonError> {
    match value {
        PythonValue::Int(value) => Ok(PythonValue::Int(value.clone())),
        PythonValue::Bool(flag) => Ok(PythonValue::Int(BigInt::from(i64::from(*flag)))),
        PythonValue::Float(value) => {
            if value.is_nan() {
                return Err(PythonError::Raised {
                    kind: "ValueError".to_string(),
                    message: "cannot convert float NaN to integer".to_string(),
                });
            }
            if value.is_infinite() {
                return Err(PythonError::Raised {
                    kind: "OverflowError".to_string(),
                    message: "cannot convert float infinity to integer".to_string(),
                });
            }
            let integer = bigint_from_f64(value.trunc())?;
            Ok(PythonValue::Int(integer))
        }
        PythonValue::Str(text) => {
            let trimmed = text.trim();
            let (negative, digits) = match trimmed.as_bytes().first() {
                Some(b'+') => (false, &trimmed[1..]),
                Some(b'-') => (true, &trimmed[1..]),
                _ => (false, trimmed),
            };
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(PythonError::Raised {
                    kind: "ValueError".to_string(),
                    message: format!("invalid literal for int() with base 10: '{}'", text),
                });
            }
            let magnitude = digits.parse::<BigInt>().map_err(|_| PythonError::Raised {
                kind: "ValueError".to_string(),
                message: format!("invalid literal for int() with base 10: '{}'", text),
            })?;
            Ok(PythonValue::Int(if negative { -magnitude } else { magnitude }))
        }
        other => Err(PythonError::Raised {
            kind: "TypeError".to_string(),
            message: format!("int() argument must be a string or a number, not '{}'", python_type_name(other)),
        }),
    }
}

fn builtin_abs(value: &PythonValue) -> Result<PythonValue, PythonError> {
    match value {
        PythonValue::Int(value) => Ok(PythonValue::Int(bigint_abs(value))),
        PythonValue::Bool(flag) => Ok(PythonValue::Int(BigInt::from(i64::from(*flag)))),
        PythonValue::Float(value) => Ok(PythonValue::Float(value.abs())),
        other => Err(PythonError::Raised {
            kind: "TypeError".to_string(),
            message: format!("bad operand type for abs(): '{}'", python_type_name(other)),
        }),
    }
}

fn builtin_min_max(args: &[PythonValue], want_max: bool) -> Result<PythonValue, PythonError> {
    let name = if want_max { "max" } else { "min" };
    let Some((first, rest)) = args.split_first()
    else {
        return Err(PythonError::Raised {
            kind: "TypeError".to_string(),
            message: format!("{name} expected at least 2 arguments, got 0"),
        });
    };
    if rest.is_empty() {
        return Err(PythonError::Raised {
            kind: "TypeError".to_string(),
            message: format!("{name} expected at least 2 arguments, got 1"),
        });
    }
    let mut best = first.clone();
    for candidate in rest {
        let better = if want_max {
            compare(HirCompareOp::Gt, candidate, &best)?
        }
        else {
            compare(HirCompareOp::Lt, candidate, &best)?
        };
        if better {
            best = candidate.clone();
        }
    }
    Ok(best)
}

fn python_type_name(value: &PythonValue) -> &'static str {
    match value {
        PythonValue::Int(_) => "int",
        PythonValue::Float(_) => "float",
        PythonValue::Str(_) => "str",
        PythonValue::Bool(_) => "bool",
        PythonValue::None => "NoneType",
        PythonValue::List(_) => "list",
        PythonValue::ExceptionType(_) => "type",
        PythonValue::Exception { .. } => "Exception",
        PythonValue::Class(_) => "type",
        PythonValue::Range { .. } => "range",
        PythonValue::Object { .. } => "object",
    }
}

/// `range` 内建语义（解释器与残差求值共用）。
pub(crate) fn builtin_range(args: Vec<PythonValue>) -> Result<PythonValue, PythonError> {
    let ints = args
        .iter()
        .map(|arg| match arg {
            PythonValue::Int(value) => Ok(value.clone()),
            PythonValue::Bool(flag) => Ok(BigInt::from(i64::from(*flag))),
            other => Err(PythonError::Raised {
                kind: "TypeError".to_string(),
                message: format!("'{}' object cannot be interpreted as an integer", other.repr()),
            }),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (start, stop, step) = match ints.as_slice() {
        [stop] => (BigInt::from(0u64), stop.clone(), BigInt::from(1u64)),
        [start, stop] => (start.clone(), stop.clone(), BigInt::from(1u64)),
        [start, stop, step] => (start.clone(), stop.clone(), step.clone()),
        _ => return Err(PythonError::Runtime("range 期望 1 到 3 个实参".to_string())),
    };
    if step == BigInt::from(0u64) {
        return Err(PythonError::Raised {
            kind: "ValueError".to_string(),
            message: "range() arg 3 must not be zero".to_string(),
        });
    }
    Ok(PythonValue::Range { start, stop, step })
}

/// 列表方法语义（解释器与残差求值共用）。
pub(crate) fn apply_list_method(receiver: PythonValue, method: &str, args: Vec<PythonValue>) -> Result<PythonValue, PythonError> {
    let PythonValue::List(items) = receiver else {
        return Err(PythonError::Runtime(format!("动态方法 `.{method}` 仅支持列表")));
    };
    match method {
        "append" => {
            if args.len() != 1 {
                return Err(PythonError::Runtime("list.append 期望 1 个实参".to_string()));
            }
            items.borrow_mut().push(args.into_iter().next().expect("长度已检查"));
            Ok(PythonValue::None)
        }
        "pop" => {
            let mut values = items.borrow_mut();
            let index = if let Some(arg) = args.first() {
                normalized_index(&values, arg)?
            } else if values.is_empty() {
                return Err(PythonError::Runtime("pop from empty list".to_string()));
            } else {
                values.len() - 1
            };
            if args.len() > 1 {
                return Err(PythonError::Runtime("list.pop 最多接受 1 个实参".to_string()));
            }
            Ok(values.remove(index))
        }
        other => Err(PythonError::Runtime(format!("列表方法 `.{other}` 不在当前 Python 子集"))),
    }
}

/// 一元运算语义（解释器与特化/残差求值共用）。
pub(crate) fn apply_unary(op: HirUnaryOp, operand: PythonValue) -> Result<PythonValue, PythonError> {
    match op {
        HirUnaryOp::Not => Ok(PythonValue::Bool(!operand.truthy())),
        HirUnaryOp::Pos => match operand {
            PythonValue::Int(_) | PythonValue::Float(_) | PythonValue::Bool(_) => Ok(operand),
            other => Err(PythonError::Runtime(format!("一元 + 不支持 {}", other.repr()))),
        },
        HirUnaryOp::Neg => match operand {
            PythonValue::Int(value) => Ok(PythonValue::Int(-value)),
            PythonValue::Float(value) => Ok(PythonValue::Float(-value)),
            PythonValue::Bool(value) => Ok(PythonValue::Int(-BigInt::from(i64::from(value)))),
            other => Err(PythonError::Runtime(format!("一元 - 不支持 {}", other.repr()))),
        },
        HirUnaryOp::Invert => match operand.as_int_like() {
            Some(value) => Ok(PythonValue::Int(-value - BigInt::from(1u64))),
            None => Err(PythonError::Runtime(format!("一元 ~ 不支持 {}", operand.repr()))),
        },
    }
}

/// 二元运算语义（解释器与特化/残差求值共用）。
pub(crate) fn apply_binary(op: HirBinaryOp, left: PythonValue, right: PythonValue) -> Result<PythonValue, PythonError> {
    if let (Some(a), Some(b)) = (left.as_int_like(), right.as_int_like()) {
        return match op {
            HirBinaryOp::Add => Ok(PythonValue::Int(a + b)),
            HirBinaryOp::Sub => Ok(PythonValue::Int(a - b)),
            HirBinaryOp::Mult => Ok(PythonValue::Int(a * b)),
            HirBinaryOp::FloorDiv => Ok(PythonValue::Int(floor_div(&a, &b)?)),
            HirBinaryOp::Mod => Ok(PythonValue::Int(py_mod(&a, &b)?)),
            HirBinaryOp::Div => {
                let divisor = bigint_to_f64(&b)?;
                if divisor == 0.0 {
                    return Err(PythonError::Runtime("除零".to_string()));
                }
                Ok(PythonValue::Float(bigint_to_f64(&a)? / divisor))
            }
            HirBinaryOp::Pow => {
                let exponent = b.to_u32().ok_or_else(|| PythonError::Runtime("负指数或过大指数不在当前整数幂子集".to_string()))?;
                Ok(PythonValue::Int(pow_bigint(a, exponent)))
            }
        };
    }
    match op {
        HirBinaryOp::Add => match (left, right) {
            (PythonValue::Str(a), PythonValue::Str(b)) => Ok(PythonValue::Str(a + &b)),
            (PythonValue::List(a), PythonValue::List(b)) => {
                let mut items = a.borrow().clone();
                items.extend(b.borrow().iter().cloned());
                Ok(PythonValue::List(Rc::new(RefCell::new(items))))
            }
            (a, b) => numeric_float_or_error(HirBinaryOp::Add, a, b),
        },
        HirBinaryOp::Mult => match (left, right) {
            (PythonValue::Str(value), other) => {
                let count = other.as_int_like().and_then(|n| n.to_usize()).ok_or_else(|| {
                    PythonError::Runtime("字符串重复次数必须是整数".to_string())
                })?;
                Ok(PythonValue::Str(value.repeat(count)))
            }
            (PythonValue::List(items), other) | (other, PythonValue::List(items)) => {
                let count = other.as_int_like().and_then(|n| n.to_usize()).unwrap_or(0);
                let source = items.borrow().clone();
                let mut out = Vec::with_capacity(source.len() * count);
                for _ in 0..count {
                    out.extend(source.iter().cloned());
                }
                Ok(PythonValue::List(Rc::new(RefCell::new(out))))
            }
            (a, b) => numeric_float_or_error(HirBinaryOp::Mult, a, b),
        },
        HirBinaryOp::FloorDiv => match (left, right) {
            (PythonValue::Float(a), b) => {
                let divisor = to_f64(&b)?;
                if divisor == 0.0 {
                    return Err(PythonError::Runtime("除零".to_string()));
                }
                Ok(PythonValue::Float((a / divisor).floor()))
            }
            (PythonValue::Int(a), PythonValue::Float(b)) => {
                if b == 0.0 {
                    return Err(PythonError::Runtime("除零".to_string()));
                }
                Ok(PythonValue::Float((bigint_to_f64(&a).unwrap_or(f64::NAN) / b).floor()))
            }
            (a, b) => numeric_float_or_error(HirBinaryOp::FloorDiv, a, b),
        },
        HirBinaryOp::Div | HirBinaryOp::Pow => numeric_float_or_error(op, left, right),
        _ => numeric_float_or_error(op, left, right),
    }
}

struct Frame {
    locals: HashMap<String, PythonValue>,
    global: bool,
}

impl Frame {
    fn global() -> Self {
        Self { locals: HashMap::new(), global: true }
    }

    fn function() -> Self {
        Self { locals: HashMap::new(), global: false }
    }
}

enum Flow {
    Normal,
    Return(PythonValue),
    Break,
    Continue,
}

pub(crate) fn is_exception_name(name: &str) -> bool {
    matches!(
        name,
        "BaseException"
            | "Exception"
            | "ValueError"
            | "ZeroDivisionError"
            | "TypeError"
            | "RuntimeError"
            | "AttributeError"
            | "KeyError"
            | "IndexError"
            | "NameError"
            | "OverflowError"
            | "AssertionError"
    )
}

fn get_attribute(object: &PythonValue, attr: &str) -> Result<PythonValue, PythonError> {
    match object {
        PythonValue::Object { class, attrs } => attrs.borrow().get(attr).cloned().ok_or_else(|| PythonError::Raised {
            kind: "AttributeError".to_string(),
            message: format!("`{class}` object has no attribute `{attr}`"),
        }),
        other => Err(PythonError::Raised {
            kind: "AttributeError".to_string(),
            message: format!("`{}` object has no attribute `{attr}`", other.repr()),
        }),
    }
}

fn bigint_from_f64(value: f64) -> Result<BigInt, PythonError> {
    format!("{value:.0}").parse::<BigInt>().map_err(|_| PythonError::Runtime("浮点无法转换为整数".to_string()))
}

fn bigint_abs(value: &BigInt) -> BigInt {
    if value.is_negative() {
        -value.clone()
    }
    else {
        value.clone()
    }
}

fn bigint_to_f64(value: &BigInt) -> Result<f64, PythonError> {
    value.to_string().parse::<f64>().map_err(|_| PythonError::Runtime("整数无法转为浮点".to_string()))
}

fn to_f64(value: &PythonValue) -> Result<f64, PythonError> {
    match value {
        PythonValue::Float(value) => Ok(*value),
        PythonValue::Int(value) => bigint_to_f64(value),
        PythonValue::Bool(value) => Ok(if *value { 1.0 } else { 0.0 }),
        other => Err(PythonError::Runtime(format!("期望数值，得到 {}", other.repr()))),
    }
}

fn numeric_float_or_error(op: HirBinaryOp, left: PythonValue, right: PythonValue) -> Result<PythonValue, PythonError> {
    let a = to_f64(&left)?;
    let b = to_f64(&right)?;
    let result = match op {
        HirBinaryOp::Add => a + b,
        HirBinaryOp::Sub => a - b,
        HirBinaryOp::Mult => a * b,
        HirBinaryOp::Div => {
            if b == 0.0 {
                return Err(PythonError::Runtime("除零".to_string()));
            }
            a / b
        }
        HirBinaryOp::FloorDiv => {
            if b == 0.0 {
                return Err(PythonError::Runtime("除零".to_string()));
            }
            (a / b).floor()
        }
        HirBinaryOp::Mod => {
            if b == 0.0 {
                return Err(PythonError::Runtime("除零".to_string()));
            }
            let quotient = (a / b).floor();
            a - quotient * b
        }
        HirBinaryOp::Pow => {
            if let Some(exponent) = right.as_int_like().and_then(|value| value.to_i64()) {
                if let Ok(n) = u32::try_from(exponent) {
                    return Ok(PythonValue::Float(a.powi(n as i32)));
                }
            }
            return Err(PythonError::Runtime("浮点幂不支持当前指数".to_string()));
        }
    };
    Ok(PythonValue::Float(result))
}

fn floor_div(a: &BigInt, b: &BigInt) -> Result<BigInt, PythonError> {
    if b == &BigInt::from(0u64) {
        return Err(PythonError::Runtime("整数除零".to_string()));
    }
    let mut quotient = a / b;
    let remainder = a % b;
    if remainder != BigInt::from(0u64) && ((remainder < BigInt::from(0u64)) != (b < &BigInt::from(0u64))) {
        quotient -= BigInt::from(1u64);
    }
    Ok(quotient)
}

fn py_mod(a: &BigInt, b: &BigInt) -> Result<BigInt, PythonError> {
    let quotient = floor_div(a, b)?;
    Ok(a - quotient * b)
}

fn pow_bigint(base: BigInt, mut exponent: u32) -> BigInt {
    let mut result = BigInt::from(1u64);
    let mut factor = base;
    while exponent > 0 {
        if exponent & 1 == 1 {
            result *= &factor;
        }
        exponent >>= 1;
        if exponent > 0 {
            factor = &factor * &factor;
        }
    }
    result
}

fn normalized_index(items: &[PythonValue], index: &PythonValue) -> Result<usize, PythonError> {
    let index = index
        .as_int_like()
        .and_then(|value| value.to_isize())
        .ok_or_else(|| PythonError::Runtime("列表下标必须是整数".to_string()))?;
    let len = items.len() as isize;
    let normalized = if index < 0 { len + index } else { index };
    if normalized < 0 || normalized >= len {
        return Err(PythonError::Runtime(format!("列表下标越界: {index}")));
    }
    Ok(normalized as usize)
}

pub(crate) fn list_get(container: &PythonValue, index: &PythonValue) -> Result<PythonValue, PythonError> {
    match container {
        PythonValue::List(items) => {
            let items = items.borrow();
            let index = normalized_index(&items, index)?;
            Ok(items[index].clone())
        }
        PythonValue::Str(value) => {
            let chars: Vec<char> = value.chars().collect();
            let as_values: Vec<PythonValue> = chars.into_iter().map(|ch| PythonValue::Str(ch.to_string())).collect();
            let index = normalized_index(&as_values, index)?;
            Ok(as_values[index].clone())
        }
        other => Err(PythonError::Runtime(format!("下标访问不支持 {}", other.repr()))),
    }
}

/// 切片整数边界：bool 按 Python 整数语义，其余类型 TypeError 失败闭合。
fn slice_int(value: &PythonValue, expected: &'static str) -> Result<i128, PythonError> {
    let number = match value {
        PythonValue::Int(value) => value.clone(),
        PythonValue::Bool(flag) => BigInt::from(i64::from(*flag)),
        other => {
            return Err(PythonError::Raised {
                kind: "TypeError".to_string(),
                message: format!("{expected}，得到 {}", other.repr()),
            })
        }
    };
    if let Some(exact) = number.to_i128() {
        return Ok(exact);
    }
    Ok(if number.is_negative() { i128::MIN } else { i128::MAX })
}

/// 按 CPython `PySlice_AdjustIndices` 语义归一化单个切片边界。
fn slice_bound(value: &PythonValue, length: i128, step_positive: bool) -> Result<i128, PythonError> {
    let raw = slice_int(value, "slice indices must be integers or None")?;
    let mut index = if raw < 0 { raw.saturating_add(length) } else { raw };
    if index < 0 {
        index = if step_positive { 0 } else { -1 };
    }
    else if index >= length {
        index = if step_positive { length } else { length - 1 };
    }
    Ok(index)
}

/// Python 切片下标序列（`PySlice_AdjustIndices` 语义）；解释器、残差与目标 provider 共用。
pub(crate) fn slice_indices(
    length: usize,
    lower: Option<&PythonValue>,
    upper: Option<&PythonValue>,
    step: Option<&PythonValue>,
) -> Result<Vec<usize>, PythonError> {
    let length = length as i128;
    let step = match step {
        Some(value) => slice_int(value, "slice step must be an integer or None")?,
        None => 1,
    };
    if step == 0 {
        return Err(PythonError::Raised {
            kind: "ValueError".to_string(),
            message: "slice step cannot be zero".to_string(),
        });
    }
    let positive = step > 0;
    let mut start = match lower {
        Some(value) => slice_bound(value, length, positive)?,
        None => if positive { 0 } else { length - 1 },
    };
    let stop = match upper {
        Some(value) => slice_bound(value, length, positive)?,
        None => if positive { length } else { -1 },
    };
    let mut indices = Vec::new();
    if positive {
        while start < stop {
            indices.push(start as usize);
            start += step;
        }
    }
    else {
        while start > stop {
            indices.push(start as usize);
            start += step;
        }
    }
    Ok(indices)
}

/// 切片读取（列表返回新列表，字符串返回新字符串；不共享列表槽位）。
pub(crate) fn list_slice(
    container: &PythonValue,
    lower: Option<&PythonValue>,
    upper: Option<&PythonValue>,
    step: Option<&PythonValue>,
) -> Result<PythonValue, PythonError> {
    match container {
        PythonValue::List(items) => {
            let items = items.borrow();
            let indices = slice_indices(items.len(), lower, upper, step)?;
            let sliced: Vec<PythonValue> = indices.into_iter().map(|index| items[index].clone()).collect();
            Ok(PythonValue::List(Rc::new(RefCell::new(sliced))))
        }
        PythonValue::Str(text) => {
            let chars: Vec<char> = text.chars().collect();
            let indices = slice_indices(chars.len(), lower, upper, step)?;
            let sliced: String = indices.into_iter().map(|index| chars[index]).collect();
            Ok(PythonValue::Str(sliced))
        }
        other => Err(PythonError::Raised {
            kind: "TypeError".to_string(),
            message: format!("'{}' object is not subscriptable", python_type_name(other)),
        }),
    }
}

pub(crate) fn list_set(container: &PythonValue, index: &PythonValue, value: PythonValue) -> Result<(), PythonError> {
    let PythonValue::List(items) = container else {
        return Err(PythonError::Runtime(format!("下标赋值不支持 {}", container.repr())));
    };
    let mut items = items.borrow_mut();
    let index_value = index
        .as_int_like()
        .and_then(|value| value.to_isize())
        .ok_or_else(|| PythonError::Runtime("列表下标必须是整数".to_string()))?;
    let len = items.len() as isize;
    let normalized = if index_value < 0 { len + index_value } else { index_value };
    if normalized < 0 || normalized >= len {
        return Err(PythonError::Runtime(format!("列表下标越界: {index_value}")));
    }
    items[normalized as usize] = value;
    Ok(())
}

fn py_eq(left: &PythonValue, right: &PythonValue) -> bool {
    if let (Some(a), Some(b)) = (left.as_int_like(), right.as_int_like()) {
        return a == b;
    }
    match (left, right) {
        (PythonValue::None, PythonValue::None) => true,
        (PythonValue::Str(a), PythonValue::Str(b)) => a == b,
        (PythonValue::Float(a), PythonValue::Float(b)) => a == b,
        (PythonValue::Float(a), other) | (other, PythonValue::Float(a)) => {
            to_f64(other).map(|value| value == *a).unwrap_or(false)
        }
        (PythonValue::List(a), PythonValue::List(b)) => {
            let a = a.borrow();
            let b = b.borrow();
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(left, right)| py_eq(left, right))
        }
        _ => false,
    }
}

fn same_identity(left: &PythonValue, right: &PythonValue) -> bool {
    match (left, right) {
        (PythonValue::None, PythonValue::None) => true,
        (PythonValue::List(a), PythonValue::List(b)) => Rc::ptr_eq(a, b),
        (PythonValue::Bool(a), PythonValue::Bool(b)) => a == b,
        (PythonValue::Int(a), PythonValue::Int(b)) => a == b,
        (PythonValue::Float(a), PythonValue::Float(b)) => a == b,
        (PythonValue::Str(a), PythonValue::Str(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn compare(op: HirCompareOp, left: &PythonValue, right: &PythonValue) -> Result<bool, PythonError> {
    match op {
        HirCompareOp::Eq | HirCompareOp::NotEq => {
            let equal = py_eq(left, right);
            Ok(if op == HirCompareOp::Eq { equal } else { !equal })
        }
        HirCompareOp::Is => Ok(same_identity(left, right)),
        HirCompareOp::IsNot => Ok(!same_identity(left, right)),
        HirCompareOp::Lt | HirCompareOp::LtE | HirCompareOp::Gt | HirCompareOp::GtE => {
            let ordering = if let (Some(a), Some(b)) = (left.as_int_like(), right.as_int_like()) {
                a.cmp(&b)
            } else {
                match (left, right) {
                    (PythonValue::Str(a), PythonValue::Str(b)) => a.cmp(b),
                    (a, b) => {
                        let a = to_f64(a)?;
                        let b = to_f64(b)?;
                        a.partial_cmp(&b).ok_or_else(|| PythonError::Runtime("NaN 比较未定义".to_string()))?
                    }
                }
            };
            Ok(match op {
                HirCompareOp::Lt => ordering.is_lt(),
                HirCompareOp::LtE => ordering.is_le(),
                HirCompareOp::Gt => ordering.is_gt(),
                HirCompareOp::GtE => ordering.is_ge(),
                _ => unreachable!(),
            })
        }
        HirCompareOp::In | HirCompareOp::NotIn => {
            let contained = match right {
                PythonValue::List(items) => items.borrow().iter().any(|item| py_eq(left, item)),
                PythonValue::Str(haystack) => match left {
                    PythonValue::Str(needle) => haystack.contains(needle),
                    other => return Err(PythonError::Runtime(format!("`in` 左侧必须是字符串，得到 {}", other.repr()))),
                },
                other => return Err(PythonError::Runtime(format!("`in` 不支持 {}", other.repr()))),
            };
            Ok(if op == HirCompareOp::NotIn { !contained } else { contained })
        }
    }
}

/// Python 迭代器（覆盖列表、字符串与 `range`）。
pub(crate) enum PythonIterator {
    /// 列表迭代（按下标推进，观察循环期间的列表长度变化）。
    List {
        /// 共享列表。
        items: Rc<RefCell<Vec<PythonValue>>>,
        /// 下一次读取的下标。
        index: usize,
    },
    /// 字符串按字符迭代。
    Text {
        /// 字符序列。
        chars: Vec<char>,
        /// 下一次读取的下标。
        index: usize,
    },
    /// `range` 惰性迭代。
    Range {
        /// 下一个产出值。
        current: BigInt,
        /// 结束值（不含）。
        stop: BigInt,
        /// 步长。
        step: BigInt,
    },
}

impl PythonIterator {
    pub(crate) fn for_value(value: &PythonValue) -> Result<Self, PythonError> {
        match value {
            PythonValue::List(items) => Ok(Self::List { items: items.clone(), index: 0 }),
            PythonValue::Str(text) => Ok(Self::Text { chars: text.chars().collect(), index: 0 }),
            PythonValue::Range { start, stop, step } => {
                Ok(Self::Range { current: start.clone(), stop: stop.clone(), step: step.clone() })
            }
            other => Err(PythonError::Raised {
                kind: "TypeError".to_string(),
                message: format!("'{}' object is not iterable", other.repr()),
            }),
        }
    }

    pub(crate) fn next(&mut self) -> Option<PythonValue> {
        match self {
            Self::List { items, index } => {
                let next = items.borrow().get(*index).cloned();
                if next.is_some() {
                    *index += 1;
                }
                next
            }
            Self::Text { chars, index } => {
                let next = chars.get(*index).map(|ch| PythonValue::Str(ch.to_string()));
                if next.is_some() {
                    *index += 1;
                }
                next
            }
            Self::Range { current, stop, step } => {
                let ascending = !step.is_negative();
                let in_bounds = if ascending { current < stop } else { current > stop };
                if !in_bounds {
                    return None;
                }
                let value = current.clone();
                *current += step.clone();
                Some(PythonValue::Int(value))
            }
        }
    }
}

fn range_len(start: &BigInt, stop: &BigInt, step: &BigInt) -> BigInt {
    let zero = BigInt::from(0u64);
    let one = BigInt::from(1u64);
    if step > &zero {
        if start >= stop {
            zero
        }
        else {
            (stop - start - &one) / step + &one
        }
    }
    else {
        if start <= stop {
            zero
        }
        else {
            let magnitude = BigInt::from(0u64) - step.clone();
            (start - stop - &one) / &magnitude + &one
        }
    }
}
