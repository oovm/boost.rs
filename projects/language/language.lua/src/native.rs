//! Lua × x86-64 C ABI adapter.
//!
//! The adapter consumes typed Lua MIR only. Lua numeric values occupy f64 XMM
//! registers and booleans occupy integer registers. Locals and the expression
//! stack use distinct frame slots; control-flow edges carry their stack depth.

use std::collections::{BTreeMap, BTreeSet};

use compiler_emitter::emitter_backend_machine::{
    MachineLibraryExport, X64CallConv, X64LibraryProgramInput, X64Platform, X64ProgramFunction, X64TextInstruction, X86_64OperatorCode,
    assemble_x64_library_image, is_c_identifier,
};
use compiler_target::abstractions::CanonicalTarget;

use crate::compiler::{LuaAbiSignature, LuaBinaryOp, LuaExpr, LuaFunction, LuaProgram, LuaStmt, LuaType, LuaUnaryOp, compile_program};

pub use compiler_emitter::emitter_backend_machine::MachineLibraryExport as LuaNativeExport;

/// Assembled Lua shared library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaNativeLibrary {
    /// PE/ELF bytes.
    pub bytes: Vec<u8>,
    /// `.dll` or `.so`.
    pub extension: String,
    /// Export signatures.
    pub exports: Vec<MachineLibraryExport>,
}

/// Parse, lower and assemble Lua source for a canonical target.
pub fn compile_to_native(source: &str, signatures: &[LuaAbiSignature], target: CanonicalTarget) -> Result<LuaNativeLibrary, String> {
    let program = compile_program(source, signatures).map_err(|error| error.to_string())?;
    to_native(&program, target)
}

/// Lower typed Lua MIR and assemble the target-private library input.
pub fn to_native(program: &LuaProgram, target: CanonicalTarget) -> Result<LuaNativeLibrary, String> {
    let platform = X64Platform::from_canonical(target)?;
    if program.functions.is_empty() {
        return Err("Lua native library requires at least one function".to_string());
    }
    let mut exports = Vec::new();
    let mut names = BTreeMap::new();
    let mut exported_count = 0usize;
    for (index, function) in program.functions.iter().enumerate() {
        if function.signature.parameters.len() != function.signature.parameter_types.len() {
            return Err(format!("function `{}` parameter signature mismatch", function.signature.name));
        }
        if names.insert(function.signature.name.clone(), index).is_some() {
            return Err(format!("duplicate Lua function `{}`", function.signature.name));
        }
        if !function.signature.exported {
            continue;
        }
        exported_count += 1;
        if !is_c_identifier(&function.signature.name) {
            return Err(format!("Lua export `{}` is not a C identifier", function.signature.name));
        }
        exports.push(MachineLibraryExport {
            source_name: function.signature.name.clone(),
            public_name: function.signature.name.clone(),
            parameters: function.signature.parameter_types.iter().map(|ty| ty.carrier().to_string()).collect(),
            parameter_names: function.signature.parameters.clone(),
            returns: function.signature.return_type.carrier().to_string(),
        });
    }

    if exported_count == 0 {
        return Err("Lua native library requires at least one exported function".to_string());
    }
    let mut functions = Vec::new();
    for (index, function) in program.functions.iter().enumerate() {
        functions.push(lower_function(index, function, &program.functions, platform)?);
    }
    let input = X64LibraryProgramInput::new(platform, functions, exports.clone());
    let image = assemble_x64_library_image(&input)?;
    Ok(LuaNativeLibrary { bytes: image.executable, extension: image.artifact_extension, exports: image.exports })
}

impl LuaType {
    fn carrier(self) -> &'static str {
        match self {
            Self::Number => "f64",
            Self::Boolean => "bool",
        }
    }

    fn is_float(self) -> bool {
        self == Self::Number
    }
}

fn lower_function(
    index: usize,
    function: &LuaFunction,
    functions: &[LuaFunction],
    platform: X64Platform,
) -> Result<X64ProgramFunction, String> {
    if function.slots > u16::MAX as usize {
        return Err(format!("Lua function `{}` has too many locals", function.signature.name));
    }
    let mut instructions = Vec::new();
    let mut integer_index = 0u8;
    let mut float_index = 0u8;
    let shared = platform.abi().shares_register_files();
    for (position, ty) in function.signature.parameter_types.iter().enumerate() {
        if shared && position >= platform.abi().integer_argument_limit().max(platform.abi().float_argument_limit()) as usize {
            if platform.abi() != X64CallConv::Win64 {
                return Err(format!("Lua function `{}` needs unsupported stack parameters", function.signature.name));
            }
            let index = (position - platform.abi().integer_argument_limit() as usize) as u8;
            if ty.is_float() {
                instructions.push(X64TextInstruction::LoadStackParamXmm { index, slot: position as u16, single: false });
            }
            else {
                instructions.push(X64TextInstruction::LoadStackParam { index, slot: position as u16 });
            }
            continue;
        }
        let register = if shared {
            position as u8
        }
        else if ty.is_float() {
            float_index
        }
        else {
            integer_index
        };
        ensure_register(platform, *ty, register, &function.signature.name)?;
        if ty.is_float() {
            instructions.push(X64TextInstruction::LoadParamXmm { index: register, slot: position as u16, single: false });
            float_index += 1;
        }
        else {
            instructions.push(X64TextInstruction::LoadParam { index: register, slot: position as u16 });
            integer_index += 1;
        }
    }

    let mut context = Context {
        function,
        functions,
        platform,
        next_temp: function.slots as u32,
        stack: Vec::new(),
        max_temp: function.slots as u32,
        labels: BTreeMap::new(),
        next_label: 0,
        edges: BTreeMap::new(),
        terminated: false,
        break_labels: Vec::new(),
        instructions: &mut instructions,
    };
    for statement in &function.body {
        context.statement(statement)?;
    }
    if !context.terminated {
        return Err(format!("Lua function `{}` must end with a return", function.signature.name));
    }
    for (label, states) in context.edges {
        let depth = context.labels.get(&label).copied().ok_or_else(|| format!("undefined label {label}"))?;
        if states.iter().any(|state| state.len() != depth) {
            return Err(format!("Lua label {label} has inconsistent stack depth"));
        }
    }
    let slot_count = context.max_temp;
    let name = if function.signature.exported { function.signature.name.clone() } else { format!("__lua_fn_{index}") };
    Ok(X64ProgramFunction { name, slot_count: slot_count as u16, instructions })
}

fn ensure_register(platform: X64Platform, ty: LuaType, index: u8, function: &str) -> Result<(), String> {
    let limit = if ty.is_float() { platform.abi().float_argument_limit() } else { platform.abi().integer_argument_limit() };
    if usize::from(index) >= limit {
        Err(format!("Lua function `{function}` exceeds {} argument registers", platform.abi().name()))
    }
    else {
        Ok(())
    }
}

struct Context<'a> {
    function: &'a LuaFunction,
    functions: &'a [LuaFunction],
    platform: X64Platform,
    next_temp: u32,
    stack: Vec<LuaType>,
    max_temp: u32,
    labels: BTreeMap<u32, usize>,
    next_label: u32,
    edges: BTreeMap<u32, BTreeSet<Vec<LuaType>>>,
    terminated: bool,
    /// End labels of enclosing loops, innermost last.
    break_labels: Vec<u32>,
    instructions: &'a mut Vec<X64TextInstruction>,
}

impl Context<'_> {
    fn fail(&self, detail: impl Into<String>) -> String {
        format!("Lua native `{}`: {}", self.function.signature.name, detail.into())
    }

    fn temp_slot(&self, depth: usize) -> u16 {
        (self.next_temp + depth as u32) as u16
    }

    fn record_edge(&mut self, label: u32) {
        self.edges.entry(label).or_default().insert(self.stack.clone());
    }

    fn push(&mut self, ty: LuaType) {
        let slot = self.temp_slot(self.stack.len());
        if ty.is_float() {
            self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot, single: false });
        }
        else {
            self.instructions.push(X64TextInstruction::StoreSlot(slot));
        }
        self.stack.push(ty);
        self.max_temp = self.max_temp.max(self.next_temp + self.stack.len() as u32);
    }

    fn load(&mut self) -> Result<(u16, LuaType), String> {
        let ty = self.stack.last().copied().ok_or_else(|| self.fail("stack underflow"))?;
        let slot = self.temp_slot(self.stack.len() - 1);
        if ty.is_float() {
            self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot, single: false });
        }
        else {
            self.instructions.push(X64TextInstruction::LoadSlot(slot));
        }
        Ok((slot, ty))
    }

    fn pop(&mut self, expected: Option<LuaType>) -> Result<(u16, LuaType), String> {
        let (slot, ty) = self.load()?;
        if let Some(expected) = expected
            && expected != ty
        {
            return Err(self.fail(format!("expected {expected:?}, found {ty:?}")));
        }
        self.stack.pop();
        Ok((slot, ty))
    }

    fn statement(&mut self, statement: &LuaStmt) -> Result<(), String> {
        if self.terminated && !matches!(statement, LuaStmt::Block(_)) {
            return Ok(());
        }
        match statement {
            LuaStmt::Expr(expr) => {
                self.expr(expr)?;
                self.pop(None)?;
                Ok(())
            }
            LuaStmt::Store { slot, value } => {
                let ty = self.expr(value)?;
                let (_, popped) = self.pop(Some(ty))?;
                if popped.is_float() {
                    self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *slot as u16, single: false });
                }
                else {
                    self.instructions.push(X64TextInstruction::StoreSlot(*slot as u16));
                }
                Ok(())
            }
            LuaStmt::Block(body) => {
                for statement in body {
                    self.statement(statement)?;
                }
                Ok(())
            }
            LuaStmt::Return(value) => {
                let ty = self.expr(value)?;
                self.pop(Some(ty))?;
                self.instructions.push(X64TextInstruction::Return);
                self.terminated = true;
                Ok(())
            }
            LuaStmt::If { condition, then, else_ } => {
                self.condition(condition)?;
                let else_label = self.fresh_label();
                let end_label = self.fresh_label();
                self.record_edge(else_label);
                self.instructions.push(X64TextInstruction::JumpIfZero(else_label));
                for statement in then {
                    self.statement(statement)?;
                }
                let then_terminated = self.terminated;
                if !then_terminated {
                    self.record_edge(end_label);
                    self.instructions.push(X64TextInstruction::Jump(end_label));
                }
                self.bind(else_label)?;
                self.terminated = false;
                for statement in else_ {
                    self.statement(statement)?;
                }
                let else_terminated = self.terminated;
                if !else_terminated {
                    self.record_edge(end_label);
                    self.instructions.push(X64TextInstruction::Jump(end_label));
                }
                self.bind(end_label)?;
                // A fully returned conditional is itself terminating; this is
                // what lets an `elseif` chain satisfy the function return gate.
                self.terminated = then_terminated && else_terminated;
                Ok(())
            }
            LuaStmt::While { condition, body } => {
                let loop_label = self.fresh_label();
                let end_label = self.fresh_label();
                self.bind(loop_label)?;
                self.condition(condition)?;
                self.record_edge(end_label);
                self.instructions.push(X64TextInstruction::JumpIfZero(end_label));
                self.break_labels.push(end_label);
                for statement in body {
                    self.statement(statement)?;
                }
                self.break_labels.pop();
                if !self.terminated {
                    self.record_edge(loop_label);
                    self.instructions.push(X64TextInstruction::Jump(loop_label));
                }
                self.bind(end_label)?;
                self.terminated = false;
                Ok(())
            }
            LuaStmt::Repeat { condition, body } => {
                let loop_label = self.fresh_label();
                let end_label = self.fresh_label();
                self.bind(loop_label)?;
                self.break_labels.push(end_label);
                for statement in body {
                    self.statement(statement)?;
                }
                self.break_labels.pop();
                if !self.terminated {
                    self.condition(condition)?;
                    self.record_edge(loop_label);
                    self.record_edge(end_label);
                    // `until` loops while the condition is false.
                    self.instructions.push(X64TextInstruction::JumpIfZero(loop_label));
                }
                self.bind(end_label)?;
                self.terminated = false;
                Ok(())
            }
            LuaStmt::NumericFor { slot, control_slot, limit_slot, step_slot, positive_slot, condition_slot, start, limit, step, body } => {
                // Lua evaluates start/limit/step exactly once, before the
                // loop. The direction flag then selects `i <= limit` or
                // `i >= limit` for the inclusive test.
                self.expr(start)?;
                self.pop(Some(LuaType::Number))?;
                self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *slot as u16, single: false });
                self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *control_slot as u16, single: false });
                self.expr(limit)?;
                self.pop(Some(LuaType::Number))?;
                self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *limit_slot as u16, single: false });
                self.expr(step)?;
                self.pop(Some(LuaType::Number))?;
                self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *step_slot as u16, single: false });
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *step_slot as u16, single: false });
                self.push(LuaType::Number);
                self.expr(&LuaExpr::Number(0.0))?;
                self.binary_operator(LuaBinaryOp::Eq)?;
                self.pop(Some(LuaType::Boolean))?;
                let nonzero_label = self.fresh_label();
                self.record_edge(nonzero_label);
                self.instructions.push(X64TextInstruction::JumpIfZero(nonzero_label));
                // A zero step would make this numeric loop non-progressing.
                // Trap instead of emitting an infinite loop.
                self.instructions.push(X64TextInstruction::Trap);
                self.bind(nonzero_label)?;
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *step_slot as u16, single: false });
                self.push(LuaType::Number);
                self.expr(&LuaExpr::Number(0.0))?;
                self.binary_operator(LuaBinaryOp::Gt)?;
                self.pop(Some(LuaType::Boolean))?;
                self.instructions.push(X64TextInstruction::StoreSlot(*positive_slot as u16));

                let loop_label = self.fresh_label();
                let end_label = self.fresh_label();
                let descending_label = self.fresh_label();
                let test_end_label = self.fresh_label();
                self.bind(loop_label)?;
                // Refresh the visible loop variable from the hidden control
                // counter; assignments to `i` inside the body do not steer it.
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *control_slot as u16, single: false });
                self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *slot as u16, single: false });
                self.instructions.push(X64TextInstruction::LoadSlot(*positive_slot as u16));
                self.record_edge(descending_label);
                self.instructions.push(X64TextInstruction::JumpIfZero(descending_label));
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *control_slot as u16, single: false });
                self.push(LuaType::Number);
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *limit_slot as u16, single: false });
                self.push(LuaType::Number);
                self.binary_operator(LuaBinaryOp::Le)?;
                self.pop(Some(LuaType::Boolean))?;
                self.instructions.push(X64TextInstruction::StoreSlot(*condition_slot as u16));
                self.record_edge(test_end_label);
                self.instructions.push(X64TextInstruction::Jump(test_end_label));
                self.bind(descending_label)?;
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *control_slot as u16, single: false });
                self.push(LuaType::Number);
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *limit_slot as u16, single: false });
                self.push(LuaType::Number);
                self.binary_operator(LuaBinaryOp::Ge)?;
                self.pop(Some(LuaType::Boolean))?;
                self.instructions.push(X64TextInstruction::StoreSlot(*condition_slot as u16));
                self.record_edge(test_end_label);
                self.bind(test_end_label)?;
                self.instructions.push(X64TextInstruction::LoadSlot(*condition_slot as u16));
                self.record_edge(end_label);
                self.instructions.push(X64TextInstruction::JumpIfZero(end_label));
                self.break_labels.push(end_label);
                for statement in body {
                    self.statement(statement)?;
                }
                self.break_labels.pop();
                if !self.terminated {
                    self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *control_slot as u16, single: false });
                    self.push(LuaType::Number);
                    self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *step_slot as u16, single: false });
                    self.push(LuaType::Number);
                    self.binary_operator(LuaBinaryOp::Add)?;
                    self.pop(Some(LuaType::Number))?;
                    self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *control_slot as u16, single: false });
                    self.record_edge(loop_label);
                    self.instructions.push(X64TextInstruction::Jump(loop_label));
                }
                self.bind(end_label)?;
                self.terminated = false;
                Ok(())
            }
            LuaStmt::Break => {
                let label = self.break_labels.last().copied().ok_or_else(|| self.fail("break outside a loop"))?;
                self.record_edge(label);
                self.instructions.push(X64TextInstruction::Jump(label));
                self.terminated = true;
                Ok(())
            }
        }
    }

    /// Evaluate a Lua condition and leave an integer truth value in `rax`.
    /// Only `false` (and `nil`, which has no scalar carrier) is falsy; every
    /// number, including zero and NaN, is truthy.
    fn condition(&mut self, expression: &LuaExpr) -> Result<(), String> {
        self.expr(expression)?;
        let (_, ty) = self.pop(None)?;
        if ty == LuaType::Number {
            self.instructions.push(X64TextInstruction::LoadI64(1));
        }
        Ok(())
    }

    fn fresh_label(&mut self) -> u32 {
        let label = self.next_label;
        self.next_label += 1;
        label
    }

    fn bind(&mut self, label: u32) -> Result<(), String> {
        if let Some(previous) = self.labels.insert(label, self.stack.len())
            && previous != self.stack.len()
        {
            return Err(self.fail(format!("label {label} stack mismatch")));
        }
        self.instructions.push(X64TextInstruction::Label(label));
        Ok(())
    }

    fn expr(&mut self, expr: &LuaExpr) -> Result<LuaType, String> {
        match expr {
            LuaExpr::Number(value) => {
                self.instructions.push(X64TextInstruction::LoadI64(value.to_bits() as i64));
                self.instructions.push(X64TextInstruction::LoadRaxToXmm0 { single: false });
                self.push(LuaType::Number);
            }
            LuaExpr::Boolean(value) => {
                self.instructions.push(X64TextInstruction::LoadI64(i64::from(*value)));
                self.push(LuaType::Boolean);
            }
            LuaExpr::Load { slot, ty } => {
                if ty.is_float() {
                    self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *slot as u16, single: false });
                }
                else {
                    self.instructions.push(X64TextInstruction::LoadSlot(*slot as u16));
                }
                self.push(*ty);
            }
            LuaExpr::Binary { op: op @ (LuaBinaryOp::And | LuaBinaryOp::Or), left, right, .. } => {
                // `and`/`or` short-circuit and yield an operand value rather
                // than a normalized boolean. Numbers are always truthy in Lua.
                self.expr(left)?;
                let ty = *self.stack.last().ok_or_else(|| self.fail("logical operand stack underflow"))?;
                if ty == LuaType::Number {
                    match op {
                        LuaBinaryOp::And => {
                            self.pop(Some(LuaType::Number))?;
                            self.expr(right)?;
                        }
                        LuaBinaryOp::Or => {}
                        _ => unreachable!(),
                    }
                }
                else {
                    let (left_slot, _) = self.load()?;
                    let right_label = self.fresh_label();
                    let end_label = self.fresh_label();
                    if *op == LuaBinaryOp::And {
                        self.record_edge(end_label);
                        self.instructions.push(X64TextInstruction::JumpIfZero(end_label));
                    }
                    else {
                        self.record_edge(right_label);
                        self.instructions.push(X64TextInstruction::JumpIfZero(right_label));
                        self.record_edge(end_label);
                        self.instructions.push(X64TextInstruction::Jump(end_label));
                        self.bind(right_label)?;
                    }
                    self.expr(right)?;
                    self.pop(Some(ty))?;
                    if ty.is_float() {
                        self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: left_slot, single: false });
                    }
                    else {
                        self.instructions.push(X64TextInstruction::StoreSlot(left_slot));
                    }
                    self.stack.pop();
                    self.stack.push(ty);
                    self.record_edge(end_label);
                    self.bind(end_label)?;
                }
            }
            LuaExpr::Binary { op, left, right, .. } => {
                self.expr(left)?;
                self.expr(right)?;
                self.binary_operator(*op)?;
            }
            LuaExpr::Unary { op, operand, .. } => {
                self.expr(operand)?;
                let (_, ty) = self.pop(None)?;
                match op {
                    LuaUnaryOp::Neg => self.instructions.push(X64TextInstruction::Operator(X86_64OperatorCode::F64Negate)),
                    LuaUnaryOp::Not => {
                        if ty == LuaType::Number {
                            // Every number, including 0.0 and NaN, is truthy in
                            // Lua, so `not number` is false after evaluation.
                            self.instructions.push(X64TextInstruction::LoadI64(0));
                        }
                        else {
                            let zero = self.temp_slot(self.stack.len() + 1);
                            self.instructions.push(X64TextInstruction::LoadI64(0));
                            self.instructions.push(X64TextInstruction::StoreSlot(zero));
                            self.instructions.push(X64TextInstruction::LoadSlotToRcx(zero));
                            self.instructions.push(X64TextInstruction::LoadSlot(self.temp_slot(self.stack.len())));
                            self.instructions.push(X64TextInstruction::Eq);
                            self.max_temp = self.max_temp.max(self.next_temp + self.stack.len() as u32 + 2);
                        }
                    }
                }
                self.push(if *op == LuaUnaryOp::Not { LuaType::Boolean } else { ty });
            }
            LuaExpr::Call { function, args, ty } => {
                let callee = self.function_by_index(*function)?;
                let parameter_types = callee.signature.parameter_types.clone();
                let callee_name = callee.signature.name.clone();
                let callee_exported = callee.signature.exported;
                let argc = args.len();
                for arg in args {
                    self.expr(arg)?;
                }
                let first = self.stack.len() - argc;
                let shared = self.platform.abi().shares_register_files();
                let mut integer = 0u8;
                let mut float = 0u8;
                for (position, parameter) in parameter_types.iter().enumerate() {
                    let slot = self.temp_slot(first + position);
                    if shared && position >= self.platform.abi().integer_argument_limit().max(self.platform.abi().float_argument_limit()) as usize {
                        if self.platform.abi() != X64CallConv::Win64 {
                            return Err(self.fail(format!("call to `{callee_name}` needs unsupported stack arguments")));
                        }
                        let index = (position - self.platform.abi().integer_argument_limit() as usize) as u8;
                        self.instructions.push(X64TextInstruction::StoreSlotToStackArg { slot, index });
                        continue;
                    }
                    let register = if shared {
                        position as u8
                    }
                    else if parameter.is_float() {
                        float
                    }
                    else {
                        integer
                    };
                    ensure_register(self.platform, *parameter, register, &callee_name)?;
                    if parameter.is_float() {
                        self.instructions.push(X64TextInstruction::LoadSlotToXmmArg { slot, index: register, single: false });
                        float += 1;
                    }
                    else {
                        self.instructions.push(X64TextInstruction::LoadSlotToArg { slot, index: register });
                        integer += 1;
                    }
                }
                let index = self
                    .functions
                    .iter()
                    .position(|candidate| candidate.signature.name == callee_name)
                    .ok_or_else(|| self.fail("callee symbol identity missing"))?;
                let symbol = if callee_exported { callee_name } else { format!("__lua_fn_{index}") };
                self.instructions.push(X64TextInstruction::Call(symbol));
                self.stack.truncate(first);
                self.push(*ty);
            }
        }
        Ok(expr.ty())
    }

    fn function_by_index(&self, index: usize) -> Result<&LuaFunction, String> {
        self.functions.get(index).ok_or_else(|| self.fail(format!("unknown callee index {index}")))
    }

    fn binary_operator(&mut self, op: LuaBinaryOp) -> Result<(), String> {
        let right = self.stack.pop().ok_or_else(|| self.fail("binary stack underflow"))?;
        let left = self.stack.pop().ok_or_else(|| self.fail("binary stack underflow"))?;
        let left_slot = self.temp_slot(self.stack.len());
        let right_slot = self.temp_slot(self.stack.len() + 1);
        if left != right {
            if matches!(op, LuaBinaryOp::Eq | LuaBinaryOp::Ne) {
                // Lua values of different types are never equal. Both operands
                // have already been evaluated, so side effects are preserved.
                let value = i64::from(op == LuaBinaryOp::Ne);
                self.instructions.push(X64TextInstruction::LoadI64(value));
                self.instructions.push(X64TextInstruction::StoreSlot(left_slot));
                self.stack.push(LuaType::Boolean);
                return Ok(());
            }
            return Err(self.fail("binary operands have different types"));
        }
        if left.is_float() {
            self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: left_slot, single: false });
            self.instructions.push(X64TextInstruction::LoadSlotToXmm1 { slot: right_slot, single: false });
            let code = match op {
                LuaBinaryOp::Add => X86_64OperatorCode::F64Add,
                LuaBinaryOp::Sub => X86_64OperatorCode::F64Subtract,
                LuaBinaryOp::Mul => X86_64OperatorCode::F64Multiply,
                LuaBinaryOp::Div => X86_64OperatorCode::F64Divide,
                LuaBinaryOp::Eq => X86_64OperatorCode::F64CompareEqual,
                LuaBinaryOp::Ne => X86_64OperatorCode::F64CompareNotEqual,
                LuaBinaryOp::Lt => X86_64OperatorCode::F64CompareLessThan,
                LuaBinaryOp::Le => X86_64OperatorCode::F64CompareLessOrEqual,
                LuaBinaryOp::Gt => X86_64OperatorCode::F64CompareGreaterThan,
                LuaBinaryOp::Ge => X86_64OperatorCode::F64CompareGreaterOrEqual,
                other => return Err(self.fail(format!("operator {other:?} has no frozen scalar encoding"))),
            };
            self.instructions.push(X64TextInstruction::Operator(code));
        }
        else {
            self.instructions.push(X64TextInstruction::LoadSlot(left_slot));
            self.instructions.push(X64TextInstruction::LoadSlotToRcx(right_slot));
            // Booleans use the integer carrier. Equality compares the normalized
            // 0/1 values; ordering on booleans is rejected by the typed lowering.
            match op {
                LuaBinaryOp::Eq => self.instructions.push(X64TextInstruction::Eq),
                LuaBinaryOp::Ne => self.instructions.push(X64TextInstruction::Ne),
                other => return Err(self.fail(format!("integer operator {other:?} has no frozen scalar encoding"))),
            }
        }
        let comparison =
            matches!(op, LuaBinaryOp::Eq | LuaBinaryOp::Ne | LuaBinaryOp::Lt | LuaBinaryOp::Le | LuaBinaryOp::Gt | LuaBinaryOp::Ge);
        let result = if comparison { LuaType::Boolean } else { LuaType::Number };
        if result.is_float() {
            self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: left_slot, single: false });
        }
        else {
            self.instructions.push(X64TextInstruction::StoreSlot(left_slot));
        }
        self.stack.push(result);
        Ok(())
    }
}
