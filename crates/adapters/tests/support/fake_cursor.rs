//! Speaks the part of ACP that the adapter relies on, the way Cursor does. The
//! prompt says what to do.

use std::io::{BufRead, StdinLock};
use std::path::Path;
use std::{env, fs, io, process, thread, time};

use serde_json::{Value, json};

fn main() {
    assert_eq!(env::args().skip(1).collect::<Vec<_>>(), ["--trust", "acp"]);
    let config = env::var("CURSOR_CONFIG_DIR").unwrap();
    fs::write(Path::new(&config).join("cli-config.json"), "{}").unwrap();
    let mut input = io::stdin().lock();
    let mut model = "default".to_owned();
    let mut effort = "high".to_owned();
    let mut servers = Value::Null;
    loop {
        let message = receive(&mut input);
        let id = &message["id"];
        let params = &message["params"];
        match message["method"].as_str().unwrap() {
            "initialize" => reply(id, json!({"protocolVersion": 1})),
            "session/new" => {
                servers = params["mcpServers"].clone();
                let mut answer = options(&model, &effort);
                answer["sessionId"] = json!("s1");
                reply(id, answer);
            }
            "session/set_config_option" => {
                let value = params["value"].as_str().unwrap().to_owned();
                match (params["configId"].as_str().unwrap(), value.as_str()) {
                    // Accepts it but keeps using something else.
                    ("model", "replaced") => {}
                    ("model", _) => model = value,
                    ("effort", _) if model == "smart" => effort = value,
                    (other, _) => {
                        let details = format!("Unknown model config option: {other}");
                        send(json!({"id": id, "error": {"code": -32602,
                            "message": "Invalid params", "data": {"message": details}}}));
                        continue;
                    }
                }
                reply(id, options(&model, &effort));
            }
            "session/prompt" => {
                let prompt = params["prompt"][0]["text"].as_str().unwrap();
                let seen = json!({"prompt": prompt, "effort": effort, "servers": servers});
                // What to do comes after the instructions, if there are any.
                let asked = prompt.rsplit("</instructions>\n\n").next().unwrap();
                run(&mut input, asked, &seen);
                let reason = if prompt == "refuse" {
                    "refusal"
                } else {
                    "end_turn"
                };
                reply(id, json!({"stopReason": reason}));
            }
            other => panic!("unexpected {other}"),
        }
    }
}

fn options(model: &str, effort: &str) -> Value {
    let mut options = vec![
        json!({"id": "mode", "currentValue": "agent"}),
        json!({"id": "model", "currentValue": model, "options": [
            {"value": "default", "name": "Auto"}, {"value": "smart", "name": "Smart"}]}),
    ];
    if model == "smart" {
        options.push(
            json!({"id": "effort", "name": "Effort", "currentValue": effort,
            "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]}),
        );
    }
    json!({ "configOptions": options })
}

fn run(input: &mut StdinLock, prompt: &str, seen: &Value) {
    match prompt {
        "hello" => {
            update(json!({"sessionUpdate": "agent_thought_chunk", "content": {"text": "hidden"}}));
            say("h");
            say("i");
        }
        "crash" => {
            eprintln!("connection lost");
            process::exit(1);
        }
        "refuse" => {}
        "run a command" => {
            say("Let me try.");
            update(
                json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "`ls`",
                "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}}),
            );
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "in_progress"}),
            );
            let allowed = ask(input, "`ls`", "execute");
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                "status": "completed", "rawOutput": if allowed { json!("out") } else { Value::Null }}),
            );
            say(if allowed { "allowed" } else { "denied" });
        }
        "use our tool" => {
            update(
                json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "MCP: tool",
                "kind": "other", "status": "pending", "rawInput": {}}),
            );
            let allowed = ask(input, "staffetta-search: search", "other");
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "title": "staffetta: search",
                "rawInput": {"providerIdentifier": "staffetta", "toolName": "search", "args": {"text": "x"}}}),
            );
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "in_progress"}),
            );
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                "rawOutput": "found"}),
            );
            say(if allowed { "allowed" } else { "denied" });
        }
        "use another server" => {
            let allowed = ask(input, "other-search: search", "other");
            say(if allowed { "allowed" } else { "denied" });
        }
        "unknown request" => {
            send(json!({"id": 7, "method": "cursor/something_new", "params": {}}));
            say(&receive(input)["error"]["code"].to_string());
        }
        "hang" => {
            say("working");
            update(
                json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "kind": "read", "status": "in_progress"}),
            );
            assert_eq!(receive(input)["method"], "session/cancel");
            fs::write("cancelled", "").unwrap();
            // Ignores the request, so it has to be killed.
            thread::sleep(time::Duration::from_secs(60));
        }
        _ => say(&seen.to_string()),
    }
}

fn ask(input: &mut StdinLock, title: &str, kind: &str) -> bool {
    send(
        json!({"id": 0, "method": "session/request_permission", "params": {
            "toolCall": {"toolCallId": "t1", "title": title, "kind": kind, "status": "pending"},
            "options": [
                {"optionId": "always", "kind": "allow_always"},
                {"optionId": "yes", "kind": "allow_once"},
                {"optionId": "no", "kind": "reject_once"},
            ],
        }}),
    );
    let answer = receive(input);
    assert_eq!(answer["id"], 0);
    match answer["result"]["outcome"]["optionId"].as_str().unwrap() {
        "yes" => true,
        "no" => false,
        other => panic!("unexpected {other}"),
    }
}

fn receive(input: &mut StdinLock) -> Value {
    let mut line = String::new();
    if input.read_line(&mut line).unwrap() == 0 {
        process::exit(0);
    }
    serde_json::from_str(&line).unwrap()
}

fn send(mut message: Value) {
    message["jsonrpc"] = json!("2.0");
    println!("{message}");
}

fn reply(id: &Value, result: Value) {
    send(json!({"id": id, "result": result}));
}

fn update(update: Value) {
    send(json!({"method": "session/update", "params": {"sessionId": "s1", "update": update}}));
}

fn say(text: &str) {
    update(
        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}),
    );
}
