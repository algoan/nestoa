//! Text helpers for JSDoc: code fences, comment gutters, links and `@example` values.

use serde_json::Value;

/// The fence open after a line reading `text`, given the one open before.
/// An opening fence is a run of three or more backticks with no other backtick
/// on the line (`` ```npm``` is `` is inline code); only a run at least as long,
/// alone on its line, closes it.
pub(super) fn next_fence(text: &str, open: Option<usize>) -> Option<usize> {
    let run = text.chars().take_while(|&c| c == '`').count();
    match open {
        Some(len) if run >= len && text[run..].trim().is_empty() => None,
        Some(len) => Some(len),
        None if run >= 3 && !text[run..].contains('`') => Some(run),
        None => None,
    }
}

/// A comment line without its leading `*` and the space after it. A `*`
/// followed by another one is markdown (`/** **Note** … */`), not a gutter. A
/// line without a gutter keeps its indentation, which an `@example` needs.
pub(super) fn strip_leading_star(line: &str) -> &str {
    match line
        .trim_start()
        .strip_prefix('*')
        .filter(|rest| !rest.starts_with('*'))
    {
        Some(rest) => rest.strip_prefix(' ').unwrap_or(rest),
        None => line,
    }
}

pub(super) fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// The end (exclusive) of the `open … close` group `s` starts with. Quoted
/// text (`[prefix="["]`) is skipped.
pub(super) fn balanced_end(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
        } else if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i + c.len_utf8());
            }
        }
    }
    None
}

/// Replace each inline `{@link target}`, `{@link target text}` or
/// `{@link target|text}` (also `@linkcode`, `@linkplain`) by its text, or by a
/// markdown link when a URL target has a text. An unclosed, empty or nested
/// tag stays as written.
pub(super) fn render_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{@link") {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else { break };
        let inner = &after[..end];
        let (tag, target) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
        let target = target.trim();
        let (target, label) = match target.find(|c: char| c == '|' || c.is_whitespace()) {
            Some(i) => {
                let label = target[i..].trim_start();
                let label = label.strip_prefix('|').unwrap_or(label);
                (&target[..i], label.trim())
            }
            None => (target, ""),
        };
        if !matches!(tag, "@link" | "@linkcode" | "@linkplain")
            || target.is_empty()
            || inner.contains('{')
        {
            out.push_str(&rest[..start + 2]);
            rest = &rest[start + 2..];
            continue;
        }
        out.push_str(&rest[..start]);
        let label = if label.is_empty() { target } else { label };
        if target.contains("://") && label != target {
            // A parenthesis would end a bare destination early.
            if target.contains(['(', ')']) {
                out.push_str(&format!("[{label}](<{target}>)"));
            } else {
                out.push_str(&format!("[{label}]({target})"));
            }
        } else if tag == "@linkcode" {
            out.push_str(&format!("`{label}`"));
        } else {
            out.push_str(label);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// The value of an `@example`: JSON when it parses (`42`, `true`, `{"a":1}`),
/// the text between single quotes, or else the text itself. A parsed value
/// the schema's `type` doesn't admit stays text, so `@example 12345` on a
/// postcode is a string; so does a scalar when the schema has no `type`
/// (`schema_types` is empty).
pub fn example_value(raw: &str, schema_types: &[&str]) -> Value {
    let parsed = serde_json::from_str::<Value>(raw).ok().or_else(|| {
        raw.strip_prefix('\'')
            .and_then(|r| r.strip_suffix('\''))
            .map(|s| Value::String(s.to_string()))
    });
    match parsed {
        Some(v) if v.is_string() => v,
        Some(v) if has_rounded_number(&v) => Value::String(raw.to_string()),
        // A `$ref` or a union: its type is unknown here, and a scalar would
        // contradict a string enum or alias.
        Some(v) if schema_types.is_empty() && (v.is_object() || v.is_array()) => v,
        // `1.0` or `1e3` on an `integer`: emitted as `1`, `1000`.
        Some(Value::Number(n))
            if schema_types.contains(&"integer") && !n.is_i64() && !n.is_u64() =>
        {
            match n.as_f64().filter(|_| is_integral_literal(raw)) {
                Some(f) => Value::from(f as i64),
                None if schema_types.contains(&"number") => Value::Number(n),
                None => Value::String(raw.to_string()),
            }
        }
        Some(v) if schema_types.iter().any(|t| has_type(&v, t)) => v,
        _ => Value::String(raw.to_string()),
    }
}

/// Whether `v` holds a float of 2^53 or more, where an `f64` no longer has
/// every integer: `12345678901234567890123` or `9007199254740993.0` would come
/// back rounded. Integers serde_json reads as `i64`/`u64` stay exact.
fn has_rounded_number(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.is_f64() && n.as_f64().is_some_and(|f| f.abs() >= 2f64.powi(53)),
        Value::Array(items) => items.iter().any(has_rounded_number),
        Value::Object(m) => m.values().any(has_rounded_number),
        _ => false,
    }
}

/// Whether a JSON number literal is an integer, judged on its digits rather
/// than its `f64`, which rounds `1.0000000000000001` to `1.0`.
fn is_integral_literal(raw: &str) -> bool {
    let digits = raw.trim().trim_start_matches('-');
    let (mantissa, exp) = match digits.split_once(['e', 'E']) {
        Some((m, e)) => match e.trim_start_matches('+').parse::<i64>() {
            Ok(e) => (m, e),
            Err(_) => return false,
        },
        None => (digits, 0),
    };
    if mantissa.chars().all(|c| c == '0' || c == '.') {
        return true;
    }
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let frac = frac.trim_end_matches('0').len() as i64;
    let int_zeros = int.len() as i64 - int.trim_end_matches('0').len() as i64;
    // `exp` shifts the point right: the fraction must fit before it, or the
    // integer part's trailing zeros must absorb a shift left.
    if exp >= 0 {
        frac <= exp
    } else {
        frac == 0 && exp.checked_neg().is_some_and(|shift| int_zeros >= shift)
    }
}

fn has_type(v: &Value, ty: &str) -> bool {
    match ty {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "string" => v.is_string(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => false,
    }
}
