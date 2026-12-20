//! PHP behaviour the prompts depend on byte for byte.
//!
//! The prompts Laravel built and the ones this program builds must be the same
//! bytes (spec/writer-runner.md, "Parity"): OpenAI's prefix cache keys on them,
//! and the parity fixtures compare them. So the few PHP functions whose output
//! reaches a prompt or a stored column are reproduced here, quirks included,
//! rather than approximated with their nearest Rust cousin.

use serde_json::Value;

/// `json_encode($v, JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE)`.
///
/// PHP indents with four spaces, escapes `/` as `\/` (no
/// JSON_UNESCAPED_SLASHES), writes control characters as lowercase `\u00xx`,
/// still escapes U+2028/U+2029, and prints a whole float as an integer. serde_json's
/// pretty printer differs on all of these.
pub fn json_pretty(v: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, v, 0, true);
    out
}

/// `json_encode($v, JSON_UNESCAPED_UNICODE)`: the compact form.
pub fn json_compact(v: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, v, 0, false);
    out
}

fn write_value(out: &mut String, v: &Value, depth: usize, pretty: bool) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&php_number(n)),
        Value::String(s) => write_string(out, s),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1, pretty);
                write_value(out, item, depth + 1, pretty);
            }
            newline(out, depth, pretty);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1, pretty);
                write_string(out, k);
                out.push_str(if pretty { ": " } else { ":" });
                write_value(out, item, depth + 1, pretty);
            }
            newline(out, depth, pretty);
            out.push('}');
        }
    }
}

fn newline(out: &mut String, depth: usize, pretty: bool) {
    if pretty {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("    ");
        }
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// PHP with serialize_precision -1 (checked on the server, 2026-12-19): the
/// shortest round-trip form, and a whole float prints as an integer
/// (json_encode(1.0) is "1").
fn php_number(n: &serde_json::Number) -> String {
    if n.is_i64() || n.is_u64() {
        return n.to_string();
    }
    let f = n.as_f64().unwrap_or(0.0);
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// PHP's `trim()` default set: " \t\n\r\0\x0B".
pub fn trim(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\0' | '\x0B'))
}

/// `mb_substr($s, 0, $len)`: characters, not bytes.
pub fn mb_prefix(s: &str, len: usize) -> String {
    s.chars().take(len).collect()
}

/// `mb_strlen`.
pub fn mb_len(s: &str) -> usize {
    s.chars().count()
}

/// `strip_tags($html)`: drops everything from `<` to the matching `>`,
/// quotes inside a tag included, and HTML comments. Like PHP, a `<` followed
/// by whitespace is text, and an unterminated tag runs to the end.
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let chars: Vec<char> = html.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '<' && chars.get(i + 1).is_some_and(|n| !n.is_whitespace()) {
            // A comment ends at "-->", not the first ">".
            if chars[i..].starts_with(&['<', '!', '-', '-']) {
                let rest: String = chars[i + 4..].iter().collect();
                match rest.find("-->") {
                    Some(end) => i += 4 + rest[..end].chars().count() + 3,
                    None => i = chars.len(),
                }
                continue;
            }
            let mut quote: Option<char> = None;
            i += 1;
            while i < chars.len() {
                let d = chars[i];
                match quote {
                    Some(q) if d == q => quote = None,
                    Some(_) => {}
                    None if d == '"' || d == '\'' => quote = Some(d),
                    None if d == '>' => {
                        i += 1;
                        break;
                    }
                    None => {}
                }
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// `html_entity_decode($s, ENT_QUOTES | ENT_HTML5)`.
pub fn html_entity_decode(s: &str) -> String {
    html_escape::decode_html_entities(s).into_owned()
}

/// `mb_strtolower`.
pub fn lower(s: &str) -> String {
    s.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pretty_matches_php() {
        let v = json!({"name": "Le Désir", "url": "a/b", "list": ["x", 1, 1.5, 2.0], "empty": [], "obj": {}});
        assert_eq!(
            json_pretty(&v),
            "{\n    \"name\": \"Le Désir\",\n    \"url\": \"a\\/b\",\n    \"list\": [\n        \"x\",\n        1,\n        1.5,\n        2\n    ],\n    \"empty\": [],\n    \"obj\": {}\n}"
        );
    }

    #[test]
    fn control_chars_are_lowercase_unicode_escapes() {
        assert_eq!(json_compact(&json!("a\u{1}b\u{2028}")), "\"a\\u0001b\\u2028\"");
    }

    #[test]
    fn strips_tags_like_php() {
        assert_eq!(strip_tags("<p class=\"a>b\">Hi</p><!-- x > y -->there < 3"), "Hithere < 3");
    }
}
