//! Minimal Maya ASCII tokenizer: quoted strings are preserved as one token,
//! outside quotes statements split on whitespace.

/// Split one statement into tokens, honoring double-quoted strings.
#[must_use]
pub fn tokenize(statement: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;

    let mut chars = statement.chars().peekable();
    while let Some(character) = chars.next() {
        if in_quote && character == '\\' && chars.peek().is_some_and(|&c| c == '"' || c == '\\') {
            current.push(chars.next().unwrap());
            continue;
        }
        if character == '"' {
            if in_quote {
                tokens.push(std::mem::take(&mut current));
            }
            in_quote = !in_quote;
            continue;
        }
        if character.is_whitespace() && !in_quote {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(character);
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    // A trailing statement separator may cling to the last token.
    if let Some(last) = tokens.last_mut() {
        *last = last.trim_end_matches(';').to_string();
    }
    tokens.retain(|token| !token.is_empty());
    tokens
}

/// Split a full ASCII scene into statements on `;` outside quoted strings.
#[must_use]
pub fn split_statements(text: &str) -> Vec<&str> {
    let mut statements = Vec::new();
    let mut start = 0;
    let mut in_quote = false;
    let bytes = text.as_bytes();

    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quote && *byte == b'\\' {
            escaped = true;
            continue;
        }
        if *byte == b'"' {
            in_quote = !in_quote;
        }
        else if *byte == b';' && !in_quote {
            statements.push(&text[start..index]);
            start = index + 1;
        }
    }
    let tail = &text[start..];
    if !tail.trim().is_empty() {
        statements.push(tail);
    }
    statements
}
