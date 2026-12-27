use crate::{
    ValkyrieLanguage,
    lexer::{keywords::ValkyrieKeywords, token_type::ValkyrieTokenType},
    parser::{element_type::ValkyrieElementType, parse_modifiers::at_identifier_like},
};
use data_text_core::parser::ParserState;

type State<'a, S> = ParserState<'a, ValkyrieLanguage, S>;

/// 解析表达式（入口，处理赋值和低优先级运算符）
pub(crate) fn parse_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_expression_with_options(state, true)
}

/// 解析 if / while 等紧随 block 的条件表达式，禁止把 `{` 当作对象字面量后缀。
pub(crate) fn parse_condition_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
) -> Result<(), data_text_core::TextError> {
    parse_expression_with_options(state, false)
}

fn parse_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    let cp = state.sink.checkpoint();
    parse_or_expression_with_options(state, allow_object_literal)?;
    // 赋值低于逻辑运算，右侧递归保证右结合；保留两侧完整 CST。
    if state.at(ValkyrieTokenType::Eq) {
        state.bump();
        parse_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析 || 表达式
pub(crate) fn parse_or_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_or_expression_with_options(state, true)
}

fn parse_or_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_and_expression_with_options(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::OrOr) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_and_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析 && 表达式
pub(crate) fn parse_and_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_and_expression_with_options(state, true)
}

fn parse_and_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_range_expression(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::AndAnd) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_range_expression(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 范围保留普通运算符节点，不在 parser 中展开迭代行为。
fn parse_range_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_equality_expression_with_options(state, allow_object_literal)?;
    // 区间运算符非结合：同一层只接受一个 `..` / `..=`，`a..b..c` 不构造成立。
    if state.at(ValkyrieTokenType::DotDot) || state.at(ValkyrieTokenType::DotDotEq) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_equality_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析 == != 表达式
pub(crate) fn parse_equality_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_equality_expression_with_options(state, true)
}

fn parse_equality_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_comparison_expression_with_options(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::EqEq)
        || state.at(ValkyrieTokenType::NotEq)
        || state.at(ValkyrieTokenType::IdentityEq)
        || state.at(ValkyrieTokenType::IdentityNotEq)
        || state.at(ValkyrieTokenType::CompatNotEq)
    {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_comparison_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析 < <= <=> > >= 表达式
pub(crate) fn parse_comparison_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
) -> Result<(), data_text_core::TextError> {
    parse_comparison_expression_with_options(state, true)
}

fn parse_comparison_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_bit_or_expression(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::LessThan)
        || state.at(ValkyrieTokenType::LessEq)
        || state.at(ValkyrieTokenType::LessEqGreater)
        || state.at(ValkyrieTokenType::GreaterThan)
        || state.at(ValkyrieTokenType::GreaterEq)
    {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_bit_or_expression(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 位或低于位与，两者均高于比较；仅产生普通二元 CST。
fn parse_bit_or_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_bit_and_expression(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::Pipe) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_bit_and_expression(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 移位与位与消费完整算术表达式，禁止把运算符作为无意义 token 丢弃。
fn parse_bit_and_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_additive_expression_with_options(state, allow_object_literal)?;
    loop {
        // 泛型闭合仍是两个 `>` token；表达式位置只把相邻的两枚识别为移位。
        let split_right_shift = state.current().zip(state.peek_at(1)).is_some_and(|(left, right)| {
            left.kind == ValkyrieTokenType::GreaterThan && right.kind == ValkyrieTokenType::GreaterThan && left.span.end == right.span.start
        });
        if !(split_right_shift
            || state.at(ValkyrieTokenType::Ampersand)
            || state.at(ValkyrieTokenType::LeftShift)
            || state.at(ValkyrieTokenType::RightShift))
        {
            break;
        }
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        if split_right_shift {
            state.bump();
        }
        parse_additive_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析 + - 表达式
pub(crate) fn parse_additive_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_additive_expression_with_options(state, true)
}

fn parse_additive_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_multiplicative_expression_with_options(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::Plus) || state.at(ValkyrieTokenType::PlusPlus) || state.at(ValkyrieTokenType::Minus) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_multiplicative_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析 * / % 表达式
pub(crate) fn parse_multiplicative_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
) -> Result<(), data_text_core::TextError> {
    parse_multiplicative_expression_with_options(state, true)
}

fn parse_multiplicative_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_caret_expression(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::Star) || state.at(ValkyrieTokenType::Slash) || state.at(ValkyrieTokenType::Percent) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_caret_expression(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 保留现有运算符合同中 caret 的独立结合层级。
fn parse_caret_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_unary_expression_with_options(state, allow_object_literal)?;
    while state.at(ValkyrieTokenType::Caret) {
        let cp = state.sink.last_node_checkpoint();
        state.bump();
        parse_unary_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::BinaryExpression);
    }
    Ok(())
}

/// 解析一元表达式
pub(crate) fn parse_unary_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_unary_expression_with_options(state, true)
}

fn parse_unary_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    if state.at(ValkyrieTokenType::Minus) || state.at(ValkyrieTokenType::Bang) {
        let cp = state.sink.checkpoint();
        state.bump();
        parse_unary_expression_with_options(state, allow_object_literal)?;
        state.sink.finish_node(cp, ValkyrieElementType::UnaryExpression);
        return Ok(());
    }
    parse_postfix_expression_with_options(state, allow_object_literal)
}

/// 解析后缀表达式（字段访问、索引、调用）
pub(crate) fn parse_postfix_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_postfix_expression_with_options(state, true)
}

/// 解析 match / catch 等结构的 scrutinee，禁止把紧随其后的 `{` 当作对象字面量。
pub(crate) fn parse_scrutinee_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
) -> Result<(), data_text_core::TextError> {
    parse_condition_expression(state)
}

/// `::<`（turbofish）与 `::[`（基数下标 ASCII 别名）是 postfix 后缀而非路径段。
fn at_postfix_colon_colon<S: data_text_core::Source + ?Sized>(state: &State<'_, S>) -> bool {
    state.at(ValkyrieTokenType::ColonColon)
        && (state.peek_non_trivia_kind_at(1) == Some(ValkyrieTokenType::LessThan)
            || state.peek_non_trivia_kind_at(1) == Some(ValkyrieTokenType::BracketL))
}

/// 表达式位置是否形如 `Type<Args>` 的泛型应用（而非 `a < b` 比较）。
///
/// 自当前 `<` 起做角括号平衡扫描，找到配平的闭合 `>` 后，仅当其后紧接
/// 成员/调用/下标延续符（`::`、`(`、`.`、`[`、`⁅`）才判为应用。
/// 这是保守判据：`Foo<T>::new(..)`、`Vec<i64>(..)` 命中；`a < b`、`a < b > c`
/// 因闭合符后是普通操作数而落回比较层；遇分号/逗号/右括号/EOF 或找不到闭合 `>`
/// 一律判非。空 `<>` 由 `parse_generic_argument_list` 另报结构化错误。
fn looks_like_type_application<S: data_text_core::Source + ?Sized>(state: &State<'_, S>) -> bool {
    let mut depth: usize = 0;
    let mut k: usize = 0;
    while k < 512 {
        let Some(kind) = state.peek_non_trivia_kind_at(k) else {
            return false;
        };
        match kind {
            ValkyrieTokenType::LessThan => depth += 1,
            ValkyrieTokenType::GreaterThan => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return matches!(
                        state.peek_non_trivia_kind_at(k + 1),
                        Some(ValkyrieTokenType::ColonColon)
                            | Some(ValkyrieTokenType::ParenthesisL)
                            | Some(ValkyrieTokenType::Dot)
                            | Some(ValkyrieTokenType::BracketL)
                            | Some(ValkyrieTokenType::OffsetL)
                    );
                }
            }
            ValkyrieTokenType::Semicolon
            | ValkyrieTokenType::Comma
            | ValkyrieTokenType::ParenthesisR
            | ValkyrieTokenType::BraceL
            | ValkyrieTokenType::BraceR
            | ValkyrieTokenType::Eof => return false,
            _ => {}
        }
        k += 1;
    }
    false
}

fn parse_postfix_expression_with_options<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
    allow_object_literal: bool,
) -> Result<(), data_text_core::TextError> {
    parse_primary_expression(state)?;
    loop {
        if state.at(ValkyrieTokenType::LessThan) && looks_like_type_application(state) {
            // 表达式位置的裸泛型应用 `Type<Args>`：脱糖为已支持的 turbofish 节点，
            // 复用 build_turbofish 与下游对 `Foo::<Args>` 的同一决议路径，
            // 使 `ArrayList<Spec>::new(16)`、`Vec<i64>(x)` 等不再落入 `<`/`>` 比较层。
            let cp = state.sink.last_node_checkpoint();
            crate::parser::parse_types::parse_generic_argument_list(state)?;
            state.sink.finish_node(cp, ValkyrieElementType::TurbofishExpression);
        }
        else if state.at(ValkyrieTokenType::Dot)
            && matches!(
                state.peek_non_trivia_kind_at(1),
                Some(ValkyrieTokenType::DiamondHollow | ValkyrieTokenType::DiamondSolid)
            )
        {
            // 原始指针后缀解引用：`ptr.◇` 只读读取，`ptr.◆` 可变访问。
            let cp = state.sink.last_node_checkpoint();
            state.bump();
            state.bump();
            state.sink.finish_node(cp, ValkyrieElementType::DerefExpression);
        }
        else if state.at(ValkyrieTokenType::Dot)
            || (state.at(ValkyrieTokenType::ColonColon)
                && state.peek_non_trivia_kind_at(1) != Some(ValkyrieTokenType::LessThan)
                && state.peek_non_trivia_kind_at(1) != Some(ValkyrieTokenType::BracketL))
        {
            let cp = state.sink.last_node_checkpoint();
            state.bump();
            // 成员名可以是软标识符，也可以是元组位置索引的整数字面量（`pair.0`）；
            // 越界与类型合法性留给语义层，语法层不判 arity。
            if at_identifier_like(state) || state.at(ValkyrieTokenType::IntegerLiteral) {
                state.bump();
            }
            else {
                return Err(state.source.syntax_error("成员路径缺少名称".into(), state.current_offset()));
            }
            state.sink.finish_node(cp, ValkyrieElementType::FieldExpression);
        }
        else if state.at(ValkyrieTokenType::OffsetL)
            || (state.at(ValkyrieTokenType::ColonColon) && state.peek_non_trivia_kind_at(1) == Some(ValkyrieTokenType::BracketL))
        {
            let cp = state.sink.last_node_checkpoint();
            let closing = if state.at(ValkyrieTokenType::ColonColon) {
                state.bump();
                ValkyrieTokenType::BracketR
            }
            else {
                ValkyrieTokenType::OffsetR
            };
            state.bump();
            parse_expression(state)?;
            if !state.at(closing) {
                return Err(state.source.syntax_error("基数下标缺少闭合括号".into(), state.current_offset()));
            }
            state.bump();
            state.sink.finish_node(cp, ValkyrieElementType::OffsetExpression);
        }
        else if state.at(ValkyrieTokenType::BracketL) {
            let cp = state.sink.last_node_checkpoint();
            state.bump();
            parse_expression(state)?;
            if state.at(ValkyrieTokenType::BracketR) {
                state.bump();
            }
            state.sink.finish_node(cp, ValkyrieElementType::IndexExpression);
        }
        else if state.at(ValkyrieTokenType::ColonColon) && state.peek_non_trivia_kind_at(1) == Some(ValkyrieTokenType::LessThan) {
            let cp = state.sink.last_node_checkpoint();
            state.bump();
            crate::parser::parse_types::parse_generic_argument_list(state)?;
            state.sink.finish_node(cp, ValkyrieElementType::TurbofishExpression);
        }
        else if state.at(ValkyrieTokenType::ParenthesisL) {
            let cp = state.sink.last_node_checkpoint();
            parse_argument_list(state)?;
            state.sink.finish_node(cp, ValkyrieElementType::CallExpression);
        }
        else if allow_object_literal && state.at(ValkyrieTokenType::BraceL) {
            let cp = state.sink.last_node_checkpoint();
            crate::parser::parse_blocks::parse_object_initializer(state)?;
            state.sink.finish_node(cp, ValkyrieElementType::ObjectExpression);
        }
        else if state.at(ValkyrieTokenType::Keyword(ValkyrieKeywords::As)) {
            let cp = state.sink.last_node_checkpoint();
            state.bump();
            crate::parser::parse_types::parse_type(state)?;
            state.sink.finish_node(cp, ValkyrieElementType::CastExpression);
        }
        else if state.at(ValkyrieTokenType::Question) {
            // 后缀 `?` 传播：只包住紧邻的操作数，不参与类型位置的 nullable 解析。
            let cp = state.sink.last_node_checkpoint();
            state.bump();
            state.sink.finish_node(cp, ValkyrieElementType::TryExpression);
        }
        else {
            break;
        }
    }
    Ok(())
}

/// 解析参数列表
pub(crate) fn parse_argument_list<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    let cp = state.sink.checkpoint();
    state.bump();
    while state.not_at_end() && !state.at(ValkyrieTokenType::ParenthesisR) {
        let before = state.checkpoint().0;
        parse_expression(state)?;
        if state.checkpoint().0 == before {
            break;
        }
        if state.at(ValkyrieTokenType::Comma) {
            state.bump();
        }
    }
    if state.at(ValkyrieTokenType::ParenthesisR) {
        state.bump();
    }
    state.sink.finish_node(cp, ValkyrieElementType::ArgList);
    Ok(())
}

/// 解析主表达式
pub(crate) fn parse_primary_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    if let Some(token) = state.current() {
        match &token.kind {
            _ if token.kind.is_soft_identifier() => {
                let cp = state.sink.checkpoint();
                let identifier_end = token.span.end;
                state.bump();
                if state.at(ValkyrieTokenType::ColonColon) && !at_postfix_colon_colon(state) {
                    while state.at(ValkyrieTokenType::ColonColon) {
                        // 路径段在 `::<`（turbofish）与 `::[`（基数下标别名）前必须停下：
                        // 这两种形态是 postfix 后缀，不是路径段；提前消费 `::` 会把
                        // `a::b::f::<T>(x)` 拆成 `a::b` 与 `<T>(x)` 的比较链。
                        if at_postfix_colon_colon(state) {
                            break;
                        }
                        state.bump();
                        if at_identifier_like(state) {
                            state.bump();
                        }
                        else {
                            break;
                        }
                    }
                    state.sink.finish_node(cp, ValkyrieElementType::PathExpression);
                }
                else if matches!(state.peek_kind(), Some(ValkyrieTokenType::StringLiteral | ValkyrieTokenType::CharLiteral))
                    && state.current().is_some_and(|literal| literal.span.start == identifier_end)
                {
                    // 紧邻的标识符 + 引号捕获粘合成一个字面量节点（如 `r'...'`、`b'0'`）。
                    // 词法不解释前缀含义；raw/byte 等语义由编译器在捕获之后判定。
                    state.bump();
                    state.sink.finish_node(cp, ValkyrieElementType::LiteralExpression);
                }
                else {
                    state.sink.finish_node(cp, ValkyrieElementType::IdentifierExpression);
                }
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Raise) if state.peek_kind_at(1) == Some(ValkyrieTokenType::ParenthesisL) => {
                // 紧邻调用括号的 `raise(...)` 是普通调用点：是否属于错误通道由调用解析
                // 按已声明 callee 身份决定，不能仅凭关键字拼写抢走普通函数调用。
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::IdentifierExpression);
                Ok(())
            }
            ValkyrieTokenType::IntegerLiteral | ValkyrieTokenType::FloatLiteral => {
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::LiteralExpression);
                Ok(())
            }
            ValkyrieTokenType::StringLiteral => {
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::LiteralExpression);
                Ok(())
            }
            ValkyrieTokenType::CharLiteral => {
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::LiteralExpression);
                Ok(())
            }
            ValkyrieTokenType::BoolLiteral
            | ValkyrieTokenType::Keyword(ValkyrieKeywords::True)
            | ValkyrieTokenType::Keyword(ValkyrieKeywords::False) => {
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::BooleanLiteral);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Null) => {
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::LiteralExpression);
                Ok(())
            }
            ValkyrieTokenType::ParenthesisL => {
                let cp = state.sink.checkpoint();
                state.bump();
                if state.at(ValkyrieTokenType::ParenthesisR) {
                    state.bump();
                    state.sink.finish_node(cp, ValkyrieElementType::UnitLiteral);
                }
                else {
                    parse_expression(state)?;
                    if state.at(ValkyrieTokenType::Comma) {
                        while state.at(ValkyrieTokenType::Comma) {
                            state.bump();
                            parse_expression(state)?;
                        }
                        if state.at(ValkyrieTokenType::ParenthesisR) {
                            state.bump();
                        }
                        state.sink.finish_node(cp, ValkyrieElementType::TupleExpression);
                    }
                    else {
                        if state.at(ValkyrieTokenType::ParenthesisR) {
                            state.bump();
                        }
                        state.sink.finish_node(cp, ValkyrieElementType::ParenthesizedExpression);
                    }
                }
                Ok(())
            }
            ValkyrieTokenType::BracketL => {
                let cp = state.sink.checkpoint();
                state.bump();
                while !state.at(ValkyrieTokenType::BracketR) && state.not_at_end() {
                    parse_expression(state)?;
                    if !state.at(ValkyrieTokenType::Comma) {
                        break;
                    }
                    state.bump();
                }
                if !state.at(ValkyrieTokenType::BracketR) {
                    return Err(state.source.syntax_error("数组字面量缺少闭合括号".into(), state.current_offset()));
                }
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::ArrayExpression);
                Ok(())
            }
            ValkyrieTokenType::BraceL => {
                // 表达式位置的 `{` 只按对象文法解析（`{}` / `{ value: x }`）；
                // 语句块只能出现在 if / 循环 / match / 函数体等语法自身的位置。
                let cp = state.sink.checkpoint();
                crate::parser::parse_blocks::parse_object_literal(state)?;
                state.sink.finish_node(cp, ValkyrieElementType::ObjectExpression);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::If) => parse_if_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Match) => parse_match_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Loop) => parse_loop_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::While) => parse_while_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::For) => parse_for_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Return) => parse_return_expression(state),
            ValkyrieTokenType::Label => parse_labeled_loop_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Break) => {
                let cp = state.sink.checkpoint();
                state.bump();
                if state.at(ValkyrieTokenType::Label) || state.at(ValkyrieTokenType::Identifier) {
                    state.bump();
                }
                state.sink.finish_node(cp, ValkyrieElementType::BreakExpression);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Continue) => {
                let cp = state.sink.checkpoint();
                state.bump();
                if state.at(ValkyrieTokenType::Label) || state.at(ValkyrieTokenType::Identifier) {
                    state.bump();
                }
                state.sink.finish_node(cp, ValkyrieElementType::ContinueExpression);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Yield) => {
                let cp = state.sink.checkpoint();
                state.bump();
                parse_expression(state)?;
                state.sink.finish_node(cp, ValkyrieElementType::YieldExpression);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Raise) => {
                let cp = state.sink.checkpoint();
                state.bump();
                parse_expression(state)?;
                state.sink.finish_node(cp, ValkyrieElementType::RaiseExpression);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Lambda) => parse_lambda_expression(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Micro) => super::parse_control::parse_anonymous_micro(state),
            ValkyrieTokenType::Keyword(ValkyrieKeywords::SelfType) => {
                let cp = state.sink.checkpoint();
                state.bump();
                state.sink.finish_node(cp, ValkyrieElementType::IdentifierExpression);
                Ok(())
            }
            ValkyrieTokenType::Keyword(ValkyrieKeywords::Super) => {
                let cp = state.sink.checkpoint();
                state.bump();
                if state.at(ValkyrieTokenType::Dot) {
                    state.bump();
                    if state.at(ValkyrieTokenType::Identifier) {
                        state.bump();
                    }
                }
                if state.at(ValkyrieTokenType::ParenthesisL) {
                    parse_argument_list(state)?;
                }
                state.sink.finish_node(cp, ValkyrieElementType::SuperCallExpression);
                Ok(())
            }
            _ => Err(state.source.syntax_error("此处需要表达式".into(), state.current_offset())),
        }
    }
    else {
        Err(state.source.syntax_error("缺少表达式".into(), state.current_offset()))
    }
}

// 以下函数在其他模块中定义
pub(crate) fn parse_if_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_if_expression(state)
}

pub(crate) fn parse_match_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_match_expression(state)
}

pub(crate) fn parse_labeled_loop_expression<S: data_text_core::Source + ?Sized>(
    state: &mut State<'_, S>,
) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_labeled_loop_expression(state)
}

pub(crate) fn parse_loop_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_loop_expression(state)
}

pub(crate) fn parse_while_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_while_expression(state)
}

pub(crate) fn parse_for_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_for_expression(state)
}

pub(crate) fn parse_return_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_return_expression(state)
}

pub(crate) fn parse_lambda_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    crate::parser::parse_control::parse_lambda_expression(state)
}
