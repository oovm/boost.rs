//! TypeScript × native C ABI adapter.
//!
//! This lane consumes the TypeScript-owned [`crate::residual::ResidualProgram`]
//! and the signature facts retained by [`crate::mir::MirProgram`]. It does not
//! introduce a shared operation enum or ask the target to interpret TypeScript.
//! The residual operand stack is spilled into target-private frame slots; local
//! types are reconstructed from actual load/store flow. Operations outside the
//! closed scalar ABI fail before an image is written instead of being replaced
//! by null, zero, or a host-side evaluator.

use std::collections::{BTreeMap, BTreeSet};

use compiler_emitter::emitter_backend_machine::{
    MachineLibraryExport, X64CallConv, X64LibraryProgramInput, X64Platform, X64ProgramFunction, X64TextInstruction, X86_64OperatorCode,
    assemble_x64_library_image, is_c_identifier,
};
use compiler_target::abstractions::CanonicalTarget;

use crate::{
    mir::{MirFunction, MirProgram, TypeFact},
    residual::{ResidualConst, ResidualFunction, ResidualOp, ResidualProgram},
    specialize::SpecializeFailure,
};

/// A fully assembled native C ABI library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLibrary {
    /// Container bytes for the requested target.
    pub bytes: Vec<u8>,
    /// `.dll` on Windows and `.so` on Linux.
    pub extension: String,
    /// Frozen export signatures, also used by external consumers.
    pub exports: Vec<MachineLibraryExport>,
}

/// Compile source through the TypeScript AST → HIR → MIR → residual chain,
/// then assemble a native library for `target`.
pub fn specialize_to_native(source: &str, target: CanonicalTarget) -> Result<NativeLibrary, SpecializeFailure> {
    let program = crate::parse(source)
        .map_err(|error| SpecializeFailure::Unsupported { construct: "TypeScript parsing".to_string(), detail: error.to_string() })?;
    let hir = crate::lower_hir(&program);
    let mir = crate::lower_mir(&hir);
    let residual = crate::specialize(&mir)?;
    to_native(&mir, &residual, target)
}

/// Lower and assemble a residual program. Signature facts come from MIR;
/// lowering consumes residual operations for function bodies.
pub fn to_native(mir: &MirProgram, residual: &ResidualProgram, target: CanonicalTarget) -> Result<NativeLibrary, SpecializeFailure> {
    let platform = X64Platform::from_canonical(target).map_err(native_failure)?;
    let signatures = signatures_by_function(mir)?;

    if residual.functions.is_empty() {
        return Err(unsupported("native library", "residual module has no functions"));
    }
    let mut exported_names = BTreeSet::new();
    let mut exports = Vec::new();
    let mut symbols = BTreeMap::<usize, String>::new();
    let mut callee_signatures = BTreeMap::<usize, Signature>::new();
    for (index, function) in residual.functions.iter().enumerate() {
        let signature = signatures
            .get(function.name.as_str())
            .cloned()
            .ok_or_else(|| unsupported("native signature", format!("`{}` is missing from MIR or has a non-scalar signature", function.name)))?;
        if function.exported {
            if !is_c_identifier(&function.name) {
                return Err(unsupported("C ABI export", format!("`{}` is not a C identifier", function.name)));
            }
            if !exported_names.insert(function.name.clone()) {
                return Err(unsupported("C ABI export", format!("duplicate export `{}`", function.name)));
            }
            exports.push(signature.export.clone());
            symbols.insert(index, function.name.clone());
        }
        else {
            symbols.insert(index, format!("__ts_fn_{index}"));
        }
        callee_signatures.insert(index, signature);
    }
    if exports.is_empty() {
        return Err(unsupported("native library", "at least one exported function is required"));
    }

    let mut functions = Vec::with_capacity(residual.functions.len());
    for (index, function) in residual.functions.iter().enumerate() {
        let mir_function = mir
            .functions
            .iter()
            .find(|candidate| candidate.name == function.name)
            .ok_or_else(|| unsupported("native signature", format!("function `{}` is missing from MIR", function.name)))?;
        functions.push(lower_function(index, function, mir_function, &callee_signatures, &symbols, platform)?);
    }
    let input = X64LibraryProgramInput::new(platform, functions, exports.clone());
    let image = assemble_x64_library_image(&input).map_err(native_failure)?;
    Ok(NativeLibrary { bytes: image.executable, extension: image.artifact_extension, exports: image.exports })
}

#[derive(Debug, Clone)]
struct Signature {
    export: MachineLibraryExport,
    parameters: Vec<ScalarType>,
    returns: ScalarType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ScalarType {
    Number,
    Boolean,
}

impl ScalarType {
    fn from_type_fact(fact: &TypeFact, position: &str) -> Result<Self, SpecializeFailure> {
        match fact {
            TypeFact::Number => Ok(Self::Number),
            TypeFact::Boolean => Ok(Self::Boolean),
            other => Err(unsupported(
                "native scalar ABI",
                format!("{position} has type `{other:?}`; only number and boolean have frozen C ABI carriers"),
            )),
        }
    }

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

fn signatures_by_function(mir: &MirProgram) -> Result<BTreeMap<String, Signature>, SpecializeFailure> {
    let mut signatures = BTreeMap::new();
    for function in &mir.functions {
        let signature = signature_of(function)?;
        if signatures.insert(function.name.clone(), signature).is_some() {
            return Err(unsupported("native signature", format!("duplicate MIR function `{}`", function.name)));
        }
    }
    Ok(signatures)
}

fn signature_of(function: &MirFunction) -> Result<Signature, SpecializeFailure> {
    if function.params.len() != function.param_types.len() {
        return Err(unsupported(
            "native signature",
            format!("`{}` has {} parameter names but {} types", function.name, function.params.len(), function.param_types.len()),
        ));
    }
    let mut parameter_names = BTreeSet::new();
    let mut parameters = Vec::with_capacity(function.params.len());
    for (index, (name, fact)) in function.params.iter().zip(&function.param_types).enumerate() {
        if name.trim().is_empty() || !parameter_names.insert(name) {
            return Err(unsupported("native signature", format!("`{}` parameter {index} must have a unique non-empty name", function.name)));
        }
        parameters.push(ScalarType::from_type_fact(fact, &format!("`{}` parameter `{name}`", function.name))?);
    }
    let returns = ScalarType::from_type_fact(&function.return_type, &format!("`{}` return type", function.name))?;
    Ok(Signature {
        export: MachineLibraryExport {
            source_name: function.name.clone(),
            public_name: function.name.clone(),
            parameters: parameters.iter().map(|ty| ty.carrier().to_string()).collect(),
            parameter_names: function.params.clone(),
            returns: returns.carrier().to_string(),
        },
        parameters,
        returns,
    })
}

fn lower_function(
    index: usize,
    function: &ResidualFunction,
    mir_function: &MirFunction,
    callees: &BTreeMap<usize, Signature>,
    symbols: &BTreeMap<usize, String>,
    platform: X64Platform,
) -> Result<X64ProgramFunction, SpecializeFailure> {
    let signature = signature_of(mir_function)?;
    if function.arity as usize != signature.parameters.len() {
        return Err(unsupported("native signature", format!("`{}` residual arity differs from MIR", function.name)));
    }
    if function.slots > u16::MAX as u32 {
        return Err(unsupported("native frame", format!("`{}` needs more than u16::MAX slots", function.name)));
    }

    let mut local_types = BTreeMap::<u32, ScalarType>::new();
    for (slot, ty) in signature.parameters.iter().enumerate() {
        local_types.insert(slot as u32, *ty);
    }
    let shared_positions = platform.abi().shares_register_files();
    let mut integer_index = 0u8;
    let mut float_index = 0u8;
    let mut instructions = Vec::new();
    for (position, ty) in signature.parameters.iter().enumerate() {
        if shared_positions && position >= platform.abi().integer_argument_limit().max(platform.abi().float_argument_limit()) as usize {
            if platform.abi() != X64CallConv::Win64 {
                return Err(unsupported("native ABI", format!("`{}` needs unsupported stack parameters", function.name)));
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
        let register = if shared_positions {
            position as u8
        }
        else if ty.is_float() {
            float_index
        }
        else {
            integer_index
        };
        if ty.is_float() {
            ensure_register(platform, *ty, register, &function.name)?;
            instructions.push(X64TextInstruction::LoadParamXmm { index: register, slot: position as u16, single: false });
            float_index += 1;
        }
        else {
            ensure_register(platform, *ty, register, &function.name)?;
            instructions.push(X64TextInstruction::LoadParam { index: register, slot: position as u16 });
            integer_index += 1;
        }
    }

    let mut label_depths = BTreeMap::<u32, usize>::new();
    let mut incoming_states = BTreeMap::<u32, BTreeSet<Vec<ScalarType>>>::new();
    let mut context = LowerContext {
        function,
        callees,
        symbols,
        platform,
        local_types: &mut local_types,
        stack_base: function.slots,
        stack_depth: 0,
        max_stack_depth: 0,
        label_depths: &mut label_depths,
        incoming_states: &mut incoming_states,
        terminated: false,
        instructions: &mut instructions,
    };
    for operation in &function.body {
        context.lower(operation)?;
    }
    let slot_count = context.stack_base + context.max_stack_depth;
    drop(context);
    for (label, states) in incoming_states {
        let Some(target) = label_depths.get(&label)
        else {
            return Err(unsupported("native CFG", format!("`{}` jumps to undefined label {label}", function.name)));
        };
        if states.is_empty() || states.iter().any(|state| state.len() != *target) {
            return Err(unsupported(
                "native CFG",
                format!("`{}` label {label} has incompatible incoming stack states {states:?}", function.name),
            ));
        }
    }
    if slot_count > u16::MAX as u32 {
        return Err(unsupported("native frame", format!("`{}` spill frame exceeds u16::MAX slots", function.name)));
    }
    let name = symbols.get(&index).cloned().ok_or_else(|| unsupported("native symbol", "missing function-table symbol"))?;
    Ok(X64ProgramFunction { name, slot_count: slot_count as u16, instructions })
}

fn ensure_register(platform: X64Platform, ty: ScalarType, index: u8, function: &str) -> Result<(), SpecializeFailure> {
    let limit = if ty.is_float() { platform.abi().float_argument_limit() } else { platform.abi().integer_argument_limit() };
    if usize::from(index) >= limit {
        return Err(unsupported("native ABI", format!("`{function}` exceeds the {} argument registers", platform.abi().name())));
    }
    Ok(())
}

struct LowerContext<'a> {
    function: &'a ResidualFunction,
    callees: &'a BTreeMap<usize, Signature>,
    symbols: &'a BTreeMap<usize, String>,
    platform: X64Platform,
    local_types: &'a mut BTreeMap<u32, ScalarType>,
    stack_base: u32,
    stack_depth: usize,
    max_stack_depth: u32,
    label_depths: &'a mut BTreeMap<u32, usize>,
    incoming_states: &'a mut BTreeMap<u32, BTreeSet<Vec<ScalarType>>>,
    terminated: bool,
    instructions: &'a mut Vec<X64TextInstruction>,
}

impl LowerContext<'_> {
    fn fail(&self, detail: impl Into<String>) -> SpecializeFailure {
        unsupported("TS native residual", format!("`{}`: {}", self.function.name, detail.into()))
    }

    fn stack_slot(&self, depth: usize) -> u16 {
        (self.stack_base + depth as u32) as u16
    }

    fn stack_types(&self) -> Vec<ScalarType> {
        (0..self.stack_depth).map(|depth| self.local_types[&(self.stack_base + depth as u32)]).collect()
    }

    fn record_edge(&mut self, label: u32) {
        let state = self.stack_types();
        self.incoming_states.entry(label).or_default().insert(state);
    }

    fn note_depth(&mut self) {
        self.max_stack_depth = self.max_stack_depth.max(self.stack_depth as u32);
    }

    fn push_value(&mut self, ty: ScalarType) {
        let slot = self.stack_slot(self.stack_depth);
        if ty.is_float() {
            self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot, single: false });
        }
        else {
            self.instructions.push(X64TextInstruction::StoreSlot(slot));
        }
        self.local_types.insert(self.stack_base + self.stack_depth as u32, ty);
        self.stack_depth += 1;
        self.note_depth();
    }

    fn load_top(&mut self) -> Result<(u16, ScalarType), SpecializeFailure> {
        if self.stack_depth == 0 {
            return Err(self.fail("operand stack underflow"));
        }
        let depth = self.stack_depth - 1;
        let slot = self.stack_slot(depth);
        let ty = self.local_types.get(&(self.stack_base + depth as u32)).copied().ok_or_else(|| self.fail("missing stack value type"))?;
        if ty.is_float() {
            self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot, single: false });
        }
        else {
            self.instructions.push(X64TextInstruction::LoadSlot(slot));
        }
        Ok((slot, ty))
    }

    fn pop_value(&mut self, expected: Option<ScalarType>) -> Result<(u16, ScalarType), SpecializeFailure> {
        let (slot, ty) = self.load_top()?;
        if let Some(expected) = expected
            && ty != expected
        {
            return Err(self.fail(format!("expected {expected:?}, found {ty:?}")));
        }
        self.stack_depth -= 1;
        Ok((slot, ty))
    }

    fn save_scratch(&mut self, value: i64) -> u16 {
        let slot = self.stack_slot(self.stack_depth + 1);
        self.instructions.push(X64TextInstruction::LoadI64(value));
        self.instructions.push(X64TextInstruction::StoreSlot(slot));
        self.max_stack_depth = self.max_stack_depth.max(self.stack_depth as u32 + 2);
        slot
    }

    fn number_truthy(&mut self, condition_slot: u16) -> Result<(), SpecializeFailure> {
        // JS truthiness for f64: false for +/-0 and NaN, true otherwise.
        // `x != x` detects NaN; `x == 0` catches both zero signs.
        let zero_slot = self.stack_slot(self.stack_depth + 1);
        let nonzero_slot = self.stack_slot(self.stack_depth + 2);
        let not_nan_slot = self.stack_slot(self.stack_depth + 3);
        self.max_stack_depth = self.max_stack_depth.max(self.stack_depth as u32 + 4);
        self.instructions.push(X64TextInstruction::LoadI64(0));
        self.instructions.push(X64TextInstruction::StoreSlot(zero_slot));
        self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: condition_slot, single: false });
        self.instructions.push(X64TextInstruction::LoadSlotToXmm1 { slot: zero_slot, single: false });
        self.instructions.push(X64TextInstruction::Operator(X86_64OperatorCode::F64CompareNotEqual));
        self.instructions.push(X64TextInstruction::StoreSlot(nonzero_slot));
        self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: condition_slot, single: false });
        self.instructions.push(X64TextInstruction::LoadSlotToXmm1 { slot: condition_slot, single: false });
        self.instructions.push(X64TextInstruction::Operator(X86_64OperatorCode::F64CompareEqual));
        self.instructions.push(X64TextInstruction::StoreSlot(not_nan_slot));
        self.instructions.push(X64TextInstruction::LoadSlot(nonzero_slot));
        self.instructions.push(X64TextInstruction::LoadSlotToRcx(not_nan_slot));
        self.instructions.push(X64TextInstruction::Mul);
        Ok(())
    }

    fn logical_not(&mut self, condition_slot: u16) -> Result<(), SpecializeFailure> {
        // `condition == 0` normalizes both booleans and avoids a second logical
        // encoding. The zero is spilled above the current residual top.
        let zero_slot = self.save_scratch(0);
        self.instructions.push(X64TextInstruction::LoadSlotToRcx(zero_slot));
        self.instructions.push(X64TextInstruction::LoadSlot(condition_slot));
        self.instructions.push(X64TextInstruction::Eq);
        Ok(())
    }

    fn jump(&mut self, label: u32) -> Result<(), SpecializeFailure> {
        self.record_edge(label);
        self.instructions.push(X64TextInstruction::Jump(label));
        self.terminated = true;
        Ok(())
    }

    fn lower(&mut self, operation: &ResidualOp) -> Result<(), SpecializeFailure> {
        if self.terminated && !matches!(operation, ResidualOp::Label(_)) {
            // Linear instructions after a terminator are unreachable until a
            // label starts a new merge block. Values belonging to the fallover
            // null placeholder therefore never need a native carrier.
            return Ok(());
        }
        match operation {
            ResidualOp::Const(constant) => match constant {
                ResidualConst::Number(value) => {
                    self.instructions.push(X64TextInstruction::LoadI64(value.to_bits() as i64));
                    self.instructions.push(X64TextInstruction::LoadRaxToXmm0 { single: false });
                    self.push_value(ScalarType::Number);
                    Ok(())
                }
                ResidualConst::Bool(value) => {
                    self.instructions.push(X64TextInstruction::LoadI64(i64::from(*value)));
                    self.push_value(ScalarType::Boolean);
                    Ok(())
                }
                other => Err(self.fail(format!("constant `{other:?}` has no scalar C ABI carrier"))),
            },
            ResidualOp::Load(slot) => {
                let ty = self.local_types.get(slot).copied().ok_or_else(|| self.fail(format!("slot {slot} has no frozen scalar type")))?;
                if ty.is_float() {
                    self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: *slot as u16, single: false });
                }
                else {
                    self.instructions.push(X64TextInstruction::LoadSlot(*slot as u16));
                }
                self.push_value(ty);
                Ok(())
            }
            ResidualOp::Store(slot) => {
                let (_, ty) = self.pop_value(None)?;
                if ty.is_float() {
                    self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: *slot as u16, single: false });
                }
                else {
                    self.instructions.push(X64TextInstruction::StoreSlot(*slot as u16));
                }
                if let Some(previous) = self.local_types.insert(*slot, ty)
                    && previous != ty
                {
                    return Err(self.fail(format!("local slot {slot} changes type from {previous:?} to {ty:?}")));
                }
                Ok(())
            }
            ResidualOp::Pop => self.pop_value(None).map(|_| ()),
            ResidualOp::Dup => {
                let (_, ty) = self.pop_value(None)?;
                self.push_value(ty);
                self.push_value(ty);
                Ok(())
            }
            ResidualOp::NumAdd
            | ResidualOp::NumSub
            | ResidualOp::NumMul
            | ResidualOp::NumDiv
            | ResidualOp::NumLt
            | ResidualOp::NumLe
            | ResidualOp::NumGt
            | ResidualOp::NumGe
            | ResidualOp::NumEq => self.lower_numeric_binary(operation),
            ResidualOp::NumNeg => {
                self.pop_value(Some(ScalarType::Number))?;
                self.instructions.push(X64TextInstruction::Operator(X86_64OperatorCode::F64Negate));
                self.push_value(ScalarType::Number);
                Ok(())
            }
            ResidualOp::Truthy => {
                let (slot, ty) = self.pop_value(None)?;
                if ty == ScalarType::Number {
                    self.number_truthy(slot)?;
                }
                else if ty != ScalarType::Boolean {
                    return Err(self.fail(format!("truthiness for {ty:?} has no scalar native contract")));
                }
                self.push_value(ScalarType::Boolean);
                Ok(())
            }
            ResidualOp::BoolNot => {
                let (slot, _) = self.pop_value(Some(ScalarType::Boolean))?;
                self.logical_not(slot)?;
                self.push_value(ScalarType::Boolean);
                Ok(())
            }
            ResidualOp::Label(label) => {
                if self.terminated {
                    let states = self.incoming_states.get(label).ok_or_else(|| self.fail(format!("label {label} has no incoming edge")))?;
                    let Some(state) = states.iter().find(|state| state.len() == *self.label_depths.get(label).unwrap_or(&state.len()))
                    else {
                        return Err(self.fail(format!("label {label} has no compatible incoming stack state: {states:?}")));
                    };
                    self.stack_depth = state.len();
                    for (depth, ty) in state.iter().enumerate() {
                        self.local_types.insert(self.stack_base + depth as u32, *ty);
                    }
                    self.terminated = false;
                }
                if let Some(previous) = self.label_depths.insert(*label, self.stack_depth)
                    && previous != self.stack_depth
                {
                    return Err(self.fail(format!("label {label} has inconsistent stack depth {previous} and {}", self.stack_depth)));
                }
                self.instructions.push(X64TextInstruction::Label(*label));
                Ok(())
            }
            ResidualOp::Jump(label) => self.jump(*label),
            ResidualOp::JumpIfFalse(label) | ResidualOp::JumpIfTrue(label) => {
                let (condition_slot, ty) = self.pop_value(Some(ScalarType::Boolean))?;
                if matches!(operation, ResidualOp::JumpIfTrue(_)) {
                    self.logical_not(condition_slot)?;
                }
                if let Some(depth) = self.label_depths.get(label)
                    && *depth != self.stack_depth
                {
                    return Err(self.fail(format!("conditional jump to label {label} changes residual depth")));
                }
                self.record_edge(*label);
                self.instructions.push(X64TextInstruction::JumpIfZero(*label));
                let _ = ty;
                Ok(())
            }
            ResidualOp::DynamicStrictEq => self.lower_strict_equality(),
            ResidualOp::Call(index) => self.lower_call(*index),
            ResidualOp::Return => {
                if self.stack_depth != 1 {
                    return Err(self.fail(format!("return requires one value, found depth {}", self.stack_depth)));
                }
                self.pop_value(None)?;
                self.instructions.push(X64TextInstruction::Return);
                self.terminated = true;
                Ok(())
            }
            other => Err(self.fail(format!("operation `{other:?}` is outside the scalar native closure"))),
        }
    }

    fn lower_strict_equality(&mut self) -> Result<(), SpecializeFailure> {
        if self.stack_depth < 2 {
            return Err(self.fail("strict equality requires two operands"));
        }
        let left_depth = self.stack_depth - 2;
        let right_depth = self.stack_depth - 1;
        let left_ty = self.local_types.get(&(self.stack_base + left_depth as u32)).copied();
        let right_ty = self.local_types.get(&(self.stack_base + right_depth as u32)).copied();
        let left = self.stack_slot(left_depth);
        let right = self.stack_slot(right_depth);
        match (left_ty, right_ty) {
            (Some(ScalarType::Boolean), Some(ScalarType::Boolean)) => {
                self.instructions.push(X64TextInstruction::LoadSlot(left));
                self.instructions.push(X64TextInstruction::LoadSlotToRcx(right));
                self.instructions.push(X64TextInstruction::Eq);
            }
            (Some(ScalarType::Number), Some(ScalarType::Number)) => {
                self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: left, single: false });
                self.instructions.push(X64TextInstruction::LoadSlotToXmm1 { slot: right, single: false });
                self.instructions.push(X64TextInstruction::Operator(X86_64OperatorCode::F64CompareEqual));
            }
            (Some(left), Some(right)) if left != right => {
                // Strict equality across scalar carriers is always false.
                self.instructions.push(X64TextInstruction::LoadI64(0));
            }
            _ => return Err(self.fail("strict equality requires two frozen scalar operands")),
        }
        self.instructions.push(X64TextInstruction::StoreSlot(left));
        self.stack_depth -= 1;
        self.local_types.insert(self.stack_base + left_depth as u32, ScalarType::Boolean);
        Ok(())
    }

    fn lower_numeric_binary(&mut self, operation: &ResidualOp) -> Result<(), SpecializeFailure> {
        if self.stack_depth < 2 {
            return Err(self.fail("numeric binary operation requires two operands"));
        }
        let left_depth = self.stack_depth - 2;
        let right_depth = self.stack_depth - 1;
        let left_ty = self.local_types.get(&(self.stack_base + left_depth as u32)).copied();
        let right_ty = self.local_types.get(&(self.stack_base + right_depth as u32)).copied();
        if left_ty != Some(ScalarType::Number) || right_ty != Some(ScalarType::Number) {
            return Err(self.fail("numeric operation requires two number operands"));
        }
        let left = self.stack_slot(left_depth);
        let right = self.stack_slot(right_depth);
        self.instructions.push(X64TextInstruction::LoadSlotToXmm0 { slot: left, single: false });
        self.instructions.push(X64TextInstruction::LoadSlotToXmm1 { slot: right, single: false });
        let code = match operation {
            ResidualOp::NumAdd => X86_64OperatorCode::F64Add,
            ResidualOp::NumSub => X86_64OperatorCode::F64Subtract,
            ResidualOp::NumMul => X86_64OperatorCode::F64Multiply,
            ResidualOp::NumDiv => X86_64OperatorCode::F64Divide,
            ResidualOp::NumLt => X86_64OperatorCode::F64CompareLessThan,
            ResidualOp::NumLe => X86_64OperatorCode::F64CompareLessOrEqual,
            ResidualOp::NumGt => X86_64OperatorCode::F64CompareGreaterThan,
            ResidualOp::NumGe => X86_64OperatorCode::F64CompareGreaterOrEqual,
            ResidualOp::NumEq => X86_64OperatorCode::F64CompareEqual,
            _ => return Err(self.fail("unexpected numeric operator")),
        };
        self.instructions.push(X64TextInstruction::Operator(code));
        self.stack_depth -= 1;
        let comparison = matches!(operation, ResidualOp::NumLt | ResidualOp::NumLe | ResidualOp::NumGt | ResidualOp::NumGe | ResidualOp::NumEq);
        let result = if comparison { ScalarType::Boolean } else { ScalarType::Number };
        if result.is_float() {
            self.instructions.push(X64TextInstruction::StoreXmm0ToSlot { slot: left, single: false });
        }
        else {
            self.instructions.push(X64TextInstruction::StoreSlot(left));
        }
        self.local_types.insert(self.stack_base + left_depth as u32, result);
        Ok(())
    }

    fn lower_call(&mut self, index: usize) -> Result<(), SpecializeFailure> {
        let signature = self.callees.get(&index).ok_or_else(|| self.fail(format!("unknown callee table index {index}")))?;
        let argc = signature.parameters.len();
        if self.stack_depth < argc {
            return Err(self.fail(format!("call to table index {index} has too few arguments")));
        }
        let name = self.symbols.get(&index).cloned().ok_or_else(|| self.fail("missing callee symbol"))?;
        let shared_positions = self.platform.abi().shares_register_files();
        let mut integer_index = 0u8;
        let mut float_index = 0u8;
        let first_depth = self.stack_depth - argc;
        for (position, ty) in signature.parameters.iter().enumerate() {
            let slot = self.stack_slot(first_depth + position);
            if shared_positions && position >= self.platform.abi().integer_argument_limit().max(self.platform.abi().float_argument_limit()) as usize {
                if self.platform.abi() != X64CallConv::Win64 {
                    return Err(self.fail(format!("call to `{name}` needs unsupported stack arguments")));
                }
                let index = (position - self.platform.abi().integer_argument_limit() as usize) as u8;
                self.instructions.push(X64TextInstruction::StoreSlotToStackArg { slot, index });
                continue;
            }
            let register = if shared_positions {
                position as u8
            }
            else if ty.is_float() {
                float_index
            }
            else {
                integer_index
            };
            ensure_register(self.platform, *ty, register, &self.function.name)?;
            if ty.is_float() {
                self.instructions.push(X64TextInstruction::LoadSlotToXmmArg { slot, index: register, single: false });
                float_index += 1;
            }
            else {
                self.instructions.push(X64TextInstruction::LoadSlotToArg { slot, index: register });
                integer_index += 1;
            }
        }
        self.instructions.push(X64TextInstruction::Call(name));
        self.stack_depth -= argc;
        self.push_value(signature.returns);
        Ok(())
    }
}

fn unsupported(construct: &str, detail: impl Into<String>) -> SpecializeFailure {
    SpecializeFailure::Unsupported { construct: construct.to_string(), detail: detail.into() }
}

fn native_failure(error: impl ToString) -> SpecializeFailure {
    unsupported("native target assembly", error.to_string())
}
