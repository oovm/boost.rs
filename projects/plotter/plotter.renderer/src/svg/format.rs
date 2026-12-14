//! 确定性数值格式化与 XML 转义。

/// 格式化一个 SVG 输出坐标。
///
/// 舍入到六位小数以保证序列化文档逐字节稳定，并把所有零（含负零）归一为 `0`。
pub fn number(value: f64) -> String {
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if rounded == 0.0 { "0".to_string() } else { rounded.to_string() }
}

/// 转义五个 XML 预定义实体。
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

/// 序列化 `points` 属性：以空格分隔的 `x,y` 对。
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
        assert_eq!(points_attr(Vec::<(f64, f64)>::new()), "");
    }
}
