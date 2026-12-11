use std::collections::HashMap;

use swc_common::BytePos;
use swc_common::comments::{Comment, CommentKind, SingleThreadedComments};

mod tags;
mod text;

use tags::{parse_param, parse_route_mapping, parse_throws, tag_body, tag_start, tag_text};
pub use text::example_value;
use text::{indent_of, next_fence, render_links, strip_leading_star};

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
