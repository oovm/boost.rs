use crate::{
    ValkyrieLanguage,
    lexer::token_type::ValkyrieTokenType,
    parser::{element_type::ValkyrieElementType, parse_modifiers::at_identifier_like, parse_statements},
};
use data_text_core::parser::ParserState;

type State<'a, S> = ParserState<'a, ValkyrieLanguage, S>;

/// 解析块表达式
pub(crate) fn parse_block<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    let cp = state.sink.checkpoint();
    state.bump();
    while state.not_at_end() && !state.at(ValkyrieTokenType::BraceR) {
        state.skip_trivia();
        if state.at(ValkyrieTokenType::BraceR) {
            break;
        }
        parse_statement(state)?;
    }
    if state.at(ValkyrieTokenType::BraceR) {
        state.bump();
    }
    state.sink.finish_node(cp, ValkyrieElementType::BlockExpression);
    Ok(())
}

/// 解析块表达式
pub(crate) fn parse_block_expression<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    if state.at(ValkyrieTokenType::BraceL) { parse_block(state) } else { Ok(()) }
}

/// 解析表达式位置的无被调者对象字面量：`{}` / `{ value: x }` / `{ x }`。
///
/// 只接受对象字段文法；`{ return x }`、`{ let x = 1 }` 这类语句块不得借普通
/// 表达式入口回退成对象或块。
pub(crate) fn parse_object_literal<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    let cp = state.sink.checkpoint();
    state.bump();
    loop {
        state.skip_trivia();
        if state.at(ValkyrieTokenType::BraceR) {
            break;
        }
        if state.at(ValkyrieTokenType::Eof) {
            return Err(state.source.syntax_error("对象字面量缺少右大括号".into(), state.current_offset()));
        }
        if !at_identifier_like(state) {
            return Err(state.source.syntax_error("对象字面量需要字段名".into(), state.current_offset()));
        }
        let stmt_cp = state.sink.checkpoint();
        let name_cp = state.sink.checkpoint();
        state.bump();
        state.sink.finish_node(name_cp, ValkyrieElementType::IdentifierExpression);
        if state.at(ValkyrieTokenType::Colon) || state.at(ValkyrieTokenType::Eq) {
            let field_cp = state.sink.last_node_checkpoint();
            state.bump();
            crate::parser::parse_expressions::parse_expression(state)?;
            state.sink.finish_node(field_cp, ValkyrieElementType::BinaryExpression);
        }
        state.sink.finish_node(stmt_cp, ValkyrieElementType::ExprStatement);
        state.skip_trivia();
        if state.at(ValkyrieTokenType::Comma) || state.at(ValkyrieTokenType::Semicolon) {
            state.bump();
            continue;
        }
        if state.at(ValkyrieTokenType::BraceR) {
            break;
        }
        return Err(state.source.syntax_error("对象字面量字段后缺少逗号或右大括号".into(), state.current_offset()));
    }
    state.bump();
    state.sink.finish_node(cp, ValkyrieElementType::BlockExpression);
    Ok(())
}

/// 解析 `Point { x: 1, y }` 对象初始化块（也容纳 trailing closure 表达式体）。
pub(crate) fn parse_object_initializer<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    let cp = state.sink.checkpoint();
    state.bump();
    while state.not_at_end() && !state.at(ValkyrieTokenType::BraceR) {
        state.skip_trivia();
        if state.at(ValkyrieTokenType::BraceR) {
            break;
        }
        let stmt_cp = state.sink.checkpoint();
        if at_identifier_like(state) {
            let name_cp = state.sink.checkpoint();
            state.bump();
            state.sink.finish_node(name_cp, ValkyrieElementType::IdentifierExpression);
            if state.at(ValkyrieTokenType::Colon) || state.at(ValkyrieTokenType::Eq) {
                let field_cp = state.sink.last_node_checkpoint();
                state.bump();
                crate::parser::parse_expressions::parse_expression(state)?;
                state.sink.finish_node(field_cp, ValkyrieElementType::BinaryExpression);
            }
        }
        else {
            crate::parser::parse_expressions::parse_expression(state)?;
        }
        state.sink.finish_node(stmt_cp, ValkyrieElementType::ExprStatement);
        state.skip_trivia();
        if state.at(ValkyrieTokenType::Comma) {
            state.bump();
        }
        if state.at(ValkyrieTokenType::Semicolon) {
            state.bump();
        }
    }
    if state.at(ValkyrieTokenType::BraceR) {
        state.bump();
    }
    state.sink.finish_node(cp, ValkyrieElementType::BlockExpression);
    Ok(())
}

// 以下函数在其他模块中定义
pub(crate) fn parse_statement<S: data_text_core::Source + ?Sized>(state: &mut State<'_, S>) -> Result<(), data_text_core::TextError> {
    parse_statements::parse_statement(state)
}
