mod common;

use std::time::Duration;

use common::{answer, error, finish, request, tool_server};
use serde_json::{Value, json};
use staffetta_adapters::cursor::Cursor;
use staffetta_core::adapter::{
    Adapter, AdapterError, Event, Outcome, Place, RunRequest, Session, Usage,
};
use staffetta_core::project::{System, SystemKind};

fn cursor(command: &str) -> Cursor {
    Cursor::new(&System {
        kind: SystemKind::CursorAgent,
        command: command.to_owned(),
        keep_env: Vec::new(),
        extra_models: Vec::new(),
    })
}

fn start(request: RunRequest) -> Session {
    cursor(env!("CARGO_BIN_EXE_staffetta-fake-cursor"))
        .start(request)
        .unwrap()
}

async fn run(request: RunRequest, allow: bool) -> Vec<Event> {
    finish(start(request), allow).await
}

fn asked(events: &[Event]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, Event::PermissionRequested { .. }))
}

#[tokio::test]
async fn a_run_streams_whole_pieces_of_text() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("hello", dir.path()), false).await;
    assert_eq!(
        events,
        [
            Event::Started {
                model: Some("default".into())
            },
            Event::Text { text: "hi".into() },
            Event::Finished {
                outcome: Outcome::Done {
                    text: "hi".into(),
                    usage: Usage::default(),
                }
            },
        ]
    );
    // Its private configuration is gone.
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn model_options_instructions_and_tools_reach_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request("show", dir.path());
    request.model = Some("smart".into());
    request.options.insert("effort".into(), "low".into());
    request.instructions = Some("Be brief.".into());
    request.tool_servers.push(tool_server());
    let events = run(request, false).await;
    let seen: Value = serde_json::from_str(answer(&events)).unwrap();
    assert_eq!(seen["effort"], "low");
    assert_eq!(seen["servers"][0]["name"], "staffetta");
    assert_eq!(seen["servers"][0]["args"], json!(["tools"]));
    let prompt = seen["prompt"].as_str().unwrap();
    assert!(prompt.starts_with("<instructions>\nBe brief.\n\nUse the tools of the \"staffetta\""));
    assert!(prompt.ends_with("\n</instructions>\n\nshow"));
}

#[tokio::test]
async fn a_model_or_option_is_never_replaced_silently() {
    let dir = tempfile::tempdir().unwrap();
    let mut no_option = request("hello", dir.path());
    no_option.options.insert("effort".into(), "low".into());
    let events = run(no_option, false).await;
    assert!(error(&events).contains("Unknown model config option"));

    let mut replaced = request("hello", dir.path());
    replaced.model = Some("replaced".into());
    let events = run(replaced, false).await;
    assert!(error(&events).contains("uses \"default\""), "{events:?}");
}

#[tokio::test]
async fn the_user_decides_on_the_tools_the_agent_was_given() {
    for (allow, expected) in [(true, "allowed"), (false, "denied")] {
        let dir = tempfile::tempdir().unwrap();
        let mut request = request("run a command", dir.path());
        request.builtin_tools.push("execute".into());
        let events = run(request, allow).await;
        assert!(asked(&events));
        assert_eq!(answer(&events), expected);
        assert!(events.contains(&Event::ToolCall {
            id: "t1".into(),
            name: "execute".into(),
            input: json!({"command": "ls"}),
        }));
        assert!(events.contains(&Event::ToolResult {
            id: "t1".into(),
            output: if allow { "out" } else { "not allowed" }.into(),
            is_error: !allow,
        }));
    }
}

#[tokio::test]
async fn a_tool_the_agent_was_not_given_is_refused_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("run a command", dir.path()), true).await;
    assert!(!asked(&events));
    assert_eq!(answer(&events), "denied");
}

#[tokio::test]
async fn only_our_own_tools_need_no_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut ours = request("use our tool", dir.path());
    ours.tool_servers.push(tool_server());
    let events = run(ours, false).await;
    assert!(!asked(&events));
    assert_eq!(answer(&events), "allowed");
    assert!(events.contains(&Event::ToolCall {
        id: "t1".into(),
        name: "mcp__staffetta__search".into(),
        input: json!({"text": "x"}),
    }));

    let mut other = request("use another server", dir.path());
    other.tool_servers.push(tool_server());
    let events = run(other, false).await;
    assert!(asked(&events));
    assert_eq!(answer(&events), "denied");
}

#[tokio::test]
async fn an_unknown_builtin_tool_is_refused_before_starting() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request("hello", dir.path());
    request.builtin_tools.push("Bash".into());
    let result = cursor(env!("CARGO_BIN_EXE_staffetta-fake-cursor")).start(request);
    assert!(matches!(result, Err(AdapterError::UnknownTool { .. })));
}

#[tokio::test]
async fn requests_we_do_not_know_do_not_block_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let events = run(request("unknown request", dir.path()), false).await;
    assert_eq!(answer(&events), "-32601");
}

#[tokio::test]
async fn failures_say_why() {
    let dir = tempfile::tempdir().unwrap();
    for (prompt, reason) in [("crash", "connection lost"), ("refuse", "refusal")] {
        let events = run(request(prompt, dir.path()), false).await;
        assert!(error(&events).contains(reason), "{prompt}: {events:?}");
    }
}

#[tokio::test]
async fn stopping_asks_first_and_then_kills() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = start(request("hang", dir.path()));
    // The text is flushed once the agent is at work.
    while !matches!(session.next_event().await, Some(Event::ToolCall { .. })) {}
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
    assert!(dir.path().join("cancelled").exists());
}

#[tokio::test]
async fn models_are_listed_and_options_read_one_model_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let place = Place {
        cwd: dir.path(),
        scratch: dir.path(),
    };
    let cursor = cursor(env!("CARGO_BIN_EXE_staffetta-fake-cursor"));
    let models = cursor.models(place).await.unwrap();
    let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["default", "smart"]);
    assert_eq!(models[1].options, None);

    let options = cursor.options(place, "smart").await.unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].id, "effort");
    assert_eq!(options[0].default.as_deref(), Some("high"));
    assert_eq!(options[0].values[0].value, "low");
    assert!(cursor.options(place, "default").await.unwrap().is_empty());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}
