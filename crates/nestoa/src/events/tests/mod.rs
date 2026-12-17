//! Tests of message event extraction.

use super::*;
use crate::config::Publisher;
use crate::parse::ParsingContext;
use serde_json::json;

mod calls;
mod consumers;
mod infer;
mod publishers;

/// The operations of a project made of `files`, all of them entry files,
/// with `asyncapi` as the config section.
pub(crate) fn extract(
    name: &str,
    files: &[(&str, &str)],
    asyncapi: AsyncApi,
) -> (Vec<EventOperation>, ComponentSchemas) {
    let dir = std::env::temp_dir().join(format!("nestoa-events-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let parser = ParsingContext::default();
    let mut project = Project::default();
    let mut entries = Vec::new();
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        project.add(parser.parse_file(&path).unwrap());
        entries.push(path);
    }
    let config = Config::default();
    let mut components = ComponentSchemas::default();
    let events = EventExtractor {
        config: &config,
        asyncapi: &asyncapi,
        project: &project,
        entry_files: &entries,
        components: &mut components,
    }
    .extract_all();
    (events, components)
}

fn publisher(method: &str) -> Publisher {
    Publisher {
        method: method.into(),
        receiver_types: Vec::new(),
        channel: 0,
        payload: 1,
        payload_property: Some("data".into()),
        type_argument: Some(0),
    }
}

const EVENTS: &str = "export enum EventName { BOOK_PUBLISHED = 'book_published' }\n\
    export interface Envelope<T> { id: string; payload: T; ack(): void; }\n\
    export interface EventPayload<P> { data: P; time?: number; }\n\
    export class BookDto { id: string; title: string; }";
