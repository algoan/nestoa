//! Parsing of JSDoc tag lines and of the bodies of `@param`, `@route-mapping` and `@throws`.

use super::text::{balanced_end, indent_of};

/// Where a tag's text starts, which is where a fence may open: after the name
/// of a `@param` (`@param id ```ts`) or the status of a `@throws`, else at the
/// start of the body. Backticks further in (`{"a": " ```"}`) are text.
pub(super) fn tag_text<'a>(name: &str, body: &'a str) -> &'a str {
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

/// The name and body of a tag opening `line`. A tag name starts with a
/// lowercase letter and ends at whitespace, the end of the line or a `{`
/// (`@route-mapping{`), optionally after a `:`, `.` or `,`. So
/// `@nestjs/common`, `@Get()` or a bare `@Injectable` stay text.
pub(super) fn tag_start(line: &str) -> Option<(&str, &str)> {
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
pub(super) fn tag_body(name: &str, tag_indent: usize, lines: &[&str]) -> String {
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
pub(super) fn parse_param(body: &str) -> Option<(&str, &str)> {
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

/// Parse a `@route-mapping` body of the form
/// `{ 'suffix': TypeName, 'other/suffix': OtherType }` into ordered
/// (suffix, type name) pairs. Entries are separated by newlines and/or commas;
/// each is `key: value` where the key may be quoted. Malformed entries (no
/// `:`, empty key or value) are skipped so a stray line can't break parsing.
pub(super) fn parse_route_mapping(body: &str) -> Vec<(String, String)> {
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
pub(super) fn parse_throws(body: &str) -> Option<(u16, Option<String>)> {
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
