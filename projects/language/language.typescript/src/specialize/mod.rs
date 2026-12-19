//! 特化（Futamura 第一投影）：MIR → 目标无关残差 IR。
//!
//! 本模块是「解释器与特化从同一 MIR 分派」的另一半：已知／未知传播、
//! 分支残差形状、副作用账本全部在 MIR 节点上裁决，不触碰 AST。
//! 框架合同（分支残差形状、副作用账本）来自 `compiler.specialize`：
//!
//! - 已知条件消去对应分支；未知条件两侧必须完整残差；
//! - 残差效应按源码序登记进账本，禁止特化期偷跑；
//! - 未知输入参与的运算保留为残差操作（禁止样例常量预执行）；
//! - 纯函数且实参全已知时用解释器（同一 MIR）结算，分派从产物消失。

use std::collections::HashMap;

use compiler_specialize::{SideEffectLedger, SpecializeError, Stage};
use language_typescript_ir::types::{BinaryOp, UnaryOp};

use crate::hir::BindingRef;
use crate::mir::{literal_to_value, merge_type, EffectClass, MirExpr, MirExprKind, MirFunction, MirProgram, MirStmt, TypeFact};
use crate::residual::{LayoutId, ResidualConst, ResidualFunction, ResidualOp, ResidualProgram, SlotId};
use crate::runtime::{semantics, Interpreter, Value};

/// 重导出框架合同，消费者只需依赖本模块即可拿到约束接口。
pub use compiler_specialize::{branch_residual_shape, check_branch_residual};
/// 类型注解收窄（语言侧事实来源）。
pub use crate::mir::narrow;
/// 兼容别名：静态类型事实即 MIR 类型事实。
pub type StaticType = TypeFact;

/// 特化失败：结构化、带确切缺项，不做猜测回退。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecializeFailure {
    /// 顶层构造不在投影子集内。
    UnsupportedTopLevel {
        /// 构造描述。
        construct: String,
    },
    /// 表达式／语句构造不受支持。
    Unsupported {
        /// 构造类别。
        construct: String,
        /// 确切缺项。
        detail: String,
    },
    /// 框架约束违约。
    Framework(SpecializeError),
}

impl std::fmt::Display for SpecializeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedTopLevel { construct } => write!(formatter, "顶层构造不在投影子集内: {construct}"),
            Self::Unsupported { construct, detail } => write!(formatter, "{construct} 不受支持: {detail}"),
            Self::Framework(error) => write!(formatter, "特化框架约束违约: {error}"),
        }
    }
}

impl std::error::Error for SpecializeFailure {}

impl From<SpecializeError> for SpecializeFailure {
    fn from(error: SpecializeError) -> Self {
        Self::Framework(error)
    }
}

/// MIR 程序 → 残差程序。
///
/// 顶层校验（模块绑定只接受 `const` 字面量）后逐函数特化；已知事实
/// （模块 `const`、全已知纯调用）在特化期结算，未知输入参与运算一律
/// 残差，绝不做样例常量预执行。
pub fn specialize(program: &MirProgram) -> Result<ResidualProgram, SpecializeFailure> {
    let mut runtime_globals = vec![None; program.globals.len()];
    let mut module_globals = 0u32;
    for (index, global) in program.globals.iter().enumerate() {
        // 模块级可变量与非字面量 `const` 进入运行时全局槽；字面量 `const` 继续折叠为已知事实。
        if global.function.is_none() && !(global.is_const && global.literal.is_some()) {
            runtime_globals[index] = Some(module_globals);
            module_globals += 1;
        }
    }
    let mut specializer = Specializer { program, effects: SideEffectLedger::new(), effect_order: 0, layouts: Vec::new(), runtime_globals, module_globals };
    specializer.check_top()?;
    let known_globals = specializer.known_globals();
    let mut functions = Vec::with_capacity(program.functions.len());
    for function in &program.functions {
        functions.push(specializer.specialize_function(function, &known_globals)?);
    }
    // 顶层可执行语句投影为同一模块初始化入口：保持源码序执行，不改变函数表下标。
    let init_statements = specializer.module_init_statements();
    if let Some(init) = specializer.specialize_module_init(&init_statements, &known_globals)? {
        functions.push(init);
    }
    Ok(ResidualProgram { functions, layouts: specializer.layouts, module_globals: specializer.module_globals })
}

struct Specializer<'a> {
    program: &'a MirProgram,
    /// 副作用账本：残差效应必须按源码序登记。
    effects: SideEffectLedger,
    /// 副作用源码序计数器。
    effect_order: u64,
    /// 布局注册序（字段名排序冻结）。
    layouts: Vec<Vec<String>>,
    /// 模块绑定 arena 下标 → 运行时全局槽（`None` = 折叠常量或函数绑定）。
    runtime_globals: Vec<Option<u32>>,
    /// 运行时全局槽总数。
    module_globals: u32,
}

/// 表达式特化结果：已知值（不产生代码）或栈顶残差。
#[derive(Debug, Clone)]
enum Residual {
    /// 特化期已结算。
    Known(Value, TypeFact),
    /// 值已压在栈顶。
    OnStack(TypeFact),
}

/// 当前函数的环境帧：局部槽镜像进堆上的环境对象，供闭包共享读写。
#[derive(Debug, Clone, Copy)]
struct EnvironmentFrame {
    /// 帧槽：持有当前函数自己的环境对象。
    slot: SlotId,
    /// 环境对象布局身份（字段 0 = 父环境，字段 `slot + 1` = 局部槽）。
    layout: LayoutId,
}

/// 残差发射目标：记录操作序列并跟踪相对语句基线的栈深度（异常清理按深度弹栈）。
struct EmitSink {
    ops: Vec<ResidualOp>,
    depth: i32,
}

impl EmitSink {
    fn new() -> Self {
        Self { ops: Vec::new(), depth: 0 }
    }

    /// 压入一条残差操作，并按操作栈效应更新深度。
    fn push(&mut self, operation: ResidualOp) {
        self.depth += residual_stack_delta(&operation);
        if matches!(operation, ResidualOp::Return) {
            self.depth = 0;
        }
        self.ops.push(operation);
    }

    /// 压入具名调用（净效应按被调函数可见形参个数结算：弹出实参、压入结果）。
    fn push_call(&mut self, index: usize, visible_arity: u32) {
        self.depth += 1 - visible_arity as i32;
        self.ops.push(ResidualOp::Call(index));
    }

    fn reset_depth(&mut self) {
        self.depth = 0;
    }
}

fn residual_stack_delta(operation: &ResidualOp) -> i32 {
    match operation {
        ResidualOp::Const(_)
        | ResidualOp::Load(_)
        | ResidualOp::ModuleLoad(_)
        | ResidualOp::Dup
        | ResidualOp::FunctionRef(_)
        | ResidualOp::ObjectNew(_)
        | ResidualOp::ExceptionActive
        | ResidualOp::ExceptionTake => 1,
        ResidualOp::Store(_)
        | ResidualOp::ModuleStore(_)
        | ResidualOp::Pop
        | ResidualOp::Throw
        | ResidualOp::JumpIfFalse(_)
        | ResidualOp::JumpIfTrue(_) => -1,
        ResidualOp::NumAdd
        | ResidualOp::NumSub
        | ResidualOp::NumMul
        | ResidualOp::NumDiv
        | ResidualOp::StrConcat
        | ResidualOp::DynamicAdd
        | ResidualOp::NumLt
        | ResidualOp::NumLe
        | ResidualOp::NumGt
        | ResidualOp::NumGe
        | ResidualOp::StrEq
        | ResidualOp::NumEq
        | ResidualOp::DynamicStrictEq
        | ResidualOp::DynamicLooseEq
        | ResidualOp::FieldSet(_, _)
        | ResidualOp::DynamicFieldGet => -1,
        ResidualOp::DynamicFieldSet => -2,
        ResidualOp::HostLog { arity } => 1 - *arity as i32,
        ResidualOp::Call(_) => 0,
        ResidualOp::ClosureNew { .. } | ResidualOp::ClosureEnvironment | ResidualOp::ClosureCode => 0,
        ResidualOp::CallIndirect { arity } => -(*arity as i32 + 1),
        ResidualOp::NumNeg
        | ResidualOp::NumToText
        | ResidualOp::Truthy
        | ResidualOp::TypeOf
        | ResidualOp::BoolNot
        | ResidualOp::FieldGet(_, _)
        | ResidualOp::Label(_)
        | ResidualOp::Jump(_)
        | ResidualOp::Return => 0,
    }
}

/// 循环上下文：跳转标签与进入循环时的异常处理帧深度。
#[derive(Debug, Clone, Copy)]
struct LoopFrame {
    break_label: u32,
    continue_label: u32,
    try_depth: usize,
}

/// `finally` 完成记录的种类编码（存入完成种类槽）。
const COMPLETION_NORMAL: f64 = 0.0;
const COMPLETION_RETURN: f64 = 1.0;
const COMPLETION_BREAK: f64 = 2.0;
const COMPLETION_CONTINUE: f64 = 3.0;
const COMPLETION_THROW: f64 = 4.0;

/// 活动 `try` 帧：catch 目标与 finally 完成记录槽位。
#[derive(Debug, Clone, Copy)]
struct TryFrame {
    /// catch 标签（仅在受保护体内对 throw 开放）。
    catch_label: Option<u32>,
    /// catch 处理器是否对当前 throw 生效（进入 catch 体内后关闭）。
    catch_enabled: bool,
    /// finally 入口标签（空 finally 视为无）。
    finally_label: Option<u32>,
    /// 完成种类槽（仅 finally 存在时分配）。
    kind_slot: Option<SlotId>,
    /// 完成值槽（return 值或待传播异常值）。
    value_slot: Option<SlotId>,
}

/// 单个函数特化期间的上下文。
struct FnCtx {
    /// 局部槽 → （已知值（`None` = 未知，必须残差），类型事实）。
    locals: HashMap<SlotId, (Option<Value>, TypeFact)>,
    /// 全局绑定 → （已知值，类型事实）：模块 `const` 预置。
    globals: HashMap<SlotId, (Value, TypeFact)>,
    /// 全局绑定 → 静态类型事实（含运行时可变量；不表示值已知）。
    global_facts: HashMap<SlotId, TypeFact>,
    /// 下一个可用帧槽（临时槽从函数帧槽之后分配）。
    next_slot: SlotId,
    /// 下一个可用标签。
    next_label: u32,
    /// 循环上下文栈。
    loops: Vec<LoopFrame>,
    /// 活动 try 帧栈（由外到内）。
    try_frames: Vec<TryFrame>,
    /// 当前函数无处理者时的异常返回出口标签。
    throw_exit_label: u32,
    /// 是否把局部槽镜像到环境对象（闭包函数或含闭包的函数）。
    environment: Option<EnvironmentFrame>,
}

impl FnCtx {
    fn alloc_slot(&mut self) -> SlotId {
        let slot = self.next_slot;
        self.next_slot += 1;
        slot
    }

    fn alloc_label(&mut self) -> u32 {
        let label = self.next_label;
        self.next_label += 1;
        label
    }
}

impl<'a> Specializer<'a> {
    /// 顶层构造校验：模块声明与可投影的可执行语句进入模块初始化入口，其余结构化失败。
    fn check_top(&self) -> Result<(), SpecializeFailure> {
        for statement in &self.program.top {
            self.check_top_statement(statement)?;
        }
        Ok(())
    }

    fn check_top_statement(&self, statement: &MirStmt) -> Result<(), SpecializeFailure> {
        match statement {
            MirStmt::Declare { binding: BindingRef::Global(id), init, .. } => {
                let global = &self.program.globals[*id as usize];
                if global.is_const && init.is_none() && global.function.is_none() {
                    return Err(SpecializeFailure::UnsupportedTopLevel { construct: format!("无初始化的模块级 `const {}`", global.name) });
                }
                Ok(())
            }
            MirStmt::Declare { binding, .. } => {
                Err(SpecializeFailure::UnsupportedTopLevel { construct: format!("顶层声明绑定 {binding:?}") })
            }
            MirStmt::FunctionDecl { .. } | MirStmt::TypeDecl => Ok(()),
            MirStmt::Expr(_) | MirStmt::Block(_) | MirStmt::If { .. } | MirStmt::While { .. } | MirStmt::For { .. } | MirStmt::Throw(_) | MirStmt::Try { .. } => Ok(()),
            MirStmt::Return(_) => Err(SpecializeFailure::UnsupportedTopLevel { construct: "顶层 `return`".to_string() }),
            MirStmt::Break | MirStmt::Continue => {
                Err(SpecializeFailure::UnsupportedTopLevel { construct: "顶层 `break` / `continue`".to_string() })
            }
            MirStmt::Export { inner, is_default: false } => self.check_top_statement(inner),
            MirStmt::Export { is_default: true, .. } => {
                Err(SpecializeFailure::UnsupportedTopLevel { construct: "default export".to_string() })
            }
            MirStmt::OpaqueDecl(detail) => Err(SpecializeFailure::UnsupportedTopLevel { construct: detail.clone() }),
        }
    }

    /// 模块 `const` 字面量 → 特化期已知事实（可变量即使字面量初始化也不折叠值）。
    fn known_globals(&self) -> HashMap<SlotId, (Value, TypeFact)> {
        let mut map = HashMap::new();
        for (id, global) in self.program.globals.iter().enumerate() {
            if global.is_const && global.function.is_none() {
                if let Some((literal, fact)) = &global.literal {
                    map.insert(id as SlotId, (literal_to_value(literal), fact.clone()));
                }
            }
        }
        map
    }

    /// 模块绑定的静态类型事实表（不携带值）。
    fn global_facts(&self) -> HashMap<SlotId, TypeFact> {
        let mut map = HashMap::new();
        for (id, global) in self.program.globals.iter().enumerate() {
            let fact = if !matches!(global.declared_type, TypeFact::Unknown) {
                global.declared_type.clone()
            }
            else if let Some((_, fact)) = &global.literal {
                fact.clone()
            }
            else {
                TypeFact::Unknown
            };
            if !matches!(fact, TypeFact::Unknown) {
                map.insert(id as SlotId, fact);
            }
        }
        map
    }

    /// 顶层语句 → 模块初始化可执行序列（跳过函数/类型声明与折叠字面量常量，保持源码序）。
    fn module_init_statements(&self) -> Vec<MirStmt> {
        let mut executable = Vec::new();
        for statement in &self.program.top {
            match statement {
                MirStmt::Declare { binding: BindingRef::Global(id), .. } => {
                    if self.runtime_globals.get(*id as usize).copied().flatten().is_some() {
                        executable.push(statement.clone());
                    }
                }
                MirStmt::FunctionDecl { .. } | MirStmt::TypeDecl => {}
                MirStmt::Export { inner, is_default: false } => match inner.as_ref() {
                    MirStmt::Declare { binding: BindingRef::Global(id), .. } => {
                        if self.runtime_globals.get(*id as usize).copied().flatten().is_some() {
                            executable.push(statement.clone());
                        }
                    }
                    MirStmt::FunctionDecl { .. } | MirStmt::TypeDecl => {}
                    other => executable.push(other.clone()),
                },
                other => executable.push(other.clone()),
            }
        }
        executable
    }

    fn specialize_function(&mut self, function: &MirFunction, known_globals: &HashMap<SlotId, (Value, TypeFact)>) -> Result<ResidualFunction, SpecializeFailure> {
        let visible_arity = function.params.len() as u32;
        // 闭包函数或含闭包的函数把局部槽镜像进环境对象；闭包的隐藏环境形参
        // 占帧槽 `visible_arity`（目标调用约定在可见实参后追加环境槽）。
        let needs_environment = function.closure || statements_contain_closure(&function.body);
        let starting_slot = if needs_environment { visible_arity + u32::from(function.closure) } else { function.slot_count };
        let mut ctx = FnCtx {
            locals: HashMap::new(),
            globals: known_globals.clone(),
            global_facts: self.global_facts(),
            next_slot: starting_slot,
            next_label: 0,
            loops: Vec::new(),
            try_frames: Vec::new(),
            throw_exit_label: 0,
            environment: None,
        };
        let throw_exit_label = ctx.alloc_label();
        ctx.throw_exit_label = throw_exit_label;
        for (index, _) in function.params.iter().enumerate() {
            let fact = function.param_types.get(index).cloned().unwrap_or(TypeFact::Unknown);
            // 形参全为未知（guest 输入）；声明的对象类型即布局合同，登记进 layouts。
            if let TypeFact::Object(fields) = &fact {
                self.register_layout(fields);
            }
            ctx.locals.insert(index as SlotId, (None, fact));
        }
        let mut body = EmitSink::new();
        if needs_environment {
            let layout = self.register_env_layout(function.slot_count);
            let env_slot = ctx.alloc_slot();
            ctx.environment = Some(EnvironmentFrame { slot: env_slot, layout });
            // 环境对象：字段 0 = 父环境（闭包取隐藏环境形参，其余为 null）。
            body.push(ResidualOp::ObjectNew(layout));
            body.push(ResidualOp::Dup);
            if function.closure {
                body.push(ResidualOp::Load(visible_arity));
            }
            else {
                body.push(ResidualOp::Const(ResidualConst::Null));
            }
            body.push(ResidualOp::FieldSet(layout, 0));
            body.push(ResidualOp::Pop);
            body.push(ResidualOp::Store(env_slot));
            // 可见形参写入环境字段 `1..=arity`。
            for index in 0..function.params.len() {
                body.push(ResidualOp::Load(index as SlotId));
                self.emit_local_store_consuming(&mut ctx, index as SlotId, &mut body);
            }
        }
        self.lower_statements(&function.body, &mut ctx, &mut body)?;
        // 统一出口：隐式完成与异常传播都返回 undefined（待传播异常由调用方/宿主边界处理）。
        body.push(ResidualOp::Label(throw_exit_label));
        body.depth = 0;
        body.push(ResidualOp::Const(ResidualConst::Undefined));
        body.push(ResidualOp::Return);
        Ok(ResidualFunction {
            name: function.name.clone(),
            arity: visible_arity,
            slots: ctx.next_slot.max(visible_arity + u32::from(function.closure)),
            body: body.ops,
            exported: function.exported,
            closure: function.closure,
            init: false,
        })
    }

    /// 顶层 `try/catch/finally` → 模块初始化残差函数（模块局部槽映射为初始化帧槽）。
    fn specialize_module_init(
        &mut self,
        statements: &[MirStmt],
        known_globals: &HashMap<SlotId, (Value, TypeFact)>,
    ) -> Result<Option<ResidualFunction>, SpecializeFailure> {
        if statements.is_empty() {
            return Ok(None);
        }
        let module_slots = self.program.module_slot_count;
        let needs_environment = statements_contain_closure(statements);
        let starting_slot = if needs_environment { 0 } else { module_slots };
        let mut ctx = FnCtx {
            locals: HashMap::new(),
            globals: known_globals.clone(),
            global_facts: self.global_facts(),
            next_slot: starting_slot,
            next_label: 0,
            loops: Vec::new(),
            try_frames: Vec::new(),
            throw_exit_label: 0,
            environment: None,
        };
        let throw_exit_label = ctx.alloc_label();
        ctx.throw_exit_label = throw_exit_label;
        let mut body = EmitSink::new();
        if needs_environment {
            let layout = self.register_env_layout(module_slots);
            let env_slot = ctx.alloc_slot();
            ctx.environment = Some(EnvironmentFrame { slot: env_slot, layout });
            body.push(ResidualOp::ObjectNew(layout));
            body.push(ResidualOp::Dup);
            body.push(ResidualOp::Const(ResidualConst::Null));
            body.push(ResidualOp::FieldSet(layout, 0));
            body.push(ResidualOp::Pop);
            body.push(ResidualOp::Store(env_slot));
        }
        self.lower_statements(statements, &mut ctx, &mut body)?;
        body.push(ResidualOp::Label(throw_exit_label));
        body.depth = 0;
        body.push(ResidualOp::Const(ResidualConst::Undefined));
        body.push(ResidualOp::Return);
        Ok(Some(ResidualFunction {
            name: "$module_init".to_string(),
            arity: 0,
            slots: ctx.next_slot.max(module_slots),
            body: body.ops,
            exported: false,
            closure: false,
            init: true,
        }))
    }

    /// 局部槽读取：有环境帧走环境字段，否则走帧槽。
    fn emit_local_load(&self, ctx: &FnCtx, slot: SlotId, out: &mut EmitSink) {
        match ctx.environment {
            Some(environment) => {
                out.push(ResidualOp::Load(environment.slot));
                out.push(ResidualOp::FieldGet(environment.layout, slot + 1));
            }
            None => out.push(ResidualOp::Load(slot)),
        }
    }

    /// 局部槽写入（消费栈顶值）：有环境帧同步写环境字段，否则写帧槽。
    fn emit_local_store_consuming(&self, ctx: &mut FnCtx, slot: SlotId, out: &mut EmitSink) {
        match ctx.environment {
            Some(environment) => {
                let temporary = ctx.alloc_slot();
                out.push(ResidualOp::Store(temporary));
                out.push(ResidualOp::Load(environment.slot));
                out.push(ResidualOp::Load(temporary));
                out.push(ResidualOp::FieldSet(environment.layout, slot + 1));
                out.push(ResidualOp::Pop);
            }
            None => out.push(ResidualOp::Store(slot)),
        }
    }

    /// 局部槽写入并保留栈顶值（赋值完成值语义）。
    fn emit_local_store_preserving(&self, ctx: &mut FnCtx, slot: SlotId, out: &mut EmitSink) {
        match ctx.environment {
            Some(environment) => {
                let temporary = ctx.alloc_slot();
                out.push(ResidualOp::Store(temporary));
                out.push(ResidualOp::Load(environment.slot));
                out.push(ResidualOp::Load(temporary));
                out.push(ResidualOp::FieldSet(environment.layout, slot + 1));
                out.push(ResidualOp::Pop);
                out.push(ResidualOp::Load(temporary));
            }
            None => {
                out.push(ResidualOp::Store(slot));
                out.push(ResidualOp::Load(slot));
            }
        }
    }

    /// 词法外层绑定读取：从当前环境对象沿父链走 `depth` 步，再取字段。
    fn emit_outer_load(&self, ctx: &FnCtx, depth: u32, slot: SlotId, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        let Some(environment) = ctx.environment else {
            return Err(SpecializeFailure::Unsupported { construct: "闭包外层绑定".to_string(), detail: "当前函数没有环境帧".to_string() });
        };
        out.push(ResidualOp::Load(environment.slot));
        for _ in 0..depth {
            out.push(ResidualOp::FieldGet(environment.layout, 0));
        }
        out.push(ResidualOp::FieldGet(environment.layout, slot + 1));
        Ok(())
    }

    /// 词法外层绑定写入并保留栈顶值。
    fn emit_outer_store_preserving(
        &self,
        ctx: &mut FnCtx,
        depth: u32,
        slot: SlotId,
        out: &mut EmitSink,
    ) -> Result<(), SpecializeFailure> {
        let Some(environment) = ctx.environment else {
            return Err(SpecializeFailure::Unsupported { construct: "闭包外层赋值".to_string(), detail: "当前函数没有环境帧".to_string() });
        };
        let temporary = ctx.alloc_slot();
        out.push(ResidualOp::Store(temporary));
        out.push(ResidualOp::Load(environment.slot));
        for _ in 0..depth {
            out.push(ResidualOp::FieldGet(environment.layout, 0));
        }
        out.push(ResidualOp::Load(temporary));
        out.push(ResidualOp::FieldSet(environment.layout, slot + 1));
        out.push(ResidualOp::Pop);
        out.push(ResidualOp::Load(temporary));
        Ok(())
    }

    /// 登记环境对象布局（字段 0 = 父环境，其余为冻结局部槽位）。
    fn register_env_layout(&mut self, slot_count: u32) -> LayoutId {
        let names: Vec<String> = (0..=slot_count).map(|index| format!("ts.env.{index:08}")).collect();
        if let Some(position) = self.layouts.iter().position(|existing| *existing == names) {
            return position as LayoutId;
        }
        self.layouts.push(names);
        (self.layouts.len() - 1) as LayoutId
    }

    /// 非纯/动态调用后保守丢弃局部已知值：闭包可能改写外层槽。
    fn invalidate_known_locals(ctx: &mut FnCtx) {
        if ctx.environment.is_some() {
            for entry in ctx.locals.values_mut() {
                entry.0 = None;
            }
        }
    }

    /// `return` 转移：先经最内层含 finally 的活动 try 帧记录完成记录，否则直接返回。
    fn emit_return_transfer(&self, ctx: &mut FnCtx, out: &mut EmitSink) {
        for frame in ctx.try_frames.iter().rev().copied() {
            if let (Some(finally_label), Some(kind_slot), Some(value_slot)) = (frame.finally_label, frame.kind_slot, frame.value_slot) {
                out.push(ResidualOp::Store(value_slot));
                out.push(ResidualOp::Const(ResidualConst::Number(COMPLETION_RETURN)));
                out.push(ResidualOp::Store(kind_slot));
                out.push(ResidualOp::Jump(finally_label));
                out.reset_depth();
                return;
            }
        }
        out.push(ResidualOp::Return);
        out.reset_depth();
    }

    /// 异常转移：待传播异常已在语言异常通道中活动，按 catch/finally 栈决定目标。
    fn emit_throw_transfer(&self, ctx: &mut FnCtx, out: &mut EmitSink) {
        for frame in ctx.try_frames.iter().rev().copied() {
            if frame.catch_enabled {
                if let Some(catch_label) = frame.catch_label {
                    out.push(ResidualOp::Jump(catch_label));
                    out.reset_depth();
                    return;
                }
            }
            if let (Some(finally_label), Some(kind_slot), Some(value_slot)) = (frame.finally_label, frame.kind_slot, frame.value_slot) {
                // 进入 finally 前把待传播异常移入完成值槽并清空异常通道，finally 内的调用检查不受外层异常干扰。
                out.push(ResidualOp::ExceptionTake);
                out.push(ResidualOp::Store(value_slot));
                out.push(ResidualOp::Const(ResidualConst::Number(COMPLETION_THROW)));
                out.push(ResidualOp::Store(kind_slot));
                out.push(ResidualOp::Jump(finally_label));
                out.reset_depth();
                return;
            }
        }
        out.push(ResidualOp::Jump(ctx.throw_exit_label));
        out.reset_depth();
    }

    /// `break` / `continue` 转移：跨越活动 try 帧时先经 finally 完成记录。
    fn emit_loop_transfer(&self, ctx: &mut FnCtx, out: &mut EmitSink, is_break: bool) -> Result<(), SpecializeFailure> {
        let Some(loop_frame) = ctx.loops.last().copied() else {
            return Err(SpecializeFailure::Unsupported {
                construct: if is_break { "break" } else { "continue" }.to_string(),
                detail: "不在循环内".to_string(),
            });
        };
        if ctx.try_frames.len() > loop_frame.try_depth {
            let completion = if is_break { COMPLETION_BREAK } else { COMPLETION_CONTINUE };
            for frame in ctx.try_frames[loop_frame.try_depth..].iter().rev().copied() {
                if let (Some(finally_label), Some(kind_slot)) = (frame.finally_label, frame.kind_slot) {
                    out.push(ResidualOp::Const(ResidualConst::Number(completion)));
                    out.push(ResidualOp::Store(kind_slot));
                    out.push(ResidualOp::Jump(finally_label));
                    out.reset_depth();
                    return Ok(());
                }
            }
        }
        out.push(ResidualOp::Jump(if is_break { loop_frame.break_label } else { loop_frame.continue_label }));
        out.reset_depth();
        Ok(())
    }

    /// 调用返回后的异常检查：若被调函数留下待传播异常，弹净当前表达式栈并转移。
    fn emit_call_exception_check(&self, ctx: &mut FnCtx, out: &mut EmitSink) {
        let depth_after_call = out.depth;
        debug_assert!(depth_after_call >= 1, "调用结果必须计入栈深度");
        let ok_label = ctx.alloc_label();
        out.push(ResidualOp::ExceptionActive);
        out.push(ResidualOp::JumpIfFalse(ok_label));
        for _ in 0..depth_after_call.max(0) {
            out.push(ResidualOp::Pop);
        }
        self.emit_throw_transfer(ctx, out);
        out.push(ResidualOp::Label(ok_label));
        out.depth = depth_after_call;
    }

    fn emit_kind_jump(&self, kind_slot: SlotId, kind: f64, label: u32, out: &mut EmitSink) {
        out.push(ResidualOp::Load(kind_slot));
        out.push(ResidualOp::Const(ResidualConst::Number(kind)));
        out.push(ResidualOp::NumEq);
        out.push(ResidualOp::JumpIfTrue(label));
    }

    /// try/catch/finally 的残差控制流下降：catch 直接捕获活动 try 体异常，finally 通过完成记录槽统一收束所有出口。
    fn lower_try(
        &mut self,
        body: &[MirStmt],
        catch: Option<&crate::mir::MirCatch>,
        finally: &[MirStmt],
        ctx: &mut FnCtx,
        out: &mut EmitSink,
    ) -> Result<(), SpecializeFailure> {
        let has_finally = !finally.is_empty();
        let catch_label = catch.map(|_| ctx.alloc_label());
        let finally_label = has_finally.then(|| ctx.alloc_label());
        let after_label = ctx.alloc_label();
        let (kind_slot, value_slot) = if has_finally { (Some(ctx.alloc_slot()), Some(ctx.alloc_slot())) } else { (None, None) };
        let frame = TryFrame { catch_label, catch_enabled: catch.is_some(), finally_label, kind_slot, value_slot };
        ctx.try_frames.push(frame);
        self.lower_statements(body, ctx, out)?;
        self.emit_normal_try_exit(frame, after_label, out);
        if let Some(catch) = catch {
            let label = catch_label.expect("catch 标签已分配");
            out.push(ResidualOp::Label(label));
            out.reset_depth();
            if let Some(top) = ctx.try_frames.last_mut() {
                top.catch_enabled = false;
            }
            out.push(ResidualOp::ExceptionTake);
            match &catch.param {
                Some(BindingRef::Local(slot)) => {
                    let slot = *slot;
                    self.emit_local_store_consuming(ctx, slot, out);
                    ctx.locals.insert(slot, (None, TypeFact::Unknown));
                }
                Some(binding) => {
                    return Err(SpecializeFailure::Unsupported { construct: "catch 绑定".to_string(), detail: format!("绑定形态 {binding:?}") });
                }
                None => out.push(ResidualOp::Pop),
            }
            self.lower_statements(&catch.body, ctx, out)?;
            self.emit_normal_try_exit(frame, after_label, out);
        }
        ctx.try_frames.pop();
        if has_finally {
            let finally_label = finally_label.expect("finally 标签已分配");
            let kind_slot = kind_slot.expect("finally 种类槽已分配");
            let value_slot = value_slot.expect("finally 值槽已分配");
            out.push(ResidualOp::Label(finally_label));
            out.reset_depth();
            self.lower_statements(finally, ctx, out)?;
            let has_loop = ctx.loops.last().is_some();
            let return_label = ctx.alloc_label();
            let break_label = has_loop.then(|| ctx.alloc_label());
            let continue_label = has_loop.then(|| ctx.alloc_label());
            let throw_label = ctx.alloc_label();
            self.emit_kind_jump(kind_slot, COMPLETION_RETURN, return_label, out);
            if let Some(label) = break_label {
                self.emit_kind_jump(kind_slot, COMPLETION_BREAK, label, out);
            }
            if let Some(label) = continue_label {
                self.emit_kind_jump(kind_slot, COMPLETION_CONTINUE, label, out);
            }
            self.emit_kind_jump(kind_slot, COMPLETION_THROW, throw_label, out);
            out.push(ResidualOp::Jump(after_label));
            out.reset_depth();
            out.push(ResidualOp::Label(return_label));
            out.reset_depth();
            out.push(ResidualOp::Load(value_slot));
            self.emit_return_transfer(ctx, out);
            if let Some(label) = break_label {
                out.push(ResidualOp::Label(label));
                out.reset_depth();
                self.emit_loop_transfer(ctx, out, true)?;
            }
            if let Some(label) = continue_label {
                out.push(ResidualOp::Label(label));
                out.reset_depth();
                self.emit_loop_transfer(ctx, out, false)?;
            }
            out.push(ResidualOp::Label(throw_label));
            out.reset_depth();
            out.push(ResidualOp::Load(value_slot));
            out.push(ResidualOp::Throw);
            self.emit_throw_transfer(ctx, out);
        }
        out.push(ResidualOp::Label(after_label));
        out.reset_depth();
        self.invalidate_assigned(body, ctx);
        if let Some(catch) = catch {
            self.invalidate_assigned(&catch.body, ctx);
        }
        self.invalidate_assigned(finally, ctx);
        Ok(())
    }

    fn emit_normal_try_exit(&self, frame: TryFrame, after_label: u32, out: &mut EmitSink) {
        if let (Some(finally_label), Some(kind_slot)) = (frame.finally_label, frame.kind_slot) {
            out.push(ResidualOp::Const(ResidualConst::Number(COMPLETION_NORMAL)));
            out.push(ResidualOp::Store(kind_slot));
            out.push(ResidualOp::Jump(finally_label));
        }
        else {
            out.push(ResidualOp::Jump(after_label));
        }
        out.reset_depth();
    }

    fn lower_statements(&mut self, statements: &[MirStmt], ctx: &mut FnCtx, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        for statement in statements {
            self.lower_statement(statement, ctx, out)?;
        }
        Ok(())
    }

    fn lower_statement(&mut self, statement: &MirStmt, ctx: &mut FnCtx, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        match statement {
            MirStmt::Expr(expression) => {
                let residual = self.emit_expr(expression, ctx, out)?;
                // 表达式语句丢弃结果，保持栈平衡。
                self.materialize(residual, out)?;
                out.push(ResidualOp::Pop);
                Ok(())
            }
            MirStmt::Declare { binding: BindingRef::Local(slot), declared, init, .. } => {
                let slot = *slot;
                match init {
                    Some(expression) => {
                        let residual = self.emit_expr(expression, ctx, out)?;
                        match residual {
                            Residual::Known(value, fact) => {
                                self.emit_known(&value, out)?;
                                self.emit_local_store_consuming(ctx, slot, out);
                                ctx.locals.insert(slot, (Some(value), declared.clone().unwrap_or(fact)));
                            }
                            Residual::OnStack(fact) => {
                                self.emit_local_store_consuming(ctx, slot, out);
                                ctx.locals.insert(slot, (None, declared.clone().unwrap_or(fact)));
                            }
                        }
                    }
                    None => {
                        out.push(ResidualOp::Const(ResidualConst::Undefined));
                        self.emit_local_store_consuming(ctx, slot, out);
                        ctx.locals.insert(slot, (None, declared.clone().unwrap_or(TypeFact::Unknown)));
                    }
                }
                Ok(())
            }
            MirStmt::Declare { binding: BindingRef::Global(id), init, .. } => {
                let Some(slot) = self.runtime_globals.get(*id as usize).copied().flatten() else {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "函数体语句".to_string(),
                        detail: format!("模块级常量 `{}` 不在运行时初始化序列内", self.program.globals[*id as usize].name),
                    });
                };
                match init {
                    Some(expression) => {
                        let residual = self.emit_expr(expression, ctx, out)?;
                        self.materialize(residual, out)?;
                    }
                    None => out.push(ResidualOp::Const(ResidualConst::Undefined)),
                }
                out.push(ResidualOp::ModuleStore(slot));
                Ok(())
            }
            MirStmt::Declare { binding, .. } => {
                Err(SpecializeFailure::Unsupported { construct: "函数体语句".to_string(), detail: format!("非局部声明绑定 {binding:?}") })
            }
            MirStmt::Block(inner) => self.lower_statements(inner, ctx, out),
            MirStmt::Export { inner, .. } => self.lower_statement(inner, ctx, out),
            MirStmt::If { test, then, else_ } => {
                let condition = self.eval_known(test, ctx).map(|value| semantics::truthy(&value));
                let shape = compiler_specialize::branch_residual_shape(&condition);
                match shape {
                    compiler_specialize::BranchResidual::ThenOnly => {
                        check_branch_residual(shape, true, false).map_err(SpecializeFailure::Framework)?;
                        self.lower_statements(then, ctx, out)?;
                    }
                    compiler_specialize::BranchResidual::ElseOnly => {
                        check_branch_residual(shape, false, true).map_err(SpecializeFailure::Framework)?;
                        self.lower_statements(else_, ctx, out)?;
                    }
                    compiler_specialize::BranchResidual::Both => {
                        check_branch_residual(shape, true, true).map_err(SpecializeFailure::Framework)?;
                        self.emit_condition(test, ctx, out)?;
                        let else_label = ctx.alloc_label();
                        let end_label = ctx.alloc_label();
                        out.push(ResidualOp::JumpIfFalse(else_label));
                        self.lower_statements(then, ctx, out)?;
                        out.push(ResidualOp::Jump(end_label));
                        out.push(ResidualOp::Label(else_label));
                        self.lower_statements(else_, ctx, out)?;
                        out.push(ResidualOp::Label(end_label));
                        // 分支内赋值使已知性保守失效（流不敏感）。
                        self.invalidate_assigned(then, ctx);
                        self.invalidate_assigned(else_, ctx);
                    }
                }
                Ok(())
            }
            MirStmt::While { test, body } => {
                // The test can observe values written by the back edge. Drop
                // stale known facts before lowering either test or body.
                self.invalidate_assigned(body, ctx);
                let loop_label = ctx.alloc_label();
                let end_label = ctx.alloc_label();
                out.push(ResidualOp::Label(loop_label));
                self.emit_condition(test, ctx, out)?;
                out.push(ResidualOp::JumpIfFalse(end_label));
                ctx.loops.push(LoopFrame { break_label: end_label, continue_label: loop_label, try_depth: ctx.try_frames.len() });
                self.lower_statements(body, ctx, out)?;
                ctx.loops.pop();
                out.push(ResidualOp::Jump(loop_label));
                out.push(ResidualOp::Label(end_label));
                self.invalidate_assigned(body, ctx);
                Ok(())
            }
            MirStmt::For { init, test, update, body } => {
                if let Some(init) = init {
                    self.lower_statement(init, ctx, out)?;
                }
                // Both body and update execute before the next test. Their
                // assignments must be unknown throughout the loop region.
                self.invalidate_assigned(body, ctx);
                if let Some(update) = update {
                    self.invalidate_expression(update, ctx);
                }
                let loop_label = ctx.alloc_label();
                let end_label = ctx.alloc_label();
                out.push(ResidualOp::Label(loop_label));
                if let Some(test) = test {
                    self.emit_condition(test, ctx, out)?;
                    out.push(ResidualOp::JumpIfFalse(end_label));
                }
                let continue_label = if update.is_some() { ctx.alloc_label() } else { loop_label };
                ctx.loops.push(LoopFrame { break_label: end_label, continue_label, try_depth: ctx.try_frames.len() });
                self.lower_statements(body, ctx, out)?;
                ctx.loops.pop();
                if let Some(update) = update {
                    out.push(ResidualOp::Label(continue_label));
                    let residual = self.emit_expr(update, ctx, out)?;
                    self.materialize(residual, out)?;
                    out.push(ResidualOp::Pop);
                }
                out.push(ResidualOp::Jump(loop_label));
                out.push(ResidualOp::Label(end_label));
                self.invalidate_assigned(body, ctx);
                Ok(())
            }
            MirStmt::Return(expression) => {
                match expression {
                    Some(expression) => {
                        let residual = self.emit_expr(expression, ctx, out)?;
                        self.materialize(residual, out)?;
                    }
                    None => out.push(ResidualOp::Const(ResidualConst::Undefined)),
                }
                self.emit_return_transfer(ctx, out);
                Ok(())
            }
            MirStmt::Throw(expression) => {
                let residual = self.emit_expr(expression, ctx, out)?;
                self.materialize(residual, out)?;
                out.push(ResidualOp::Throw);
                self.emit_throw_transfer(ctx, out);
                Ok(())
            }
            MirStmt::Try { body, catch, finally } => self.lower_try(body, catch.as_ref(), finally, ctx, out),
            MirStmt::FunctionDecl { binding, function } => match binding {
                BindingRef::Global(_) => Ok(()),
                BindingRef::Local(slot) => {
                    let slot = *slot;
                    let Some(environment) = ctx.environment else {
                        return Err(SpecializeFailure::Unsupported { construct: "嵌套函数声明".to_string(), detail: "当前函数没有环境帧".to_string() });
                    };
                    out.push(ResidualOp::Load(environment.slot));
                    out.push(ResidualOp::ClosureNew { function: *function });
                    self.emit_local_store_consuming(ctx, slot, out);
                    ctx.locals.insert(slot, (None, TypeFact::Unknown));
                    Ok(())
                }
                other => Err(SpecializeFailure::Unsupported { construct: "嵌套函数声明".to_string(), detail: format!("绑定形态 {other:?}") }),
            },
            MirStmt::Break => self.emit_loop_transfer(ctx, out, true),
            MirStmt::Continue => self.emit_loop_transfer(ctx, out, false),
            other => Err(SpecializeFailure::Unsupported { construct: "函数体语句".to_string(), detail: describe_statement(other) }),
        }
    }

    /// 发射条件并留下可被 `JumpIfFalse` 消费的布尔栈顶。
    fn emit_condition(&mut self, test: &MirExpr, ctx: &mut FnCtx, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        let fact = self.fact_of(test, ctx);
        let residual = self.emit_expr(test, ctx, out)?;
        match residual {
            Residual::Known(value, _) => self.emit_known(&Value::Bool(semantics::truthy(&value)), out)?,
            Residual::OnStack(_) => {
                if !matches!(fact, TypeFact::Boolean) {
                    // 动态非 bool：truthiness 残差。
                    out.push(ResidualOp::Truthy);
                }
            }
        }
        Ok(())
    }

    fn materialize(&mut self, residual: Residual, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        match residual {
            Residual::Known(value, _) => self.emit_known(&value, out),
            Residual::OnStack(_) => Ok(()),
        }
    }

    fn emit_known(&mut self, value: &Value, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        match value {
            Value::Number(number) => out.push(ResidualOp::Const(ResidualConst::Number(*number))),
            Value::String(text) => out.push(ResidualOp::Const(ResidualConst::String(text.to_string()))),
            Value::Bool(flag) => out.push(ResidualOp::Const(ResidualConst::Bool(*flag))),
            Value::Null => out.push(ResidualOp::Const(ResidualConst::Null)),
            Value::Undefined => out.push(ResidualOp::Const(ResidualConst::Undefined)),
            _ => {
                return Err(SpecializeFailure::Unsupported {
                    construct: "特化期常量".to_string(),
                    detail: "对象 / 数组 / 函数值无法直接进常量池".to_string(),
                })
            }
        }
        Ok(())
    }

    /// 发射表达式，返回已知值或栈顶残差。
    fn emit_expr(&mut self, expression: &MirExpr, ctx: &mut FnCtx, out: &mut EmitSink) -> Result<Residual, SpecializeFailure> {
        match &expression.kind {
            MirExprKind::Literal(literal) => {
                let value = literal_to_value(literal);
                Ok(Residual::Known(value.clone(), value_fact(&value)))
            }
            MirExprKind::Binding(binding) => match binding {
                BindingRef::Local(slot) => {
                    let (value, fact) = ctx
                        .locals
                        .get(slot)
                        .cloned()
                        .ok_or_else(|| SpecializeFailure::Unsupported { construct: "标识符".to_string(), detail: format!("槽 `{slot}` 未绑定") })?;
                    match value {
                        Some(value) => Ok(Residual::Known(value, fact)),
                        None => {
                            self.emit_local_load(ctx, *slot, out);
                            Ok(Residual::OnStack(fact))
                        }
                    }
                }
                BindingRef::Global(id) => match ctx.globals.get(id) {
                    Some((value, fact)) => Ok(Residual::Known(value.clone(), fact.clone())),
                    None => {
                        let global = &self.program.globals[*id as usize];
                        if let Some(function) = global.function {
                            out.push(ResidualOp::FunctionRef(function));
                            Ok(Residual::OnStack(TypeFact::Unknown))
                        }
                        else if let Some(slot) = self.runtime_globals.get(*id as usize).copied().flatten() {
                            out.push(ResidualOp::ModuleLoad(slot));
                            Ok(Residual::OnStack(ctx.global_facts.get(id).cloned().unwrap_or(TypeFact::Unknown)))
                        }
                        else {
                            Err(SpecializeFailure::Unsupported {
                                construct: "标识符".to_string(),
                                detail: format!("`{}` 未绑定", global.name),
                            })
                        }
                    }
                },
                BindingRef::This => Err(SpecializeFailure::Unsupported { construct: "标识符".to_string(), detail: "`this` 未绑定".to_string() }),
                BindingRef::HostConsole => {
                    Err(SpecializeFailure::Unsupported { construct: "标识符".to_string(), detail: "`console` 未绑定".to_string() })
                }
                BindingRef::Outer { depth, slot } => {
                    self.emit_outer_load(ctx, *depth, *slot, out)?;
                    Ok(Residual::OnStack(TypeFact::Unknown))
                }
                BindingRef::Unbound(name) => {
                    Err(SpecializeFailure::Unsupported { construct: "标识符".to_string(), detail: format!("`{name}` 未绑定") })
                }
            },
            MirExprKind::Binary { op, left, right } => self.emit_binary(op.clone(), left, right, ctx, out),
            MirExprKind::Unary { op: UnaryOp::Neg, operand } => {
                let residual = self.emit_expr(operand, ctx, out)?;
                match residual {
                    Residual::Known(value, fact) => Ok(Residual::Known(Value::Number(-semantics::to_number(&value)), fact)),
                    Residual::OnStack(fact) => {
                        if !matches!(fact, TypeFact::Number) {
                            return Err(SpecializeFailure::Unsupported {
                                construct: "一元 `-`".to_string(),
                                detail: "操作数静态类型不是 number".to_string(),
                            });
                        }
                        out.push(ResidualOp::NumNeg);
                        Ok(Residual::OnStack(TypeFact::Number))
                    }
                }
            }
            MirExprKind::Unary { op: UnaryOp::Not, operand } => {
                let residual = self.emit_expr(operand, ctx, out)?;
                match residual {
                    Residual::Known(value, _) => Ok(Residual::Known(Value::Bool(!semantics::truthy(&value)), TypeFact::Boolean)),
                    Residual::OnStack(fact) => {
                        if !matches!(fact, TypeFact::Boolean) {
                            out.push(ResidualOp::Truthy);
                        }
                        out.push(ResidualOp::BoolNot);
                        Ok(Residual::OnStack(TypeFact::Boolean))
                    }
                }
            }
            MirExprKind::Unary { op: UnaryOp::TypeOf, operand } => {
                let residual = self.emit_expr(operand, ctx, out)?;
                match residual {
                    Residual::Known(value, _) => Ok(Residual::Known(Value::string(semantics::type_of(&value)), TypeFact::String)),
                    Residual::OnStack(_) => {
                        out.push(ResidualOp::TypeOf);
                        Ok(Residual::OnStack(TypeFact::String))
                    }
                }
            }
            MirExprKind::Unary { op: UnaryOp::Void, operand } => {
                let residual = self.emit_expr(operand, ctx, out)?;
                if matches!(residual, Residual::OnStack(_)) {
                    out.push(ResidualOp::Pop);
                }
                Ok(Residual::Known(Value::Undefined, TypeFact::Unknown))
            }
            MirExprKind::Unary { op, .. } => {
                Err(SpecializeFailure::Unsupported { construct: "一元操作".to_string(), detail: format!("{op:?}") })
            }
            MirExprKind::Conditional { test, then, else_ } => {
                let condition = self.eval_known(test, ctx).map(|value| semantics::truthy(&value));
                match condition {
                    Stage::Known(true) => self.emit_expr(then, ctx, out),
                    Stage::Known(false) => self.emit_expr(else_, ctx, out),
                    Stage::Unknown => {
                        let then_fact = self.fact_of(then, ctx);
                        let else_fact = self.fact_of(else_, ctx);
                        let result_fact = merge_type(&then_fact, &else_fact);
                        self.emit_condition(test, ctx, out)?;
                        let else_label = ctx.alloc_label();
                        let end_label = ctx.alloc_label();
                        let tmp = ctx.alloc_slot();
                        out.push(ResidualOp::JumpIfFalse(else_label));
                        let cons = self.emit_expr(then, ctx, out)?;
                        self.materialize(cons, out)?;
                        out.push(ResidualOp::Store(tmp));
                        out.push(ResidualOp::Jump(end_label));
                        out.push(ResidualOp::Label(else_label));
                        let alt = self.emit_expr(else_, ctx, out)?;
                        self.materialize(alt, out)?;
                        out.push(ResidualOp::Store(tmp));
                        out.push(ResidualOp::Label(end_label));
                        out.push(ResidualOp::Load(tmp));
                        Ok(Residual::OnStack(result_fact))
                    }
                }
            }
            MirExprKind::Assignment { target, value } => match target {
                crate::mir::MirAssignTarget::Binding(BindingRef::Local(slot)) => {
                    let slot = *slot;
                    let residual = self.emit_expr(value, ctx, out)?;
                    let fact = match residual {
                        Residual::Known(value, fact) => {
                            self.emit_known(&value, out)?;
                            self.emit_local_store_preserving(ctx, slot, out);
                            ctx.locals.insert(slot, (Some(value), fact.clone()));
                            fact
                        }
                        Residual::OnStack(fact) => {
                            self.emit_local_store_preserving(ctx, slot, out);
                            ctx.locals.insert(slot, (None, fact.clone()));
                            fact
                        }
                    };
                    Ok(Residual::OnStack(fact))
                }
                crate::mir::MirAssignTarget::Binding(BindingRef::Outer { depth, slot }) => {
                    let residual = self.emit_expr(value, ctx, out)?;
                    let fact = match &residual {
                        Residual::Known(_, fact) | Residual::OnStack(fact) => fact.clone(),
                    };
                    self.materialize(residual, out)?;
                    self.emit_outer_store_preserving(ctx, *depth, *slot, out)?;
                    Ok(Residual::OnStack(fact))
                }
                crate::mir::MirAssignTarget::Binding(BindingRef::Global(id)) => {
                    let global = &self.program.globals[*id as usize];
                    if global.is_const || global.function.is_some() {
                        return Err(SpecializeFailure::Unsupported {
                            construct: "赋值".to_string(),
                            detail: format!("模块级绑定 `{}` 的赋值不可残差", global.name),
                        });
                    }
                    let Some(slot) = self.runtime_globals.get(*id as usize).copied().flatten() else {
                        return Err(SpecializeFailure::Unsupported {
                            construct: "赋值".to_string(),
                            detail: format!("模块级绑定 `{}` 没有运行时槽", global.name),
                        });
                    };
                    let residual = self.emit_expr(value, ctx, out)?;
                    let fact = match &residual {
                        Residual::Known(_, fact) | Residual::OnStack(fact) => fact.clone(),
                    };
                    self.materialize(residual, out)?;
                    out.push(ResidualOp::ModuleStore(slot));
                    out.push(ResidualOp::ModuleLoad(slot));
                    Ok(Residual::OnStack(fact))
                }
                crate::mir::MirAssignTarget::Binding(binding) => {
                    Err(SpecializeFailure::Unsupported { construct: "赋值左侧".to_string(), detail: format!("{binding:?}") })
                }
                crate::mir::MirAssignTarget::Member { object, key } => {
                    let key = key.clone().ok_or_else(|| SpecializeFailure::Unsupported {
                        construct: "成员名".to_string(),
                        detail: "动态成员名不在投影子集内".to_string(),
                    })?;
                    let object_residual = self.emit_expr(object, ctx, out)?;
                    let value_residual = self.emit_expr(value, ctx, out)?;
                    match (&object_residual, &value_residual) {
                        (Residual::Known(Value::Object(fields), _), Residual::Known(value, fact)) => {
                            fields.borrow_mut().insert(key, value.clone());
                            Ok(Residual::Known(value.clone(), fact.clone()))
                        }
                        (Residual::OnStack(TypeFact::Object(fields)), _) => {
                            let layout = self.register_layout(fields);
                            let slot = self.field_slot(fields, &key);
                            match &value_residual {
                                Residual::Known(value, _) => self.emit_known(value, out)?,
                                Residual::OnStack(_) => {}
                            }
                            out.push(ResidualOp::FieldSet(layout, slot));
                            Ok(Residual::OnStack(TypeFact::Unknown))
                        }
                        _ => Err(SpecializeFailure::Unsupported {
                            construct: "成员赋值".to_string(),
                            detail: "对象或字段类型不可静态判定".to_string(),
                        }),
                    }
                }
                crate::mir::MirAssignTarget::Index { object, index } => {
                    let object_residual = self.emit_expr(object, ctx, out)?;
                    if !matches!(object_residual, Residual::OnStack(TypeFact::Object(_))) {
                        return Err(SpecializeFailure::Unsupported {
                            construct: "下标写入".to_string(),
                            detail: "对象静态类型必须是具名对象".to_string(),
                        });
                    }
                    let index_residual = self.emit_expr(index, ctx, out)?;
                    self.materialize(index_residual, out)?;
                    let value_residual = self.emit_expr(value, ctx, out)?;
                    let fact = match &value_residual {
                        Residual::Known(_, fact) | Residual::OnStack(fact) => fact.clone(),
                    };
                    self.materialize(value_residual, out)?;
                    out.push(ResidualOp::DynamicFieldSet);
                    Ok(Residual::OnStack(fact))
                }
            },
            MirExprKind::Member { object, key } => {
                let key = key.clone().ok_or_else(|| SpecializeFailure::Unsupported {
                    construct: "成员名".to_string(),
                    detail: "动态成员名不在投影子集内".to_string(),
                })?;
                let object_residual = self.emit_expr(object, ctx, out)?;
                match object_residual {
                    Residual::Known(Value::Object(fields), _) => match fields.borrow().get(&key) {
                        Some(value) => Ok(Residual::Known(value.clone(), value_fact(&value))),
                        None => Ok(Residual::Known(Value::Undefined, TypeFact::Unknown)),
                    },
                    Residual::Known(_, _) => {
                        Err(SpecializeFailure::Unsupported { construct: "成员访问".to_string(), detail: "已知值不是对象".to_string() })
                    }
                    Residual::OnStack(TypeFact::Object(fields)) => {
                        let slot = self.field_slot(&fields, &key);
                        let layout = self.register_layout(&fields);
                        let field_fact = fields.iter().find(|(name, _)| *name == key).map(|(_, fact)| fact.clone()).unwrap_or(TypeFact::Unknown);
                        out.push(ResidualOp::FieldGet(layout, slot));
                        Ok(Residual::OnStack(field_fact))
                    }
                    Residual::OnStack(fact) => Err(SpecializeFailure::Unsupported {
                        construct: format!("成员访问 `.{key}`"),
                        detail: format!("对象静态类型不可判定（{fact:?}）"),
                    }),
                }
            }
            MirExprKind::Index { object, index } => {
                let object_residual = self.emit_expr(object, ctx, out)?;
                if !matches!(object_residual, Residual::OnStack(TypeFact::Object(_))) {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "下标访问".to_string(),
                        detail: "对象静态类型必须是具名对象".to_string(),
                    });
                }
                let index_residual = self.emit_expr(index, ctx, out)?;
                self.materialize(index_residual, out)?;
                out.push(ResidualOp::DynamicFieldGet);
                Ok(Residual::OnStack(TypeFact::Unknown))
            }
            MirExprKind::Array { .. } => {
                Err(SpecializeFailure::Unsupported { construct: "表达式".to_string(), detail: "数组字面量不在投影子集内".to_string() })
            }
            MirExprKind::Object { fields } => {
                let typed: Vec<(String, TypeFact)> = fields.iter().map(|(key, value)| (key.clone(), self.fact_of(value, ctx))).collect();
                let layout = self.register_layout(&typed);
                out.push(ResidualOp::ObjectNew(layout));
                for (key, value) in fields {
                    let slot = self.field_slot(&typed, key);
                    out.push(ResidualOp::Dup);
                    let residual = self.emit_expr(value, ctx, out)?;
                    self.materialize(residual, out)?;
                    out.push(ResidualOp::FieldSet(layout, slot));
                    out.push(ResidualOp::Pop);
                }
                Ok(Residual::OnStack(TypeFact::Object(typed)))
            }
            MirExprKind::Call { target, args, arity } => match target {
                crate::mir::MirCallTarget::HostLog => {
                    for arg in args {
                        let residual = self.emit_expr(arg, ctx, out)?;
                        self.materialize(residual, out)?;
                    }
                    // 副作用按源码序登记进账本（框架约束）。
                    self.effect_order += 1;
                    self.effects.record(self.effect_order, "console.log").map_err(SpecializeFailure::Framework)?;
                    out.push(ResidualOp::HostLog { arity: *arity });
                    Ok(Residual::OnStack(TypeFact::Unknown))
                }
                crate::mir::MirCallTarget::Named(index) => {
                    let known_args: Option<Vec<Value>> = args.iter().map(|arg| self.eval_known(arg, ctx).value().cloned()).collect();
                    let target_function = self.program.functions[*index].clone();
                    if let Some(known_args) = known_args {
                        if target_function.pure {
                            // 解释器分派在特化期结算（同一 MIR），从产物中消失。
                            if let Some(value) = self.inline_eval(*index, &known_args) {
                                let fact =
                                    if target_function.return_type.is_decided() { target_function.return_type.clone() } else { value_fact(&value) };
                                return Ok(Residual::Known(value, fact));
                            }
                        }
                    }
                    let expected = target_function.params.len();
                    for (position, arg) in args.iter().enumerate() {
                        let residual = self.emit_expr(arg, ctx, out)?;
                        self.materialize(residual, out)?;
                        if position >= expected {
                            // JS 仍求值多余实参，但被调函数按形参个数接收。
                            out.push(ResidualOp::Pop);
                        }
                    }
                    // JS 缺省实参为 undefined。
                    for _ in args.len()..expected {
                        out.push(ResidualOp::Const(ResidualConst::Undefined));
                    }
                    out.push_call(*index, expected as u32);
                    self.emit_call_exception_check(ctx, out);
                    Self::invalidate_known_locals(ctx);
                    Ok(Residual::OnStack(target_function.return_type.clone()))
                }
                crate::mir::MirCallTarget::Dynamic(callee) => {
                    // JS 先求值 callee 再求值实参；间接调用把闭包拆成
                    // `[args..., environment, code]`，故先把 callee 存入临时槽。
                    let callee_residual = self.emit_expr(callee, ctx, out)?;
                    let callee_slot = ctx.alloc_slot();
                    self.materialize(callee_residual, out)?;
                    out.push(ResidualOp::Store(callee_slot));
                    for arg in args {
                        let residual = self.emit_expr(arg, ctx, out)?;
                        self.materialize(residual, out)?;
                    }
                    out.push(ResidualOp::Load(callee_slot));
                    out.push(ResidualOp::ClosureEnvironment);
                    out.push(ResidualOp::Load(callee_slot));
                    out.push(ResidualOp::ClosureCode);
                    out.push(ResidualOp::CallIndirect { arity: *arity });
                    self.emit_call_exception_check(ctx, out);
                    Self::invalidate_known_locals(ctx);
                    Ok(Residual::OnStack(TypeFact::Unknown))
                }
            },
            MirExprKind::Function(index) => {
                let Some(environment) = ctx.environment else {
                    return Err(SpecializeFailure::Unsupported { construct: "函数表达式/闭包".to_string(), detail: "当前函数没有环境帧".to_string() });
                };
                out.push(ResidualOp::Load(environment.slot));
                out.push(ResidualOp::ClosureNew { function: *index });
                Ok(Residual::OnStack(TypeFact::Unknown))
            }
            MirExprKind::Unsupported(detail) => {
                Err(SpecializeFailure::Unsupported { construct: "表达式".to_string(), detail: detail.clone() })
            }
        }
    }

    fn emit_binary(&mut self, op: BinaryOp, left: &MirExpr, right: &MirExpr, ctx: &mut FnCtx, out: &mut EmitSink) -> Result<Residual, SpecializeFailure> {
        let left_known = self.eval_known(left, ctx);
        let right_known = self.eval_known(right, ctx);
        if let (Stage::Known(a), Stage::Known(b)) = (&left_known, &right_known) {
            let value = fold_binary(&op, a, b).ok_or_else(|| SpecializeFailure::Unsupported {
                construct: "已知二元运算".to_string(),
                detail: format!("{op:?}"),
            })?;
            return Ok(Residual::Known(value, TypeFact::Unknown));
        }
        let left_ty = self.fact_of(left, ctx);
        let right_ty = self.fact_of(right, ctx);
        use BinaryOp::*;
        match op {
            Add => {
                let result_ty = match (&left_ty, &right_ty) {
                    (TypeFact::String, TypeFact::Number) | (TypeFact::Number, TypeFact::String) | (TypeFact::String, TypeFact::String) => TypeFact::String,
                    (TypeFact::Number, TypeFact::Number) => TypeFact::Number,
                    _ => TypeFact::Unknown,
                };
                match (&left_ty, &right_ty) {
                    (TypeFact::Number, TypeFact::Number) => {
                        self.emit_operand(left, &left_known, ctx, out)?;
                        self.emit_operand(right, &right_known, ctx, out)?;
                        out.push(ResidualOp::NumAdd);
                    }
                    (TypeFact::String, TypeFact::Number) => {
                        self.emit_operand(left, &left_known, ctx, out)?;
                        self.emit_operand(right, &right_known, ctx, out)?;
                        out.push(ResidualOp::NumToText);
                        out.push(ResidualOp::StrConcat);
                    }
                    (TypeFact::Number, TypeFact::String) => {
                        self.emit_operand(left, &left_known, ctx, out)?;
                        out.push(ResidualOp::NumToText);
                        self.emit_operand(right, &right_known, ctx, out)?;
                        out.push(ResidualOp::StrConcat);
                    }
                    (TypeFact::String, TypeFact::String) => {
                        self.emit_operand(left, &left_known, ctx, out)?;
                        self.emit_operand(right, &right_known, ctx, out)?;
                        out.push(ResidualOp::StrConcat);
                    }
                    _ => {
                        // 类型不可判定：JS `+` 残差。
                        self.emit_operand(left, &left_known, ctx, out)?;
                        self.emit_operand(right, &right_known, ctx, out)?;
                        out.push(ResidualOp::DynamicAdd);
                    }
                }
                Ok(Residual::OnStack(result_ty))
            }
            Sub | Mul | Div => {
                if !(matches!(left_ty, TypeFact::Number) && matches!(right_ty, TypeFact::Number)) {
                    return Err(SpecializeFailure::Unsupported {
                        construct: format!("二元 `{op:?}`"),
                        detail: "两侧静态类型必须都是 number".to_string(),
                    });
                }
                self.emit_operand(left, &left_known, ctx, out)?;
                self.emit_operand(right, &right_known, ctx, out)?;
                out.push(match op { Sub => ResidualOp::NumSub, Mul => ResidualOp::NumMul, _ => ResidualOp::NumDiv });
                Ok(Residual::OnStack(TypeFact::Number))
            }
            StrictEq | StrictNeq => {
                let strategy = match (&left_ty, &right_ty) {
                    (TypeFact::String, TypeFact::String) => ResidualOp::StrEq,
                    (TypeFact::Number, TypeFact::Number) => ResidualOp::NumEq,
                    _ => ResidualOp::DynamicStrictEq,
                };
                self.emit_operand(left, &left_known, ctx, out)?;
                self.emit_operand(right, &right_known, ctx, out)?;
                out.push(strategy);
                if matches!(op, StrictNeq) {
                    out.push(ResidualOp::BoolNot);
                }
                Ok(Residual::OnStack(TypeFact::Boolean))
            }
            Eq | Neq => {
                self.emit_operand(left, &left_known, ctx, out)?;
                self.emit_operand(right, &right_known, ctx, out)?;
                out.push(ResidualOp::DynamicLooseEq);
                if matches!(op, Neq) {
                    out.push(ResidualOp::BoolNot);
                }
                Ok(Residual::OnStack(TypeFact::Boolean))
            }
            Lt | Lte | Gt | Gte => {
                if !(matches!(left_ty, TypeFact::Number) && matches!(right_ty, TypeFact::Number)) {
                    return Err(SpecializeFailure::Unsupported {
                        construct: format!("关系 `{op:?}`"),
                        detail: "两侧静态类型必须都是 number".to_string(),
                    });
                }
                self.emit_operand(left, &left_known, ctx, out)?;
                self.emit_operand(right, &right_known, ctx, out)?;
                out.push(match op { Lt => ResidualOp::NumLt, Lte => ResidualOp::NumLe, Gt => ResidualOp::NumGt, _ => ResidualOp::NumGe });
                Ok(Residual::OnStack(TypeFact::Boolean))
            }
            And | Or => {
                // 短路：值语义（返回操作数本身），残差经临时槽。
                let left_fact = self.fact_of(left, ctx);
                let tmp = ctx.alloc_slot();
                let left_residual = self.emit_expr(left, ctx, out)?;
                self.materialize(left_residual, out)?;
                out.push(ResidualOp::Store(tmp));
                out.push(ResidualOp::Load(tmp));
                if !matches!(left_fact, TypeFact::Boolean) {
                    out.push(ResidualOp::Truthy);
                }
                let end_label = ctx.alloc_label();
                out.push(if matches!(op, And) { ResidualOp::JumpIfFalse(end_label) } else { ResidualOp::JumpIfTrue(end_label) });
                let right_residual = self.emit_expr(right, ctx, out)?;
                self.materialize(right_residual, out)?;
                out.push(ResidualOp::Store(tmp));
                out.push(ResidualOp::Label(end_label));
                out.push(ResidualOp::Load(tmp));
                Ok(Residual::OnStack(merge_type(&left_fact, &self.fact_of(right, ctx))))
            }
            other => Err(SpecializeFailure::Unsupported { construct: "二元运算".to_string(), detail: format!("{other:?}") }),
        }
    }

    fn emit_operand(&mut self, expression: &MirExpr, known: &Stage<Value>, ctx: &mut FnCtx, out: &mut EmitSink) -> Result<(), SpecializeFailure> {
        match known {
            Stage::Known(value) => self.emit_known(value, out),
            Stage::Unknown => {
                let residual = self.emit_expr(expression, ctx, out)?;
                self.materialize(residual, out)
            }
        }
    }

    /// 特化期已知表达式求值：只接受字面量与已知绑定的纯组合。
    ///
    /// 任何一步都调用 `runtime::semantics`，与解释器、provider 同源。
    pub fn eval_known(&self, expression: &MirExpr, ctx: &FnCtx) -> Stage<Value> {
        if !matches!(expression.effect, EffectClass::Pure | EffectClass::IdentitySensitive) {
            return Stage::Unknown;
        }
        match &expression.kind {
            MirExprKind::Literal(literal) => Stage::Known(literal_to_value(literal)),
            MirExprKind::Binding(BindingRef::Local(slot)) => {
                match ctx.locals.get(slot).and_then(|(value, _)| value.clone()) {
                    Some(value) => Stage::Known(value),
                    None => Stage::Unknown,
                }
            }
            MirExprKind::Binding(BindingRef::Global(id)) => {
                match ctx.globals.get(id) {
                    Some((value, _)) => Stage::Known(value.clone()),
                    None => Stage::Unknown,
                }
            }
            MirExprKind::Binary { op, left, right } => {
                let left = match self.eval_known(left, ctx) {
                    Stage::Known(value) => value,
                    Stage::Unknown => return Stage::Unknown,
                };
                let right = match self.eval_known(right, ctx) {
                    Stage::Known(value) => value,
                    Stage::Unknown => return Stage::Unknown,
                };
                match fold_binary(op, &left, &right) {
                    Some(value) => Stage::Known(value),
                    None => Stage::Unknown,
                }
            }
            MirExprKind::Unary { op, operand } => {
                let value = match self.eval_known(operand, ctx) {
                    Stage::Known(value) => value,
                    Stage::Unknown => return Stage::Unknown,
                };
                match op {
                    UnaryOp::Not => Stage::Known(Value::Bool(!semantics::truthy(&value))),
                    UnaryOp::Neg => Stage::Known(Value::Number(-semantics::to_number(&value))),
                    UnaryOp::TypeOf => Stage::Known(Value::string(semantics::type_of(&value))),
                    UnaryOp::Void => Stage::Known(Value::Undefined),
                    _ => Stage::Unknown,
                }
            }
            MirExprKind::Conditional { test, then, else_ } => {
                match self.eval_known(test, ctx) {
                    Stage::Known(value) => {
                        if semantics::truthy(&value) {
                            self.eval_known(then, ctx)
                        }
                        else {
                            self.eval_known(else_, ctx)
                        }
                    }
                    Stage::Unknown => Stage::Unknown,
                }
            }
            _ => Stage::Unknown,
        }
    }

    /// 表达式在当前语境下的类型事实（语义裁决的输入）。
    fn fact_of(&self, expression: &MirExpr, ctx: &FnCtx) -> TypeFact {
        match &expression.kind {
            MirExprKind::Literal(literal) => value_fact(&literal_to_value(literal)),
            MirExprKind::Binding(BindingRef::Local(slot)) => ctx.locals.get(slot).map(|(_, fact)| fact.clone()).unwrap_or(TypeFact::Unknown),
            MirExprKind::Binding(BindingRef::Global(id)) => ctx
                .globals
                .get(id)
                .map(|(_, fact)| fact.clone())
                .or_else(|| ctx.global_facts.get(id).cloned())
                .unwrap_or(TypeFact::Unknown),
            MirExprKind::Binding(_) => TypeFact::Unknown,
            MirExprKind::Member { object, key } => match key.as_ref().and_then(|key| self.field_fact(object, key, ctx)) {
                Some(fact) => fact,
                None => TypeFact::Unknown,
            },
            MirExprKind::Binary { op, left, right } => {
                let left = self.fact_of(left, ctx);
                let right = self.fact_of(right, ctx);
                use BinaryOp::*;
                match op {
                    Add => match (&left, &right) {
                        (TypeFact::String, TypeFact::Number)
                        | (TypeFact::Number, TypeFact::String)
                        | (TypeFact::String, TypeFact::String) => TypeFact::String,
                        (TypeFact::Number, TypeFact::Number) => TypeFact::Number,
                        _ => TypeFact::Unknown,
                    },
                    Sub | Mul | Div | Mod => {
                        if matches!(left, TypeFact::Number) && matches!(right, TypeFact::Number) {
                            TypeFact::Number
                        }
                        else {
                            TypeFact::Unknown
                        }
                    }
                    StrictEq | StrictNeq | Eq | Neq | Lt | Lte | Gt | Gte => TypeFact::Boolean,
                    _ => TypeFact::Unknown,
                }
            }
            MirExprKind::Unary { op, operand } => match op {
                UnaryOp::Not => TypeFact::Boolean,
                UnaryOp::TypeOf => TypeFact::String,
                UnaryOp::Void => TypeFact::Unknown,
                UnaryOp::Neg => {
                    if matches!(self.fact_of(operand, ctx), TypeFact::Number) {
                        TypeFact::Number
                    }
                    else {
                        TypeFact::Unknown
                    }
                }
                _ => TypeFact::Unknown,
            },
            MirExprKind::Conditional { then, else_, .. } => {
                let then_fact = self.fact_of(then, ctx);
                let else_fact = self.fact_of(else_, ctx);
                merge_type(&then_fact, &else_fact)
            }
            MirExprKind::Assignment { value, .. } => self.fact_of(value, ctx),
            MirExprKind::Object { fields } => {
                TypeFact::Object(fields.iter().map(|(name, value)| (name.clone(), self.fact_of(value, ctx))).collect())
            }
            MirExprKind::Call { target, .. } => match target {
                crate::mir::MirCallTarget::Named(index) => self.program.functions[*index].return_type.clone(),
                _ => TypeFact::Unknown,
            },
            _ => TypeFact::Unknown,
        }
    }

    fn field_fact(&self, object: &MirExpr, key: &str, ctx: &FnCtx) -> Option<TypeFact> {
        match self.fact_of(object, ctx) {
            TypeFact::Object(fields) => fields.iter().find(|(name, _)| name == key).map(|(_, fact)| fact.clone()),
            _ => None,
        }
    }

    /// 分支内赋值使已知性保守失效。
    fn invalidate_assigned(&self, statements: &[MirStmt], ctx: &mut FnCtx) {
        for statement in statements {
            match statement {
                MirStmt::Declare { binding: BindingRef::Local(slot), .. } => {
                    if let Some(entry) = ctx.locals.get_mut(slot) {
                        entry.0 = None;
                    }
                }
                MirStmt::Expr(expression) => {
                    if let MirExprKind::Assignment { target: crate::mir::MirAssignTarget::Binding(BindingRef::Local(slot)), .. } = &expression.kind {
                        if let Some(entry) = ctx.locals.get_mut(slot) {
                            entry.0 = None;
                        }
                    }
                }
                MirStmt::Block(inner) => self.invalidate_assigned(inner, ctx),
                MirStmt::If { then, else_, .. } => {
                    self.invalidate_assigned(then, ctx);
                    self.invalidate_assigned(else_, ctx);
                }
                MirStmt::While { body, .. } | MirStmt::For { body, .. } => self.invalidate_assigned(body, ctx),
                MirStmt::Try { body, catch, finally } => {
                    self.invalidate_assigned(body, ctx);
                    if let Some(catch) = catch {
                        self.invalidate_assigned(&catch.body, ctx);
                    }
                    self.invalidate_assigned(finally, ctx);
                }
                _ => {}
            }
        }
    }

    /// Invalidate bindings written by an assignment expression and its RHS.
    fn invalidate_expression(&self, expression: &MirExpr, ctx: &mut FnCtx) {
        if let MirExprKind::Assignment { target: crate::mir::MirAssignTarget::Binding(BindingRef::Local(slot)), value, .. } = &expression.kind {
            if let Some(entry) = ctx.locals.get_mut(slot) {
                entry.0 = None;
            }
            self.invalidate_expression(value, ctx);
        }
    }

    /// 解释器分派结算：纯函数 + 全已知实参 → 特化期结果值。
    ///
    /// 这就是「解释器与特化从同一 MIR 分派」：内联求值直接复用 [`Interpreter`]
    /// 执行同一 MIR 程序，分派本身从产物中消失。
    fn inline_eval(&self, index: usize, args: &[Value]) -> Option<Value> {
        let mut interpreter = Interpreter::from_mir(self.program).ok()?;
        interpreter.call_exported(&self.program.functions[index].name, args).ok()
    }

    /// 登记对象布局（字段按名字排序冻结），返回布局下标。
    fn register_layout(&mut self, fields: &[(String, TypeFact)]) -> LayoutId {
        let mut names: Vec<String> = fields.iter().map(|(name, _)| name.clone()).collect();
        names.sort();
        names.dedup();
        if let Some(index) = self.layouts.iter().position(|existing| *existing == names) {
            return index as LayoutId;
        }
        self.layouts.push(names);
        (self.layouts.len() - 1) as LayoutId
    }

    /// 字段名 → 冻结槽位（按名字排序）。
    fn field_slot(&mut self, fields: &[(String, TypeFact)], key: &str) -> u32 {
        let layout = self.register_layout(fields);
        let names = &self.layouts[layout as usize];
        names.iter().position(|name| name == key).unwrap_or(0) as u32
    }
}

/// 运行时值 → 类型事实（标量；对象 / 数组 / 函数不可判定）。
fn value_fact(value: &Value) -> TypeFact {
    match value {
        Value::Number(_) => TypeFact::Number,
        Value::String(_) => TypeFact::String,
        Value::Bool(_) => TypeFact::Boolean,
        _ => TypeFact::Unknown,
    }
}

/// 已知二元折叠：任何一步都走 `runtime::semantics`。
fn fold_binary(op: &BinaryOp, left: &Value, right: &Value) -> Option<Value> {
    Some(match op {
        BinaryOp::Add => semantics::add(left, right),
        BinaryOp::Sub => Value::Number(semantics::to_number(left) - semantics::to_number(right)),
        BinaryOp::Mul => Value::Number(semantics::to_number(left) * semantics::to_number(right)),
        BinaryOp::Div => Value::Number(semantics::to_number(left) / semantics::to_number(right)),
        BinaryOp::Mod => Value::Number(semantics::to_number(left) % semantics::to_number(right)),
        BinaryOp::StrictEq => Value::Bool(semantics::strict_eq(left, right)),
        BinaryOp::StrictNeq => Value::Bool(!semantics::strict_eq(left, right)),
        BinaryOp::Eq => Value::Bool(semantics::loose_eq(left, right)),
        BinaryOp::Neq => Value::Bool(!semantics::loose_eq(left, right)),
        BinaryOp::And => {
            if semantics::truthy(left) { right.clone() } else { left.clone() }
        }
        BinaryOp::Or => {
            if semantics::truthy(left) { left.clone() } else { right.clone() }
        }
        BinaryOp::Lt | BinaryOp::Lte | BinaryOp::Gt | BinaryOp::Gte => {
            let a = number_order(left)?;
            let b = number_order(right)?;
            Value::Bool(match op {
                BinaryOp::Lt => a < b,
                BinaryOp::Lte => a <= b,
                BinaryOp::Gt => a > b,
                _ => a >= b,
            })
        }
        _ => return None,
    })
}

fn number_order(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) if !number.is_nan() => Some(*number),
        _ => None,
    }
}

/// 函数体是否创建闭包（函数表达式或嵌套函数声明）：需要在环境帧中运行。
fn statements_contain_closure(statements: &[MirStmt]) -> bool {
    statements.iter().any(|statement| match statement {
        MirStmt::Expr(expression) => expression_contains_closure(expression),
        MirStmt::Declare { init: Some(expression), .. } => expression_contains_closure(expression),
        MirStmt::Block(inner) => statements_contain_closure(inner),
        MirStmt::If { test, then, else_ } => expression_contains_closure(test) || statements_contain_closure(then) || statements_contain_closure(else_),
        MirStmt::While { test, body } => expression_contains_closure(test) || statements_contain_closure(body),
        MirStmt::For { init, test, update, body } => {
            init.as_deref().is_some_and(|statement| statements_contain_closure(std::slice::from_ref(statement)))
                || test.as_ref().is_some_and(expression_contains_closure)
                || update.as_ref().is_some_and(expression_contains_closure)
                || statements_contain_closure(body)
        }
        MirStmt::Return(Some(expression)) => expression_contains_closure(expression),
        MirStmt::Throw(expression) => expression_contains_closure(expression),
        MirStmt::Try { body, catch, finally } => {
            statements_contain_closure(body)
                || catch.as_ref().is_some_and(|catch| statements_contain_closure(&catch.body))
                || statements_contain_closure(finally)
        }
        MirStmt::FunctionDecl { binding: BindingRef::Local(_), .. } => true,
        MirStmt::Export { inner, .. } => statements_contain_closure(std::slice::from_ref(inner)),
        _ => false,
    })
}

fn expression_contains_closure(expression: &MirExpr) -> bool {
    match &expression.kind {
        MirExprKind::Function(_) => true,
        MirExprKind::Binary { left, right, .. } => expression_contains_closure(left) || expression_contains_closure(right),
        MirExprKind::Unary { operand, .. } => expression_contains_closure(operand),
        MirExprKind::Conditional { test, then, else_ } => {
            expression_contains_closure(test) || expression_contains_closure(then) || expression_contains_closure(else_)
        }
        MirExprKind::Assignment { target, value } => {
            let target_has = match target {
                crate::mir::MirAssignTarget::Member { object, .. } => expression_contains_closure(object),
                crate::mir::MirAssignTarget::Index { object, index } => expression_contains_closure(object) || expression_contains_closure(index),
                crate::mir::MirAssignTarget::Binding(_) => false,
            };
            target_has || expression_contains_closure(value)
        }
        MirExprKind::Member { object, .. } => expression_contains_closure(object),
        MirExprKind::Index { object, index } => expression_contains_closure(object) || expression_contains_closure(index),
        MirExprKind::Object { fields } => fields.iter().any(|(_, value)| expression_contains_closure(value)),
        MirExprKind::Array { elements } => elements.iter().any(expression_contains_closure),
        MirExprKind::Call { target, args, .. } => {
            let callee_has = match target {
                crate::mir::MirCallTarget::Dynamic(callee) => expression_contains_closure(callee),
                _ => false,
            };
            callee_has || args.iter().any(expression_contains_closure)
        }
        _ => false,
    }
}

/// 函数体语句的诊断描述。
fn describe_statement(statement: &MirStmt) -> String {
    match statement {
        MirStmt::FunctionDecl { .. } => "嵌套函数声明".to_string(),
        MirStmt::TypeDecl => "类型声明".to_string(),
        MirStmt::OpaqueDecl(detail) => detail.clone(),
        MirStmt::Export { .. } => "export 包装".to_string(),
        other => format!("{other:?}"),
    }
}
