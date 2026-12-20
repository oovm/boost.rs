//! Python 部分求值 / 特化（Futamura 第一投影）。
//!
//! 本模块把 Python 私有 MIR 特化为 Python 私有残差 IR：
//! - 任意精度整数、地板除法、字符串等已知常量在特化期按 Python 语义折叠；
//! - 未知形参参与的运算、分支与循环原样残差，绝不以样例输入预执行；
//! - 已知条件按 `compiler.specialize` 的分支残差合同消去未选分支；
//! - `print` 必须按源码序残差并登记副作用账本，特化期不得偷跑；
//! - 列表、类、异常、`for`、未知调用等尚未具备特化合同的构造结构化失败闭合。

use std::collections::{BTreeSet, HashMap};

use compiler_specialize::{SideEffectLedger, SpecializeError, Stage, branch_residual_shape, check_branch_residual};

use crate::compiler::hir::{HirBinaryOp, HirBoolOp, HirUnaryOp};
use crate::compiler::mir::{MirExpr, MirFunction, MirProgram, MirStmt, MirTarget};
use crate::compiler::residual::{
    ResidualClass, ResidualConst, ResidualExcept, ResidualExpr, ResidualFunction, ResidualProgram, ResidualStmt,
};
use crate::compiler::runtime::{
    PythonError, PythonValue, apply_binary, apply_builtin, apply_unary, compare, compile_mir, is_builtin_name, is_exception_name,
};

/// 特化失败：结构化点名缺项，不做猜测回退。
#[derive(Debug, Clone, PartialEq)]
pub enum SpecializeFailure {
    /// 构造不在当前特化子集内。
    Unsupported {
        /// 构造类别。
        construct: String,
        /// 确切缺项。
        detail: String,
    },
    /// 框架约束违约。
    Framework(SpecializeError),
    /// 已知常量求值失败（Python 运行期错误）。
    Evaluation(PythonError),
}

impl std::fmt::Display for SpecializeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported { construct, detail } => write!(formatter, "Python 特化不支持 `{construct}`: {detail}"),
            Self::Framework(error) => write!(formatter, "特化框架约束违约: {error}"),
            Self::Evaluation(error) => write!(formatter, "特化期已知常量求值失败: {error}"),
        }
    }
}

impl std::error::Error for SpecializeFailure {}

impl From<SpecializeError> for SpecializeFailure {
    fn from(error: SpecializeError) -> Self {
        Self::Framework(error)
    }
}

impl From<PythonError> for SpecializeFailure {
    fn from(error: PythonError) -> Self {
        Self::Evaluation(error)
    }
}

/// 源码 → HIR → MIR → 残差程序。
pub fn specialize_source(source: &str) -> Result<ResidualProgram, SpecializeFailure> {
    let program = compile_mir(source)?;
    specialize_program(&program)
}

/// 私有 MIR → 残差程序。
pub(crate) fn specialize_program(program: &MirProgram) -> Result<ResidualProgram, SpecializeFailure> {
    if !program.top_level.is_empty() {
        return Err(SpecializeFailure::Unsupported {
            construct: "top-level statement".to_string(),
            detail: format!("顶层可执行语句（{} 条）尚未进入当前特化子集", program.top_level.len()),
        });
    }
    let class_names: BTreeSet<String> = program.classes.iter().map(|class| class.name.clone()).collect();
    let function_arities: HashMap<String, usize> =
        program.functions.iter().map(|function| (function.name.clone(), function.params.len())).collect();
    let mut specializer = Specializer { effects: SideEffectLedger::new(), effect_order: 0, loop_depth: 0, class_names, function_arities };
    let mut functions = Vec::with_capacity(program.functions.len());
    for function in &program.functions {
        functions.push(specializer.specialize_function(function)?);
    }
    let mut classes = Vec::with_capacity(program.classes.len());
    for class in &program.classes {
        let mut methods = Vec::with_capacity(class.methods.len());
        for method in &class.methods {
            methods.push(specializer.specialize_function(method)?);
        }
        classes.push(ResidualClass { name: class.name.clone(), methods });
    }
    Ok(ResidualProgram {
        functions,
        classes,
        effects: specializer.effects.entries().iter().map(|entry| entry.identity.clone()).collect(),
    })
}

struct Specializer {
    effects: SideEffectLedger,
    effect_order: u64,
    loop_depth: u32,
    class_names: BTreeSet<String>,
    /// 模块内用户函数名 → 形参个数。
    function_arities: HashMap<String, usize>,
}

type Env = HashMap<String, Option<PythonValue>>;

enum ExprOutcome {
    Known(PythonValue),
    Residual(ResidualExpr),
}

impl Specializer {
    fn record_effect(&mut self, identity: String) -> Result<(), SpecializeFailure> {
        self.effect_order += 1;
        self.effects.record(self.effect_order, identity)?;
        Ok(())
    }

    fn specialize_function(&mut self, function: &MirFunction) -> Result<ResidualFunction, SpecializeFailure> {
        let mut env: Env = HashMap::new();
        for param in &function.params {
            env.insert(param.clone(), None);
        }
        let mut body = Vec::new();
        self.lower_statements(&function.body, &mut env, &mut body)?;
        Ok(ResidualFunction { name: function.name.clone(), params: function.params.clone(), arity: function.params.len(), body })
    }

    fn lower_statements(&mut self, statements: &[MirStmt], env: &mut Env, out: &mut Vec<ResidualStmt>) -> Result<(), SpecializeFailure> {
        for statement in statements {
            self.lower_statement(statement, env, out)?;
        }
        Ok(())
    }

    fn lower_statement(&mut self, statement: &MirStmt, env: &mut Env, out: &mut Vec<ResidualStmt>) -> Result<(), SpecializeFailure> {
        match statement {
            MirStmt::Expr(expression) => {
                if let MirExpr::Call { callee, args } = expression
                    && matches!(callee.as_ref(), MirExpr::Name(name) if name == "print")
                {
                    let mut residual_args = Vec::with_capacity(args.len());
                    for arg in args {
                        let outcome = self.lower_expr(arg, env)?;
                        residual_args.push(residual_expr(&outcome)?);
                    }
                    out.push(ResidualStmt::Print(residual_args));
                    self.record_effect(format!("print:{}", args.len()))?;
                    return Ok(());
                }
                match self.lower_expr(expression, env)? {
                    ExprOutcome::Known(_) => {}
                    ExprOutcome::Residual(expr) => out.push(ResidualStmt::Expr(expr)),
                }
                Ok(())
            }
            MirStmt::Assign { target, value } => match target {
                MirTarget::Name(name) => {
                    let outcome = self.lower_expr(value, env)?;
                    self.assign_name(name, outcome, env, out)
                }
                MirTarget::Subscript { value: container_expr, index: index_expr } => {
                    let value = self.lower_expr(value, env)?;
                    let container = self.lower_expr(container_expr, env)?;
                    let index = self.lower_expr(index_expr, env)?;
                    out.push(ResidualStmt::SubscriptAssign {
                        value: residual_expr(&value)?,
                        container: residual_expr(&container)?,
                        index: residual_expr(&index)?,
                    });
                    Ok(())
                }
                MirTarget::Attribute { value: object_expr, attr } => {
                    let value = self.lower_expr(value, env)?;
                    let object = self.lower_expr(object_expr, env)?;
                    out.push(ResidualStmt::AttributeAssign {
                        value: residual_expr(&value)?,
                        object: residual_expr(&object)?,
                        attr: attr.clone(),
                    });
                    Ok(())
                }
            },
            MirStmt::AugAssign { target, op, value } => {
                let MirTarget::Name(name) = target else {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "augmented assignment target".to_string(),
                        detail: "属性/下标增强赋值尚未进入当前特化子集".to_string(),
                    });
                };
                let current = match env.get(name) {
                    Some(Some(value)) => ExprOutcome::Known(value.clone()),
                    Some(None) => ExprOutcome::Residual(ResidualExpr::Load(name.clone())),
                    None => {
                        return Err(SpecializeFailure::Unsupported {
                            construct: "augmented assignment".to_string(),
                            detail: format!("局部 `{name}` 未在特化环境绑定"),
                        })
                    }
                };
                let right = self.lower_expr(value, env)?;
                let combined = combine_binary(*op, current, right)?;
                self.assign_name(name, combined, env, out)
            }
            MirStmt::Return(expression) => {
                let residual = match expression {
                    Some(expression) => {
                        let outcome = self.lower_expr(expression, env)?;
                        Some(residual_expr(&outcome)?)
                    }
                    None => None,
                };
                out.push(ResidualStmt::Return(residual));
                Ok(())
            }
            MirStmt::If { test, body, orelse } => self.lower_if(test, body, orelse, env, out),
            MirStmt::While { test, body } => self.lower_while(test, body, env, out),
            MirStmt::Pass => Ok(()),
            MirStmt::For { target, iter, body } => {
                let MirTarget::Name(target_name) = target else {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "for target".to_string(),
                        detail: "迭代变量必须是局部名，属性/下标目标尚未进入当前特化子集".to_string(),
                    });
                };
                let iter_outcome = self.lower_expr(iter, env)?;
                let iter_residual = residual_expr(&iter_outcome)?;
                let mut assigned = BTreeSet::new();
                assigned.insert(target_name.clone());
                collect_assigned(body, &mut assigned);
                let mut loop_env = env.clone();
                for name in assigned {
                    loop_env.insert(name, None);
                }
                self.loop_depth += 1;
                let mut body_out = Vec::new();
                let lowered = self.lower_statements(body, &mut loop_env, &mut body_out);
                self.loop_depth -= 1;
                lowered?;
                out.push(ResidualStmt::For { target: target_name.clone(), iter: iter_residual, body: body_out });
                *env = loop_env;
                Ok(())
            }
            MirStmt::Try { body, handlers, orelse, finalbody } => {
                let mut assigned = BTreeSet::new();
                collect_assigned(body, &mut assigned);
                collect_assigned(orelse, &mut assigned);
                collect_assigned(finalbody, &mut assigned);
                for handler in handlers {
                    collect_assigned(&handler.body, &mut assigned);
                    if let Some(name) = &handler.name {
                        assigned.insert(name.clone());
                    }
                }
                let mut body_env = env.clone();
                let mut body_out = Vec::new();
                self.lower_statements(body, &mut body_env, &mut body_out)?;
                let mut handler_out = Vec::with_capacity(handlers.len());
                for handler in handlers {
                    let type_name = match &handler.type_expr {
                        None => None,
                        Some(MirExpr::Name(name)) if is_exception_name(name) => Some(name.clone()),
                        Some(other) => {
                            return Err(SpecializeFailure::Unsupported {
                                construct: "except type".to_string(),
                                detail: format!("异常处理器类型表达式 `{other:?}` 尚未进入当前特化子集"),
                            });
                        }
                    };
                    let mut handler_env = env.clone();
                    for name in &assigned {
                        handler_env.insert(name.clone(), None);
                    }
                    if let Some(name) = &handler.name {
                        handler_env.insert(name.clone(), None);
                    }
                    let mut handler_body = Vec::new();
                    self.lower_statements(&handler.body, &mut handler_env, &mut handler_body)?;
                    handler_out.push(ResidualExcept { type_name, name: handler.name.clone(), body: handler_body });
                }
                let mut orelse_env = body_env.clone();
                let mut orelse_out = Vec::new();
                self.lower_statements(orelse, &mut orelse_env, &mut orelse_out)?;
                let mut final_env = env.clone();
                for name in &assigned {
                    final_env.insert(name.clone(), None);
                }
                let mut final_out = Vec::new();
                self.lower_statements(finalbody, &mut final_env, &mut final_out)?;
                for name in assigned {
                    env.insert(name, None);
                }
                out.push(ResidualStmt::Try {
                    body: body_out,
                    handlers: handler_out,
                    orelse: orelse_out,
                    finalbody: final_out,
                });
                Ok(())
            }
            MirStmt::Raise(expression) => {
                let residual = match expression {
                    Some(expression) => {
                        let outcome = self.lower_expr(expression, env)?;
                        Some(residual_expr(&outcome)?)
                    }
                    None => None,
                };
                out.push(ResidualStmt::Raise(residual));
                Ok(())
            }
            MirStmt::Break => {
                if self.loop_depth == 0 {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "break".to_string(),
                        detail: "break 不在循环内".to_string(),
                    });
                }
                out.push(ResidualStmt::Break);
                Ok(())
            }
            MirStmt::Continue => {
                if self.loop_depth == 0 {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "continue".to_string(),
                        detail: "continue 不在循环内".to_string(),
                    });
                }
                out.push(ResidualStmt::Continue);
                Ok(())
            }
        }
    }

    fn assign_name(&self, name: &str, outcome: ExprOutcome, env: &mut Env, out: &mut Vec<ResidualStmt>) -> Result<(), SpecializeFailure> {
        match outcome {
            ExprOutcome::Known(value) => {
                let constant = const_from_value(&value)?;
                out.push(ResidualStmt::Assign { name: name.to_string(), value: ResidualExpr::Const(constant) });
                env.insert(name.to_string(), Some(value));
            }
            ExprOutcome::Residual(expr) => {
                out.push(ResidualStmt::Assign { name: name.to_string(), value: expr });
                env.insert(name.to_string(), None);
            }
        }
        Ok(())
    }

    fn lower_if(&mut self, test: &MirExpr, body: &[MirStmt], orelse: &[MirStmt], env: &mut Env, out: &mut Vec<ResidualStmt>) -> Result<(), SpecializeFailure> {
        let test_outcome = self.lower_expr(test, env)?;
        let condition: Stage<bool> = match &test_outcome {
            ExprOutcome::Known(value) => Stage::Known(value.truthy()),
            ExprOutcome::Residual(_) => Stage::Unknown,
        };
        let shape = branch_residual_shape(&condition);
        match shape {
            compiler_specialize::BranchResidual::ThenOnly => {
                check_branch_residual(shape, true, false)?;
                self.lower_statements(body, env, out)
            }
            compiler_specialize::BranchResidual::ElseOnly => {
                check_branch_residual(shape, false, true)?;
                self.lower_statements(orelse, env, out)
            }
            compiler_specialize::BranchResidual::Both => {
                check_branch_residual(shape, true, true)?;
                let ExprOutcome::Residual(test_expr) = test_outcome else {
                    unreachable!("未知条件必有残差测试表达式");
                };
                let before = env.clone();
                let mut then_env = env.clone();
                let mut then_body = Vec::new();
                self.lower_statements(body, &mut then_env, &mut then_body)?;
                let mut else_env = env.clone();
                let mut else_body = Vec::new();
                self.lower_statements(orelse, &mut else_env, &mut else_body)?;
                *env = merge_branches(&before, &then_env, &else_env);
                out.push(ResidualStmt::If { test: test_expr, body: then_body, orelse: else_body });
                Ok(())
            }
        }
    }

    fn lower_while(&mut self, test: &MirExpr, body: &[MirStmt], env: &mut Env, out: &mut Vec<ResidualStmt>) -> Result<(), SpecializeFailure> {
        let mut assigned = BTreeSet::new();
        collect_assigned(body, &mut assigned);
        let mut loop_env = env.clone();
        for name in assigned {
            loop_env.insert(name, None);
        }
        let test_outcome = self.lower_expr(test, &loop_env)?;
        match test_outcome {
            ExprOutcome::Known(value) => {
                if !value.truthy() {
                    return Ok(());
                }
                return Err(SpecializeFailure::Unsupported {
                    construct: "while".to_string(),
                    detail: "静态为真的循环不在当前特化子集".to_string(),
                });
            }
            ExprOutcome::Residual(test_expr) => {
                let mut body_out = Vec::new();
                self.loop_depth += 1;
                let lowered = self.lower_statements(body, &mut loop_env, &mut body_out);
                self.loop_depth -= 1;
                lowered?;
                out.push(ResidualStmt::While { test: test_expr, body: body_out });
                *env = loop_env;
                Ok(())
            }
        }
    }

    fn lower_expr(&mut self, expression: &MirExpr, env: &Env) -> Result<ExprOutcome, SpecializeFailure> {
        match expression {
            MirExpr::Int(value) => Ok(ExprOutcome::Known(PythonValue::Int(value.clone()))),
            MirExpr::Float(value) => Ok(ExprOutcome::Known(PythonValue::Float(*value))),
            MirExpr::Str(value) => Ok(ExprOutcome::Known(PythonValue::Str(value.clone()))),
            MirExpr::Bool(value) => Ok(ExprOutcome::Known(PythonValue::Bool(*value))),
            MirExpr::None => Ok(ExprOutcome::Known(PythonValue::None)),
            MirExpr::Name(name) => match env.get(name) {
                Some(Some(value)) => Ok(ExprOutcome::Known(value.clone())),
                Some(None) => Ok(ExprOutcome::Residual(ResidualExpr::Load(name.clone()))),
                None if is_exception_name(name) => {
                    Ok(ExprOutcome::Residual(ResidualExpr::ExceptionType(name.clone())))
                }
                None => Err(SpecializeFailure::Unsupported {
                    construct: "identifier".to_string(),
                    detail: format!("名称 `{name}` 未在特化环境绑定"),
                }),
            },
            MirExpr::Binary { op, left, right } => {
                let left = self.lower_expr(left, env)?;
                let right = self.lower_expr(right, env)?;
                combine_binary(*op, left, right)
            }
            MirExpr::Unary { op, operand } => {
                let operand = self.lower_expr(operand, env)?;
                combine_unary(*op, operand)
            }
            MirExpr::BoolOp { op, values } => self.lower_bool_op(*op, values, env),
            MirExpr::Compare { left, ops, comparators } => {
                let left_outcome = self.lower_expr(left, env)?;
                let comparator_outcomes =
                    comparators.iter().map(|comparator| self.lower_expr(comparator, env)).collect::<Result<Vec<_>, _>>()?;
                let all_known = matches!(left_outcome, ExprOutcome::Known(_))
                    && comparator_outcomes.iter().all(|outcome| matches!(outcome, ExprOutcome::Known(_)));
                if all_known {
                    let mut previous = match left_outcome {
                        ExprOutcome::Known(value) => value,
                        ExprOutcome::Residual(_) => unreachable!(),
                    };
                    for (op, outcome) in ops.iter().zip(comparator_outcomes) {
                        let ExprOutcome::Known(right) = outcome else {
                            unreachable!();
                        };
                        if !compare(*op, &previous, &right)? {
                            return Ok(ExprOutcome::Known(PythonValue::Bool(false)));
                        }
                        previous = right;
                    }
                    Ok(ExprOutcome::Known(PythonValue::Bool(true)))
                }
                else {
                    let left = residual_expr(&left_outcome)?;
                    let comparators = comparator_outcomes
                        .iter()
                        .map(residual_expr)
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(ExprOutcome::Residual(ResidualExpr::Compare {
                        left: Box::new(left),
                        ops: ops.clone(),
                        comparators,
                    }))
                }
            }
            MirExpr::Call { callee, args } => self.lower_call(callee, args, env),
            MirExpr::Attribute { value, attr } => {
                let value = self.lower_expr(value, env)?;
                Ok(ExprOutcome::Residual(ResidualExpr::Attribute {
                    value: Box::new(residual_expr(&value)?),
                    attr: attr.clone(),
                }))
            }
            MirExpr::Subscript { value, index } => {
                let value = self.lower_expr(value, env)?;
                let index = self.lower_expr(index, env)?;
                Ok(ExprOutcome::Residual(ResidualExpr::Subscript {
                    value: Box::new(residual_expr(&value)?),
                    index: Box::new(residual_expr(&index)?),
                }))
            }
            MirExpr::SliceSubscript { value, lower, upper, step } => {
                let value = self.lower_expr(value, env)?;
                let lower = match lower {
                    Some(bound) => Some(Box::new(residual_expr(&self.lower_expr(bound, env)?)?)),
                    None => None,
                };
                let upper = match upper {
                    Some(bound) => Some(Box::new(residual_expr(&self.lower_expr(bound, env)?)?)),
                    None => None,
                };
                let step = match step {
                    Some(bound) => Some(Box::new(residual_expr(&self.lower_expr(bound, env)?)?)),
                    None => None,
                };
                Ok(ExprOutcome::Residual(ResidualExpr::SliceSubscript {
                    value: Box::new(residual_expr(&value)?),
                    lower,
                    upper,
                    step,
                }))
            }
            MirExpr::List(elements) => {
                let mut residual_elements = Vec::with_capacity(elements.len());
                for element in elements {
                    let outcome = self.lower_expr(element, env)?;
                    residual_elements.push(residual_expr(&outcome)?);
                }
                Ok(ExprOutcome::Residual(ResidualExpr::List(residual_elements)))
            }
        }
    }

    fn lower_call(&mut self, callee: &MirExpr, args: &[MirExpr], env: &Env) -> Result<ExprOutcome, SpecializeFailure> {
        match callee {
            MirExpr::Name(name) if self.class_names.contains(name) => {
                let mut residual_args = Vec::with_capacity(args.len());
                for arg in args {
                    let outcome = self.lower_expr(arg, env)?;
                    residual_args.push(residual_expr(&outcome)?);
                }
                Ok(ExprOutcome::Residual(ResidualExpr::Construct { class: name.clone(), args: residual_args }))
            }
            MirExpr::Name(name) if is_exception_name(name) => {
                let mut residual_args = Vec::with_capacity(args.len());
                for arg in args {
                    let outcome = self.lower_expr(arg, env)?;
                    residual_args.push(residual_expr(&outcome)?);
                }
                Ok(ExprOutcome::Residual(ResidualExpr::Exception { kind: name.clone(), args: residual_args }))
            }
            MirExpr::Name(name) if is_builtin_name(name) => {
                let arity_ok = match name.as_str() {
                    "len" | "abs" => args.len() == 1,
                    "bool" | "int" | "str" => args.len() <= 1,
                    "min" | "max" => args.len() >= 2,
                    "range" => true,
                    _ => false,
                };
                if !arity_ok {
                    let detail = match name.as_str() {
                        "len" | "abs" => format!("{name} 期望 1 个实参"),
                        "bool" | "int" | "str" => format!("{name} 期望 0 或 1 个实参"),
                        "min" | "max" => format!("{name} 当前仅支持至少 2 个标量实参"),
                        _ => format!("{name} 实参个数不在当前子集"),
                    };
                    return Err(SpecializeFailure::Unsupported { construct: "call".to_string(), detail });
                }
                if name == "range" {
                    let mut residual_args = Vec::with_capacity(args.len());
                    for arg in args {
                        let outcome = self.lower_expr(arg, env)?;
                        residual_args.push(residual_expr(&outcome)?);
                    }
                    return Ok(ExprOutcome::Residual(ResidualExpr::Builtin { name: name.clone(), args: residual_args }));
                }
                let mut outcomes = Vec::with_capacity(args.len());
                for arg in args {
                    outcomes.push(self.lower_expr(arg, env)?);
                }
                if outcomes.iter().all(|outcome| matches!(outcome, ExprOutcome::Known(_))) {
                    let values = outcomes
                        .into_iter()
                        .map(|outcome| match outcome {
                            ExprOutcome::Known(value) => value,
                            ExprOutcome::Residual(_) => unreachable!("全部实参已知"),
                        })
                        .collect::<Vec<_>>();
                    match apply_builtin(name, values).expect("内建名已匹配") {
                        Ok(value) => return Ok(ExprOutcome::Known(value)),
                        Err(error) => return Err(SpecializeFailure::Evaluation(error)),
                    }
                }
                let residual_args = outcomes.iter().map(residual_expr).collect::<Result<Vec<_>, _>>()?;
                Ok(ExprOutcome::Residual(ResidualExpr::Builtin { name: name.clone(), args: residual_args }))
            }
            MirExpr::Attribute { value: receiver, attr } => {
                let receiver = self.lower_expr(receiver, env)?;
                let mut residual_args = Vec::with_capacity(args.len());
                for arg in args {
                    let outcome = self.lower_expr(arg, env)?;
                    residual_args.push(residual_expr(&outcome)?);
                }
                Ok(ExprOutcome::Residual(ResidualExpr::MethodCall {
                    receiver: Box::new(residual_expr(&receiver)?),
                    method: attr.clone(),
                    args: residual_args,
                }))
            }
            MirExpr::Name(name) if name == "print" => Err(SpecializeFailure::Unsupported {
                construct: "call".to_string(),
                detail: "print 仅支持表达式语句位置".to_string(),
            }),
            MirExpr::Name(name) if self.function_arities.contains_key(name) => {
                let arity = self.function_arities[name];
                if args.len() != arity {
                    return Err(SpecializeFailure::Unsupported {
                        construct: "call".to_string(),
                        detail: format!("函数 `{name}` 期望 {arity} 个实参，得到 {}", args.len()),
                    });
                }
                let mut residual_args = Vec::with_capacity(args.len());
                for arg in args {
                    let outcome = self.lower_expr(arg, env)?;
                    residual_args.push(residual_expr(&outcome)?);
                }
                Ok(ExprOutcome::Residual(ResidualExpr::Call { function: name.clone(), args: residual_args }))
            }
            _ => Err(SpecializeFailure::Unsupported {
                construct: "call".to_string(),
                detail: "类/未知调用尚未进入当前特化子集".to_string(),
            }),
        }
    }

    fn lower_bool_op(&mut self, op: HirBoolOp, values: &[MirExpr], env: &Env) -> Result<ExprOutcome, SpecializeFailure> {
        let mut residualized: Vec<ResidualExpr> = Vec::new();
        let mut unknown = false;
        let mut last_known = PythonValue::None;
        for value in values {
            let outcome = self.lower_expr(value, env)?;
            if unknown {
                residualized.push(residual_expr(&outcome)?);
                continue;
            }
            match outcome {
                ExprOutcome::Known(value) => {
                    let stops = match op {
                        HirBoolOp::And => !value.truthy(),
                        HirBoolOp::Or => value.truthy(),
                    };
                    if stops {
                        return Ok(ExprOutcome::Known(value));
                    }
                    residualized.push(ResidualExpr::Const(const_from_value(&value)?));
                    last_known = value;
                }
                ExprOutcome::Residual(expr) => {
                    unknown = true;
                    residualized.push(expr);
                }
            }
        }
        if unknown {
            Ok(ExprOutcome::Residual(ResidualExpr::BoolOp { op, values: residualized }))
        }
        else {
            Ok(ExprOutcome::Known(last_known))
        }
    }
}

fn combine_binary(op: HirBinaryOp, left: ExprOutcome, right: ExprOutcome) -> Result<ExprOutcome, SpecializeFailure> {
    match (left, right) {
        (ExprOutcome::Known(left), ExprOutcome::Known(right)) => {
            Ok(ExprOutcome::Known(apply_binary(op, left, right)?))
        }
        (left, right) => Ok(ExprOutcome::Residual(ResidualExpr::Binary {
            op,
            left: Box::new(residual_expr(&left)?),
            right: Box::new(residual_expr(&right)?),
        })),
    }
}

fn combine_unary(op: HirUnaryOp, operand: ExprOutcome) -> Result<ExprOutcome, SpecializeFailure> {
    match operand {
        ExprOutcome::Known(value) => Ok(ExprOutcome::Known(apply_unary(op, value)?)),
        ExprOutcome::Residual(operand) => {
            Ok(ExprOutcome::Residual(ResidualExpr::Unary { op, operand: Box::new(operand) }))
        }
    }
}

fn residual_expr(outcome: &ExprOutcome) -> Result<ResidualExpr, SpecializeFailure> {
    match outcome {
        ExprOutcome::Known(value) => Ok(ResidualExpr::Const(const_from_value(value)?)),
        ExprOutcome::Residual(expr) => Ok(expr.clone()),
    }
}

fn const_from_value(value: &PythonValue) -> Result<ResidualConst, SpecializeFailure> {
    match value {
        PythonValue::None => Ok(ResidualConst::None),
        PythonValue::Bool(flag) => Ok(ResidualConst::Bool(*flag)),
        PythonValue::Int(value) => Ok(ResidualConst::Int(value.clone())),
        PythonValue::Float(value) => Ok(ResidualConst::Float(*value)),
        PythonValue::Str(value) => Ok(ResidualConst::Str(value.clone())),
        other => Err(SpecializeFailure::Unsupported {
            construct: "constant".to_string(),
            detail: format!("非标量值 `{}` 不能进入残差常量", other.repr()),
        }),
    }
}

fn merge_branches(before: &Env, then_env: &Env, else_env: &Env) -> Env {
    let mut merged = before.clone();
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(then_env.keys());
    keys.extend(else_env.keys());
    for key in keys {
        let value = match (then_env.get(key), else_env.get(key)) {
            (Some(Some(left)), Some(Some(right))) if left == right => Some(Some(left.clone())),
            _ => Some(None),
        };
        merged.insert(key.clone(), value.unwrap_or(None));
    }
    merged
}

fn collect_assigned(statements: &[MirStmt], assigned: &mut BTreeSet<String>) {
    for statement in statements {
        match statement {
            MirStmt::Assign { target: MirTarget::Name(name), .. } | MirStmt::AugAssign { target: MirTarget::Name(name), .. } => {
                assigned.insert(name.clone());
            }
            MirStmt::If { body, orelse, .. } => {
                collect_assigned(body, assigned);
                collect_assigned(orelse, assigned);
            }
            MirStmt::While { body, .. } => collect_assigned(body, assigned),
            MirStmt::Try { body, handlers, orelse, finalbody } => {
                collect_assigned(body, assigned);
                for handler in handlers {
                    collect_assigned(&handler.body, assigned);
                }
                collect_assigned(orelse, assigned);
                collect_assigned(finalbody, assigned);
            }
            MirStmt::For { target: MirTarget::Name(name), body, .. } => {
                assigned.insert(name.clone());
                collect_assigned(body, assigned);
            }
            _ => {}
        }
    }
}
