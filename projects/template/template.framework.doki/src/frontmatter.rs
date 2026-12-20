//! Front matter split for Markdown sources (`---` YAML or `+++` TOML).

use data_model::{DataObject, DataValue};

use crate::error::{CoreError, CoreResult};

/// Parsed page metadata + remaining Markdown body.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedDocument {
    /// Metadata extracted from the front matter block.
    pub front_matter: FrontMatter,
    /// Markdown body left after the front matter block.
    pub body: String,
}

/// Page metadata decoded from YAML or TOML front matter.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FrontMatter {
    /// Page title used by templates and the head.
    pub title: Option<String>,
    /// Optional meta description.
    pub description: Option<String>,
    /// Front matter `type` (`home` / `post` / `page`), validated by the site model.
    pub page_type: Option<String>,
    /// Explicit layout name overriding the type default.
    pub layout: Option<String>,
    /// Publication date as written in the front matter.
    pub date: Option<String>,
    /// Draft pages are excluded from a production build.
    pub draft: bool,
    /// Sort weight within a page type; lower sorts first.
    pub weight: Option<i64>,
    /// Front matter `tags` sequence — the only input for tag taxonomy aggregation.
    pub tags: Vec<String>,
    /// Front matter `lang` overrides the site `lang` for this page's locale.
    pub lang: Option<String>,
    /// Full table as data for plugin / template context later.
    pub fields: DataObject,
}

impl FrontMatter {
    /// Decode the known metadata keys from a raw front matter table.
    pub fn from_map(fields: DataObject) -> Self {
        let title = string_field(&fields, "title");
        let description = string_field(&fields, "description");
        let page_type = string_field(&fields, "type");
        let layout = string_field(&fields, "layout");
        let date = string_field(&fields, "date");
        let draft = bool_field(&fields, "draft").unwrap_or(false);
        let weight = i64_field(&fields, "weight");
        let tags = tags_field(&fields);
        let lang = string_field(&fields, "lang");
        Self { title, description, page_type, layout, date, draft, weight, tags, lang, fields }
    }
}

/// Split optional front matter from Markdown source.
pub fn parse_document(source: &str) -> CoreResult<ParsedDocument> {
    let trimmed = strip_bom(source);
    if let Some(doc) = try_delimited(trimmed, "---")? {
        return Ok(doc);
    }
    if let Some(doc) = try_delimited(trimmed, "+++")? {
        return Ok(doc);
    }
    Ok(ParsedDocument { front_matter: FrontMatter::default(), body: trimmed.to_string() })
}

fn try_delimited(source: &str, fence: &str) -> CoreResult<Option<ParsedDocument>> {
    let first = source.lines().next().unwrap_or("").trim_end_matches('\r');
    if first != fence {
        return Ok(None);
    }
    let rest = match source.find('\n') {
        Some(i) => &source[i + 1..],
        None => return Ok(None),
    };
    let close = format!("\n{fence}");
    let Some(end) = rest.find(&close)
    else {
        return Err(CoreError::build(format!("unclosed front matter delimiter `{fence}`")));
    };
    let matter = &rest[..end];
    let after = &rest[end + close.len()..];
    let body = after.strip_prefix('\n').unwrap_or(after).to_string();
    let fields = if fence == "---" { parse_yaml_map(matter)? } else { parse_toml_map(matter)? };
    Ok(Some(ParsedDocument { front_matter: FrontMatter::from_map(fields), body }))
}

fn parse_yaml_map(matter: &str) -> CoreResult<DataObject> {
    if matter.trim().is_empty() {
        return Ok(DataObject::new());
    }
    let mut lines = Vec::new();
    for line in matter.lines() {
        let trimmed = strip_yaml_comment(line);
        if trimmed.trim().is_empty() {
            continue;
        }
        let indent = trimmed.len() - trimmed.trim_start_matches(' ').len();
        lines.push((indent, trimmed.trim().to_string()));
    }
    if lines.is_empty() {
        return Ok(DataObject::new());
    }
    let mut index = 0;
    let value = parse_yaml_block(&lines, &mut index, lines[0].0).map_err(|message| CoreError::build(format!("invalid YAML front matter: {message}")))?;
    if index < lines.len() {
        return Err(CoreError::build("invalid YAML front matter: unexpected indentation"));
    }
    match value {
        DataValue::Object(map) => Ok(map),
        DataValue::Null => Ok(DataObject::new()),
        other => Err(CoreError::build(format!("front matter must be a mapping, got {other}"))),
    }
}

/// Strip a YAML comment outside quoted strings.
fn strip_yaml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote = None;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' && active == b'"' {
                index += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
        }
        else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        }
        else if byte == b'#' && (index == 0 || bytes[index - 1].is_ascii_whitespace()) {
            return &line[..index];
        }
        index += 1;
    }
    line
}

fn parse_yaml_block(lines: &[(usize, String)], index: &mut usize, indent: usize) -> std::result::Result<DataValue, String> {
    let (_, first) = lines.get(*index).ok_or_else(|| "missing block".to_string())?;
    if first == "-" || first.starts_with("- ") {
        let mut items = Vec::new();
        while let Some((line_indent, content)) = lines.get(*index) {
            if *line_indent < indent {
                break;
            }
            if *line_indent != indent || !(content == "-" || content.starts_with("- ")) {
                break;
            }
            let remainder = content.strip_prefix('-').unwrap_or(content).trim();
            *index += 1;
            if remainder.is_empty() {
                let next_indent = lines.get(*index).map(|(next, _)| *next).unwrap_or(indent);
                if next_indent > indent {
                    items.push(parse_yaml_block(lines, index, next_indent)?);
                }
                else {
                    items.push(DataValue::Null);
                }
            }
            else if let Some((key, value)) = split_mapping_entry(remainder) {
                let mut map = DataObject::new();
                if value.is_empty() {
                    let next_indent = lines.get(*index).map(|(next, _)| *next).unwrap_or(indent);
                    if next_indent > indent {
                        map.insert(key, parse_yaml_block(lines, index, next_indent)?);
                    }
                    else {
                        map.insert(key, DataValue::Null);
                    }
                }
                else {
                    map.insert(key, parse_yaml_inline(&value)?);
                }
                while let Some((line_indent, content)) = lines.get(*index) {
                    if *line_indent <= indent || content.starts_with("- ") || content == "-" {
                        break;
                    }
                    let Some((nested_key, nested_value)) = split_mapping_entry(content) else {
                        break;
                    };
                    let base_indent = *line_indent;
                    *index += 1;
                    if nested_value.is_empty() {
                        let next_indent = lines.get(*index).map(|(next, _)| *next).unwrap_or(base_indent);
                        if next_indent > base_indent {
                            map.insert(nested_key, parse_yaml_block(lines, index, next_indent)?);
                        }
                        else {
                            map.insert(nested_key, DataValue::Null);
                        }
                    }
                    else {
                        map.insert(nested_key, parse_yaml_inline(&nested_value)?);
                    }
                }
                items.push(DataValue::Object(map));
            }
            else {
                items.push(parse_yaml_inline(remainder)?);
            }
        }
        Ok(DataValue::Array(items))
    }
    else {
        let mut map = DataObject::new();
        while let Some((line_indent, content)) = lines.get(*index) {
            if *line_indent < indent {
                break;
            }
            if *line_indent != indent {
                return Err(format!("unexpected indentation at `{content}`"));
            }
            let Some((key, value)) = split_mapping_entry(content) else {
                return Err(format!("expected `key: value`, got `{content}`"));
            };
            *index += 1;
            if value.is_empty() {
                let next_indent = lines.get(*index).map(|(next, _)| *next).unwrap_or(indent);
                if next_indent > indent {
                    map.insert(key, parse_yaml_block(lines, index, next_indent)?);
                }
                else {
                    map.insert(key, DataValue::Null);
                }
            }
            else {
                map.insert(key, parse_yaml_inline(&value)?);
            }
        }
        Ok(DataValue::Object(map))
    }
}

fn split_mapping_entry(line: &str) -> Option<(String, String)> {
    let mut quote = None;
    let bytes = line.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if let Some(active) = quote {
            if byte == active && (index == 0 || bytes[index - 1] != b'\\' || active != b'"') {
                quote = None;
            }
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
            continue;
        }
        if byte == b':' && (index + 1 == bytes.len() || bytes[index + 1].is_ascii_whitespace()) {
            let key = parse_yaml_key(line[..index].trim())?;
            return Some((key, line[index + 1..].trim().to_string()));
        }
    }
    None
}

fn parse_yaml_key(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let value = parse_yaml_inline(raw).ok()?;
    match value {
        DataValue::String(text) => Some(text),
        DataValue::Integer(number) => Some(number.to_string()),
        DataValue::Unsigned(number) => Some(number.to_string()),
        DataValue::Float(number) => Some(number.to_string()),
        DataValue::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn parse_yaml_inline(raw: &str) -> std::result::Result<DataValue, String> {
    let text = raw.trim();
    if text.is_empty() || text == "~" || text == "null" || text == "Null" || text == "NULL" {
        return Ok(DataValue::Null);
    }
    if let Some(inner) = text.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        let items = split_flow_items(inner)?;
        let mut values = Vec::with_capacity(items.len());
        for item in items {
            if !item.trim().is_empty() {
                values.push(parse_yaml_inline(&item)?);
            }
        }
        return Ok(DataValue::Array(values));
    }
    if let Some(inner) = text.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) {
        let items = split_flow_items(inner)?;
        let mut map = DataObject::new();
        for item in items {
            if item.trim().is_empty() {
                continue;
            }
            let (key, value) = split_mapping_entry(item.trim()).ok_or_else(|| format!("invalid inline mapping entry `{item}`"))?;
            map.insert(key, parse_yaml_inline(&value)?);
        }
        return Ok(DataValue::Object(map));
    }
    if let Some(inner) = text.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        return Ok(DataValue::String(unescape_double_quoted(inner)?));
    }
    if let Some(inner) = text.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')) {
        return Ok(DataValue::String(inner.replace("''", "'")));
    }
    if text.eq_ignore_ascii_case("true") {
        return Ok(DataValue::Bool(true));
    }
    if text.eq_ignore_ascii_case("false") {
        return Ok(DataValue::Bool(false));
    }
    if let Ok(integer) = text.parse::<i128>() {
        return Ok(DataValue::Integer(integer));
    }
    if let Ok(float) = text.parse::<f64>()
        && float.is_finite()
    {
        return Ok(DataValue::Float(float));
    }
    Ok(DataValue::String(text.to_string()))
}

fn split_flow_items(inner: &str) -> std::result::Result<Vec<String>, String> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut quote = None;
    let bytes = inner.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' && active == b'"' {
                index += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
        }
        else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' | b'{' => depth += 1,
                b']' | b'}' => {
                    if depth == 0 {
                        return Err("unbalanced flow collection".to_string());
                    }
                    depth -= 1;
                }
                b',' if depth == 0 => {
                    items.push(inner[start..index].to_string());
                    start = index + 1;
                }
                _ => {}
            }
        }
        index += 1;
    }
    if quote.is_some() || depth != 0 {
        return Err("unclosed quoted string or flow collection".to_string());
    }
    items.push(inner[start..].to_string());
    Ok(items)
}

fn unescape_double_quoted(inner: &str) -> std::result::Result<String, String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Err("trailing escape in quoted string".to_string());
        };
        match escaped {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '0' => out.push('\0'),
            'u' => {
                let hex: String = chars.by_ref().take(4).collect();
                if hex.len() != 4 {
                    return Err("incomplete unicode escape".to_string());
                }
                let code = u32::from_str_radix(&hex, 16).map_err(|_| "invalid unicode escape".to_string())?;
                out.push(char::from_u32(code).ok_or_else(|| "invalid unicode scalar".to_string())?);
            }
            other => return Err(format!("unsupported escape `\\{other}`")),
        }
    }
    Ok(out)
}

fn parse_toml_map(matter: &str) -> CoreResult<DataObject> {
    if matter.trim().is_empty() {
        return Ok(DataObject::new());
    }
    let value = data_text_toml::parse_data(matter).map_err(|e| CoreError::build(format!("invalid TOML front matter: {e}")))?;
    match value {
        DataValue::Object(map) => Ok(map),
        other => Err(CoreError::build(format!("front matter must be a mapping, got {other}"))),
    }
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn scalar_to_string(value: &DataValue) -> Option<String> {
    match value {
        DataValue::String(text) => Some(text.clone()),
        DataValue::Integer(number) => Some(number.to_string()),
        DataValue::Unsigned(number) => Some(number.to_string()),
        DataValue::Float(number) => Some(number.to_string()),
        DataValue::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn string_field(fields: &DataObject, key: &str) -> Option<String> {
    scalar_to_string(fields.get(key)?)
}

fn bool_field(fields: &DataObject, key: &str) -> Option<bool> {
    match fields.get(key)? {
        DataValue::Bool(b) => Some(*b),
        DataValue::String(s) => match s.as_str() {
            "true" | "True" | "yes" | "1" => Some(true),
            "false" | "False" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn i64_field(fields: &DataObject, key: &str) -> Option<i64> {
    match fields.get(key)? {
        DataValue::Integer(number) => i64::try_from(*number).ok(),
        DataValue::Unsigned(number) => i64::try_from(*number).ok(),
        DataValue::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Front matter `tags` sequence as raw strings; non-array values contribute nothing.
fn tags_field(fields: &DataObject) -> Vec<String> {
    match fields.get("tags") {
        Some(DataValue::Array(items)) => items.iter().filter_map(scalar_to_string).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_front_matter() {
        let doc = parse_document("---\ntitle: Hello\ntype: page\ndraft: true\nweight: 3\n---\n\n# Body\n").unwrap();
        assert_eq!(doc.front_matter.title.as_deref(), Some("Hello"));
        assert_eq!(doc.front_matter.page_type.as_deref(), Some("page"));
        assert!(doc.front_matter.draft);
        assert_eq!(doc.front_matter.weight, Some(3));
        assert!(doc.body.contains("# Body"));
    }

    #[test]
    fn parses_toml_front_matter() {
        let doc = parse_document("+++\ntitle = \"Tom\"\ndraft = false\n+++\nHi\n").unwrap();
        assert_eq!(doc.front_matter.title.as_deref(), Some("Tom"));
        assert!(!doc.front_matter.draft);
        assert_eq!(doc.body.trim(), "Hi");
    }

    #[test]
    fn no_front_matter_keeps_body() {
        let doc = parse_document("# Just md\n").unwrap();
        assert!(doc.front_matter.title.is_none());
        assert_eq!(doc.body, "# Just md\n");
    }

    #[test]
    fn lang_override_is_extracted() {
        let doc = parse_document("---\ntitle: T\nlang: zh-TW\n---\n\nx\n").unwrap();
        assert_eq!(doc.front_matter.lang.as_deref(), Some("zh-TW"));
        let missing = parse_document("---\ntitle: T\n---\n\nx\n").unwrap();
        assert!(missing.front_matter.lang.is_none());
    }

    #[test]
    fn tags_sequence_is_extracted_and_non_arrays_are_ignored() {
        let doc = parse_document("---\ntags: [Meta, 技术, 42]\n---\n\nx\n").unwrap();
        assert_eq!(doc.front_matter.tags, ["Meta", "技术", "42"]);
        let scalar = parse_document("---\ntags: Meta\n---\n\nx\n").unwrap();
        assert!(scalar.front_matter.tags.is_empty());
        let missing = parse_document("---\ntitle: T\n---\n\nx\n").unwrap();
        assert!(missing.front_matter.tags.is_empty());
    }
}
