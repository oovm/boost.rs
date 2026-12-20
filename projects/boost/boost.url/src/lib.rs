//! 内部 URL 解析、引用解析、修改与序列化。
//!
//! 支持特殊协议（`http` / `https` / `ws` / `wss` / `ftp` / `file`）的常规解析、
//! 相对引用合并、点段规范化、默认端口省略与基本百分号编码。

#![doc = include_str!("../readme.md")]
#![warn(missing_docs)]

use std::fmt::{self, Debug, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// URL 解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl Display for ParseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

/// URL 源（scheme + host + port）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    serialized: String,
}

impl Origin {
    /// ASCII 序列化文本。
    pub fn ascii_serialization(&self) -> String {
        self.serialized.clone()
    }

    /// Unicode 序列化文本。
    pub fn unicode_serialization(&self) -> String {
        self.serialized.clone()
    }
}

impl Display for Origin {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialized)
    }
}

/// 解析后的 URL。
#[derive(Clone, PartialEq, Eq)]
pub struct Url {
    scheme: String,
    username: String,
    password: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
    has_authority: bool,
    serialized: String,
}

impl Url {
    /// 解析绝对 URL。
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        let cleaned = trim_input(input);
        let colon = cleaned.find(':').ok_or_else(|| ParseError::new("relative URL without a base"))?;
        let scheme = &cleaned[..colon];
        if !valid_scheme(scheme) {
            return Err(ParseError::new(format!("invalid URL scheme `{scheme}`")));
        }
        let scheme = scheme.to_ascii_lowercase();
        let rest = &cleaned[colon + 1..];
        let special = is_special(&scheme);
        let mut url = Url {
            scheme: scheme.clone(),
            username: String::new(),
            password: None,
            host: None,
            port: None,
            path: String::new(),
            query: None,
            fragment: None,
            has_authority: false,
            serialized: String::new(),
        };

        if scheme == "file" {
            let rest = rest.strip_prefix("//").unwrap_or(rest);
            url.has_authority = true;
            let (authority, _tail) = split_authority(rest);
            if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
                url.host = Some(authority.to_ascii_lowercase());
            }
            let after = &rest[authority.len()..];
            let (path, query, fragment) = split_path_query_fragment(after);
            url.path = normalize_path(&encode_path(path, true), true);
            if url.path.is_empty() {
                url.path.push('/');
            }
            url.query = query.map(encode_query);
            url.fragment = fragment.map(encode_fragment);
        }
        else if special {
            let rest = if let Some(after) = rest.strip_prefix("//") {
                after
            }
            else {
                rest.trim_start_matches(['/', '\\'])
            };
            url.has_authority = true;
            let (authority, tail) = split_authority(rest);
            if authority.is_empty() {
                return Err(ParseError::new("empty host"));
            }
            parse_authority(&mut url, authority)?;
            let (raw_path, query, fragment) = split_path_query_fragment(tail);
            let encoded_path = encode_path(raw_path, true);
            let mut path = normalize_path(&encoded_path, true);
            if path.is_empty() {
                path.push('/');
            }
            url.path = path;
            url.query = query.map(encode_query);
            url.fragment = fragment.map(encode_fragment);
        }
        else {
            // 非特殊协议：保持不透明路径。
            let (body, fragment) = match rest.split_once('#') {
                Some((before, after)) => (before, Some(after)),
                None => (rest, None),
            };
            let (body, query) = match body.split_once('?') {
                Some((before, after)) => (before, Some(after)),
                None => (body, None),
            };
            url.path = body.to_string();
            url.query = query.map(encode_query);
            url.fragment = fragment.map(encode_fragment);
        }

        url.refresh();
        Ok(url)
    }

    /// 协议名（小写）。
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// 主机文本，IPv6 保留方括号。
    pub fn host_str(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// 显式端口（默认端口已被规范化移除）。
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// 显式端口或协议默认端口。
    pub fn port_or_known_default(&self) -> Option<u16> {
        self.port.or_else(|| default_port(&self.scheme))
    }

    /// 路径文本。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 查询字符串。
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// 片段。
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// 用户名（保持百分号编码）。
    pub fn username(&self) -> &str {
        &self.username
    }

    /// 密码（保持百分号编码）。
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// 完整 URL 文本。
    pub fn as_str(&self) -> &str {
        &self.serialized
    }

    /// URL 源。
    pub fn origin(&self) -> Origin {
        if matches!(self.scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
            let mut text = format!("{}://", self.scheme);
            if let Some(host) = &self.host {
                text.push_str(host);
                if let Some(port) = self.port {
                    text.push(':');
                    text.push_str(&port.to_string());
                }
            }
            Origin { serialized: text }
        }
        else {
            Origin { serialized: "null".to_string() }
        }
    }

    /// 相对引用解析。
    pub fn join(&self, input: &str) -> Result<Url, ParseError> {
        let reference = trim_input(input);
        if reference.is_empty() {
            let mut out = self.clone();
            out.fragment = None;
            out.refresh();
            return Ok(out);
        }
        if has_scheme(reference) {
            return Url::parse(reference);
        }
        if let Some(after) = reference.strip_prefix("//") {
            return Url::parse(&format!("{}://{after}", self.scheme));
        }
        let prefix = self.scheme_authority_prefix();
        if reference.starts_with('/') {
            return Url::parse(&format!("{prefix}{reference}"));
        }
        if reference.starts_with('?') {
            return Url::parse(&format!("{prefix}{}{reference}", self.path));
        }
        if reference.starts_with('#') {
            let mut out = self.clone();
            out.fragment = Some(encode_fragment(&reference[1..]));
            out.refresh();
            return Ok(out);
        }
        let base_path = if self.path.is_empty() { "/" } else { &self.path };
        let directory = match base_path.rfind('/') {
            Some(index) => &base_path[..=index],
            None => "/",
        };
        Url::parse(&format!("{prefix}{directory}{reference}"))
    }

    /// 查询参数的可变写入视图。
    pub fn query_pairs_mut(&mut self) -> QueryPairsMut<'_> {
        QueryPairsMut { url: self }
    }

    /// 路径段的可变写入视图。
    pub fn path_segments_mut(&mut self) -> Result<PathSegmentsMut<'_>, ()> {
        if !self.has_authority {
            return Err(());
        }
        Ok(PathSegmentsMut { url: self })
    }

    /// 修改片段。
    pub fn set_fragment(&mut self, fragment: Option<&str>) {
        self.fragment = fragment.map(encode_fragment);
        self.refresh();
    }

    /// 修改路径。
    pub fn set_path(&mut self, path: &str) {
        let encoded = encode_path(path, true);
        let mut normalized = normalize_path(&encoded, true);
        if self.has_authority && !normalized.starts_with('/') {
            normalized.insert(0, '/');
        }
        self.path = normalized;
        self.refresh();
    }

    /// 修改查询字符串。
    pub fn set_query(&mut self, query: Option<&str>) {
        self.query = query.map(encode_query);
        self.refresh();
    }

    /// 修改端口。
    pub fn set_port(&mut self, port: Option<u16>) -> Result<(), ParseError> {
        if let Some(port) = port
            && port == 0
        {
            return Err(ParseError::new("invalid port 0"));
        }
        self.port = port.filter(|port| Some(*port) != default_port(&self.scheme));
        self.refresh();
        Ok(())
    }

    /// 修改主机。
    pub fn set_host(&mut self, host: Option<&str>) -> Result<(), ParseError> {
        match host {
            None => {
                if is_special(&self.scheme) {
                    return Err(ParseError::new("cannot remove host from a special URL"));
                }
                self.host = None;
            }
            Some(value) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return Err(ParseError::new("empty host"));
                }
                self.host = Some(trimmed.to_ascii_lowercase());
            }
        }
        self.refresh();
        Ok(())
    }

    /// 从本地文件路径生成 `file:` URL。
    pub fn from_file_path(path: impl AsRef<Path>) -> Result<Url, ParseError> {
        let path = path.as_ref();
        let text = path.to_string_lossy().replace('\\', "/");
        let normalized = if cfg!(windows) {
            if !text.starts_with('/') {
                format!("/{text}")
            }
            else {
                text
            }
        }
        else {
            text
        };
        let encoded = encode_path(&normalized, false);
        let url_text = format!("file://{encoded}");
        Url::parse(&url_text)
    }

    /// 转换为本地文件路径。
    pub fn to_file_path(&self) -> Result<PathBuf, ParseError> {
        if self.scheme != "file" {
            return Err(ParseError::new("URL scheme is not file"));
        }
        if let Some(host) = &self.host
            && !host.eq_ignore_ascii_case("localhost")
        {
            return Err(ParseError::new("file URL has a remote host"));
        }
        let decoded = percent_decode(&self.path);
        if cfg!(windows) {
            let trimmed = decoded.trim_start_matches('/');
            if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
                return Ok(PathBuf::from(trimmed.replace('/', "\\")));
            }
            if decoded.starts_with('/') {
                return Ok(PathBuf::from(decoded.replace('/', "\\")));
            }
            return Err(ParseError::new("file URL path is not absolute"));
        }
        if !decoded.starts_with('/') {
            return Err(ParseError::new("file URL path is not absolute"));
        }
        Ok(PathBuf::from(decoded))
    }

    fn scheme_authority_prefix(&self) -> String {
        let mut prefix = format!("{}://", self.scheme);
        if !self.username.is_empty() || self.password.is_some() {
            prefix.push_str(&self.username);
            if let Some(password) = &self.password {
                prefix.push(':');
                prefix.push_str(password);
            }
            prefix.push('@');
        }
        if let Some(host) = &self.host {
            prefix.push_str(host);
        }
        if let Some(port) = self.port {
            prefix.push(':');
            prefix.push_str(&port.to_string());
        }
        prefix
    }

    fn refresh(&mut self) {
        let mut text = String::new();
        text.push_str(&self.scheme);
        text.push(':');
        if self.has_authority {
            text.push_str("//");
            if !self.username.is_empty() || self.password.is_some() {
                text.push_str(&self.username);
                if let Some(password) = &self.password {
                    text.push(':');
                    text.push_str(password);
                }
                text.push('@');
            }
            if let Some(host) = &self.host {
                text.push_str(host);
            }
            if let Some(port) = self.port {
                text.push(':');
                text.push_str(&port.to_string());
            }
        }
        text.push_str(&self.path);
        if let Some(query) = &self.query {
            text.push('?');
            text.push_str(query);
        }
        if let Some(fragment) = &self.fragment {
            text.push('#');
            text.push_str(fragment);
        }
        self.serialized = text;
    }
}

/// `query_pairs_mut` 返回的查询参数写入器。
pub struct QueryPairsMut<'a> {
    url: &'a mut Url,
}

impl<'a> QueryPairsMut<'a> {
    /// 追加一个 `name=value` 查询参数。
    pub fn append_pair(&mut self, name: &str, value: &str) -> &mut Self {
        let pair = format!("{}={}", form_encode(name), form_encode(value));
        match &mut self.url.query {
            Some(query) => {
                if !query.is_empty() {
                    query.push('&');
                }
                query.push_str(&pair);
            }
            None => self.url.query = Some(pair),
        }
        self.url.refresh();
        self
    }

    /// 清空查询字符串。
    pub fn clear(&mut self) -> &mut Self {
        self.url.query = None;
        self.url.refresh();
        self
    }

    /// 结束写入并返回 URL。
    pub fn finish(self) -> &'a mut Url {
        self.url
    }
}

/// `path_segments_mut` 返回的路径段写入器。
pub struct PathSegmentsMut<'a> {
    url: &'a mut Url,
}

impl<'a> PathSegmentsMut<'a> {
    /// 追加一个路径段。
    pub fn push(&mut self, segment: &str) -> &mut Self {
        let encoded = encode_segment(segment);
        if self.url.path.is_empty() || self.url.path == "/" {
            self.url.path = format!("/{encoded}");
        }
        else if self.url.path.ends_with('/') {
            self.url.path.push_str(&encoded);
        }
        else {
            self.url.path.push('/');
            self.url.path.push_str(&encoded);
        }
        self.url.refresh();
        self
    }

    /// 移除最后一个路径段。
    pub fn pop(&mut self) -> &mut Self {
        while self.url.path.ends_with('/') && self.url.path.len() > 1 {
            self.url.path.pop();
        }
        if let Some(index) = self.url.path.rfind('/') {
            if index == 0 {
                self.url.path.truncate(1);
            }
            else {
                self.url.path.truncate(index);
            }
        }
        else {
            self.url.path.clear();
        }
        self.url.refresh();
        self
    }

    /// 清空路径段。
    pub fn clear(&mut self) -> &mut Self {
        self.url.path.clear();
        self.url.refresh();
        self
    }

    /// 批量追加路径段。
    pub fn extend<I, S>(&mut self, segments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for segment in segments {
            self.push(segment.as_ref());
        }
        self
    }
}

fn form_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        }
        else if byte == b' ' {
            out.push('+');
        }
        else {
            push_percent(&mut out, byte);
        }
    }
    out
}

fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for &byte in segment.as_bytes() {
        if is_segment_byte(byte) {
            out.push(byte as char);
        }
        else {
            push_percent(&mut out, byte);
        }
    }
    out
}

fn is_segment_byte(byte: u8) -> bool {
    is_path_byte(byte) && byte != b'/'
}

impl Debug for Url {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Url").field(&self.serialized).finish()
    }
}

impl Display for Url {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialized)
    }
}

impl Hash for Url {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.serialized.hash(state);
    }
}

impl FromStr for Url {
    type Err = ParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Url::parse(input)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Url {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.serialized)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Url {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Url::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "data-model")]
impl data_model::ToData for Url {
    fn to_data(&self) -> data_model::DataValue {
        data_model::DataValue::String(self.serialized.clone())
    }
}

#[cfg(feature = "data-model")]
impl data_model::FromData for Url {
    fn from_data(value: &data_model::DataValue) -> Result<Self, data_model::DataError> {
        let text = value
            .as_str()
            .ok_or_else(|| data_model::DataError::new(format!("expected URL string, found {}", value.kind())))?;
        Url::parse(text).map_err(|error| data_model::DataError::new(error.to_string()))
    }
}

fn trim_input(input: &str) -> &str {
    input.trim_matches(|ch: char| ch <= ' ' || ch == '\u{7f}')
}

fn valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

fn has_scheme(input: &str) -> bool {
    let Some(colon) = input.find(':') else {
        return false;
    };
    valid_scheme(&input[..colon])
}

fn is_special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn split_authority(input: &str) -> (&str, &str) {
    let end = input.find(|ch| matches!(ch, '/' | '?' | '#' | '\\')).unwrap_or(input.len());
    (&input[..end], &input[end..])
}

fn parse_authority(url: &mut Url, authority: &str) -> Result<(), ParseError> {
    let (userinfo, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, rest)) => (Some(userinfo), rest),
        None => (None, authority),
    };
    if let Some(userinfo) = userinfo {
        let (username, password) = match userinfo.split_once(':') {
            Some((username, password)) => (username, Some(password)),
            None => (userinfo, None),
        };
        url.username = username.to_string();
        url.password = password.map(str::to_string);
    }
    let mut host_part = host_port;
    let mut port = None;
    if host_port.starts_with('[') {
        let Some(end) = host_port.find(']') else {
            return Err(ParseError::new("unterminated IPv6 host"));
        };
        host_part = &host_port[..=end];
        let rest = &host_port[end + 1..];
        if let Some(port_text) = rest.strip_prefix(':') {
            port = Some(parse_port(port_text)?);
        }
        else if !rest.is_empty() {
            return Err(ParseError::new("unexpected text after IPv6 host"));
        }
    }
    else if let Some((host, port_text)) = host_port.rsplit_once(':')
        && host_port.matches(':').count() == 1
    {
        host_part = host;
        if !port_text.is_empty() {
            port = Some(parse_port(port_text)?);
        }
    }
    if host_part.is_empty() {
        return Err(ParseError::new("empty host"));
    }
    url.host = Some(host_part.to_ascii_lowercase());
    url.port = port.filter(|port| Some(*port) != default_port(&url.scheme));
    Ok(())
}

fn parse_port(text: &str) -> Result<u16, ParseError> {
    let port = text.parse::<u16>().map_err(|_| ParseError::new(format!("invalid port `{text}`")))?;
    if port == 0 {
        return Err(ParseError::new("invalid port 0"));
    }
    Ok(port)
}

fn split_path_query_fragment(input: &str) -> (&str, Option<&str>, Option<&str>) {
    let (without_fragment, fragment) = match input.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (input, None),
    };
    let (path, query) = match without_fragment.split_once('?') {
        Some((before, after)) => (before, Some(after)),
        None => (without_fragment, None),
    };
    (path, query, fragment)
}

fn normalize_path(path: &str, replace_backslash: bool) -> String {
    let input = if replace_backslash { path.replace('\\', "/") } else { path.to_string() };
    if input.is_empty() {
        return String::new();
    }
    let absolute = input.starts_with('/');
    let trailing_slash = input.ends_with('/') || input.ends_with("/.") || input.ends_with("/..");
    let mut segments: Vec<&str> = Vec::new();
    for segment in input.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = String::new();
    if absolute {
        out.push('/');
    }
    out.push_str(&segments.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    if out.is_empty() && absolute {
        out.push('/');
    }
    out
}

fn encode_path(path: &str, preserve_empty: bool) -> String {
    if path.is_empty() && preserve_empty {
        return String::new();
    }
    let mut out = String::with_capacity(path.len());
    for &byte in path.as_bytes() {
        if is_path_byte(byte) {
            out.push(byte as char);
        }
        else {
            push_percent(&mut out, byte);
        }
    }
    out
}

fn encode_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for &byte in query.as_bytes() {
        if is_query_byte(byte) {
            out.push(byte as char);
        }
        else {
            push_percent(&mut out, byte);
        }
    }
    out
}

fn encode_fragment(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    for &byte in fragment.as_bytes() {
        if is_fragment_byte(byte) {
            out.push(byte as char);
        }
        else {
            push_percent(&mut out, byte);
        }
    }
    out
}

fn is_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'@' | b'/'
                | b'%'
        )
}

fn is_query_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'@' | b'/' | b'?'
                | b'&' | b'%'
        )
}

fn is_fragment_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b':' | b'@' | b'/'
                | b'?' | b'%'
        )
}

fn push_percent(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(byte >> 4) as usize] as char);
    out.push(HEX[(byte & 0x0f) as usize] as char);
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push(high << 4 | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_http_url() {
        let url = Url::parse("HTTP://Example.COM:80/a/./b/../c?x=1#frag").unwrap();
        assert_eq!(url.scheme(), "http");
        assert_eq!(url.host_str(), Some("example.com"));
        assert_eq!(url.port(), None);
        assert_eq!(url.path(), "/a/c");
        assert_eq!(url.query(), Some("x=1"));
        assert_eq!(url.fragment(), Some("frag"));
        assert_eq!(url.as_str(), "http://example.com/a/c?x=1#frag");
    }

    #[test]
    fn resolves_relative_references() {
        let base = Url::parse("https://example.com/dir/page?old=1").unwrap();
        assert_eq!(base.join("next").unwrap().as_str(), "https://example.com/dir/next");
        assert_eq!(base.join("../up?q=2").unwrap().as_str(), "https://example.com/up?q=2");
        assert_eq!(base.join("/root#f").unwrap().as_str(), "https://example.com/root#f");
        assert_eq!(base.join("//other.test/x").unwrap().as_str(), "https://other.test/x");
        assert_eq!(base.join("#new").unwrap().as_str(), "https://example.com/dir/page?old=1#new");
    }

    #[test]
    fn parses_userinfo_and_proxy_form() {
        let url = Url::parse("http://user:secret@127.0.0.1:7897").unwrap();
        assert_eq!(url.username(), "user");
        assert_eq!(url.password(), Some("secret"));
        assert_eq!(url.port(), Some(7897));
        assert_eq!(url.path(), "/");
        assert!(Url::parse("127.0.0.1:7897").is_err());
    }

    #[test]
    fn origins_compare_scheme_host_and_port() {
        let a = Url::parse("https://example.com/a").unwrap();
        let b = Url::parse("https://example.com:443/b").unwrap();
        let c = Url::parse("http://example.com/a").unwrap();
        assert_eq!(a.origin(), b.origin());
        assert_ne!(a.origin(), c.origin());
        assert_eq!(a.origin().ascii_serialization(), "https://example.com");
    }

    #[test]
    fn mutates_query_and_path_segments() {
        let mut url = Url::parse("https://api.github.com/").unwrap();
        url.path_segments_mut().unwrap().extend(["repos", "owner", "repo"]).pop();
        assert_eq!(url.as_str(), "https://api.github.com/repos/owner");
        url.query_pairs_mut().append_pair("per_page", "30").append_pair("branch", "feature branch");
        assert_eq!(url.as_str(), "https://api.github.com/repos/owner?per_page=30&branch=feature+branch");
    }

    #[test]
    fn file_round_trip() {
        let url = Url::parse("file:///seq").unwrap();
        assert_eq!(url.host_str(), None);
        assert_eq!(url.as_str(), "file:///seq");
        assert_eq!(url.to_file_path().unwrap(), PathBuf::from(if cfg!(windows) { "\\seq" } else { "/seq" }));
    }
}
