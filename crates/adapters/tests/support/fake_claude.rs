//! Speaks the part of Claude Code's protocol that the adapter relies on. The
//! prompt says what to do.

use std::io::{BufRead, StdinLock, Write};
use std::{env, fs, io, process, thread, time};

use serde_json::{Value, json};

fn main() {
    let mut input = io::stdin().lock();
    let prompt = receive(&mut input);
    if prompt["request"]["subtype"] == "initialize" {
        send(
            json!({"type": "control_response", "response": {"subtype": "success", "response": {"models": [
                {"value": "smart", "displayName": "Smart", "resolvedModel": "fake-smart-1",
                    "supportedEffortLevels": ["low", "high"]},
                {"value": "plain", "displayName": "Plain"},
            ]}}}),
        );
        return;
    }
    let prompt = prompt["message"]["content"].as_str().unwrap().to_owned();
    if prompt == "crash" {
        eprintln!("not signed in");
        process::exit(1);
    }
    println!("a line that is not JSON");
    let servers = match prompt.as_str() {
        "broken server" => json!([{"name": "staffetta", "status": "failed"}]),
        _ => json!([]),
    };
    let key = if prompt == "api key" { "user" } else { "none" };
    send(
        json!({"type": "system", "subtype": "init", "model": "fake-1", "apiKeySource": key, "mcp_servers": servers}),
    );
    match prompt.as_str() {
        "arguments" => {
            let args: Vec<String> = env::args().skip(1).collect();
            let file = |flag: &str| {
                let at = args.iter().position(|a| a == flag)?;
                fs::read_to_string(&args[at + 1]).ok()
            };
            let seen = json!({
                "args": args,
                "instructions": file("--system-prompt-file"),
                "servers": file("--mcp-config"),
            });
            done(&seen.to_string());
        }
        "use Bash" | "use mcp__staffetta__search" => {
            let tool = prompt.strip_prefix("use ").unwrap();
            assistant(json!({"type": "tool_use", "id": "t1", "name": tool, "input": {"x": 1}}));
            send(
                json!({"type": "control_request", "request_id": "r1", "request":
                {"subtype": "can_use_tool", "tool_name": tool, "input": {"x": 1}}}),
            );
            let answer = receive(&mut input);
            let answer = &answer["response"]["response"];
            let allowed = answer["behavior"] == "allow" && answer["updatedInput"]["x"] == 1;
            send(
                json!({"type": "user", "message": {"content": [{"type": "tool_result",
                "tool_use_id": "t1", "is_error": !allowed, "content": [{"type": "text", "text": "out"}]}]}}),
            );
            done(if allowed { "allowed" } else { "denied" });
        }
        "unknown request" => {
            send(json!({"type": "control_request", "request_id": "r1",
                "request": {"subtype": "something_new"}}));
            let answer = receive(&mut input);
            done(answer["response"]["subtype"].as_str().unwrap());
        }
        "fail" => send(
            json!({"type": "result", "subtype": "success", "is_error": true, "result": "limit reached"}),
        ),
        "hang" => {
            let request = receive(&mut input);
            assert_eq!(request["request"]["subtype"], "interrupt");
            fs::write("interrupted", "").unwrap();
            // Ignores the request, so it has to be killed.
            thread::sleep(time::Duration::from_secs(60));
        }
        _ => {
            assistant(json!({"type": "thinking", "thinking": "hidden"}));
            assistant(json!({"type": "text", "text": "hi"}));
            done("hi");
        }
    }
}

fn receive(input: &mut StdinLock) -> Value {
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn send(message: Value) {
    println!("{message}");
    io::stdout().flush().unwrap();
}

fn assistant(block: Value) {
    send(json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [block]}}));
}

fn done(result: &str) {
    send(json!({
        "type": "result", "subtype": "success", "is_error": false, "result": result,
        "total_cost_usd": 0.5,
        "usage": {"input_tokens": 1, "cache_creation_input_tokens": 10,
            "cache_read_input_tokens": 100, "output_tokens": 7},
    }));
}
