//! Lua 独立解释器：多返回、可变参数、nil/false 真值、`and`/`or` 操作数、
//! 闭包共享 upvalue 与动态作用域链。
//!
//! 本模块只属于 Lua 源语言前端；不依赖 Valkyrie、TypeScript 或 Python 的
//! 语义/IR，也不把 Lua 语义映射成其它语言的中间表示。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use data_text_core::{Builder, parser::session::ParseSession};
use data_text_lua::{
    LuaBuilder, LuaLanguage,
    ast::{LuaBinaryExpression, LuaExpression, LuaForStatement, LuaFunctionExpression, LuaStatement},
};

/// Lua 运行时值。
#[derive(Debug, Clone)]
pub enum LuaValue {
    /// `nil`。
    Nil,
    /// 布尔。
    Bool(bool),
    /// IEEE-754 双精度数值。
    Number(f64),
    /// 字符串。
    Str(String),
    /// 闭包函数值。
    Function(Rc<LuaClosure>),
    /// 内建函数（当前提供 `print`）。
    Builtin(&'static str),
}

impl PartialEq for LuaValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Nil, Self::Nil) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Number(left), Self::Number(right)) => left == right,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Function(left), Self::Function(right)) => Rc::ptr_eq(left, right),
            (Self::Builtin(left), Self::Builtin(right)) => left == right,
            _ => false,
        }
    }
}

impl LuaValue {
    /// 创建数值。
    pub fn number(value: f64) -> Self {
        Self::Number(value)
    }

    /// 创建字符串。
    pub fn string(value: impl Into<String>) -> Self {
        Self::Str(value.into())
    }

    /// Lua 真值：仅 `nil` 与 `false` 为假（`0` 与空串为真）。
    pub fn truthy(&self) -> bool {
        !matches!(self, Self::Nil | Self::Bool(false))
    }

    /// 诊断/`print` 文本。
    pub fn display(&self) -> String {
        match self {
            Self::Nil => "nil".to_string(),
            Self::Bool(value) => if *value { "true" } else { "false" }.to_string(),
            Self::Number(value) => format_number(*value),
            Self::Str(value) => value.clone(),
            Self::Function(_) => "function".to_string(),
            Self::Builtin(name) => name.to_string(),
        }
    }

    fn as_number(&self) -> Result<f64, LuaRuntimeError> {
        match self {
            Self::Number(value) => Ok(*value),
            other => Err(LuaRuntimeError::new(format!("number expected, got {}", other.display()))),
        }
    }
}

impl fmt::Display for LuaValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display())
    }
}

/// Lua 闭包。
#[derive(Debug, Clone)]
pub struct LuaClosure {
    /// 形参名。
    pub params: Vec<String>,
    /// 是否接受 `...` 可变参数。
    pub is_vararg: bool,
    /// 函数体。
    pub body: Vec<LuaStatement>,
    /// 创建点捕获的词法作用域。
    pub env: Rc<Scope>,
}

/// Lua 词法作用域（每个局部变量是共享单元，闭包共享 upvalue）。
#[derive(Debug)]
pub struct Scope {
    vars: RefCell<HashMap<String, Rc<RefCell<LuaValue>>>>,
    parent: Option<Rc<Scope>>,
}

impl Scope {
    fn root() -> Rc<Self> {
        Rc::new(Self { vars: RefCell::new(HashMap::new()), parent: None })
    }

    fn child(parent: &Rc<Scope>) -> Rc<Self> {
        Rc::new(Self { vars: RefCell::new(HashMap::new()), parent: Some(parent.clone()) })
    }

    fn declare_cell(&self, name: &str, value: LuaValue) -> Rc<RefCell<LuaValue>> {
        let cell = Rc::new(RefCell::new(value));
        self.vars.borrow_mut().insert(name.to_string(), cell.clone());
        cell
    }

    fn find_cell(&self, name: &str) -> Option<Rc<RefCell<LuaValue>>> {
        if let Some(cell) = self.vars.borrow().get(name) {
            return Some(cell.clone());
        }
        self.parent.as_ref().and_then(|parent| parent.find_cell(name))
    }

    fn get(&self, name: &str) -> Result<LuaValue, LuaRuntimeError> {
        match self.find_cell(name) {
            Some(cell) => Ok(cell.borrow().clone()),
            None => Ok(LuaValue::Nil),
        }
    }

    fn assign(&self, name: &str, value: LuaValue) -> Result<(), LuaRuntimeError> {
        if let Some(cell) = self.find_cell(name) {
            *cell.borrow_mut() = value;
            return Ok(());
        }
        // 未声明名字写入全局根作用域。
        let mut scope = self;
        while let Some(parent) = &scope.parent {
            scope = parent;
        }
        scope.vars.borrow_mut().insert(name.to_string(), Rc::new(RefCell::new(value)));
        Ok(())
    }
}

/// Lua 运行时错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaRuntimeError {
    /// 错误消息。
    pub message: String,
}

impl LuaRuntimeError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for LuaRuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LuaRuntimeError {}

/// 解析 Lua 源码并执行入口函数；返回多返回值和 `print` 输出。
pub fn run_lua_function(
    source: &str,
    entry: &str,
    args: Vec<LuaValue>,
) -> Result<(Vec<LuaValue>, Vec<String>), LuaRuntimeError> {
    let language = LuaLanguage::default();
    let builder = LuaBuilder::new(&language);
    let mut cache = ParseSession::<LuaLanguage>::default();
    let output = builder.build(source, &[], &mut cache);
    let root = output.result.map_err(|error| LuaRuntimeError::new(format!("Lua 解析失败: {error}")))?;
    let mut interpreter = LuaInterpreter::new();
    interpreter.exec_block(&root.statements, &interpreter.globals.clone())?;
    let callee = interpreter.globals.get(entry)?;
    if matches!(callee, LuaValue::Nil) {
        return Err(LuaRuntimeError::new(format!("入口函数 `{entry}` 未定义")));
    }
    let values = interpreter.call_value(callee, args)?;
    Ok((values, interpreter.output))
}

/// Lua 解释器状态。
pub struct LuaInterpreter {
    /// 全局/主 chunk 作用域。
    pub globals: Rc<Scope>,
    output: Vec<String>,
    varargs_stack: Vec<Vec<LuaValue>>,
    call_depth: usize,
}

enum Flow {
    Normal,
    Break,
    Return(Vec<LuaValue>),
}

impl LuaInterpreter {
    /// 新建解释器并安装 `print` 内建。
    pub fn new() -> Self {
        let globals = Scope::root();
        globals.declare_cell("print", LuaValue::Builtin("print"));
        Self { globals, output: Vec::new(), varargs_stack: Vec::new(), call_depth: 0 }
    }

    /// 取走 `print` 输出。
    pub fn take_output(&mut self) -> Vec<String> {
        std::mem::take(&mut self.output)
    }

    fn exec_block(&mut self, statements: &[LuaStatement], scope: &Rc<Scope>) -> Result<Flow, LuaRuntimeError> {
        let block_scope = Scope::child(scope);
        self.exec_block_in_scope(statements, &block_scope)
    }

    fn exec_block_in_scope(&mut self, statements: &[LuaStatement], scope: &Rc<Scope>) -> Result<Flow, LuaRuntimeError> {
        for statement in statements {
            match self.exec_statement(statement, scope)? {
                Flow::Normal => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Normal)
    }

    fn exec_statement(&mut self, statement: &LuaStatement, scope: &Rc<Scope>) -> Result<Flow, LuaRuntimeError> {
        match statement {
            LuaStatement::Local(local) => {
                let values = self.eval_expr_list(&local.values, scope)?;
                for (index, name) in local.names.iter().enumerate() {
                    scope.declare_cell(name, values.get(index).cloned().unwrap_or(LuaValue::Nil));
                }
                Ok(Flow::Normal)
            }
            LuaStatement::Assignment(assignment) => {
                let values = self.eval_expr_list(&assignment.values, scope)?;
                for (index, target) in assignment.targets.iter().enumerate() {
                    let value = values.get(index).cloned().unwrap_or(LuaValue::Nil);
                    match target {
                        LuaExpression::Identifier(name) => scope.assign(name, value)?,
                        _ => {
                            return Err(LuaRuntimeError::new("赋值目标当前仅支持局部/全局名字"));
                        }
                    }
                }
                Ok(Flow::Normal)
            }
            LuaStatement::Expression(expression) => {
                let _ = self.eval_expr_multi(expression, scope)?;
                Ok(Flow::Normal)
            }
            LuaStatement::Return(return_statement) => {
                let values = self.eval_expr_list(&return_statement.values, scope)?;
                Ok(Flow::Return(values))
            }
            LuaStatement::If(if_statement) => {
                if self.eval_expr_single(&if_statement.condition, scope)?.truthy() {
                    return self.exec_block(&if_statement.then_block, scope);
                }
                for (condition, block) in &if_statement.else_ifs {
                    if self.eval_expr_single(condition, scope)?.truthy() {
                        return self.exec_block(block, scope);
                    }
                }
                if let Some(block) = &if_statement.else_block {
                    return self.exec_block(block, scope);
                }
                Ok(Flow::Normal)
            }
            LuaStatement::While(while_statement) => {
                while self.eval_expr_single(&while_statement.condition, scope)?.truthy() {
                    match self.exec_block(&while_statement.block, scope)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        flow @ Flow::Return(_) => return Ok(flow),
                    }
                }
                Ok(Flow::Normal)
            }
            LuaStatement::Repeat(repeat_statement) => {
                loop {
                    let iteration_scope = Scope::child(scope);
                    match self.exec_block_in_scope(&repeat_statement.block, &iteration_scope)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        flow @ Flow::Return(_) => return Ok(flow),
                    }
                    if self.eval_expr_single(&repeat_statement.condition, &iteration_scope)?.truthy() {
                        break;
                    }
                }
                Ok(Flow::Normal)
            }
            LuaStatement::For(LuaForStatement::Numeric { variable, start, end, step, block }) => {
                let start = self.eval_expr_single(start, scope)?.as_number()?;
                let limit = self.eval_expr_single(end, scope)?.as_number()?;
                let step = match step {
                    Some(step) => self.eval_expr_single(step, scope)?.as_number()?,
                    None => 1.0,
                };
                if step == 0.0 {
                    return Err(LuaRuntimeError::new("numeric for step 不能为 0"));
                }
                let mut value = start;
                while if step > 0.0 { value <= limit } else { value >= limit } {
                    let iteration_scope = Scope::child(scope);
                    iteration_scope.declare_cell(variable, LuaValue::Number(value));
                    match self.exec_block_in_scope(block, &iteration_scope)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        flow @ Flow::Return(_) => return Ok(flow),
                    }
                    value += step;
                }
                Ok(Flow::Normal)
            }
            LuaStatement::For(LuaForStatement::Generic { .. }) => Err(LuaRuntimeError::new("generic for 尚未进入解释器子集")),
            LuaStatement::Do(block) => self.exec_block(block, scope),
            LuaStatement::Break => Ok(Flow::Break),
            LuaStatement::Function(function) => {
                if function.name.len() != 1 || function.receiver.is_some() {
                    return Err(LuaRuntimeError::new("函数声明当前仅支持单级名字"));
                }
                let closure = Rc::new(LuaClosure {
                    params: function.parameters.clone(),
                    is_vararg: function.is_vararg,
                    body: function.block.clone(),
                    env: scope.clone(),
                });
                scope.assign(&function.name[0], LuaValue::Function(closure))?;
                Ok(Flow::Normal)
            }
            LuaStatement::LocalFunction(function) => {
                if function.name.len() != 1 || function.receiver.is_some() {
                    return Err(LuaRuntimeError::new("local function 当前仅支持单级名字"));
                }
                let name = &function.name[0];
                let cell = scope.declare_cell(name, LuaValue::Nil);
                let closure = Rc::new(LuaClosure {
                    params: function.parameters.clone(),
                    is_vararg: function.is_vararg,
                    body: function.block.clone(),
                    env: scope.clone(),
                });
                *cell.borrow_mut() = LuaValue::Function(closure);
                Ok(Flow::Normal)
            }
            LuaStatement::Goto(_) | LuaStatement::Label(_) => Err(LuaRuntimeError::new("goto/label 尚未进入解释器子集")),
        }
    }

    fn eval_expr_list(&mut self, expressions: &[LuaExpression], scope: &Rc<Scope>) -> Result<Vec<LuaValue>, LuaRuntimeError> {
        let mut values = Vec::new();
        for (index, expression) in expressions.iter().enumerate() {
            if index + 1 == expressions.len() {
                values.extend(self.eval_expr_multi(expression, scope)?);
            }
            else {
                values.push(self.eval_expr_single(expression, scope)?);
            }
        }
        Ok(values)
    }

    fn eval_expr_multi(&mut self, expression: &LuaExpression, scope: &Rc<Scope>) -> Result<Vec<LuaValue>, LuaRuntimeError> {
        match expression {
            LuaExpression::Call(call) => {
                let callee = self.eval_expr_single(&call.function, scope)?;
                let args = self.eval_expr_list(&call.arguments, scope)?;
                self.call_value(callee, args)
            }
            LuaExpression::Vararg => self
                .varargs_stack
                .last()
                .cloned()
                .ok_or_else(|| LuaRuntimeError::new("`...` 不在可变参数函数内")),
            other => Ok(vec![self.eval_expr_single(other, scope)?]),
        }
    }

    fn eval_expr_single(&mut self, expression: &LuaExpression, scope: &Rc<Scope>) -> Result<LuaValue, LuaRuntimeError> {
        match expression {
            LuaExpression::Nil => Ok(LuaValue::Nil),
            LuaExpression::Boolean(value) => Ok(LuaValue::Bool(*value)),
            LuaExpression::Number(value) => Ok(LuaValue::Number(*value)),
            LuaExpression::String(value) => Ok(LuaValue::Str(value.clone())),
            LuaExpression::Identifier(name) => scope.get(name),
            LuaExpression::Vararg | LuaExpression::Call(_) => {
                Ok(self.eval_expr_multi(expression, scope)?.into_iter().next().unwrap_or(LuaValue::Nil))
            }
            LuaExpression::Unary(unary) => {
                let operand = self.eval_expr_single(&unary.operand, scope)?;
                match unary.op.as_str() {
                    "not" => Ok(LuaValue::Bool(!operand.truthy())),
                    "-" => Ok(LuaValue::Number(-operand.as_number()?)),
                    "#" => match operand {
                        LuaValue::Str(value) => Ok(LuaValue::Number(value.chars().count() as f64)),
                        other => Err(LuaRuntimeError::new(format!("`#` 不支持 {}", other.display()))),
                    },
                    other => Err(LuaRuntimeError::new(format!("一元运算符 `{other}` 尚未支持"))),
                }
            }
            LuaExpression::Binary(binary) => self.eval_binary(binary, scope),
            LuaExpression::Function(function) => Ok(LuaValue::Function(self.closure_from_function(function, scope))),
            LuaExpression::Table(_) | LuaExpression::Index(_) | LuaExpression::Member(_) => {
                Err(LuaRuntimeError::new("table/索引访问尚未进入当前解释器子集"))
            }
        }
    }

    fn closure_from_function(&self, function: &LuaFunctionExpression, scope: &Rc<Scope>) -> Rc<LuaClosure> {
        Rc::new(LuaClosure {
            params: function.parameters.clone(),
            is_vararg: function.is_vararg,
            body: function.block.clone(),
            env: scope.clone(),
        })
    }

    fn eval_binary(&mut self, binary: &LuaBinaryExpression, scope: &Rc<Scope>) -> Result<LuaValue, LuaRuntimeError> {
        match binary.op.as_str() {
            "and" => {
                let left = self.eval_expr_single(&binary.left, scope)?;
                if !left.truthy() {
                    return Ok(left);
                }
                return self.eval_expr_single(&binary.right, scope);
            }
            "or" => {
                let left = self.eval_expr_single(&binary.left, scope)?;
                if left.truthy() {
                    return Ok(left);
                }
                return self.eval_expr_single(&binary.right, scope);
            }
            _ => {}
        }
        let left = self.eval_expr_single(&binary.left, scope)?;
        let right = self.eval_expr_single(&binary.right, scope)?;
        match binary.op.as_str() {
            "+" => Ok(LuaValue::Number(left.as_number()? + right.as_number()?)),
            "-" => Ok(LuaValue::Number(left.as_number()? - right.as_number()?)),
            "*" => Ok(LuaValue::Number(left.as_number()? * right.as_number()?)),
            "/" => Ok(LuaValue::Number(left.as_number()? / right.as_number()?)),
            "%" => {
                let a = left.as_number()?;
                let b = right.as_number()?;
                Ok(LuaValue::Number(a - (a / b).floor() * b))
            }
            "^" => Ok(LuaValue::Number(left.as_number()?.powf(right.as_number()?))),
            ".." => Ok(LuaValue::Str(format!("{}{}", left.display(), right.display()))),
            "==" => Ok(LuaValue::Bool(left == right)),
            "~=" => Ok(LuaValue::Bool(left != right)),
            "<" | "<=" | ">" | ">=" => {
                let ordering = match (&left, &right) {
                    (LuaValue::Number(a), LuaValue::Number(b)) => a.partial_cmp(b),
                    (LuaValue::Str(a), LuaValue::Str(b)) => Some(a.cmp(b)),
                    _ => return Err(LuaRuntimeError::new("比较需要同类型 number 或 string")),
                };
                let ordering = ordering.ok_or_else(|| LuaRuntimeError::new("NaN 比较未定义"))?;
                let result = match binary.op.as_str() {
                    "<" => ordering.is_lt(),
                    "<=" => ordering.is_le(),
                    ">" => ordering.is_gt(),
                    _ => ordering.is_ge(),
                };
                Ok(LuaValue::Bool(result))
            }
            other => Err(LuaRuntimeError::new(format!("二元运算符 `{other}` 尚未支持"))),
        }
    }

    fn call_value(&mut self, callee: LuaValue, args: Vec<LuaValue>) -> Result<Vec<LuaValue>, LuaRuntimeError> {
        match callee {
            LuaValue::Builtin("print") => {
                self.output.push(args.iter().map(LuaValue::display).collect::<Vec<_>>().join("\t"));
                Ok(Vec::new())
            }
            LuaValue::Function(closure) => {
                if self.call_depth >= 512 {
                    return Err(LuaRuntimeError::new("递归深度超过 512"));
                }
                self.call_depth += 1;
                let scope = Scope::child(&closure.env);
                for (index, param) in closure.params.iter().enumerate() {
                    scope.declare_cell(param, args.get(index).cloned().unwrap_or(LuaValue::Nil));
                }
                let varargs = if closure.is_vararg {
                    args.iter().skip(closure.params.len()).cloned().collect()
                }
                else {
                    Vec::new()
                };
                self.varargs_stack.push(varargs);
                let outcome = self.exec_block_in_scope(&closure.body, &scope);
                self.varargs_stack.pop();
                self.call_depth -= 1;
                match outcome? {
                    Flow::Return(values) => Ok(values),
                    Flow::Normal => Ok(Vec::new()),
                    Flow::Break => Err(LuaRuntimeError::new("函数内 break 越出循环")),
                }
            }
            other => Err(LuaRuntimeError::new(format!("{} 不可调用", other.display()))),
        }
    }
}

impl Default for LuaInterpreter {
    fn default() -> Self {
        Self::new()
    }
}

fn format_number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{value:.0}")
    }
    else {
        format!("{value}")
    }
}
