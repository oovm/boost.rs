use crate::{
    JsonLanguage,
    ast::{JsonArray, JsonBoolean, JsonField, JsonNull, JsonNumber, JsonObject, JsonRoot, JsonString, JsonValueNode},
    lexer::JsonLexer,
    parser::JsonParser,
};
use data_text_core::{
    Builder, BuilderCache, GreenNode, Lexer, Parser, SourceText, TextDiagnostics, TextEdit, TextError, parser::session::ParseSession,
    source::Source,
};

/// AST builder for JSON.
#[derive(Clone)]
pub struct JsonBuilder<'config> {
    config: &'config JsonLanguage,
}

impl<'config> JsonBuilder<'config> {
    /// Creates a new JSON builder.
    pub fn new(config: &'config JsonLanguage) -> Self {
        Self { config }
    }
}

impl<'config> Builder<JsonLanguage> for JsonBuilder<'config> {
    fn build<'a, S: Source + ?Sized>(
        &self,
        source: &S,
        edits: &[TextEdit],
        _cache: &'a mut impl BuilderCache<JsonLanguage>,
    ) -> TextDiagnostics<JsonRoot> {
        let parser = JsonParser::new(self.config);
        let lexer = JsonLexer::new(self.config);

        let mut cache = ParseSession::<JsonLanguage>::default();
        lexer.lex(source, edits, &mut cache);
        let parse_result = parser.parse(source, edits, &mut cache);
        let TextDiagnostics { result, diagnostics } = parse_result;

        match result {
            Ok(green_tree) => {
                let text = source.get_text_in((0..source.length()).into());
                let source_text = SourceText::new(text.into_owned());
                match self.build_root(&green_tree, &source_text) {
                    Ok(ast_root) => TextDiagnostics { result: Ok(ast_root), diagnostics },
                    Err(build_error) => {
                        let mut diagnostics = diagnostics;
                        diagnostics.push(build_error.clone());
                        TextDiagnostics { result: Err(build_error), diagnostics }
                    }
                }
            }
            Err(parse_error) => TextDiagnostics { result: Err(parse_error), diagnostics },
        }
    }
}

impl<'config> JsonBuilder<'config> {
    fn build_root<'a>(&self, green_tree: &GreenNode<'a, JsonLanguage>, source: &SourceText) -> Result<JsonRoot, TextError> {
        let root_node = match green_tree.children.first() {
            Some(data_text_core::GreenTree::Node(n)) => n,
            _ => return Err(TextError::unexpected_eof(0, None)),
        };

        let value = self.build_value(root_node, 0, source)?;
        Ok(JsonRoot { value })
    }

    fn build_value<'a>(&self, node: &GreenNode<'a, JsonLanguage>, offset: usize, source: &SourceText) -> Result<JsonValueNode, TextError> {
        use crate::parser::element_type::JsonElementType;
        let span: data_text_core::Range<usize> = (offset..offset + node.byte_length as usize).into();

        match node.kind {
            JsonElementType::Object => {
                let mut fields = Vec::new();
                let mut current_offset = offset;
                for child in node.children {
                    match child {
                        data_text_core::GreenTree::Node(n) => {
                            if n.kind == JsonElementType::ObjectEntry {
                                fields.push(self.build_field(n, current_offset, source)?);
                            }
                            current_offset += n.byte_length as usize;
                        }
                        data_text_core::GreenTree::Leaf(l) => {
                            current_offset += l.length as usize;
                        }
                    }
                }
                Ok(JsonValueNode::Object(JsonObject { fields, span }))
            }
            JsonElementType::Array => {
                let mut elements = Vec::new();
                let mut current_offset = offset;
                for child in node.children {
                    match child {
                        data_text_core::GreenTree::Node(n) => {
                            match n.kind {
                                JsonElementType::ArrayElement
                                | JsonElementType::Value
                                | JsonElementType::Object
                                | JsonElementType::Array
                                | JsonElementType::String
                                | JsonElementType::Number
                                | JsonElementType::Boolean
                                | JsonElementType::Null => {
                                    elements.push(self.build_value(n, current_offset, source)?);
                                }
                                _ => {}
                            }
                            current_offset += n.byte_length as usize;
                        }
                        data_text_core::GreenTree::Leaf(l) => {
                            current_offset += l.length as usize;
                        }
                    }
                }
                Ok(JsonValueNode::Array(JsonArray { elements, span }))
            }
            JsonElementType::String => {
                let text = source.get_text_in(span.clone());
                let value = decode_json_string(&text);
                Ok(JsonValueNode::String(JsonString { value, span }))
            }
            JsonElementType::Number => {
                let text = source.get_text_in(span.clone());
                let integer = if text == "-0" {
                    None
                }
                else if let Ok(value) = text.parse::<i64>() {
                    Some(i128::from(value))
                }
                else if let Ok(value) = text.parse::<u64>() {
                    Some(i128::from(value))
                }
                else {
                    None
                };
                if let Some(integer) = integer {
                    return Ok(JsonValueNode::Number(JsonNumber::from_i128_at(integer, span)));
                }
                let value = text.parse::<f64>().map_err(|_| TextError::syntax_error(format!("Invalid number: {}", text), span.start, None))?;
                Ok(JsonValueNode::Number(JsonNumber { value, integer: None, span }))
            }
            JsonElementType::Boolean => {
                let text = source.get_text_in(span.clone());
                let value = text == "true";
                Ok(JsonValueNode::Boolean(JsonBoolean { value, span }))
            }
            JsonElementType::Null => Ok(JsonValueNode::Null(JsonNull { span })),
            JsonElementType::Value | JsonElementType::ArrayElement | JsonElementType::Root => {
                let mut current_offset = offset;
                for child in node.children {
                    if let data_text_core::GreenTree::Node(n) = child {
                        return self.build_value(n, current_offset, source);
                    }
                    else if let data_text_core::GreenTree::Leaf(l) = child {
                        current_offset += l.length as usize;
                    }
                }
                Err(TextError::unexpected_eof(span.start, None))
            }
            _ => Err(TextError::syntax_error(format!("Unexpected node kind: {:?}", node.kind), span.start, None)),
        }
    }

    fn build_field<'a>(&self, node: &GreenNode<'a, JsonLanguage>, offset: usize, source: &SourceText) -> Result<JsonField, TextError> {
        use crate::{lexer::token_type::JsonTokenType, parser::element_type::JsonElementType};
        let span: data_text_core::Range<usize> = (offset..offset + node.byte_length as usize).into();
        let mut name = None;
        let mut value = None;
        let mut seen_colon = false;
        let mut current_offset = offset;

        for child in node.children {
            match child {
                data_text_core::GreenTree::Node(n) => {
                    if !seen_colon {
                        if n.kind == JsonElementType::String {
                            let s_span: data_text_core::Range<usize> = (current_offset..current_offset + n.byte_length as usize).into();
                            let text = source.get_text_in(s_span.clone());
                            name = Some(JsonString { value: decode_json_string(&text), span: s_span });
                        }
                    }
                    else if value.is_none() {
                        match n.kind {
                            JsonElementType::Value
                            | JsonElementType::Object
                            | JsonElementType::Array
                            | JsonElementType::String
                            | JsonElementType::Number
                            | JsonElementType::Boolean
                            | JsonElementType::Null => {
                                value = Some(self.build_value(n, current_offset, source)?);
                            }
                            _ => {}
                        }
                    }
                    current_offset += n.byte_length as usize;
                }
                data_text_core::GreenTree::Leaf(l) => {
                    if l.kind == JsonTokenType::Colon {
                        seen_colon = true;
                    }
                    else if !seen_colon && name.is_none() && matches!(l.kind, JsonTokenType::StringLiteral | JsonTokenType::BareKey) {
                        let key_span: data_text_core::Range<usize> = (current_offset..current_offset + l.length as usize).into();
                        let text = source.get_text_in(key_span.clone());
                        let value = if l.kind == JsonTokenType::StringLiteral { decode_json_string(&text) } else { text.to_string() };
                        name = Some(JsonString { value, span: key_span });
                    }
                    current_offset += l.length as usize;
                }
            }
        }

        Ok(JsonField {
            name: name.ok_or_else(|| TextError::syntax_error("Missing field name", offset, None))?,
            value: value.ok_or_else(|| TextError::syntax_error("Missing field value", offset, None))?,
            span,
        })
    }
}

fn decode_json_string(raw: &str) -> String {
    let inner = raw.strip_prefix('"').and_then(|text| text.strip_suffix('"')).unwrap_or(raw);
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::with_capacity(inner.len());
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch != '\\' {
            out.push(ch);
            index += 1;
            continue;
        }
        index += 1;
        if index >= chars.len() {
            break;
        }
        let escaped = chars[index];
        index += 1;
        match escaped {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{08}'),
            'f' => out.push('\u{0c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let Some(mut code) = hex4(&chars, index)
                else {
                    out.push('\\');
                    out.push('u');
                    continue;
                };
                index += 4;
                if (0xD800..=0xDBFF).contains(&code)
                    && index + 5 < chars.len()
                    && chars[index] == '\\'
                    && chars[index + 1] == 'u'
                    && let Some(low) = hex4(&chars, index + 2)
                    && (0xDC00..=0xDFFF).contains(&low)
                {
                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                    index += 6;
                }
                if let Some(decoded) = char::from_u32(code) {
                    out.push(decoded);
                }
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

fn hex4(chars: &[char], start: usize) -> Option<u32> {
    if start + 4 > chars.len() {
        return None;
    }
    let mut value = 0u32;
    for &ch in &chars[start..start + 4] {
        value = value * 16 + ch.to_digit(16)?;
    }
    Some(value)
}
