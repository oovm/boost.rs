//! Source Map data structure and parsing.

use data_text_json::ast::{JsonArray, JsonField, JsonNumber, JsonObject, JsonString, JsonValueNode};

use crate::{Mapping, Result, SOURCE_MAP_VERSION, SourceMapError, vlq::vlq_decode_many};

/// Input source for source map parsing.
#[derive(Debug, Clone)]
pub enum SourceMapInput {
    /// JSON string input.
    Json(String),
    /// Byte slice input.
    Bytes(Vec<u8>),
    /// File path input.
    File(std::path::PathBuf),
}

impl From<String> for SourceMapInput {
    fn from(s: String) -> Self {
        SourceMapInput::Json(s)
    }
}

impl From<&str> for SourceMapInput {
    fn from(s: &str) -> Self {
        SourceMapInput::Json(s.to_string())
    }
}

impl From<Vec<u8>> for SourceMapInput {
    fn from(bytes: Vec<u8>) -> Self {
        SourceMapInput::Bytes(bytes)
    }
}

/// Source Map v3 representation.
///
/// This is the main data structure for working with source maps.
/// It follows the [Source Map v3 specification](https://sourcemaps.info/spec.html).
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    /// Version (always 3).
    pub version: u8,
    /// List of source file paths.
    pub sources: Vec<String>,
    /// List of source file contents (optional).
    pub sources_content: Vec<Option<String>>,
    /// List of symbol names.
    pub names: Vec<String>,
    /// Encoded mappings string.
    pub mappings: String,
    /// Output file path (optional).
    pub file: Option<String>,
    /// Source root (optional).
    pub source_root: Option<String>,
    /// Source map references (for indexed source maps).
    pub sections: Vec<SourceMapSection>,
}

/// Section in an indexed source map.
#[derive(Debug, Clone)]
pub struct SourceMapSection {
    /// Offset in the generated file.
    pub offset: SectionOffset,
    /// URL to the source map for this section.
    pub map: Option<String>,
}

/// Offset for a section.
#[derive(Debug, Clone)]
pub struct SectionOffset {
    /// Line offset.
    pub line: u32,
    /// Column offset.
    pub column: u32,
}

fn json_string(value: &str) -> JsonValueNode {
    JsonValueNode::String(JsonString { value: value.to_string(), span: (0..0).into() })
}

fn json_number(value: i128) -> JsonValueNode {
    JsonValueNode::Number(JsonNumber::from_i128(value))
}

fn json_array(items: Vec<JsonValueNode>) -> JsonValueNode {
    JsonValueNode::Array(JsonArray { elements: items, span: (0..0).into() })
}

fn json_object(fields: Vec<(&str, JsonValueNode)>) -> JsonValueNode {
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name.to_string(), span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

fn encode_pretty(value: &JsonValueNode) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

fn write_pretty(value: &JsonValueNode, indent: usize, out: &mut String) {
    match value {
        JsonValueNode::Array(array) if array.elements.is_empty() => out.push_str("[]"),
        JsonValueNode::Array(array) => {
            out.push_str("[\n");
            for (index, item) in array.elements.iter().enumerate() {
                for _ in 0..indent + 2 {
                    out.push(' ');
                }
                write_pretty(item, indent + 2, out);
                if index + 1 < array.elements.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        JsonValueNode::Object(object) if object.fields.is_empty() => out.push_str("{}"),
        JsonValueNode::Object(object) => {
            out.push_str("{\n");
            for (index, field) in object.fields.iter().enumerate() {
                for _ in 0..indent + 2 {
                    out.push(' ');
                }
                out.push_str(&json_string(&field.name.value).to_string());
                out.push_str(": ");
                write_pretty(&field.value, indent + 2, out);
                if index + 1 < object.fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn parse_section_json(value: &JsonValueNode) -> Result<SourceMapSection> {
    let object = value.as_object().ok_or_else(|| SourceMapError::JsonError("`sections` 条目必须是对象".into()))?;
    let offset_node = object.get("offset").ok_or(SourceMapError::MissingField("offset"))?;
    let offset_object = offset_node.as_object().ok_or_else(|| SourceMapError::JsonError("`sections[].offset` 必须是对象".into()))?;
    let line = offset_object
        .get("line")
        .and_then(JsonValueNode::as_i128)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| SourceMapError::JsonError("`sections[].offset.line` 必须是非负整数".into()))?;
    let column = offset_object
        .get("column")
        .and_then(JsonValueNode::as_i128)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| SourceMapError::JsonError("`sections[].offset.column` 必须是非负整数".into()))?;
    let map = match object.get("map") {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| SourceMapError::JsonError("`sections[].map` 必须是字符串或 null".into()))?
                .to_string(),
        ),
    };
    Ok(SourceMapSection { offset: SectionOffset { line, column }, map })
}

fn parse_source_map_json(text: &str) -> Result<SourceMap> {
    let root = data_text_json::parse(text).map_err(SourceMapError::JsonError)?;
    let object = root.as_object().ok_or_else(|| SourceMapError::JsonError("source map 根必须是 JSON 对象".into()))?;

    let version = object
        .get("version")
        .ok_or(SourceMapError::MissingField("version"))?
        .as_i128()
        .and_then(|value| u8::try_from(value).ok())
        .ok_or_else(|| SourceMapError::JsonError("`version` 必须是 u8 整数".into()))?;

    let sources = match object.get("sources") {
        None | Some(JsonValueNode::Null(_)) => Vec::new(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| SourceMapError::JsonError("`sources` 必须是字符串数组".into()))?
            .elements
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| SourceMapError::JsonError("`sources` 条目必须是字符串".into()))
            })
            .collect::<Result<Vec<_>>>()?,
    };

    let sources_content = match object.get("sources_content") {
        None | Some(JsonValueNode::Null(_)) => Vec::new(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| SourceMapError::JsonError("`sources_content` 必须是数组".into()))?
            .elements
            .iter()
            .map(|item| match item {
                JsonValueNode::Null(_) => Ok(None),
                other => other
                    .as_str()
                    .map(|text| Some(text.to_string()))
                    .ok_or_else(|| SourceMapError::JsonError("`sources_content` 条目必须是字符串或 null".into())),
            })
            .collect::<Result<Vec<_>>>()?,
    };

    let names = match object.get("names") {
        None | Some(JsonValueNode::Null(_)) => Vec::new(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| SourceMapError::JsonError("`names` 必须是字符串数组".into()))?
            .elements
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| SourceMapError::JsonError("`names` 条目必须是字符串".into()))
            })
            .collect::<Result<Vec<_>>>()?,
    };

    let mappings = match object.get("mappings") {
        None | Some(JsonValueNode::Null(_)) => String::new(),
        Some(value) => value
            .as_str()
            .ok_or_else(|| SourceMapError::JsonError("`mappings` 必须是字符串".into()))?
            .to_string(),
    };

    let file = match object.get("file") {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| SourceMapError::JsonError("`file` 必须是字符串".into()))?
                .to_string(),
        ),
    };

    let source_root = match object.get("source_root") {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| SourceMapError::JsonError("`source_root` 必须是字符串".into()))?
                .to_string(),
        ),
    };

    let sections = match object.get("sections") {
        None | Some(JsonValueNode::Null(_)) => Vec::new(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| SourceMapError::JsonError("`sections` 必须是数组".into()))?
            .elements
            .iter()
            .map(parse_section_json)
            .collect::<Result<Vec<_>>>()?,
    };

    Ok(SourceMap { version, sources, sources_content, names, mappings, file, source_root, sections })
}

fn source_map_to_node(source_map: &SourceMap) -> JsonValueNode {
    let mut fields = vec![
        ("version".to_string(), json_number(i128::from(source_map.version))),
        ("sources".to_string(), json_array(source_map.sources.iter().map(|source| json_string(source)).collect())),
    ];
    if !source_map.sources_content.is_empty() {
        fields.push((
            "sources_content".to_string(),
            json_array(
                source_map
                    .sources_content
                    .iter()
                    .map(|content| match content {
                        Some(text) => json_string(text),
                        None => JsonValueNode::Null(data_text_json::ast::JsonNull { span: (0..0).into() }),
                    })
                    .collect(),
            ),
        ));
    }
    fields.push(("names".to_string(), json_array(source_map.names.iter().map(|name| json_string(name)).collect())));
    fields.push(("mappings".to_string(), json_string(&source_map.mappings)));
    if let Some(file) = &source_map.file {
        fields.push(("file".to_string(), json_string(file)));
    }
    if let Some(root) = &source_map.source_root {
        fields.push(("source_root".to_string(), json_string(root)));
    }
    if !source_map.sections.is_empty() {
        fields.push((
            "sections".to_string(),
            json_array(
                source_map
                    .sections
                    .iter()
                    .map(|section| {
                        json_object(vec![
                            (
                                "offset",
                                json_object(vec![
                                    ("line", json_number(i128::from(section.offset.line))),
                                    ("column", json_number(i128::from(section.offset.column))),
                                ]),
                            ),
                            (
                                "map",
                                match &section.map {
                                    Some(map) => json_string(map),
                                    None => JsonValueNode::Null(data_text_json::ast::JsonNull { span: (0..0).into() }),
                                },
                            ),
                        ])
                    })
                    .collect(),
            ),
        ));
    }
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name, span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

/// Metadata about a source map.
#[derive(Debug, Clone)]
pub struct SourceMapMetadata {
    /// Number of sources.
    pub sources_count: usize,
    /// Number of names.
    pub names_count: usize,
    /// Number of mappings.
    pub mappings_count: usize,
    /// Number of lines.
    pub lines_count: usize,
    /// Whether sources content is included.
    pub has_sources_content: bool,
    /// Whether it's an indexed source map.
    pub is_indexed: bool,
}

impl SourceMap {
    /// Creates a new empty source map.
    pub fn new() -> Self {
        Self { version: SOURCE_MAP_VERSION, ..Default::default() }
    }

    /// Parses a source map from JSON.
    pub fn parse(json: impl Into<SourceMapInput>) -> Result<Self> {
        let input = json.into();
        let json_str = match input {
            SourceMapInput::Json(s) => s,
            SourceMapInput::Bytes(b) => String::from_utf8(b)
                .map_err(|e| SourceMapError::JsonError(e.to_string()))?,
            SourceMapInput::File(path) => {
                let content = std::fs::read_to_string(&path)?;
                content
            }
        };

        let sm = parse_source_map_json(&json_str)?;

        if sm.version != SOURCE_MAP_VERSION {
            return Err(SourceMapError::InvalidVersion(sm.version));
        }

        Ok(sm)
    }

    /// Converts the source map to JSON.
    pub fn to_json(&self) -> Result<String> {
        Ok(source_map_to_node(self).to_string())
    }

    /// Converts the source map to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        Ok(encode_pretty(&source_map_to_node(self)))
    }

    /// Adds a source file.
    pub fn add_source(&mut self, source: impl Into<String>) -> usize {
        let source_str = source.into();
        if let Some(idx) = self.sources.iter().position(|s| s == &source_str) {
            idx
        }
        else {
            self.sources.push(source_str);
            self.sources_content.push(None);
            self.sources.len() - 1
        }
    }

    /// Adds a name.
    pub fn add_name(&mut self, name: impl Into<String>) -> usize {
        let name_str = name.into();
        if let Some(idx) = self.names.iter().position(|n| n == &name_str) {
            idx
        }
        else {
            self.names.push(name_str);
            self.names.len() - 1
        }
    }

    /// Sets the content for a source.
    pub fn set_source_content(&mut self, index: usize, content: impl Into<String>) {
        if index < self.sources_content.len() {
            self.sources_content[index] = Some(content.into());
        }
    }

    /// Gets the source path at an index.
    pub fn get_source(&self, index: usize) -> Option<&str> {
        self.sources.get(index).map(|s| s.as_str())
    }

    /// Gets the name at an index.
    pub fn get_name(&self, index: usize) -> Option<&str> {
        self.names.get(index).map(|s| s.as_str())
    }

    /// Gets the source content at an index.
    pub fn get_source_content(&self, index: usize) -> Option<Option<&String>> {
        self.sources_content.get(index).map(|c| c.as_ref())
    }

    /// Parses all mappings into a vector.
    pub fn parse_mappings(&self) -> Result<Vec<Mapping>> {
        let mut mappings = Vec::new();
        let mut generated_line = 0u32;
        let mut generated_column = 0u32;
        let mut source_index = 0u32;
        let mut original_line = 0u32;
        let mut original_column = 0u32;
        let mut name_index = 0u32;

        for line in self.mappings.split(';') {
            if line.is_empty() {
                generated_line += 1;
                generated_column = 0;
                continue;
            }

            for segment in line.split(',') {
                if segment.is_empty() {
                    continue;
                }

                let values = vlq_decode_many(segment)?;

                generated_column = (generated_column as i32 + values.get(0).copied().unwrap_or(0)) as u32;

                let mut mapping = Mapping::generated_only(generated_line, generated_column);

                if values.len() >= 5 {
                    source_index = (source_index as i32 + values[1]) as u32;
                    original_line = (original_line as i32 + values[2]) as u32;
                    original_column = (original_column as i32 + values[3]) as u32;

                    mapping.source_index = Some(source_index);
                    mapping.original_line = Some(original_line);
                    mapping.original_column = Some(original_column);

                    if values.len() >= 6 {
                        name_index = (name_index as i32 + values[5]) as u32;
                        mapping.name_index = Some(name_index);
                    }
                }

                mappings.push(mapping);
            }

            generated_line += 1;
            generated_column = 0;
        }

        Ok(mappings)
    }

    /// Returns metadata about this source map.
    pub fn metadata(&self) -> SourceMapMetadata {
        let mappings = self.parse_mappings().ok();
        let lines_count = self.mappings.split(';').count();

        SourceMapMetadata {
            sources_count: self.sources.len(),
            names_count: self.names.len(),
            mappings_count: mappings.map(|m| m.len()).unwrap_or(0),
            lines_count,
            has_sources_content: self.sources_content.iter().any(|c| c.is_some()),
            is_indexed: !self.sections.is_empty(),
        }
    }

    /// Generates the inline source map comment.
    pub fn to_inline_comment(&self) -> Result<String> {
        use data_encoding::representation::Base64;
        let json = self.to_json()?;
        let encoded = Base64::standard_strict().encode_text(json.as_bytes());
        Ok(format!("//# sourceMappingURL=data:application/json;base64,{}", encoded))
    }

    /// Generates the external source map comment.
    pub fn to_external_comment(&self, filename: &str) -> String {
        format!("//# sourceMappingURL={}", filename)
    }

    /// Checks if this is an indexed source map.
    pub fn is_indexed(&self) -> bool {
        !self.sections.is_empty()
    }

    /// Checks if this source map has sources content.
    pub fn has_sources_content(&self) -> bool {
        self.sources_content.iter().any(|c| c.is_some())
    }

    /// Returns the full source path for a source index.
    pub fn get_full_source_path(&self, index: usize) -> Option<String> {
        self.sources.get(index).map(|source| if let Some(ref root) = self.source_root { format!("{}{}", root, source) } else { source.clone() })
    }
}

impl Default for SourceMapMetadata {
    fn default() -> Self {
        Self { sources_count: 0, names_count: 0, mappings_count: 0, lines_count: 0, has_sources_content: false, is_indexed: false }
    }
}
