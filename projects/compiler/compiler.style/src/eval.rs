//! SCSS 语句求值。

use std::collections::{HashMap, HashSet};

use crate::parse::{self, Item, MixinDef};
use crate::value::{
    evaluate_builtin, eval_arithmetic, format_number, is_truthy, parse_number_unit, split_top_level, strip_quotes, find_top_level, compare_values,
};
use crate::{Error, Importer, Result};

/// 求值后的中间输出节点。
#[derive(Clone, Debug)]
pub enum Out {
    Rule { selectors: Vec<String>, decls: Vec<(String, String)> },
    At { prelude: String, children: Vec<Out> },
    DeclBlock { prelude: String, decls: Vec<(String, String)> },
    Raw(String),
}

struct ContentCtx {
    items: Vec<Item>,
    scopes: Vec<HashMap<String, String>>,
}

struct Env<'a> {
    importer: &'a dyn Importer,
    scopes: Vec<HashMap<String, String>>,
    mixins: HashMap<String, MixinDef>,
    extends: Vec<(String, String)>,
    imported_once: HashSet<String>,
    import_stack: Vec<String>,
    content_stack: Vec<ContentCtx>,
    depth: usize,
}

const MAX_DEPTH: usize = 128;
const MAX_LOOP: usize = 10_000;

/// 求值入口：返回 CSS 文本。
pub fn evaluate(items: &[Item], importer: &dyn Importer, from: Option<&str>) -> Result<String> {
    let mut env = Env {
        importer,
        scopes: vec![HashMap::new()],
        mixins: HashMap::new(),
        extends: Vec::new(),
        imported_once: HashSet::new(),
        import_stack: Vec::new(),
        content_stack: Vec::new(),
        depth: 0,
    };
    if let Some(id) = from {
        env.import_stack.push(id.to_string());
    }
    let mut out = Vec::new();
    env.eval_items(items, None, from, &mut out)?;
    Ok(crate::emit::render(&out, &env.extends))
}

impl<'a> Env<'a> {
    fn error(&self, message: impl Into<String>, line: usize) -> Error {
        Error::new(message, line, 1)
    }

    fn lookup_var(&self, name: &str) -> Option<&String> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value);
            }
        }
        None
    }

    fn set_var(&mut self, name: &str, value: String, default: bool, global: bool) {
        if default && self.lookup_var(name).is_some() {
            return;
        }
        if global {
            self.scopes[0].insert(name.to_string(), value);
            return;
        }
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), value);
                return;
            }
        }
        if let Some(current) = self.scopes.last_mut() {
            current.insert(name.to_string(), value);
        }
    }

    fn flush(&self, pending: &mut Vec<(String, String)>, selectors: Option<&[String]>, out: &mut Vec<Out>) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        let Some(selectors) = selectors else {
            return Err(Error::new("declaration outside a rule", 1, 1));
        };
        out.push(Out::Rule { selectors: selectors.to_vec(), decls: std::mem::take(pending) });
        Ok(())
    }

    fn eval_items(&mut self, items: &[Item], selectors: Option<&[String]>, from: Option<&str>, out: &mut Vec<Out>) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err(Error::new("stylesheet nesting too deep", 1, 1));
        }
        let result = self.eval_items_inner(items, selectors, from, out);
        self.depth -= 1;
        result
    }

    fn eval_items_inner(&mut self, items: &[Item], selectors: Option<&[String]>, from: Option<&str>, out: &mut Vec<Out>) -> Result<()> {
        let mut pending: Vec<(String, String)> = Vec::new();
        for item in items {
            match item {
                Item::Decl { name, value, line } => {
                    if selectors.is_none() {
                        return Err(self.error("declaration outside a rule", *line));
                    }
                    let resolved_name = self.resolve_value(name)?;
                    let resolved_value = self.resolve_value(value)?;
                    pending.push((resolved_name, resolved_value));
                }
                Item::Var { name, value, default, global, line } => {
                    let resolved = self.resolve_value(value).map_err(|error| self.relocate(error, *line))?;
                    self.set_var(name, resolved, *default, *global);
                }
                Item::Mixin(def) => {
                    self.mixins.insert(def.name.clone(), def.clone());
                }
                Item::Rule { prelude, body, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let resolved = self.resolve_selector(prelude).map_err(|error| self.relocate(error, *line))?;
                    let combined = combine_selectors(selectors, &resolved);
                    if combined.is_empty() {
                        continue;
                    }
                    self.eval_items(body, Some(&combined), from, out)?;
                }
                Item::AtRule { name, prelude, body, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let resolved_prelude = self.resolve_value(prelude).map_err(|error| self.relocate(error, *line))?;
                    let header = if resolved_prelude.is_empty() {
                        format!("@{name}")
                    }
                    else {
                        format!("@{name} {resolved_prelude}")
                    };
                    match body {
                        None => out.push(Out::Raw(format!("{header};"))),
                        Some(body) => match name.as_str() {
                            "at-root" => self.eval_items(body, None, from, out)?,
                            "font-face" | "page" | "property" | "counter-style" | "viewport" | "font-feature-values" => {
                                let sentinel = vec![String::new()];
                                let mut inner = Vec::new();
                                self.eval_items(body, Some(&sentinel), from, &mut inner)?;
                                let decls = collect_decls(&inner);
                                out.push(Out::DeclBlock { prelude: header, decls });
                            }
                            "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "-o-keyframes" => {
                                let mut children = Vec::new();
                                self.eval_items(body, None, from, &mut children)?;
                                out.push(Out::At { prelude: header, children });
                            }
                            _ => {
                                let mut children = Vec::new();
                                self.eval_items(body, selectors, from, &mut children)?;
                                out.push(Out::At { prelude: header, children });
                            }
                        },
                    }
                }
                Item::Include { name, args, content, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let Some(def) = self.mixins.get(name).cloned() else {
                        return Err(self.error(format!("undefined mixin '{name}'"), *line));
                    };
                    self.scopes.push(HashMap::new());
                    let bind_result = self.bind_args(&def.params, args, &def.name, *line);
                    if let Err(error) = bind_result {
                        self.scopes.pop();
                        return Err(error);
                    }
                    let had_content = self.content_stack.len();
                    if let Some(content) = content {
                        let caller_scopes = self.scopes[..self.scopes.len() - 1].to_vec();
                        self.content_stack.push(ContentCtx { items: content.clone(), scopes: caller_scopes });
                    }
                    let body_result = self.eval_items(&def.body, selectors, from, out);
                    if self.content_stack.len() > had_content {
                        self.content_stack.pop();
                    }
                    self.scopes.pop();
                    body_result?;
                }
                Item::Import { targets, use_once, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    for target in targets {
                        let specifier = strip_quotes(target).to_string();
                        if is_css_import(&specifier) {
                            out.push(Out::Raw(format!("@import {target};")));
                            continue;
                        }
                        let Some(file) = self.importer.resolve(&specifier, from) else {
                            return Err(self.error(format!("cannot resolve import '{specifier}'"), *line));
                        };
                        if *use_once && self.imported_once.contains(&file.id) {
                            continue;
                        }
                        if self.import_stack.iter().any(|id| id == &file.id) {
                            return Err(self.error(format!("import cycle detected at '{}'", file.id), *line));
                        }
                        if *use_once {
                            self.imported_once.insert(file.id.clone());
                        }
                        let items = parse::parse(&file.source)?;
                        self.import_stack.push(file.id.clone());
                        let result = self.eval_items(&items, selectors, Some(&file.id), out);
                        self.import_stack.pop();
                        result?;
                    }
                }
                Item::If { branches, else_body, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let mut matched = false;
                    for (condition, body) in branches {
                        if self.eval_condition(condition).map_err(|error| self.relocate(error, *line))? {
                            self.eval_items(body, selectors, from, out)?;
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        if let Some(body) = else_body {
                            self.eval_items(body, selectors, from, out)?;
                        }
                    }
                }
                Item::Each { vars, list, body, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let resolved = self.resolve_value(list).map_err(|error| self.relocate(error, *line))?;
                    let entries = expand_each_entries(&resolved, vars.len());
                    let mut iterations = 0usize;
                    for entry in entries {
                        iterations += 1;
                        if iterations > MAX_LOOP {
                            return Err(self.error("@each loop exceeded iteration limit", *line));
                        }
                        self.scopes.push(HashMap::new());
                        for (name, value) in vars.iter().zip(entry.iter()) {
                            if let Some(current) = self.scopes.last_mut() {
                                current.insert(name.clone(), value.clone());
                            }
                        }
                        let result = self.eval_items(body, selectors, from, out);
                        self.scopes.pop();
                        result?;
                    }
                }
                Item::For { var, from: from_expr, to, inclusive, body, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let start_text = self.resolve_value(from_expr).map_err(|error| self.relocate(error, *line))?;
                    let end_text = self.resolve_value(to).map_err(|error| self.relocate(error, *line))?;
                    let (start, unit) = parse_number_unit(&start_text).ok_or_else(|| self.error(format!("invalid @for start '{start_text}'"), *line))?;
                    let (end, _) = parse_number_unit(&end_text).ok_or_else(|| self.error(format!("invalid @for end '{end_text}'"), *line))?;
                    let step = if start <= end { 1.0 } else { -1.0 };
                    let mut value = start;
                    let mut iterations = 0usize;
                    loop {
                        let continue_loop = if step > 0.0 { if *inclusive { value <= end + 1e-9 } else { value < end - 1e-9 } } else if *inclusive { value >= end - 1e-9 } else { value > end + 1e-9 };
                        if !continue_loop {
                            break;
                        }
                        iterations += 1;
                        if iterations > MAX_LOOP {
                            return Err(self.error("@for loop exceeded iteration limit", *line));
                        }
                        self.scopes.push(HashMap::new());
                        if let Some(current) = self.scopes.last_mut() {
                            current.insert(var.clone(), format!("{}{unit}", format_number(value)));
                        }
                        let result = self.eval_items(body, selectors, from, out);
                        self.scopes.pop();
                        result?;
                        value += step;
                    }
                }
                Item::While { cond, body, line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let mut iterations = 0usize;
                    while self.eval_condition(cond).map_err(|error| self.relocate(error, *line))? {
                        iterations += 1;
                        if iterations > MAX_LOOP {
                            return Err(self.error("@while loop exceeded iteration limit", *line));
                        }
                        self.eval_items(body, selectors, from, out)?;
                    }
                }
                Item::Content { line } => {
                    self.flush(&mut pending, selectors, out)?;
                    let Some(content) = self.content_stack.pop() else {
                        return Err(self.error("@content outside a mixin content block", *line));
                    };
                    let saved = std::mem::replace(&mut self.scopes, content.scopes);
                    let result = self.eval_items(&content.items, selectors, from, out);
                    let evaluated_scopes = std::mem::replace(&mut self.scopes, saved);
                    self.content_stack.push(ContentCtx { items: content.items, scopes: evaluated_scopes });
                    result?;
                }
                Item::Extend { selector, line } => {
                    let resolved = self.resolve_selector(selector).map_err(|error| self.relocate(error, *line))?;
                    if let Some(current) = selectors {
                        for extender in current {
                            if !extender.is_empty() {
                                self.extends.push((resolved.clone(), extender.clone()));
                            }
                        }
                    }
                }
                Item::Noop => {}
            }
        }
        self.flush(&mut pending, selectors, out)?;
        Ok(())
    }

    fn relocate(&self, error: Error, line: usize) -> Error {
        if error.line() == 1 {
            Error::new(error.message().to_string(), line, error.column())
        }
        else {
            error
        }
    }

    fn bind_args(&mut self, params: &[(String, Option<String>)], raw_args: &str, mixin: &str, line: usize) -> Result<()> {
        let mut positional: Vec<String> = Vec::new();
        let mut keywords: HashMap<String, String> = HashMap::new();
        if !raw_args.trim().is_empty() {
            for part in split_top_level(raw_args, ',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                if let Some(rest) = part.strip_prefix('$') {
                    if let Some(colon) = find_top_level(rest, ':') {
                        keywords.insert(rest[..colon].trim().to_string(), rest[colon + 1..].trim().to_string());
                        continue;
                    }
                }
                positional.push(part.to_string());
            }
        }
        let mut position = 0usize;
        for (name, default) in params {
            let raw = if let Some(value) = keywords.get(name) {
                Some(value.clone())
            }
            else if position < positional.len() {
                let value = positional[position].clone();
                position += 1;
                Some(value)
            }
            else {
                default.clone()
            };
            let Some(raw) = raw else {
                return Err(self.error(format!("missing argument ${name} for mixin '{mixin}'"), line));
            };
            let value = self.resolve_value(&raw).map_err(|error| self.relocate(error, line))?;
            if let Some(current) = self.scopes.last_mut() {
                current.insert(name.clone(), value);
            }
        }
        Ok(())
    }

    /// 选择器求值：先处理插值与变量，再拼接父选择器。
    fn resolve_selector(&self, prelude: &str) -> Result<String> {
        let raw = self.resolve_value(prelude)?;
        Ok(raw.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// 值求值：插值、变量替换、内置函数与算术。
    fn resolve_value(&self, raw: &str) -> Result<String> {
        let mut current = interpolate(raw, self)?;
        current = self.substitute_vars(&current)?;
        current = self.evaluate_functions(&current, 0)?;
        let trimmed = current.trim();
        if let Some(result) = eval_arithmetic(trimmed) {
            return Ok(result);
        }
        Ok(trimmed.to_string())
    }

    fn substitute_vars(&self, input: &str) -> Result<String> {
        let mut out = String::with_capacity(input.len());
        let mut chars = input.char_indices().peekable();
        let mut quote: Option<char> = None;
        while let Some((_, ch)) = chars.next() {
            if let Some(active) = quote {
                out.push(ch);
                if ch == '\\' {
                    if let Some((_, next)) = chars.next() {
                        out.push(next);
                    }
                }
                else if ch == active {
                    quote = None;
                }
                continue;
            }
            if ch == '"' || ch == '\'' {
                quote = Some(ch);
                out.push(ch);
                continue;
            }
            if ch == '$' {
                let mut name = String::new();
                while let Some(&(_, next)) = chars.peek() {
                    if next.is_ascii_alphanumeric() || next == '_' || next == '-' {
                        name.push(next);
                        chars.next();
                    }
                    else {
                        break;
                    }
                }
                if name.is_empty() {
                    out.push('$');
                    continue;
                }
                let Some(value) = self.lookup_var(&name) else {
                    return Err(Error::new(format!("undefined variable ${name}"), 1, 1));
                };
                out.push_str(value);
                continue;
            }
            out.push(ch);
        }
        Ok(out)
    }

    fn evaluate_functions(&self, input: &str, depth: usize) -> Result<String> {
        if depth > 64 {
            return Err(Error::new("function evaluation nesting too deep", 1, 1));
        }
        let mut current = input.to_string();
        let mut rounds = 0;
        loop {
            rounds += 1;
            if rounds > 256 {
                break;
            }
            let Some(call) = find_function_call(&current) else {
                break;
            };
            let (start, end, name, raw_args) = call;
            let replacement = if name == "if" {
                let args = split_top_level(&raw_args, ',');
                if args.len() != 3 {
                    break;
                }
                let condition = self.resolve_value(args[0])?;
                let truthy = self.eval_condition(&condition)?;
                let chosen = if truthy { args[1] } else { args[2] };
                self.resolve_value(chosen)?
            }
            else {
                let mut evaluated = Vec::new();
                let mut valid = true;
                for arg in split_top_level(&raw_args, ',') {
                    let trimmed = arg.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match self.resolve_value(trimmed) {
                        Ok(value) => evaluated.push(value),
                        Err(_) => {
                            valid = false;
                            break;
                        }
                    }
                }
                if !valid {
                    break;
                }
                match evaluate_builtin(&name, &evaluated) {
                    Some(value) => value,
                    None => {
                        // 未知函数保留原文，继续扫描后续调用。
                        let tail = self.evaluate_functions(&current[end..], depth + 1)?;
                        return Ok(format!("{}{tail}", &current[..end]));
                    }
                }
            };
            current = format!("{}{}{}", &current[..start], replacement, &current[end..]);
        }
        Ok(current)
    }

    fn eval_condition(&self, raw: &str) -> Result<bool> {
        let resolved = self.resolve_value(raw)?;
        let trimmed = strip_outer_parens(resolved.trim());
        for part in split_keyword(trimmed, " or ") {
            let mut all = true;
            for clause in split_keyword(part, " and ") {
                if !self.eval_clause(clause)? {
                    all = false;
                    break;
                }
            }
            if all {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn eval_clause(&self, clause: &str) -> Result<bool> {
        let clause = strip_outer_parens(clause.trim());
        if let Some(rest) = clause.strip_prefix("not ") {
            return Ok(!self.eval_clause(rest.trim())?);
        }
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if let Some(index) = find_top_level(clause, op.chars().next().unwrap()) {
                if clause[index..].starts_with(op) {
                    let left = &clause[..index];
                    let right = &clause[index + op.len()..];
                    return Ok(compare_values(left, op, right));
                }
            }
        }
        Ok(is_truthy(&self.resolve_value(clause)?))
    }
}

fn collect_decls(nodes: &[Out]) -> Vec<(String, String)> {
    let mut decls = Vec::new();
    for node in nodes {
        match node {
            Out::Rule { decls: rule_decls, .. } => decls.extend(rule_decls.iter().cloned()),
            Out::DeclBlock { decls: block_decls, .. } => decls.extend(block_decls.iter().cloned()),
            Out::At { children, .. } => decls.extend(collect_decls(children)),
            Out::Raw(_) => {}
        }
    }
    decls
}

fn is_css_import(specifier: &str) -> bool {
    specifier.ends_with(".css") || specifier.starts_with("http://") || specifier.starts_with("https://") || specifier.starts_with("//") || specifier.starts_with("url(")
}

fn combine_selectors(parents: Option<&[String]>, child: &str) -> Vec<String> {
    let children: Vec<&str> = split_top_level(child, ',')
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    match parents {
        None => children.into_iter().map(str::to_string).collect(),
        Some(parents) => {
            let mut out = Vec::new();
            for child in children {
                if child.contains('&') {
                    for parent in parents {
                        out.push(child.replace('&', parent));
                    }
                }
                else {
                    for parent in parents {
                        if parent.trim().is_empty() {
                            out.push(child.to_string());
                        }
                        else {
                            out.push(format!("{parent} {child}"));
                        }
                    }
                }
            }
            out
        }
    }
}

fn interpolate(input: &str, env: &Env<'_>) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find("#{") {
        out.push_str(&rest[..index]);
        let after = &rest[index + 2..];
        let mut depth = 1i32;
        let mut end = None;
        let mut quote: Option<char> = None;
        let mut chars = after.char_indices().peekable();
        while let Some((offset, ch)) = chars.next() {
            if let Some(active) = quote {
                if ch == '\\' {
                    chars.next();
                }
                else if ch == active {
                    quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => quote = Some(ch),
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            return Err(Error::new("unterminated interpolation", 1, 1));
        };
        let inner = &after[..end];
        out.push_str(&env.resolve_value(inner)?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn expand_each_entries(value: &str, var_count: usize) -> Vec<Vec<String>> {
    let trimmed = value.trim();
    if trimmed.starts_with('(') && trimmed.ends_with(')') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut entries = Vec::new();
        let mut all_maps = !inner.trim().is_empty();
        for part in split_top_level(inner, ',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some(colon) = find_top_level(part, ':') {
                entries.push(vec![part[..colon].trim().to_string(), part[colon + 1..].trim().to_string()]);
            }
            else {
                all_maps = false;
                entries.push(vec![part.to_string()]);
            }
        }
        if all_maps {
            return entries;
        }
    }
    let items = crate::value::parse_list_items(trimmed);
    if var_count >= 2 {
        items
            .into_iter()
            .map(|item| {
                let parts: Vec<String> = item.split_whitespace().map(str::to_string).collect();
                if parts.len() >= var_count {
                    parts
                }
                else {
                    vec![item]
                }
            })
            .collect()
    }
    else {
        items.into_iter().map(|item| vec![item]).collect()
    }
}

fn strip_outer_parens(mut input: &str) -> &str {
    loop {
        let trimmed = input.trim();
        if trimmed.starts_with('(') && trimmed.ends_with(')') {
            let mut depth = 0i32;
            let mut whole = true;
            for (index, ch) in trimmed.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 && index != trimmed.len() - 1 {
                            whole = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if whole {
                input = &trimmed[1..trimmed.len() - 1];
                continue;
            }
        }
        return trimmed;
    }
}

fn split_keyword<'a>(input: &'a str, keyword: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0i32;
    let bytes = input.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => paren += 1,
            b')' => paren -= 1,
            _ => {}
        }
        if paren == 0 && input[index..].starts_with(keyword) {
            parts.push(&input[start..index]);
            index += keyword.len();
            start = index;
            continue;
        }
        index += 1;
    }
    parts.push(&input[start..]);
    parts
}

/// 在文本中查找最左侧的已知内置函数调用（或 `if(...)`）。
fn find_function_call(input: &str) -> Option<(usize, usize, String, String)> {
    const NAMES: &[&str] = &[
        "if", "rgb", "rgba", "hsl", "hsla", "lighten", "darken", "saturate", "desaturate", "adjust-hue", "fade-in", "fade-out", "opacify",
        "transparentize", "mix", "invert", "complement", "quote", "unquote", "to-upper-case", "to-lower-case", "str-length", "str-slice",
        "str-index", "length", "nth", "join", "append", "index", "map-get", "map-has-key", "map-keys", "map-values", "map-merge", "abs",
        "ceil", "floor", "round", "percentage", "unit", "unitless", "min", "max",
    ];
    let bytes = input.as_bytes();
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => {
                quote = Some(byte);
                index += 1;
                continue;
            }
            _ => {}
        }
        if byte.is_ascii_alphabetic() || byte == b'-' || byte == b'_' {
            let previous_ident = index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || matches!(bytes[index - 1], b'_' | b'-' | b'$' | b'.'));
            let start = index;
            while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'-' || bytes[index] == b'_') {
                index += 1;
            }
            let name = &input[start..index];
            if !previous_ident && index < bytes.len() && bytes[index] == b'(' && NAMES.contains(&name) {
                if let Some(close) = find_matching_paren(input, index) {
                    let args = input[index + 1..close].to_string();
                    return Some((start, close + 1, name.to_string(), args));
                }
            }
            continue;
        }
        index += 1;
    }
    None
}

fn find_matching_paren(input: &str, open: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut index = open;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}
