//! Deterministic number formatting and XML escaping.

/// Format one coordinate for SVG output.
///
/// Rounds to six decimals so serialized documents stay byte-stable, and
/// normalizes every zero (including negative zero) to `0`.
pub fn number(value: f64) -> String {
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if rounded == 0.0 { "0".to_string() } else { rounded.to_string() }
}

/// Escape the five predefined XML entities.
pub fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// Serialize a `points` attribute list: `x,y` pairs separated by spaces.
pub fn points_attr(points: impl IntoIterator<Item = (f64, f64)>) -> String {
    let mut data = String::new();
    for (index, (x, y)) in points.into_iter().enumerate() {
        if index > 0 {
            data.push(' ');
        }
        data.push_str(&number(x));
        data.push(',');
        data.push_str(&number(y));
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_rounds_to_six_decimals_and_normalizes_zero() {
        assert_eq!(number(240.0), "240");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(1.0 / 3.0), "0.333333");
        assert_eq!(number(0.000_000_4), "0");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(-1.25), "-1.25");
    }

    #[test]
    fn escape_covers_the_xml_predefined_entities() {
        assert_eq!(escape("<A> & \"B\" 'C'"), "&lt;A&gt; &amp; &quot;B&quot; &apos;C&apos;");
    }

    #[test]
    fn points_join_with_spaces() {
        assert_eq!(points_attr([(1.0, 2.5), (3.0, 4.0)]), "1,2.5 3,4");
        assert_eq!(points_attr([]), "");
    }
}
