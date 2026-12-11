use std::collections::HashMap;

use serde_json::Value;
use swc_common::BytePos;
use swc_common::comments::{Comment, CommentKind, SingleThreadedComments};

/// Parsed JSDoc block.
#[derive(Debug, Default, Clone)]
pub struct JsDoc {
    pub summary: Option<String>,
    pub description: Option<String>,
    pub deprecated: bool,
    pub deprecated_reason: Option<String>,
    /// `@internal` (or `@private`): the annotated member is implementation-only
    /// and must be omitted from the emitted schema.
    pub internal: bool,
    /// Free-form tags as (name, body) pairs, preserving order.
    pub tags: Vec<(String, String)>,
    /// `@param name desc` lookup.
    pub params: HashMap<String, String>,
    pub example: Option<String>,
    /// `@route-mapping{ 'suffix': TypeName, ... }`: ordered (path-suffix, type
    /// name) pairs letting one method serving several paths declare a distinct
    /// response type per path. Empty when the tag is absent.
    pub route_mapping: Vec<(String, String)>,
    /// `@throws <status> [description]` (aliases `@httpError`, `@exception`):
    /// error responses a handler produces by throwing — including ones thrown
    /// deep in called service code, which no static route analysis can see. Each
    /// entry is (status code, optional description). Empty when the tag is absent.
    pub throws: Vec<(u16, Option<String>)>,
}

impl JsDoc {
    pub fn parse(raw: &str) -> Self {
        let mut doc = JsDoc::default();
        let mut description_lines: Vec<&str> = Vec::new();
        // A tag's name, the indentation of its line, and its lines.
        let mut current_tag: Option<(&str, usize, Vec<&str>)> = None;
        // The length of the open fence's backtick run.
        let mut fence: Option<usize> = None;
        for (i, line) in raw.lines().enumerate() {
            let line = strip_leading_star(line).trim_end();
            // The first line follows `/**`: its leading space separates it.
            let line = if i == 0 { line.trim_start() } else { line };
            let tag = if fence.is_some() {
                None
            } else {
                tag_start(line.trim_start())
            };
            let text = match tag {
                Some((name, body)) => tag_text(name, body),
                None => line.trim_start(),
            };
            fence = next_fence(text, fence);
            if let Some((name, body)) = tag {
                if let Some((name, indent, lines)) = current_tag.take() {
                    doc.consume_tag(name, &tag_body(name, indent, &lines));
                }
                current_tag = Some((name, indent_of(line), vec![body]));
            } else if let Some((_, _, lines)) = current_tag.as_mut() {
                lines.push(line);
            } else {
                description_lines.push(line.trim_start());
            }
        }
        if let Some((name, indent, lines)) = current_tag {
            doc.consume_tag(name, &tag_body(name, indent, &lines));
        }
        let joined = description_lines.join("\n").trim().to_string();
        if !joined.is_empty() {
            // The first paragraph is the summary, the rest the description.
            let mut iter = joined.split("\n\n");
            doc.summary = iter
                .next()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let rest = iter.collect::<Vec<_>>().join("\n\n").trim().to_string();
            if !rest.is_empty() {
                doc.description = Some(rest);
            }
        }
        // OpenAPI has no field for the reason, so it ends the description.
        if let Some(reason) = &doc.deprecated_reason {
            let note = format!("Deprecated: {reason}");
            doc.description = Some(match doc.description.take() {
                Some(d) => format!("{d}\n\n{note}"),
                None => note,
            });
        }
        doc.render_links();
        doc
    }

    fn consume_tag(&mut self, name: &str, body: &str) {
        match name {
            "deprecated" => {
                self.deprecated = true;
                if !body.is_empty() {
                    self.deprecated_reason = Some(body.to_string());
                }
            }
            "internal" | "private" => self.internal = true,
            "example" => self.example = Some(body.to_string()),
            "summary" => self.summary = Some(body.to_string()),
            "description" => self.description = Some(body.to_string()),
            "param" => {
                if let Some((name, desc)) = parse_param(body) {
                    self.params.insert(name.to_string(), desc.to_string());
                }
            }
            "route-mapping" => self.route_mapping = parse_route_mapping(body),
            "throws" | "httpError" | "exception" => {
                if let Some(entry) = parse_throws(body) {
                    self.throws.push(entry);
                }
            }
            _ => {}
        }
        self.tags.push((name.to_string(), body.to_string()));
    }

    fn render_links(&mut self) {
        let texts = [
            &mut self.summary,
            &mut self.description,
            &mut self.deprecated_reason,
        ]
        .into_iter()
        .flatten()
        .chain(self.params.values_mut())
        .chain(self.throws.iter_mut().filter_map(|(_, d)| d.as_mut()));
        for text in texts {
            *text = render_links(text);
        }
    }
}

/// Where a tag's text starts, which is where a fence may open: after the name
/// of a `@param` (`@param id ```ts`) or the status of a `@throws`, else at the
/// start of the body. Backticks further in (`{"a": " ```"}`) are text.
fn tag_text<'a>(name: &str, body: &'a str) -> &'a str {
    let body = body.trim_start();
    match name {
        "param" => parse_param(body).map_or("", |(_, desc)| desc),
        "throws" | "httpError" | "exception" => {
            let rest = match body.strip_prefix('{') {
                Some(after) => after.split_once('}').map_or("", |(_, r)| r),
                None => body.split_once(char::is_whitespace).map_or("", |(_, r)| r),
            };
            rest.trim_start()
        }
        _ => body,
    }
}

/// The fence open after a line reading `text`, given the one open before.
/// An opening fence is a run of three or more backticks with no other backtick
/// on the line (`` ```npm``` is `` is inline code); only a run at least as long,
/// alone on its line, closes it.
fn next_fence(text: &str, open: Option<usize>) -> Option<usize> {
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
fn strip_leading_star(line: &str) -> &str {
    match line
        .trim_start()
        .strip_prefix('*')
        .filter(|rest| !rest.starts_with('*'))
    {
        Some(rest) => rest.strip_prefix(' ').unwrap_or(rest),
        None => line,
    }
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// The name and body of a tag opening `line`. A tag name starts with a
/// lowercase letter and ends at whitespace, the end of the line or a `{`
/// (`@route-mapping{`), optionally after a `:`, `.` or `,`. So
/// `@nestjs/common`, `@Get()` or a bare `@Injectable` stay text.
fn tag_start(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('@')?;
    let name_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    let mut body = &rest[name_end..];
    // `@deprecated: use v2`, `@deprecated.`: punctuation that ends the line or
    // a word, unlike `@example.com`.
    if let Some(after) = body.strip_prefix([':', '.', ','])
        && (after.is_empty() || after.starts_with(char::is_whitespace) || after.starts_with('{'))
    {
        body = after;
    }
    if !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !(body.is_empty() || body.starts_with(char::is_whitespace) || body.starts_with('{'))
    {
        return None;
    }
    Some((name, body.strip_prefix(char::is_whitespace).unwrap_or(body)))
}

/// A tag's lines as one body. An `@example` keeps its lines' indentation,
/// less the indentation they share with the tag's line (`tag_indent`) when
/// the body starts on it; other tags' lines are trimmed.
fn tag_body(name: &str, tag_indent: usize, lines: &[&str]) -> String {
    let (first, rest) = lines.split_first().map_or(("", &[][..]), |(f, r)| (*f, r));
    let body = if name == "example" {
        let indent = rest
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| indent_of(l))
            .chain((!first.is_empty()).then_some(tag_indent))
            .min()
            .unwrap_or(0);
        std::iter::once(first)
            .chain(rest.iter().map(|l| dedent(l, indent)))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        std::iter::once(first)
            .chain(rest.iter().map(|l| l.trim_start()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    body.trim().to_string()
}

/// `line` without its first `indent` characters, all whitespace.
fn dedent(line: &str, indent: usize) -> &str {
    line.char_indices()
        .nth(indent)
        .map_or("", |(i, _)| &line[i..])
}

/// Parse a `@param` body: `[{type}] name [desc]`, where the name may be
/// `[name]` or `[name=default]` and the description may open with `-`.
fn parse_param(body: &str) -> Option<(&str, &str)> {
    let mut rest = body.trim_start();
    if rest.starts_with('{') {
        rest = rest[balanced_end(rest, '{', '}')?..].trim_start();
    }
    let (name, desc) = if rest.starts_with('[') {
        let end = balanced_end(rest, '[', ']')?;
        let inner = &rest[1..end - 1];
        (inner.split('=').next().unwrap_or("").trim(), &rest[end..])
    } else {
        let (name, desc) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        // `@param id: the id`
        (name.strip_suffix(':').unwrap_or(name), desc)
    };
    if name.is_empty() {
        return None;
    }
    let desc = desc.trim();
    let desc = match desc.strip_prefix('-') {
        Some(after) if after.is_empty() || after.starts_with(char::is_whitespace) => after.trim(),
        _ => desc,
    };
    Some((name, desc))
}

/// The end (exclusive) of the `open … close` group `s` starts with. Quoted
/// text (`[prefix="["]`) is skipped.
fn balanced_end(s: &str, open: char, close: char) -> Option<usize> {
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
fn render_links(text: &str) -> String {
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

/// Parse a `@route-mapping` body of the form
/// `{ 'suffix': TypeName, 'other/suffix': OtherType }` into ordered
/// (suffix, type name) pairs. Entries are separated by newlines and/or commas;
/// each is `key: value` where the key may be quoted. Malformed entries (no
/// `:`, empty key or value) are skipped so a stray line can't break parsing.
fn parse_route_mapping(body: &str) -> Vec<(String, String)> {
    let body = body.trim();
    let inner = body.strip_prefix('{').unwrap_or(body);
    let inner = inner.strip_suffix('}').unwrap_or(inner);
    let mut out = Vec::new();
    for entry in inner.split(['\n', ',']) {
        let Some((key, val)) = entry.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches(|c| c == '\'' || c == '"').trim();
        let val = val.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        out.push((key.to_string(), val.to_string()));
    }
    out
}

/// Parse a `@throws` body into (status, optional description). Accepts both the
/// JSDoc `{...}` type-brace form (`@throws {409} Conflict`) and a bare leading
/// token (`@throws 409 Conflict`). Returns `None` when the leading token is not
/// a numeric status, so `@throws {ConflictException} ...` (no code) is skipped
/// rather than mis-parsed.
fn parse_throws(body: &str) -> Option<(u16, Option<String>)> {
    let body = body.trim();
    let (code_tok, rest) = if let Some(after) = body.strip_prefix('{') {
        let (inside, rest) = after.split_once('}')?;
        (inside.trim(), rest.trim())
    } else {
        let mut parts = body.splitn(2, char::is_whitespace);
        (
            parts.next().unwrap_or("").trim(),
            parts.next().unwrap_or("").trim(),
        )
    };
    let status: u16 = code_tok.parse().ok()?;
    let desc = (!rest.is_empty()).then(|| rest.to_string());
    Some((status, desc))
}

/// One file's comments, indexed for JSDoc lookup.
#[derive(Debug, Default)]
pub struct DocComments {
    /// Each comment, keyed by the first non-whitespace position after it.
    before: HashMap<BytePos, Comment>,
    /// A declaration's start, mapped to where its JSDoc sits: before its
    /// `export` keyword or first decorator, which its span leaves out.
    decl_starts: HashMap<BytePos, BytePos>,
}

impl DocComments {
    pub fn new(src: &str, file_start: BytePos, comments: SingleThreadedComments) -> Self {
        let (leading, trailing) = comments.take_all();
        let before = [leading, trailing]
            .into_iter()
            .flat_map(|m| m.take().into_values().flatten())
            .map(|c| {
                let hi = (c.span.hi.0 - file_start.0) as usize;
                let gap = src[hi..].len() - src[hi..].trim_start().len();
                (BytePos(c.span.hi.0 + gap as u32), c)
            })
            .collect();
        Self {
            before,
            decl_starts: HashMap::new(),
        }
    }

    pub fn add_decl_start(&mut self, decl: BytePos, start: BytePos) {
        if start < decl {
            self.decl_starts.insert(decl, start);
        }
    }

    /// The JSDoc of the node starting at `lo`: the nearest `/** */` block among
    /// the comments directly before it, as TypeScript picks it.
    pub fn jsdoc(&self, lo: BytePos) -> Option<JsDoc> {
        let mut pos = self.decl_starts.get(&lo).copied().unwrap_or(lo);
        while let Some(c) = self.before.get(&pos) {
            if c.kind == CommentKind::Block
                && let Some(body) = c.text.strip_prefix('*')
            {
                return Some(JsDoc::parse(body));
            }
            pos = c.span.lo;
        }
        None
    }
}

#[cfg(test)]
mod tests;
