use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use staffetta_adapters::claude::ClaudeCode;
use staffetta_core::adapter::{
    Adapter, AdapterError, Event, Outcome, RunRequest, Session, ToolServer, Usage,
};
use staffetta_core::project::{System, SystemKind};

fn claude(command: &str) -> ClaudeCode {
    ClaudeCode::new(&System {
        kind: SystemKind::ClaudeCode,
        command: command.to_owned(),
        keep_env: Vec::new(),
    })
}

fn request(prompt: &str, dir: &Path) -> RunRequest {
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

fn start(request: RunRequest) -> Session {
    claude(env!("CARGO_BIN_EXE_staffetta-fake-claude"))
        .start(request)
        .unwrap()
}

/// Runs to the end, answering every permission request with `allow`.
async fn run(request: RunRequest, allow: bool) -> Vec<Event> {
    let mut session = start(request);
    let mut events = Vec::new();
    while let Some(event) = session.next_event().await {
        if let Event::PermissionRequested { id, .. } = &event {
            session.answer(id, allow);
        }
        events.push(event);
    }
    events
}

fn answer(events: &[Event]) -> &str {
    match events.last() {
        Some(Event::Finished {
            outcome: Outcome::Done { text, .. },
        }) => text,
        other => panic!("not done: {other:?}"),
    }
}

fn error(events: &[Event]) -> &str {
    match events.last() {
        Some(Event::Finished {
            outcome: Outcome::Failed { error },
        }) => error,
        other => panic!("not failed: {other:?}"),
    }
}

#[tokio::test]
async fn a_run_streams_events_and_ends_with_usage() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("hello", dir.path()), false).await;
    assert_eq!(
        events,
        [
            Event::Started {
                model: Some("fake-1".into())
            },
            Event::Text { text: "hi".into() },
            Event::Finished {
                outcome: Outcome::Done {
                    text: "hi".into(),
                    usage: Usage {
                        input_tokens: Some(111),
                        cached_input_tokens: Some(100),
                        output_tokens: Some(7),
                        estimated_cost_usd: Some(0.5),
                    },
                }
            },
        ]
    );
}

#[tokio::test]
async fn the_request_reaches_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request("arguments", dir.path());
    request.instructions = Some("Be \"brief\".\nAlways.".into());
    request.model = Some("haiku".into());
    request.options.insert("effort".into(), "low".into());
    request.builtin_tools = vec!["Read".into(), "Bash".into()];
    request.tool_servers.push(ToolServer {
        name: "staffetta".into(),
        command: "staffetta".into(),
        args: vec!["tools".into()],
    });
    let events = run(request, false).await;
    let seen: Value = serde_json::from_str(answer(&events)).unwrap();
    let args: Vec<_> = seen["args"].as_array().unwrap().iter().collect();
    let after = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
    assert_eq!(after("--model"), "haiku");
    assert_eq!(after("--effort"), "low");
    assert_eq!(after("--tools"), "Read,Bash");
    assert_eq!(seen["instructions"], "Be \"brief\".\nAlways.");
    let servers: Value = serde_json::from_str(seen["servers"].as_str().unwrap()).unwrap();
    assert_eq!(servers["mcpServers"]["staffetta"]["args"][0], "tools");
}

#[tokio::test]
async fn without_tools_the_cli_is_told_to_offer_none() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("arguments", dir.path()), false).await;
    let seen: Value = serde_json::from_str(answer(&events)).unwrap();
    let args = seen["args"].as_array().unwrap();
    let at = args.iter().position(|a| a == "--tools").unwrap();
    assert_eq!(args[at + 1], "");
}

#[tokio::test]
async fn an_unknown_option_is_refused_before_starting() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request("hello", dir.path());
    request.options.insert("context".into(), "1m".into());
    let result = claude(env!("CARGO_BIN_EXE_staffetta-fake-claude")).start(request);
    assert!(
        matches!(result, Err(AdapterError::UnknownOption { option, .. }) if option == "context")
    );
}

#[tokio::test]
async fn the_user_decides_on_builtin_tools() {
    for (allow, expected) in [(true, "allowed"), (false, "denied")] {
        let dir = tempfile::tempdir().unwrap();
        let events = run(request("use Bash", dir.path()), allow).await;
        assert_eq!(answer(&events), expected);
        assert!(events.contains(&Event::PermissionAnswered {
            id: "r1".into(),
            allowed: allow
        }));
        assert!(events.contains(&Event::ToolResult {
            id: "t1".into(),
            output: "out".into(),
            is_error: !allow
        }));
    }
}

#[tokio::test]
async fn our_own_tools_need_no_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request("use mcp__staffetta__search", dir.path());
    request.tool_servers.push(ToolServer {
        name: "staffetta".into(),
        command: "staffetta".into(),
        args: Vec::new(),
    });
    let events = run(request, false).await;
    assert_eq!(answer(&events), "allowed");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::PermissionRequested { .. }))
    );
}

#[tokio::test]
async fn requests_we_do_not_know_do_not_block_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("unknown request", dir.path()), false).await;
    assert_eq!(answer(&events), "error");
}

#[tokio::test]
async fn failures_say_why() {
    let dir = tempfile::tempdir().unwrap();
    for (prompt, reason) in [
        ("crash", "not signed in"),
        ("fail", "limit reached"),
        ("broken server", "staffetta"),
    ] {
        let events = run(request(prompt, dir.path()), false).await;
        assert!(error(&events).contains(reason), "{prompt}: {events:?}");
    }
    assert!(
        claude("staffetta-no-such-cli")
            .start(request("x", dir.path()))
            .is_err()
    );
}

#[tokio::test]
async fn an_api_key_is_never_used_silently() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("api key", dir.path()), false).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Notice { message } if message.contains("API key")))
    );
}

#[tokio::test]
async fn stopping_asks_first_and_then_kills() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = start(request("hang", dir.path()));
    session.next_event().await.unwrap();
    session.stop();
    let last = tokio::time::timeout(Duration::from_secs(10), session.next_event())
        .await
        .expect("the run did not stop");
    assert_eq!(
        last,
        Some(Event::Finished {
            outcome: Outcome::Stopped
        })
    );
    assert!(dir.path().join("interrupted").exists());
    assert_eq!(session.next_event().await, None);
}
