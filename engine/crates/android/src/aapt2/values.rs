//! AGP's JVM resource compiler and native aapt2 disagree on whitespace around
//! partially quoted strings. Keep native parsing, escaping and space folding.
use super::ResFile;
use crate::error::{At, Result};

pub(super) fn adjusted(file: &ResFile) -> Result<Option<String>> {
    if !file.is_values() {
        return Ok(None);
    }
    let bytes = std::fs::read(&file.path).at(&file.path)?;
    // Leave encoding and XML diagnostics to aapt2.
    Ok(std::str::from_utf8(&bytes).ok().and_then(adjust))
}

fn space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn adjust(xml: &str) -> Option<String> {
    // Most values files have no text with both quotes and edge whitespace.
    // Check decoded text only if the raw spelling could qualify.
    if !xml.contains("<![CDATA[")
        && !xml.split('<').filter_map(|s| s.split_once('>')).any(|(_, s)| {
            (s.starts_with(space) || s.ends_with(space) || s.contains("&#") || s.contains('>')) && (s.contains('"') || s.contains("&quot;") || s.contains("&#"))
        })
    {
        return None;
    }
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut output = String::new();
    let mut cursor = 0;
    let root = doc.root_element();
    for node in root.descendants().filter(|n| n.is_element()) {
        let Some(parent) = node.parent_element() else { continue };
        let string = if parent == root {
            node.has_tag_name("string") || (node.has_tag_name("item") && node.attribute("type") == Some("string"))
        } else {
            node.has_tag_name("item") && parent.parent_element() == Some(root) && (parent.has_tag_name("string-array") || parent.has_tag_name("plurals"))
        };
        // Spans use different trimming rules and their offsets must not move.
        if !string || node.children().any(|n| !n.is_text()) {
            continue;
        }
        let Some(value) = node.text() else { continue };
        let (left, right) = edges(value);
        if left || right {
            // Empty quotes protect an edge from aapt2's trim without quoting
            // its whitespace. In particular, newlines still fold to one space.
            let range = node.range();
            let start = node.first_child()?.range().start;
            let end = range.start + xml[range.clone()].rfind("</")?;
            for at in [left.then_some(start), right.then_some(end)].into_iter().flatten() {
                output.push_str(&xml[cursor..at]);
                output.push_str("\"\"");
                cursor = at;
            }
        }
    }
    if cursor == 0 {
        return None;
    }
    output.push_str(&xml[cursor..]);
    Some(output)
}

fn edges(value: &str) -> (bool, bool) {
    // XmlStringBuilder trims each side only as far as the first/last
    // unescaped quote, and only when no other text lies beyond that quote.
    let left = value.starts_with(space);
    let right = value.ends_with(space);
    if !(left || right) || !value.contains('"') {
        return (false, false);
    }
    let text = value.trim_matches(space);
    let mut chars = text.char_indices();
    let mut quoted = false;
    let mut last = None;
    while let Some((index, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' => {
                quoted = !quoted;
                last = Some(index);
            }
            _ => {}
        }
    }
    match last {
        Some(i) if !quoted => (left && !text.starts_with('"'), right && i + 1 < text.len()),
        _ => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_only_the_edge_beyond_a_quoted_part() {
        for (value, expected) in [
            ("  a \"b\" c \n", "\"\"  a \"b\" c \n\"\""),
            (" a &quot;b&quot;  ", "\"\" a &quot;b&quot;  "),
            (" &#34;b&#34; c ", " &#34;b&#34; c \"\""),
            ("<![CDATA[<a href=\"x\">a</a>\n]]>", "<![CDATA[<a href=\"x\">a</a>\n]]>\"\""),
            (" <![CDATA[a \"b\" c]]> ", "\"\" <![CDATA[a \"b\" c]]> \"\""),
        ] {
            let xml = |s: &str| format!(r#"<resources><string name="a">{s}</string></resources>"#);
            let fixed = adjust(&xml(value)).unwrap();
            assert_eq!(fixed, xml(expected));
            assert_eq!(adjust(&fixed), None);
        }
    }

    #[test]
    fn ordinary_escaped_quoted_and_styled_values_are_untouched() {
        for value in [
            r#" "a" "#,
            " abc ",
            "a \"b\" c",
            r#" a \"b\" c "#,
            r#" "a" b "c" "#,
            r#" a "b "#,
            r#" a "b" <b>c</b> "#,
            " @string/other ",
        ] {
            assert_eq!(adjust(&format!(r#"<resources><string name="a">{value}</string></resources>"#)), None);
        }
        assert_eq!(adjust(r#"<resources><color name="a"> a "b" c </color></resources>"#), None);
        assert_eq!(adjust(r#"<resources><string> a "b" c "#), None);
    }
}
