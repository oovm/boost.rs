//! Python 语言私有 MIR。
//!
//! MIR 保留 Python 语义（引用列表、任意精度整数、真值与操作数返回），
//! 但显式区分顶层语句、函数与目标写入，供后续解释器/特化/目标适配消费。

use crate::compiler::hir::{
    HirBinaryOp, HirBoolOp, HirClass, HirCompareOp, HirExpr, HirFunction, HirProgram, HirStmt, HirTarget, HirUnaryOp,
};

/// MIR 模块。
#[derive(Debug, Clone, Default)]
pub(crate) struct MirProgram {
    /// 函数定义。
    pub(crate) functions: Vec<MirFunction>,
    /// 类定义。
    pub(crate) classes: Vec<MirClass>,
    /// 顶层语句。
    pub(crate) top_level: Vec<MirStmt>,
}

/// MIR 类定义。
#[derive(Debug, Clone)]
pub(crate) struct MirClass {
    /// 类名。
    pub(crate) name: String,
    /// 方法。
    pub(crate) methods: Vec<MirFunction>,
}

/// MIR 函数。
#[derive(Debug, Clone)]
pub(crate) struct MirFunction {
    /// 函数名。
    pub(crate) name: String,
    /// 形参名。
    pub(crate) params: Vec<String>,
    /// 函数体。
    pub(crate) body: Vec<MirStmt>,
}

/// MIR 赋值目标。
#[derive(Debug, Clone)]
pub(crate) enum MirTarget {
    /// 名称写入。
    Name(String),
    /// 动态属性写入。
    Attribute {
        /// 对象。
        value: Box<MirExpr>,
        /// 属性名。
        attr: String,
    },
    /// 下标写入。
    Subscript {
        /// 容器。
        value: Box<MirExpr>,
        /// 下标。
        index: Box<MirExpr>,
    },
}

/// MIR 表达式。
#[derive(Debug, Clone)]
pub(crate) enum MirExpr {
    /// 任意精度整数。
    Int(boost_math::numeric::bigint::BigInteger),
    /// 浮点。
    Float(f64),
    /// 字符串。
    Str(String),
    /// 布尔。
    Bool(bool),
    /// None。
    None,
    /// 名称读取。
    Name(String),
    /// 二元运算。
    Binary {
        /// 运算符。
        op: HirBinaryOp,
        /// 左操作数。
        left: Box<MirExpr>,
        /// 右操作数。
        right: Box<MirExpr>,
    },
    /// 一元运算。
    Unary {
        /// 运算符。
        op: HirUnaryOp,
        /// 操作数。
        operand: Box<MirExpr>,
    },
    /// 布尔运算。
    BoolOp {
        /// 运算符。
        op: HirBoolOp,
        /// 操作数。
        values: Vec<MirExpr>,
    },
    /// 比较链。
    Compare {
        /// 左操作数。
        left: Box<MirExpr>,
        /// 运算符序列。
        ops: Vec<HirCompareOp>,
        /// 右操作数序列。
        comparators: Vec<MirExpr>,
    },
    /// 调用。
    Call {
        /// 被调表达式。
        callee: Box<MirExpr>,
        /// 实参。
        args: Vec<MirExpr>,
    },
    /// 属性访问。
    Attribute {
        /// 接收者。
        value: Box<MirExpr>,
        /// 属性名。
        attr: String,
    },
    /// 下标访问。
    Subscript {
        /// 容器。
        value: Box<MirExpr>,
        /// 下标。
        index: Box<MirExpr>,
    },
    /// 切片访问（`value[lower:upper:step]`），返回新容器。
    SliceSubscript {
        /// 容器。
        value: Box<MirExpr>,
        /// 起始（含），省略为 `None`。
        lower: Option<Box<MirExpr>>,
        /// 结束（不含），省略为 `None`。
        upper: Option<Box<MirExpr>>,
        /// 步长，省略为 `None`。
        step: Option<Box<MirExpr>>,
    },
    /// 列表字面量。
    List(Vec<MirExpr>),
}

/// MIR 异常处理器。
#[derive(Debug, Clone)]
pub(crate) struct MirExcept {
    /// 可选的异常类型。
    pub(crate) type_expr: Option<MirExpr>,
    /// 可选的绑定名。
    pub(crate) name: Option<String>,
    /// 处理器语句。
    pub(crate) body: Vec<MirStmt>,
}

/// MIR 语句。
#[derive(Debug, Clone)]
pub(crate) enum MirStmt {
    /// try/except/else/finally。
    Try {
        /// 受保护语句。
        body: Vec<MirStmt>,
        /// 异常处理器。
        handlers: Vec<MirExcept>,
        /// 无异常时 else。
        orelse: Vec<MirStmt>,
        /// 始终执行 finally。
        finalbody: Vec<MirStmt>,
    },
    /// raise。
    Raise(Option<MirExpr>),
    /// 赋值。
    Assign {
        /// 目标。
        target: MirTarget,
        /// 值。
        value: MirExpr,
    },
    /// 增强赋值。
    AugAssign {
        /// 目标。
        target: MirTarget,
        /// 运算符。
        op: HirBinaryOp,
        /// 值。
        value: MirExpr,
    },
    /// 表达式语句。
    Expr(MirExpr),
    /// return。
    Return(Option<MirExpr>),
    /// if。
    If {
        /// 条件。
        test: MirExpr,
        /// 真分支。
        body: Vec<MirStmt>,
        /// 假分支。
        orelse: Vec<MirStmt>,
    },
    /// while。
    While {
        /// 条件。
        test: MirExpr,
        /// 循环体。
        body: Vec<MirStmt>,
    },
    /// for 迭代。
    For {
        /// 每轮赋值目标。
        target: MirTarget,
        /// 可迭代对象。
        iter: MirExpr,
        /// 循环体。
        body: Vec<MirStmt>,
    },
    /// break。
    Break,
    /// continue。
    Continue,
    /// pass。
    Pass,
}

/// 将 HIR 降为独立 MIR。
pub(crate) fn lower_program(program: &HirProgram) -> MirProgram {
    MirProgram {
        functions: program.functions.iter().map(lower_function).collect(),
        classes: program.classes.iter().map(lower_class).collect(),
        top_level: program.top_level.iter().map(lower_statement).collect(),
    }
}

fn lower_class(class: &HirClass) -> MirClass {
    MirClass { name: class.name.clone(), methods: class.methods.iter().map(lower_function).collect() }
}

fn lower_function(function: &HirFunction) -> MirFunction {
    MirFunction {
        name: function.name.clone(),
        params: function.params.clone(),
        body: function.body.iter().map(lower_statement).collect(),
    }
}

fn lower_target(target: &HirTarget) -> MirTarget {
    match target {
        HirTarget::Name(name) => MirTarget::Name(name.clone()),
        HirTarget::Attribute { value, attr } => MirTarget::Attribute {
            value: Box::new(lower_expression(value)),
            attr: attr.clone(),
        },
        HirTarget::Subscript { value, index } => MirTarget::Subscript {
            value: Box::new(lower_expression(value)),
            index: Box::new(lower_expression(index)),
        },
    }
}

fn lower_expression(expression: &HirExpr) -> MirExpr {
    match expression {
        HirExpr::Int(value) => MirExpr::Int(value.clone()),
        HirExpr::Float(value) => MirExpr::Float(*value),
        HirExpr::Str(value) => MirExpr::Str(value.clone()),
        HirExpr::Bool(value) => MirExpr::Bool(*value),
        HirExpr::None => MirExpr::None,
        HirExpr::Name(name) => MirExpr::Name(name.clone()),
        HirExpr::Binary { op, left, right } => MirExpr::Binary {
            op: *op,
            left: Box::new(lower_expression(left)),
            right: Box::new(lower_expression(right)),
        },
        HirExpr::Unary { op, operand } => MirExpr::Unary {
            op: *op,
            operand: Box::new(lower_expression(operand)),
        },
        HirExpr::BoolOp { op, values } => {
            MirExpr::BoolOp { op: *op, values: values.iter().map(lower_expression).collect() }
        }
        HirExpr::Compare { left, ops, comparators } => MirExpr::Compare {
            left: Box::new(lower_expression(left)),
            ops: ops.clone(),
            comparators: comparators.iter().map(lower_expression).collect(),
        },
        HirExpr::Call { callee, args } => MirExpr::Call {
            callee: Box::new(lower_expression(callee)),
            args: args.iter().map(lower_expression).collect(),
        },
        HirExpr::Attribute { value, attr } => MirExpr::Attribute {
            value: Box::new(lower_expression(value)),
            attr: attr.clone(),
        },
        HirExpr::Subscript { value, index } => MirExpr::Subscript {
            value: Box::new(lower_expression(value)),
            index: Box::new(lower_expression(index)),
        },
        HirExpr::SliceSubscript { value, lower, upper, step } => MirExpr::SliceSubscript {
            value: Box::new(lower_expression(value)),
            lower: lower.as_deref().map(lower_expression).map(Box::new),
            upper: upper.as_deref().map(lower_expression).map(Box::new),
            step: step.as_deref().map(lower_expression).map(Box::new),
        },
        HirExpr::List(values) => MirExpr::List(values.iter().map(lower_expression).collect()),
    }
}

fn lower_statement(statement: &HirStmt) -> MirStmt {
    match statement {
        HirStmt::Assign { target, value } => {
            MirStmt::Assign { target: lower_target(target), value: lower_expression(value) }
        }
        HirStmt::AugAssign { target, op, value } => {
            MirStmt::AugAssign { target: lower_target(target), op: *op, value: lower_expression(value) }
        }
        HirStmt::Try { body, handlers, orelse, finalbody } => MirStmt::Try {
            body: body.iter().map(lower_statement).collect(),
            handlers: handlers
                .iter()
                .map(|handler| MirExcept {
                    type_expr: handler.type_expr.as_ref().map(lower_expression),
                    name: handler.name.clone(),
                    body: handler.body.iter().map(lower_statement).collect(),
                })
                .collect(),
            orelse: orelse.iter().map(lower_statement).collect(),
            finalbody: finalbody.iter().map(lower_statement).collect(),
        },
        HirStmt::Raise(expression) => MirStmt::Raise(expression.as_ref().map(lower_expression)),
        HirStmt::Expr(expression) => MirStmt::Expr(lower_expression(expression)),
        HirStmt::Return(expression) => {
            MirStmt::Return(expression.as_ref().map(lower_expression))
        }
        HirStmt::If { test, body, orelse } => MirStmt::If {
            test: lower_expression(test),
            body: body.iter().map(lower_statement).collect(),
            orelse: orelse.iter().map(lower_statement).collect(),
        },
        HirStmt::While { test, body } => MirStmt::While {
            test: lower_expression(test),
            body: body.iter().map(lower_statement).collect(),
        },
        HirStmt::For { target, iter, body } => MirStmt::For {
            target: lower_target(target),
            iter: lower_expression(iter),
            body: body.iter().map(lower_statement).collect(),
        },
        HirStmt::Break => MirStmt::Break,
        HirStmt::Continue => MirStmt::Continue,
        HirStmt::Pass => MirStmt::Pass,
    }
}
