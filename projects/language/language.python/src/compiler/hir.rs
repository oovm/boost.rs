//! Python 语言私有 HIR。
//!
//! 只携带 Python 源语言语义：任意精度整数、引用语义列表、动态真值与
//! 操作数返回逻辑。不依赖 Valkyrie、Lua 或 TypeScript 的 IR。

use boost_math::numeric::bigint::BigInteger as BigInt;

use data_text_python::ast::{BinaryOperator, BoolOperator, CompareOperator, Expression, Literal, Statement, UnaryOperator};

/// HIR 编译错误。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HirError(pub String);

/// Python 二元运算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HirBinaryOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mult,
    /// `/`
    Div,
    /// `//`
    FloorDiv,
    /// `%`
    Mod,
    /// `**`
    Pow,
}

/// Python 一元运算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HirUnaryOp {
    /// 一元负号。
    Neg,
    /// 一元正号。
    Pos,
    /// `not`
    Not,
    /// `~`
    Invert,
}

/// Python 布尔运算（返回操作数而非强制布尔）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HirBoolOp {
    /// `and`
    And,
    /// `or`
    Or,
}

/// Python 比较运算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HirCompareOp {
    /// `==`
    Eq,
    /// `!=`
    NotEq,
    /// `<`
    Lt,
    /// `<=`
    LtE,
    /// `>`
    Gt,
    /// `>=`
    GtE,
    /// `is`
    Is,
    /// `is not`
    IsNot,
    /// `in`
    In,
    /// `not in`
    NotIn,
}

/// HIR 表达式。
#[derive(Debug, Clone)]
pub(crate) enum HirExpr {
    /// 任意精度整数。
    Int(BigInt),
    /// 浮点。
    Float(f64),
    /// 字符串。
    Str(String),
    /// 布尔。
    Bool(bool),
    /// None。
    None,
    /// 名称。
    Name(String),
    /// 二元运算。
    Binary {
        /// 运算符。
        op: HirBinaryOp,
        /// 左操作数。
        left: Box<HirExpr>,
        /// 右操作数。
        right: Box<HirExpr>,
    },
    /// 一元运算。
    Unary {
        /// 运算符。
        op: HirUnaryOp,
        /// 操作数。
        operand: Box<HirExpr>,
    },
    /// 布尔运算。
    BoolOp {
        /// 运算符。
        op: HirBoolOp,
        /// 按顺序求值的操作数。
        values: Vec<HirExpr>,
    },
    /// 比较链。
    Compare {
        /// 左操作数。
        left: Box<HirExpr>,
        /// 运算符序列。
        ops: Vec<HirCompareOp>,
        /// 右操作数序列。
        comparators: Vec<HirExpr>,
    },
    /// 函数/方法调用。
    Call {
        /// 被调表达式。
        callee: Box<HirExpr>,
        /// 位置实参。
        args: Vec<HirExpr>,
    },
    /// 属性访问（方法调用目标）。
    Attribute {
        /// 接收者。
        value: Box<HirExpr>,
        /// 属性名。
        attr: String,
    },
    /// 下标访问。
    Subscript {
        /// 容器。
        value: Box<HirExpr>,
        /// 下标。
        index: Box<HirExpr>,
    },
    /// 切片访问（`value[lower:upper:step]`），返回新容器。
    SliceSubscript {
        /// 容器。
        value: Box<HirExpr>,
        /// 起始（含），省略为 `None`。
        lower: Option<Box<HirExpr>>,
        /// 结束（不含），省略为 `None`。
        upper: Option<Box<HirExpr>>,
        /// 步长，省略为 `None`。
        step: Option<Box<HirExpr>>,
    },
    /// 列表字面量（引用语义容器）。
    List(Vec<HirExpr>),
}

/// HIR 类定义（仅支持方法定义）。
#[derive(Debug, Clone)]
pub(crate) struct HirClass {
    /// 类名。
    pub(crate) name: String,
    /// 方法。
    pub(crate) methods: Vec<HirFunction>,
}

/// 赋值目标。
#[derive(Debug, Clone)]
pub(crate) enum HirTarget {
    /// 名称绑定。
    Name(String),
    /// 动态属性写入。
    Attribute {
        /// 对象表达式。
        value: Box<HirExpr>,
        /// 属性名。
        attr: String,
    },
    /// 下标写入。
    Subscript {
        /// 容器。
        value: Box<HirExpr>,
        /// 下标。
        index: Box<HirExpr>,
    },
}

/// HIR 异常处理器。
#[derive(Debug, Clone)]
pub(crate) struct HirExcept {
    /// 可选的异常类型表达式。
    pub(crate) type_expr: Option<HirExpr>,
    /// 可选的绑定名。
    pub(crate) name: Option<String>,
    /// 处理器语句。
    pub(crate) body: Vec<HirStmt>,
}

/// HIR 语句。
#[derive(Debug, Clone)]
pub(crate) enum HirStmt {
    /// try/except/else/finally。
    Try {
        /// 受保护语句。
        body: Vec<HirStmt>,
        /// 异常处理器。
        handlers: Vec<HirExcept>,
        /// 无异常时执行的 else。
        orelse: Vec<HirStmt>,
        /// 始终执行的 finally。
        finalbody: Vec<HirStmt>,
    },
    /// raise。
    Raise(Option<HirExpr>),
    /// 赋值。
    Assign {
        /// 目标。
        target: HirTarget,
        /// 值。
        value: HirExpr,
    },
    /// 增强赋值。
    AugAssign {
        /// 目标。
        target: HirTarget,
        /// 运算符。
        op: HirBinaryOp,
        /// 值。
        value: HirExpr,
    },
    /// 表达式语句。
    Expr(HirExpr),
    /// return。
    Return(Option<HirExpr>),
    /// if。
    If {
        /// 条件。
        test: HirExpr,
        /// 真分支。
        body: Vec<HirStmt>,
        /// 假分支。
        orelse: Vec<HirStmt>,
    },
    /// while。
    While {
        /// 条件。
        test: HirExpr,
        /// 循环体。
        body: Vec<HirStmt>,
    },
    /// for 迭代。
    For {
        /// 每轮赋值目标。
        target: HirTarget,
        /// 可迭代对象。
        iter: HirExpr,
        /// 循环体。
        body: Vec<HirStmt>,
    },
    /// break。
    Break,
    /// continue。
    Continue,
    /// pass。
    Pass,
}

/// HIR 函数。
#[derive(Debug, Clone)]
pub(crate) struct HirFunction {
    /// 函数名。
    pub(crate) name: String,
    /// 形参名。
    pub(crate) params: Vec<String>,
    /// 函数体。
    pub(crate) body: Vec<HirStmt>,
}

/// HIR 模块。
#[derive(Debug, Clone, Default)]
pub(crate) struct HirProgram {
    /// 顶层函数。
    pub(crate) functions: Vec<HirFunction>,
    /// 顶层类。
    pub(crate) classes: Vec<HirClass>,
    /// 顶层语句（不含函数定义）。
    pub(crate) top_level: Vec<HirStmt>,
}

/// 将 Python AST 降为独立 HIR。
pub(crate) fn lower_root(root: &data_text_python::PythonRoot) -> Result<HirProgram, HirError> {
    let mut program = HirProgram::default();
    for statement in &root.program.statements {
        match statement {
            Statement::FunctionDef { decorators, name, parameters, body, .. } => {
                if !decorators.is_empty() {
                    return Err(HirError(format!("函数 `{name}` 的装饰器不在当前 Python 子集")));
                }
                let mut params = Vec::new();
                for parameter in parameters {
                    if parameter.default.is_some() || parameter.is_vararg || parameter.is_kwarg {
                        return Err(HirError(format!("函数 `{name}` 的默认/变长参数不在当前 Python 子集")));
                    }
                    params.push(parameter.name.clone());
                }
                program.functions.push(HirFunction {
                    name: name.clone(),
                    params,
                    body: lower_statements(body)?,
                });
            }
            Statement::ClassDef { decorators, name, bases, body } => {
                if !bases.is_empty() || !decorators.is_empty() {
                    return Err(HirError(format!("类 `{name}` 的继承/装饰器不在当前 Python 子集")));
                }
                let mut methods = Vec::new();
                for statement in body {
                    match statement {
                        Statement::Pass => {}
                        Statement::FunctionDef { decorators, name: method_name, parameters, body, .. } => {
                            if !decorators.is_empty() {
                                return Err(HirError(format!("方法 `{method_name}` 的装饰器不在当前 Python 子集")));
                            }
                            let mut params = Vec::new();
                            for parameter in parameters {
                                if parameter.default.is_some() || parameter.is_vararg || parameter.is_kwarg {
                                    return Err(HirError(format!(
                                        "方法 `{method_name}` 的默认/变长参数不在当前 Python 子集"
                                    )));
                                }
                                params.push(parameter.name.clone());
                            }
                            methods.push(HirFunction { name: method_name.clone(), params, body: lower_statements(body)? });
                        }
                        other => {
                            return Err(HirError(format!(
                                "类 `{name}` 中的语句 `{}` 不在当前 Python 子集",
                                statement_name(other)
                            )))
                        }
                    }
                }
                program.classes.push(HirClass { name: name.clone(), methods });
            }
            other => program.top_level.push(lower_statement(other)?),
        }
    }
    Ok(program)
}

fn lower_statements(statements: &[Statement]) -> Result<Vec<HirStmt>, HirError> {
    statements.iter().map(lower_statement).collect()
}

fn lower_statement(statement: &Statement) -> Result<HirStmt, HirError> {
    match statement {
        Statement::Assignment { target, value } => Ok(HirStmt::Assign {
            target: lower_target(target)?,
            value: lower_expression(value)?,
        }),
        Statement::AugmentedAssignment { target, operator, value } => {
            let op = match operator {
                data_text_python::ast::AugmentedOperator::Add => HirBinaryOp::Add,
                data_text_python::ast::AugmentedOperator::Sub => HirBinaryOp::Sub,
                data_text_python::ast::AugmentedOperator::Mult => HirBinaryOp::Mult,
                data_text_python::ast::AugmentedOperator::FloorDiv => HirBinaryOp::FloorDiv,
                data_text_python::ast::AugmentedOperator::Mod => HirBinaryOp::Mod,
                data_text_python::ast::AugmentedOperator::Pow => HirBinaryOp::Pow,
                other => return Err(HirError(format!("增强赋值 `{other:?}` 不在当前 Python 子集"))),
            };
            Ok(HirStmt::AugAssign { target: lower_target(target)?, op, value: lower_expression(value)? })
        }
        Statement::Expression(expression) => Ok(HirStmt::Expr(lower_expression(expression)?)),
        Statement::Try { body, handlers, orelse, finalbody } => {
            let mut lowered_handlers = Vec::new();
            for handler in handlers {
                lowered_handlers.push(HirExcept {
                    type_expr: handler.type_.as_ref().map(lower_expression).transpose()?,
                    name: handler.name.clone(),
                    body: lower_statements(&handler.body)?,
                });
            }
            Ok(HirStmt::Try {
                body: lower_statements(body)?,
                handlers: lowered_handlers,
                orelse: lower_statements(orelse)?,
                finalbody: lower_statements(finalbody)?,
            })
        }
        Statement::Raise { exc, cause } => {
            if cause.is_some() {
                return Err(HirError("raise ... from 不在当前 Python 子集".to_string()));
            }
            Ok(HirStmt::Raise(exc.as_ref().map(lower_expression).transpose()?))
        }
        Statement::Return(expression) => {
            Ok(HirStmt::Return(expression.as_ref().map(lower_expression).transpose()?))
        }
        Statement::If { test, body, orelse } => Ok(HirStmt::If {
            test: lower_expression(test)?,
            body: lower_statements(body)?,
            orelse: lower_statements(orelse)?,
        }),
        Statement::While { test, body, orelse } => {
            if !orelse.is_empty() {
                return Err(HirError("while ... else 不在当前 Python 子集".to_string()));
            }
            Ok(HirStmt::While {
                test: lower_expression(test)?,
                body: lower_statements(body)?,
            })
        }
        Statement::For { target, iter, body, orelse } => {
            if !orelse.is_empty() {
                return Err(HirError("for ... else 不在当前 Python 子集".to_string()));
            }
            Ok(HirStmt::For {
                target: lower_target(target)?,
                iter: lower_expression(iter)?,
                body: lower_statements(body)?,
            })
        }
        Statement::Break => Ok(HirStmt::Break),
        Statement::Continue => Ok(HirStmt::Continue),
        Statement::Pass => Ok(HirStmt::Pass),
        other => Err(HirError(format!("语句 `{}` 不在当前 Python 子集", statement_name(other)))),
    }
}

fn statement_name(statement: &Statement) -> &'static str {
    match statement {
        Statement::FunctionDef { .. } => "function def",
        Statement::AsyncFunctionDef { .. } => "async function def",
        Statement::ClassDef { .. } => "class def",
        Statement::Assignment { .. } => "assignment",
        Statement::AugmentedAssignment { .. } => "augmented assignment",
        Statement::Expression(_) => "expression",
        Statement::Return(_) => "return",
        Statement::If { .. } => "if",
        Statement::For { .. } => "for",
        Statement::AsyncFor { .. } => "async for",
        Statement::While { .. } => "while",
        Statement::Break => "break",
        Statement::Continue => "continue",
        Statement::Pass => "pass",
        Statement::Import { .. } => "import",
        Statement::ImportFrom { .. } => "from import",
        Statement::Global { .. } => "global",
        Statement::Nonlocal { .. } => "nonlocal",
        Statement::Try { .. } => "try",
        Statement::Raise { .. } => "raise",
        Statement::With { .. } => "with",
        Statement::AsyncWith { .. } => "async with",
        Statement::Assert { .. } => "assert",
        Statement::Match { .. } => "match",
        Statement::Delete { .. } => "delete",
    }
}

fn lower_target(target: &Expression) -> Result<HirTarget, HirError> {
    match target {
        Expression::Name(name) => Ok(HirTarget::Name(name.clone())),
        Expression::Attribute { value, attr } => Ok(HirTarget::Attribute {
            value: Box::new(lower_expression(value)?),
            attr: attr.clone(),
        }),
        Expression::Subscript { value, slice } => {
            if matches!(slice.as_ref(), Expression::Slice { .. }) {
                return Err(HirError("切片赋值目标不在当前 Python 子集".to_string()));
            }
            Ok(HirTarget::Subscript {
                value: Box::new(lower_expression(value)?),
                index: Box::new(lower_expression(slice)?),
            })
        }
        other => Err(HirError(format!("赋值目标 `{other:?}` 不在当前 Python 子集"))),
    }
}

fn lower_expression(expression: &Expression) -> Result<HirExpr, HirError> {
    match expression {
        Expression::Literal(Literal::Integer(value)) => Ok(HirExpr::Int(BigInt::from(*value))),
        Expression::Literal(Literal::Float(value)) => Ok(HirExpr::Float(*value)),
        Expression::Literal(Literal::String(value)) => Ok(HirExpr::Str(value.clone())),
        Expression::Literal(Literal::Boolean(value)) => Ok(HirExpr::Bool(*value)),
        Expression::Literal(Literal::None) => Ok(HirExpr::None),
        Expression::Name(name) => Ok(HirExpr::Name(name.clone())),
        Expression::BinaryOp { left, operator, right } => Ok(HirExpr::Binary {
            op: lower_binary(operator)?,
            left: Box::new(lower_expression(left)?),
            right: Box::new(lower_expression(right)?),
        }),
        Expression::UnaryOp { operator, operand } => Ok(HirExpr::Unary {
            op: match operator {
                UnaryOperator::USub => HirUnaryOp::Neg,
                UnaryOperator::UAdd => HirUnaryOp::Pos,
                UnaryOperator::Not => HirUnaryOp::Not,
                UnaryOperator::Invert => HirUnaryOp::Invert,
            },
            operand: Box::new(lower_expression(operand)?),
        }),
        Expression::BoolOp { operator, values } => Ok(HirExpr::BoolOp {
            op: match operator {
                BoolOperator::And => HirBoolOp::And,
                BoolOperator::Or => HirBoolOp::Or,
            },
            values: values.iter().map(lower_expression).collect::<Result<Vec<_>, _>>()?,
        }),
        Expression::Compare { left, ops, comparators } => Ok(HirExpr::Compare {
            left: Box::new(lower_expression(left)?),
            ops: ops.iter().map(lower_compare).collect::<Result<Vec<_>, _>>()?,
            comparators: comparators.iter().map(lower_expression).collect::<Result<Vec<_>, _>>()?,
        }),
        Expression::Call { func, args, keywords } => {
            if !keywords.is_empty() {
                return Err(HirError("关键字实参不在当前 Python 子集".to_string()));
            }
            Ok(HirExpr::Call {
                callee: Box::new(lower_expression(func)?),
                args: args.iter().map(lower_expression).collect::<Result<Vec<_>, _>>()?,
            })
        }
        Expression::Attribute { value, attr } => Ok(HirExpr::Attribute {
            value: Box::new(lower_expression(value)?),
            attr: attr.clone(),
        }),
        Expression::Subscript { value, slice } => {
            let value = Box::new(lower_expression(value)?);
            match slice.as_ref() {
                Expression::Slice { lower, upper, step } => Ok(HirExpr::SliceSubscript {
                    value,
                    lower: lower.as_deref().map(lower_expression).transpose()?.map(Box::new),
                    upper: upper.as_deref().map(lower_expression).transpose()?.map(Box::new),
                    step: step.as_deref().map(lower_expression).transpose()?.map(Box::new),
                }),
                other => Ok(HirExpr::Subscript { value, index: Box::new(lower_expression(other)?) }),
            }
        }
        Expression::List { elts } => {
            Ok(HirExpr::List(elts.iter().map(lower_expression).collect::<Result<Vec<_>, _>>()?))
        }
        other => Err(HirError(format!("表达式 `{other:?}` 不在当前 Python 子集"))),
    }
}

fn lower_binary(operator: &BinaryOperator) -> Result<HirBinaryOp, HirError> {
    match operator {
        BinaryOperator::Add => Ok(HirBinaryOp::Add),
        BinaryOperator::Sub => Ok(HirBinaryOp::Sub),
        BinaryOperator::Mult => Ok(HirBinaryOp::Mult),
        BinaryOperator::Div => Ok(HirBinaryOp::Div),
        BinaryOperator::FloorDiv => Ok(HirBinaryOp::FloorDiv),
        BinaryOperator::Mod => Ok(HirBinaryOp::Mod),
        BinaryOperator::Pow => Ok(HirBinaryOp::Pow),
        other => Err(HirError(format!("二元运算 `{other:?}` 不在当前 Python 子集"))),
    }
}

fn lower_compare(operator: &CompareOperator) -> Result<HirCompareOp, HirError> {
    match operator {
        CompareOperator::Eq => Ok(HirCompareOp::Eq),
        CompareOperator::NotEq => Ok(HirCompareOp::NotEq),
        CompareOperator::Lt => Ok(HirCompareOp::Lt),
        CompareOperator::LtE => Ok(HirCompareOp::LtE),
        CompareOperator::Gt => Ok(HirCompareOp::Gt),
        CompareOperator::GtE => Ok(HirCompareOp::GtE),
        CompareOperator::Is => Ok(HirCompareOp::Is),
        CompareOperator::IsNot => Ok(HirCompareOp::IsNot),
        CompareOperator::In => Ok(HirCompareOp::In),
        CompareOperator::NotIn => Ok(HirCompareOp::NotIn),
    }
}
