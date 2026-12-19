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
    ast::{LuaBinaryExpression, LuaExpression, LuaForStatement, LuaFunctionExpression, LuaStatement, LuaTableConstructor, LuaTableField},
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
    /// 表：引用身份共享、可变、按插入顺序保留键。
    Table(Rc<RefCell<LuaTable>>),
    /// 内建函数（`print`、`pairs`、`ipairs`、`next` 及迭代器）。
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
            (Self::Table(left), Self::Table(right)) => Rc::ptr_eq(left, right),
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

    /// 创建空表。
    pub fn table() -> Self {
        Self::Table(Rc::new(RefCell::new(LuaTable::default())))
    }

    /// Lua 真值：仅 `nil` 与 `false` 为假（`0`、空串与表为真）。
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
            Self::Table(_) => "table".to_string(),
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

/// Lua 表：保持插入顺序的键值集合；写入 `nil` 等价删除。
#[derive(Debug, Default)]
pub struct LuaTable {
    entries: Vec<(LuaValue, LuaValue)>,
}

impl LuaTable {
    fn get(&self, key: &LuaValue) -> LuaValue {
        if matches!(key, LuaValue::Nil) {
            return LuaValue::Nil;
        }
        self.entries.iter().find(|(existing, _)| existing == key).map(|(_, value)| value.clone()).unwrap_or(LuaValue::Nil)
    }

    fn set(&mut self, key: LuaValue, value: LuaValue) -> Result<(), LuaRuntimeError> {
        if matches!(key, LuaValue::Nil) {
            return Err(LuaRuntimeError::new("table index is nil"));
        }
        if matches!(key, LuaValue::Number(number) if number.is_nan()) {
            return Err(LuaRuntimeError::new("table index is NaN"));
        }
        if let Some(position) = self.entries.iter().position(|(existing, _)| existing == &key) {
            if matches!(value, LuaValue::Nil) {
                self.entries.remove(position);
            }
            else {
                self.entries[position].1 = value;
            }
        }
        else if !matches!(value, LuaValue::Nil) {
            self.entries.push((key, value));
        }
        Ok(())
    }

    fn length(&self) -> usize {
        let mut length = 0usize;
        loop {
            let next = LuaValue::Number((length + 1) as f64);
            if matches!(self.get(&next), LuaValue::Nil) {
                return length;
            }
            length += 1;
        }
    }

    fn next_after(&self, control: &LuaValue) -> Option<(LuaValue, LuaValue)> {
        if matches!(control, LuaValue::Nil) {
            return self.entries.first().cloned();
        }
        let position = self.entries.iter().position(|(key, _)| key == control)?;
        self.entries.get(position + 1).cloned()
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
        globals.declare_cell("pairs", LuaValue::Builtin("pairs"));
        globals.declare_cell("ipairs", LuaValue::Builtin("ipairs"));
        globals.declare_cell("next", LuaValue::Builtin("next"));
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
                        LuaExpression::Index(index_expression) => {
                            let table = self.eval_expr_single(&index_expression.table, scope)?;
                            let key = self.eval_expr_single(&index_expression.index, scope)?;
                            self.set_index_value(table, key, value)?;
                        }
                        LuaExpression::Member(member) if !member.is_method => {
                            let table = self.eval_expr_single(&member.table, scope)?;
                            self.set_index_value(table, LuaValue::Str(member.member.clone()), value)?;
                        }
                        _ => {
                            return Err(LuaRuntimeError::new("赋值目标仅支持名字、索引字段或成员字段"));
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
            LuaStatement::For(LuaForStatement::Generic { variables, iterators, block }) => {
                let initial = self.eval_expr_list(iterators, scope)?;
                let iterator = initial.first().cloned().unwrap_or(LuaValue::Nil);
                let state = initial.get(1).cloned().unwrap_or(LuaValue::Nil);
                let mut control = initial.get(2).cloned().unwrap_or(LuaValue::Nil);
                loop {
                    let results = self.call_value(iterator.clone(), vec![state.clone(), control.clone()])?;
                    let first = results.first().cloned().unwrap_or(LuaValue::Nil);
                    if matches!(first, LuaValue::Nil) {
                        break;
                    }
                    control = first;
                    let iteration_scope = Scope::child(scope);
                    for (index, variable) in variables.iter().enumerate() {
                        iteration_scope.declare_cell(variable, results.get(index).cloned().unwrap_or(LuaValue::Nil));
                    }
                    match self.exec_block_in_scope(block, &iteration_scope)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        flow @ Flow::Return(_) => return Ok(flow),
                    }
                }
                Ok(Flow::Normal)
            }
            LuaStatement::Do(block) => self.exec_block(block, scope),
            LuaStatement::Break => Ok(Flow::Break),
            LuaStatement::Function(function) => {
                if function.name.len() == 1 && function.receiver.is_none() {
                    let closure = Rc::new(LuaClosure {
                        params: function.parameters.clone(),
                        is_vararg: function.is_vararg,
                        body: function.block.clone(),
                        env: scope.clone(),
                    });
                    scope.assign(&function.name[0], LuaValue::Function(closure))?;
                    return Ok(Flow::Normal);
                }
                let (table_path, member_name) = match &function.receiver {
                    Some(member) => (function.name.as_slice(), member.clone()),
                    None if !function.name.is_empty() => {
                        (&function.name[..function.name.len() - 1], function.name[function.name.len() - 1].clone())
                    }
                    None => return Err(LuaRuntimeError::new("函数声明缺少名字")),
                };
                let Some((root, nested)) = table_path.split_first()
                else {
                    return Err(LuaRuntimeError::new("函数声明缺少所属表"));
                };
                let mut target = scope.get(root)?;
                for part in nested {
                    target = self.index_value(target, LuaValue::Str(part.clone()))?;
                }
                let mut params = Vec::with_capacity(function.parameters.len() + 1);
                if function.receiver.is_some() {
                    params.push("self".to_string());
                }
                params.extend(function.parameters.iter().cloned());
                let closure = Rc::new(LuaClosure {
                    params,
                    is_vararg: function.is_vararg,
                    body: function.block.clone(),
                    env: scope.clone(),
                });
                self.set_index_value(target, LuaValue::Str(member_name), LuaValue::Function(closure))?;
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
                if let LuaExpression::Member(member) = &call.function
                    && member.is_method
                {
                    let receiver = self.eval_expr_single(&member.table, scope)?;
                    let callee = self.index_value(receiver.clone(), LuaValue::Str(member.member.clone()))?;
                    let mut args = vec![receiver];
                    args.extend(self.eval_expr_list(&call.arguments, scope)?);
                    return self.call_value(callee, args);
                }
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
                        LuaValue::Table(table) => Ok(LuaValue::Number(table.borrow().length() as f64)),
                        other => Err(LuaRuntimeError::new(format!("`#` 不支持 {}", other.display()))),
                    },
                    other => Err(LuaRuntimeError::new(format!("一元运算符 `{other}` 尚未支持"))),
                }
            }
            LuaExpression::Binary(binary) => self.eval_binary(binary, scope),
            LuaExpression::Function(function) => Ok(LuaValue::Function(self.closure_from_function(function, scope))),
            LuaExpression::Table(table) => self.eval_table(table, scope),
            LuaExpression::Index(index) => {
                let table = self.eval_expr_single(&index.table, scope)?;
                let key = self.eval_expr_single(&index.index, scope)?;
                self.index_value(table, key)
            }
            LuaExpression::Member(member) => {
                let table = self.eval_expr_single(&member.table, scope)?;
                self.index_value(table, LuaValue::Str(member.member.clone()))
            }
        }
    }

    fn eval_table(&mut self, table: &LuaTableConstructor, scope: &Rc<Scope>) -> Result<LuaValue, LuaRuntimeError> {
        let value = LuaValue::table();
        let LuaValue::Table(entries) = &value else { unreachable!() };
        let mut next_list_index = 1i64;
        for (position, field) in table.fields.iter().enumerate() {
            match field {
                LuaTableField::Keyed { key, value: field_value } => {
                    let key = self.eval_expr_single(key, scope)?;
                    let field_value = self.eval_expr_single(field_value, scope)?;
                    entries.borrow_mut().set(key, field_value)?;
                }
                LuaTableField::Named { name, value: field_value } => {
                    let field_value = self.eval_expr_single(field_value, scope)?;
                    entries.borrow_mut().set(LuaValue::Str(name.clone()), field_value)?;
                }
                LuaTableField::List { value: field_value } => {
                    // 列表字段按位置接续；末字段为调用或 vararg 时按其多返回值展开。
                    let values = if position + 1 == table.fields.len() {
                        self.eval_expr_multi(field_value, scope)?
                    }
                    else {
                        vec![self.eval_expr_single(field_value, scope)?]
                    };
                    for item in values {
                        entries.borrow_mut().set(LuaValue::Number(next_list_index as f64), item)?;
                        next_list_index += 1;
                    }
                }
            }
        }
        Ok(value)
    }

    fn require_table(&self, value: LuaValue) -> Result<Rc<RefCell<LuaTable>>, LuaRuntimeError> {
        match value {
            LuaValue::Table(table) => Ok(table),
            other => Err(LuaRuntimeError::new(format!("table expected, got {}", other.display()))),
        }
    }

    fn index_value(&self, table: LuaValue, key: LuaValue) -> Result<LuaValue, LuaRuntimeError> {
        let table = self.require_table(table)?;
        Ok(table.borrow().get(&key))
    }

    fn set_index_value(&self, table: LuaValue, key: LuaValue, value: LuaValue) -> Result<(), LuaRuntimeError> {
        let table = self.require_table(table)?;
        table.borrow_mut().set(key, value)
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
            LuaValue::Builtin("pairs") => {
                let table = args.into_iter().next().unwrap_or(LuaValue::Nil);
                self.require_table(table.clone())?;
                Ok(vec![LuaValue::Builtin("pairs_iter"), table, LuaValue::Nil])
            }
            LuaValue::Builtin("ipairs") => {
                let table = args.into_iter().next().unwrap_or(LuaValue::Nil);
                self.require_table(table.clone())?;
                Ok(vec![LuaValue::Builtin("ipairs_iter"), table, LuaValue::Number(0.0)])
            }
            LuaValue::Builtin("next") => {
                let table = args.first().cloned().unwrap_or(LuaValue::Nil);
                let control = args.get(1).cloned().unwrap_or(LuaValue::Nil);
                let table = self.require_table(table)?;
                let next = table.borrow().next_after(&control);
                Ok(match next {
                    Some((key, value)) => vec![key, value],
                    None => vec![LuaValue::Nil],
                })
            }
            LuaValue::Builtin("pairs_iter") => {
                let table = self.require_table(args.first().cloned().unwrap_or(LuaValue::Nil))?;
                let control = args.get(1).cloned().unwrap_or(LuaValue::Nil);
                let next = table.borrow().next_after(&control);
                Ok(match next {
                    Some((key, value)) => vec![key, value],
                    None => vec![LuaValue::Nil],
                })
            }
            LuaValue::Builtin("ipairs_iter") => {
                let table = self.require_table(args.first().cloned().unwrap_or(LuaValue::Nil))?;
                let control = args.get(1).cloned().unwrap_or(LuaValue::Number(0.0)).as_number()?;
                let index = (control.trunc() as i64) + 1;
                let value = table.borrow().get(&LuaValue::Number(index as f64));
                Ok(if matches!(value, LuaValue::Nil) { vec![LuaValue::Nil] } else { vec![LuaValue::Number(index as f64), value] })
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
