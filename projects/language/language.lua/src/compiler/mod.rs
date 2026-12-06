//! Lua-owned semantic model and first projection.
//!
//! This is intentionally a Lua representation, not a shared cross-language IR.
//! The closed scalar domain used by the native lane keeps number/boolean facts
//! on every local and expression. Dynamic Lua values, tables, methods,
//! varargs and multiple returns are rejected until their runtime contracts are
//! implemented; they are never mapped to a zero or nil placeholder.

use std::collections::{BTreeSet, HashMap};

use data_text_core::{Builder, parser::session::ParseSession};
use data_text_lua::{
    LuaBuilder, LuaLanguage,
    ast::{LuaBinaryExpression, LuaExpression, LuaForStatement, LuaStatement, LuaUnaryExpression},
};

/// Lua compilation failure with the exact unsupported construct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaCompileError {
    /// Source construct or pipeline stage.
    pub construct: String,
    /// Why it is outside the current semantic/native closure.
    pub detail: String,
}

impl LuaCompileError {
    fn unsupported(construct: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { construct: construct.into(), detail: detail.into() }
    }
}

impl std::fmt::Display for LuaCompileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Lua `{}` is unsupported: {}", self.construct, self.detail)
    }
}

impl std::error::Error for LuaCompileError {}

/// Scalar Lua value category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LuaType {
    /// IEEE-754 double, including Lua integer-style arithmetic in this lane.
    Number,
    /// Lua truth semantics are represented by boolean conditions only.
    Boolean,
}

/// One validated function signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaSignature {
    /// Source function name.
    pub name: String,
    /// Parameter names in declaration order.
    pub parameters: Vec<String>,
    /// Parameter types.
    pub parameter_types: Vec<LuaType>,
    /// Single return type.
    pub return_type: LuaType,
    /// Whether the source declared this as a global function.
    pub exported: bool,
}

/// Typed expression in Lua's own scalar MIR.
#[derive(Debug, Clone, PartialEq)]
pub enum LuaExpr {
    /// Numeric constant.
    Number(f64),
    /// Boolean constant.
    Boolean(bool),
    /// Local slot read with its frozen scalar type.
    Load {
        /// Slot identity.
        slot: usize,
        /// Value type.
        ty: LuaType,
    },
    /// Binary operation.
    Binary {
        /// Source operator identity.
        op: LuaBinaryOp,
        /// Left operand.
        left: Box<Self>,
        /// Right operand.
        right: Box<Self>,
        /// Result type.
        ty: LuaType,
    },
    /// Unary operation.
    Unary {
        /// Source operator identity.
        op: LuaUnaryOp,
        /// Operand.
        operand: Box<Self>,
        /// Result type.
        ty: LuaType,
    },
    /// Named scalar function call.
    Call {
        /// Function-table index.
        function: usize,
        /// Evaluated arguments.
        args: Vec<Self>,
        /// Result type.
        ty: LuaType,
    },
}

/// Lua scalar binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuaBinaryOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `^`
    Pow,
    /// `==`
    Eq,
    /// `~=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `and`
    And,
    /// `or`
    Or,
}

/// Lua scalar unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuaUnaryOp {
    /// unary `-`
    Neg,
    /// `not`
    Not,
}

/// Typed Lua statement.
#[derive(Debug, Clone, PartialEq)]
pub enum LuaStmt {
    /// Evaluate and discard an expression.
    Expr(LuaExpr),
    /// Write one local slot.
    Store {
        /// Slot identity.
        slot: usize,
        /// Value to store.
        value: LuaExpr,
    },
    /// Scoped block.
    Block(Vec<Self>),
    /// Conditional with optional else branch.
    If {
        /// Boolean condition.
        condition: LuaExpr,
        /// Then block.
        then: Vec<Self>,
        /// Else/else-if block.
        else_: Vec<Self>,
    },
    /// Numeric `for` loop.
    NumericFor {
        /// Loop variable slot visible to the body.
        slot: usize,
        /// Hidden iteration counter; body assignments to `slot` do not affect it.
        control_slot: usize,
        /// Hidden slot holding the limit, evaluated once before entry.
        limit_slot: usize,
        /// Hidden slot holding the step, evaluated once before entry.
        step_slot: usize,
        /// Hidden boolean slot: `step > 0`, matching Lua's ascending test.
        positive_slot: usize,
        /// Hidden boolean slot carrying the per-iteration condition.
        condition_slot: usize,
        /// Start value.
        start: LuaExpr,
        /// Inclusive limit, evaluated once.
        limit: LuaExpr,
        /// Increment, evaluated once.
        step: LuaExpr,
        /// Loop body.
        body: Vec<Self>,
    },
    /// `while` loop.
    While {
        /// Boolean condition.
        condition: LuaExpr,
        /// Loop body.
        body: Vec<Self>,
    },
    /// `repeat ... until condition` loop.
    Repeat {
        /// Boolean exit condition, evaluated after the body.
        condition: LuaExpr,
        /// Loop body, sharing its lexical scope with the condition.
        body: Vec<Self>,
    },
    /// Return one scalar value.
    Return(LuaExpr),
    /// `break`
    Break,
}

/// Typed Lua function.
#[derive(Debug, Clone, PartialEq)]
pub struct LuaFunction {
    /// Signature and export fact.
    pub signature: LuaSignature,
    /// Total source local slots (parameters first).
    pub slots: usize,
    /// Typed body.
    pub body: Vec<LuaStmt>,
}

/// Lua semantic program.
#[derive(Debug, Clone, PartialEq)]
pub struct LuaProgram {
    /// Functions in declaration order.
    pub functions: Vec<LuaFunction>,
}

/// Explicit ABI facts for one Lua function.
///
/// Lua source has no parameter annotations. These facts come from a frozen
/// export manifest/author contract and are checked against the lowered body;
/// they are never inferred from a function name or a single arithmetic use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaAbiSignature {
    /// Function name.
    pub name: String,
    /// Parameter types in declaration order.
    pub parameters: Vec<LuaType>,
    /// Required single return type.
    pub return_type: LuaType,
    /// Whether this function is exported from the native library.
    pub exported: bool,
}

/// Parse and lower Lua source into the scalar semantic closure.
pub fn compile_program(source: &str, signatures: &[LuaAbiSignature]) -> Result<LuaProgram, LuaCompileError> {
    let language = LuaLanguage::default();
    let builder = LuaBuilder::new(&language);
    let mut cache = ParseSession::<LuaLanguage>::default();
    let output = builder.build(source, &[], &mut cache);
    let root = output.result.map_err(|error| LuaCompileError::unsupported("parser", error.to_string()))?;
    Lowering::lower(&root.statements, signatures)
}

struct Lowering {
    functions: Vec<LuaFunction>,
    function_indices: HashMap<String, usize>,
    function_types: HashMap<usize, (Vec<LuaType>, LuaType)>,
    local_functions: BTreeSet<usize>,
}

impl Lowering {
    fn lower(statements: &[LuaStatement], signatures: &[LuaAbiSignature]) -> Result<LuaProgram, LuaCompileError> {
        let mut functions = Vec::new();
        let mut function_indices = HashMap::new();
        for statement in statements {
            let function = match statement {
                LuaStatement::Function(function) => function,
                LuaStatement::LocalFunction(function) => function,
                _ => continue,
            };
            if function.name.len() != 1 || function.receiver.is_some() || function.is_vararg {
                return Err(LuaCompileError::unsupported("function", "only plain named scalar functions are supported"));
            }
            let name = function.name[0].clone();
            if function_indices.contains_key(&name) {
                return Err(LuaCompileError::unsupported("function", format!("duplicate function `{name}`")));
            }
            let index = functions.len();
            function_indices.insert(name.clone(), index);
            functions.push(PendingFunction {
                name,
                parameters: function.parameters.clone(),
                body: function.block.clone(),
                is_local: matches!(statement, LuaStatement::LocalFunction(_)),
            });
        }
        for signature in signatures {
            if !function_indices.contains_key(&signature.name) {
                return Err(LuaCompileError::unsupported("ABI signature", format!("unknown function `{}`", signature.name)));
            }
        }
        let mut function_types = HashMap::new();
        let mut local_functions = BTreeSet::new();
        for (index, pending) in functions.iter().enumerate() {
            if pending.is_local {
                local_functions.insert(index);
            }
            let signature = signatures.iter().find(|signature| signature.name == pending.name).ok_or_else(|| {
                LuaCompileError::unsupported(
                    "ABI signature",
                    format!("`{}` requires an explicit frozen parameter and return signature", pending.name),
                )
            })?;
            if signature.parameters.len() != pending.parameters.len() {
                return Err(LuaCompileError::unsupported(
                    "ABI signature",
                    format!(
                        "`{}` has {} source parameters but {} ABI types",
                        pending.name,
                        pending.parameters.len(),
                        signature.parameters.len()
                    ),
                ));
            }
            if signature.exported == pending.is_local {
                return Err(LuaCompileError::unsupported(
                    "ABI signature",
                    format!("`{}` export flag contradicts its source declaration", pending.name),
                ));
            }
            function_types.insert(index, (signature.parameters.clone(), signature.return_type));
        }
        let mut lowering = Self { functions: Vec::new(), function_indices, function_types, local_functions };
        for (index, pending) in functions.into_iter().enumerate() {
            let signature = signatures.iter().find(|signature| signature.name == pending.name).ok_or_else(|| {
                LuaCompileError::unsupported(
                    "ABI signature",
                    format!("`{}` requires an explicit frozen parameter and return signature", pending.name),
                )
            })?;
            let function = lowering.lower_function(index, pending, signature)?;
            lowering.functions.push(function);
        }
        // Top-level executable statements are not an export surface yet. Their
        // presence must not be silently discarded.
        if statements.iter().any(|statement| !matches!(statement, LuaStatement::Function(_) | LuaStatement::LocalFunction(_))) {
            return Err(LuaCompileError::unsupported("top-level statement", "native library exports require function declarations only"));
        }
        Ok(LuaProgram { functions: lowering.functions })
    }

    fn lower_function(&self, index: usize, function: PendingFunction, signature: &LuaAbiSignature) -> Result<LuaFunction, LuaCompileError> {
        if signature.parameters.len() != function.parameters.len() {
            return Err(LuaCompileError::unsupported(
                "ABI signature",
                format!("`{}` has {} source parameters but {} ABI types", function.name, function.parameters.len(), signature.parameters.len()),
            ));
        }
        let mut parameter_scope = HashMap::new();
        let mut types = Vec::new();
        for (slot, name) in function.parameters.iter().enumerate() {
            if parameter_scope.insert(name.clone(), slot).is_some() {
                return Err(LuaCompileError::unsupported("parameter", format!("duplicate `{name}`")));
            }
            types.push(Some(signature.parameters[slot]));
        }
        let mut context = FunctionLowering {
            functions: &self.function_indices,
            function_types: &self.function_types,
            visible_functions: (0..self.function_indices.len())
                .filter(|callee| !self.local_functions.contains(callee) || *callee <= index)
                .collect(),
            scopes: vec![parameter_scope],
            types,
            next_slot: function.parameters.len(),
            declared_return: signature.return_type,
            returns: BTreeSet::new(),
        };
        let body = context.lower_block(&function.body)?;
        let parameter_types = context.types[..function.parameters.len()].iter().map(|ty| ty.unwrap_or(LuaType::Number)).collect();
        if context.returns.is_empty() {
            return Err(LuaCompileError::unsupported("return", format!("`{}` has no scalar return", function.name)));
        }
        if context.returns.len() != 1 || context.returns.first() != Some(&signature.return_type) {
            return Err(LuaCompileError::unsupported(
                "ABI signature",
                format!("`{}` returns {:?}, but its frozen ABI declares {:?}", function.name, context.returns, signature.return_type),
            ));
        }
        Ok(LuaFunction {
            signature: LuaSignature {
                name: function.name,
                parameters: function.parameters,
                parameter_types,
                return_type: signature.return_type,
                exported: !function.is_local,
            },
            slots: context.next_slot,
            body,
        })
    }
}

struct PendingFunction {
    name: String,
    parameters: Vec<String>,
    body: Vec<LuaStatement>,
    is_local: bool,
}

struct FunctionLowering<'a> {
    functions: &'a HashMap<String, usize>,
    function_types: &'a HashMap<usize, (Vec<LuaType>, LuaType)>,
    /// Function indices visible at this declaration point.
    visible_functions: BTreeSet<usize>,
    /// Lexical name scopes, innermost last. Slots are never reused after a
    /// scope ends because the native frame is laid out before emission.
    scopes: Vec<HashMap<String, usize>>,
    types: Vec<Option<LuaType>>,
    next_slot: usize,
    declared_return: LuaType,
    returns: BTreeSet<LuaType>,
}

impl FunctionLowering<'_> {
    fn lower_block(&mut self, statements: &[LuaStatement]) -> Result<Vec<LuaStmt>, LuaCompileError> {
        self.scopes.push(HashMap::new());
        let lowered = statements.iter().map(|statement| self.lower_statement(statement)).collect::<Result<Vec<_>, _>>();
        self.scopes.pop();
        lowered
    }

    fn resolve_local(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name).copied())
    }

    fn declare_local(&mut self, name: &str) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.types.push(None);
        self.scopes.last_mut().expect("function scope exists").insert(name.to_string(), slot);
        slot
    }

    fn allocate_hidden(&mut self, ty: LuaType) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.types.push(Some(ty));
        slot
    }

    fn lower_statement(&mut self, statement: &LuaStatement) -> Result<LuaStmt, LuaCompileError> {
        match statement {
            LuaStatement::Local(local) => {
                if local.names.len() != 1 || local.values.len() > 1 {
                    return Err(LuaCompileError::unsupported("local", "multiple assignment is outside the scalar closure"));
                }
                let name = &local.names[0];
                // The initializer is evaluated before the new name enters
                // scope: `local x = x` reads the outer x in Lua.
                let value = match local.values.first() {
                    Some(expression) => self.lower_expr(expression, None)?,
                    None => return Err(LuaCompileError::unsupported("local nil", "nil has no scalar native carrier")),
                };
                let slot = self.declare_local(name);
                self.types[slot] = Some(value.ty());
                Ok(LuaStmt::Store { slot, value })
            }
            LuaStatement::Assignment(assignment) => {
                if assignment.targets.len() != 1 || assignment.values.len() != 1 {
                    return Err(LuaCompileError::unsupported("assignment", "multiple assignment is outside the scalar closure"));
                }
                let name = match &assignment.targets[0] {
                    LuaExpression::Identifier(name) => name,
                    _ => return Err(LuaCompileError::unsupported("assignment target", "only named locals are supported")),
                };
                let slot =
                    self.resolve_local(name).ok_or_else(|| LuaCompileError::unsupported("assignment", format!("unknown local `{name}`")))?;
                let value = self.lower_expr(&assignment.values[0], self.types[slot])?;
                if let Some(previous) = self.types[slot]
                    && previous != value.ty()
                {
                    return Err(LuaCompileError::unsupported(
                        "assignment",
                        format!("`{name}` changes type from {previous:?} to {:?}", value.ty()),
                    ));
                }
                self.types[slot] = Some(value.ty());
                Ok(LuaStmt::Store { slot, value })
            }
            LuaStatement::Return(return_) => {
                if return_.values.len() != 1 {
                    return Err(LuaCompileError::unsupported("return", "exactly one scalar return value is required"));
                }
                let value = self.lower_expr(&return_.values[0], Some(self.declared_return))?;
                self.returns.insert(value.ty());
                Ok(LuaStmt::Return(value))
            }
            LuaStatement::If(if_) => {
                let condition = self.lower_expr(&if_.condition, Some(LuaType::Boolean))?;
                let then = self.lower_block(&if_.then_block)?;
                let mut else_ = match &if_.else_block {
                    Some(block) => self.lower_block(block)?,
                    None => Vec::new(),
                };
                // Rebuild `elseif` as nested ifs at the MIR boundary. This is
                // the same language-private tree shape; no shared IR change.
                let mut else_ifs = Vec::with_capacity(if_.else_ifs.len());
                for (condition, block) in &if_.else_ifs {
                    let condition = self.lower_expr(condition, Some(LuaType::Boolean))?;
                    let then = self.lower_block(block)?;
                    else_ifs.push((condition, then));
                }
                for (condition, then) in else_ifs.into_iter().rev() {
                    else_ = vec![LuaStmt::If { condition, then, else_ }];
                }
                Ok(LuaStmt::If { condition, then, else_ })
            }
            LuaStatement::While(while_) => Ok(LuaStmt::While {
                condition: self.lower_expr(&while_.condition, Some(LuaType::Boolean))?,
                body: self.lower_block(&while_.block)?,
            }),
            LuaStatement::Repeat(repeat) => {
                // The body and the until condition are one lexical scope in
                // Lua: a local declared in the body is visible to `until`.
                self.scopes.push(HashMap::new());
                let body = repeat.block.iter().map(|statement| self.lower_statement(statement)).collect::<Result<Vec<_>, _>>();
                let condition = self.lower_expr(&repeat.condition, Some(LuaType::Boolean));
                self.scopes.pop();
                Ok(LuaStmt::Repeat { condition: condition?, body: body? })
            }
            LuaStatement::For(LuaForStatement::Numeric { variable, start, end, step, block }) => {
                let start = self.lower_expr(start, Some(LuaType::Number))?;
                let limit = self.lower_expr(end, Some(LuaType::Number))?;
                let step = match step {
                    Some(step) => self.lower_expr(step, Some(LuaType::Number))?,
                    None => LuaExpr::Number(1.0),
                };
                // The loop variable is visible only inside the loop body.
                self.scopes.push(HashMap::new());
                let slot = self.declare_local(variable);
                self.types[slot] = Some(LuaType::Number);
                let control_slot = self.allocate_hidden(LuaType::Number);
                let limit_slot = self.allocate_hidden(LuaType::Number);
                let step_slot = self.allocate_hidden(LuaType::Number);
                let positive_slot = self.allocate_hidden(LuaType::Boolean);
                let condition_slot = self.allocate_hidden(LuaType::Boolean);
                let body = self.lower_block(block);
                self.scopes.pop();
                Ok(LuaStmt::NumericFor {
                    slot,
                    control_slot,
                    limit_slot,
                    step_slot,
                    positive_slot,
                    condition_slot,
                    start,
                    limit,
                    step,
                    body: body?,
                })
            }
            LuaStatement::Break => Ok(LuaStmt::Break),
            LuaStatement::Do(block) => Ok(LuaStmt::Block(self.lower_block(block)?)),
            other => Err(LuaCompileError::unsupported("statement", format!("{other:?} is outside the scalar closure"))),
        }
    }

    fn lower_expr(&self, expression: &LuaExpression, expected: Option<LuaType>) -> Result<LuaExpr, LuaCompileError> {
        let lowered = match expression {
            LuaExpression::Number(value) => LuaExpr::Number(*value),
            LuaExpression::Boolean(value) => LuaExpr::Boolean(*value),
            LuaExpression::Identifier(name) => {
                let slot = self.resolve_local(name).ok_or_else(|| LuaCompileError::unsupported("identifier", format!("unknown `{name}`")))?;
                let ty = self.types[slot].ok_or_else(|| LuaCompileError::unsupported("identifier", format!("`{name}` has no frozen type")))?;
                if let Some(expected) = expected
                    && ty != expected
                {
                    return Err(LuaCompileError::unsupported("type", format!("`{name}` is {ty:?}, expected {expected:?}")));
                }
                LuaExpr::Load { slot, ty }
            }
            LuaExpression::Binary(binary) => self.lower_binary(binary)?,
            LuaExpression::Unary(unary) => self.lower_unary(unary)?,
            LuaExpression::Call(call) => {
                let LuaExpression::Identifier(name) = &call.function
                else {
                    return Err(LuaCompileError::unsupported("call", "only named scalar functions are supported"));
                };
                let function =
                    *self.functions.get(name).ok_or_else(|| LuaCompileError::unsupported("call", format!("unknown function `{name}`")))?;
                if !self.visible_functions.contains(&function) {
                    return Err(LuaCompileError::unsupported(
                        "call",
                        format!("local function `{name}` is not declared before this call"),
                    ));
                }
                let (parameter_types, return_type) = self
                    .function_types
                    .get(&function)
                    .ok_or_else(|| LuaCompileError::unsupported("call", format!("callee `{name}` has no frozen signature")))?;
                if call.arguments.len() != parameter_types.len() {
                    return Err(LuaCompileError::unsupported(
                        "call",
                        format!("`{name}` expects {} arguments but got {}", parameter_types.len(), call.arguments.len()),
                    ));
                }
                let args = call
                    .arguments
                    .iter()
                    .zip(parameter_types)
                    .map(|(arg, ty)| self.lower_expr(arg, Some(*ty)))
                    .collect::<Result<Vec<_>, _>>()?;
                LuaExpr::Call { function, args, ty: *return_type }
            }
            other => return Err(LuaCompileError::unsupported("expression", format!("{other:?} is outside the scalar closure"))),
        };
        if let Some(expected) = expected
            && lowered.ty() != expected
        {
            return Err(LuaCompileError::unsupported("type", format!("expected {expected:?}, found {:?}", lowered.ty())));
        }
        Ok(lowered)
    }

    fn lower_binary(&self, binary: &LuaBinaryExpression) -> Result<LuaExpr, LuaCompileError> {
        let op = match binary.op.as_str() {
            "+" => LuaBinaryOp::Add,
            "-" => LuaBinaryOp::Sub,
            "*" => LuaBinaryOp::Mul,
            "/" => LuaBinaryOp::Div,
            "%" => LuaBinaryOp::Rem,
            "^" => LuaBinaryOp::Pow,
            "==" => LuaBinaryOp::Eq,
            "~=" => LuaBinaryOp::Ne,
            "<" => LuaBinaryOp::Lt,
            "<=" => LuaBinaryOp::Le,
            ">" => LuaBinaryOp::Gt,
            ">=" => LuaBinaryOp::Ge,
            "and" => LuaBinaryOp::And,
            "or" => LuaBinaryOp::Or,
            other => return Err(LuaCompileError::unsupported("binary operator", other.to_string())),
        };
        let comparison =
            matches!(op, LuaBinaryOp::Eq | LuaBinaryOp::Ne | LuaBinaryOp::Lt | LuaBinaryOp::Le | LuaBinaryOp::Gt | LuaBinaryOp::Ge);
        let logical = matches!(op, LuaBinaryOp::And | LuaBinaryOp::Or);
        let (left_expected, right_expected) = match op {
            // Ordering and arithmetic are numeric in the scalar closure.
            LuaBinaryOp::Add
            | LuaBinaryOp::Sub
            | LuaBinaryOp::Mul
            | LuaBinaryOp::Div
            | LuaBinaryOp::Rem
            | LuaBinaryOp::Pow
            | LuaBinaryOp::Lt
            | LuaBinaryOp::Le
            | LuaBinaryOp::Gt
            | LuaBinaryOp::Ge => (Some(LuaType::Number), Some(LuaType::Number)),
            // Equality is defined across scalar carriers: differing types are
            // simply unequal. Ordering still requires one numeric type.
            LuaBinaryOp::Eq | LuaBinaryOp::Ne => (None, None),
            // `and`/`or` return one of their operands. Without a union carrier
            // both operands must share the same frozen scalar type.
            LuaBinaryOp::And | LuaBinaryOp::Or => (None, None),
        };
        let left = self.lower_expr(&binary.left, left_expected)?;
        let right = self.lower_expr(&binary.right, right_expected)?;
        if logical && left.ty() != right.ty() {
            return Err(LuaCompileError::unsupported(
                "type",
                format!("cannot combine {:?} with {:?} using {op:?}", left.ty(), right.ty()),
            ));
        }
        if comparison && !matches!(op, LuaBinaryOp::Eq | LuaBinaryOp::Ne) && left.ty() != right.ty() {
            return Err(LuaCompileError::unsupported(
                "type",
                format!("cannot order {:?} with {:?}", left.ty(), right.ty()),
            ));
        }
        let ty = if comparison {
            LuaType::Boolean
        }
        else if logical {
            left.ty()
        }
        else {
            LuaType::Number
        };
        Ok(LuaExpr::Binary { op, left: Box::new(left), right: Box::new(right), ty })
    }

    fn lower_unary(&self, unary: &LuaUnaryExpression) -> Result<LuaExpr, LuaCompileError> {
        let (op, expected, ty) = match unary.op.as_str() {
            "-" => (LuaUnaryOp::Neg, Some(LuaType::Number), LuaType::Number),
            "not" => (LuaUnaryOp::Not, None, LuaType::Boolean),
            other => return Err(LuaCompileError::unsupported("unary operator", other.to_string())),
        };
        let operand = self.lower_expr(&unary.operand, expected)?;
        Ok(LuaExpr::Unary { op, operand: Box::new(operand), ty })
    }
}

impl LuaExpr {
    /// Result type of a lowered expression.
    pub fn ty(&self) -> LuaType {
        match self {
            Self::Number(_) => LuaType::Number,
            Self::Boolean(_) => LuaType::Boolean,
            Self::Load { ty, .. } => *ty,
            Self::Binary { ty, .. } | Self::Unary { ty, .. } | Self::Call { ty, .. } => *ty,
        }
    }
}
