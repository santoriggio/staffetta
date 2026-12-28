//! Shared by the tests of every adapter.

use std::collections::BTreeMap;
use std::path::Path;

use staffetta_core::adapter::{Event, Outcome, RunRequest, Session, ToolServer};

pub fn request(prompt: &str, dir: &Path) -> RunRequest {
    RunRequest {
        prompt: prompt.to_owned(),
        instructions: None,
        model: None,
        options: BTreeMap::new(),
        cwd: dir.to_owned(),
        builtin_tools: Vec::new(),
        tool_servers: Vec::new(),
        scratch: dir.to_owned(),
    }
}

pub fn tool_server() -> ToolServer {
    ToolServer {
        name: "staffetta".into(),
        command: "staffetta".into(),
        args: vec!["tools".into()],
    }
}

/// Runs to the end, answering every permission request with `allow`.
pub async fn finish(mut session: Session, allow: bool) -> Vec<Event> {
    let mut events = Vec::new();
    while let Some(event) = session.next_event().await {
        if let Event::PermissionRequested { id, .. } = &event {
            session.answer(id, allow);
        }
        events.push(event);
    }
    events
}

pub fn answer(events: &[Event]) -> &str {
    match events.last() {
        Some(Event::Finished {
            outcome: Outcome::Done { text, .. },
        }) => text,
        other => panic!("not done: {other:?}"),
    }
}

pub fn error(events: &[Event]) -> &str {
    match events.last() {
        Some(Event::Finished {
            outcome: Outcome::Failed { error },
        }) => error,
        other => panic!("not failed: {other:?}"),
    }
}
