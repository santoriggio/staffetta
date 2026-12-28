//! Claude Code, driven through its JSON lines protocol.
//!
//! `docs/cli-findings.md` records how the CLI behaves and how it was checked.

use std::collections::HashMap;
use std::fs;
use std::time::Duration;

use serde_json::{Value, json};
use staffetta_core::adapter::{
    Adapter, AdapterError, Command, Event, Outcome, RunRequest, Session, SessionDriver, Usage,
};
use staffetta_core::process::{EnvRules, Process, ProcessSpec};
use staffetta_core::project::System;
use tokio::time::timeout;

/// Without these the CLI uses the stored login, so the subscription. The
/// `CLAUDE_CODE_` ones also leak in when Staffetta runs inside Claude Code.
const ENV: EnvRules = EnvRules {
    strip_prefixes: &["ANTHROPIC_", "CLAUDE_CODE_"],
    strip: &["CLAUDECODE"],
    allow: &["CLAUDE_CODE_GIT_BASH_PATH", "CLAUDE_CODE_OAUTH_TOKEN"],
};

/// How long the CLI may take to end its own children when asked to stop, and
/// to exit after its last message.
const GRACE: Duration = Duration::from_secs(3);

pub struct ClaudeCode {
    command: String,
    keep_env: Vec<String>,
}

impl ClaudeCode {
    pub fn new(system: &System) -> Self {
        Self {
            command: system.command.clone(),
            keep_env: system.keep_env.clone(),
        }
    }

    fn process(&self, request: &RunRequest) -> Result<ProcessSpec, AdapterError> {
        let mut spec = ProcessSpec::new(&self.command, &request.cwd)
            .clean_env(ENV, &self.keep_env)
            .args(["-p", "--verbose"])
            .args(["--input-format", "stream-json"])
            .args(["--output-format", "stream-json"])
            // The run holds what the user declared in Staffetta, nothing else.
            .args(["--setting-sources", ""])
            .args(["--disable-slash-commands", "--strict-mcp-config"])
            .args(["--no-session-persistence"])
            .args(["--permission-prompt-tool", "stdio"])
            .args(["--tools", &request.builtin_tools.join(",")]);
        if let Some(model) = &request.model {
            spec = spec.args(["--model", model]);
        }
        for (name, value) in &request.options {
            spec = match name.as_str() {
                "effort" => spec.args(["--effort", value]),
                _ => {
                    return Err(AdapterError::UnknownOption {
                        system: "Claude Code",
                        option: name.clone(),
                    });
                }
            };
        }
        // Files instead of arguments: no length limit and no quoting trouble.
        if let Some(instructions) = &request.instructions {
            let path = request.scratch.join("instructions.md");
            fs::write(&path, instructions)?;
            spec = spec.arg("--system-prompt-file").arg(path);
        }
        if !request.tool_servers.is_empty() {
            let servers: serde_json::Map<_, _> = request
                .tool_servers
                .iter()
                .map(|s| {
                    (
                        s.name.clone(),
                        json!({"command": s.command, "args": s.args}),
                    )
                })
                .collect();
            let path = request.scratch.join("tool-servers.json");
            fs::write(&path, json!({ "mcpServers": servers }).to_string())?;
            spec = spec.arg("--mcp-config").arg(path);
        }
        Ok(spec)
    }
}

impl Adapter for ClaudeCode {
    fn start(&self, request: RunRequest) -> Result<Session, AdapterError> {
        let process = self.process(&request)?.start()?;
        let (session, driver) = Session::new();
        let run = Run {
            process,
            driver,
            own_tools: request
                .tool_servers
                .iter()
                .map(|s| format!("mcp__{}__", s.name))
                .collect(),
            pending: HashMap::new(),
        };
        tokio::spawn(run.drive(request.prompt));
        Ok(session)
    }
}

struct Run {
    process: Process,
    driver: SessionDriver,
    /// Prefixes of the tools that Staffetta itself offers.
    own_tools: Vec<String>,
    /// Inputs of the calls waiting for an answer, by request id.
    pending: HashMap<String, Value>,
}

impl Run {
    async fn drive(mut self, prompt: String) {
        let outcome = self.exchange(prompt).await;
        self.emit(Event::Finished { outcome }).await;
    }

    async fn exchange(&mut self, prompt: String) -> Outcome {
        // Writing fails if the CLI has already quit. The reason is then in
        // what it printed, which the loop below reads.
        let _ = self
            .send(json!({
                "type": "user",
                "message": {"role": "user", "content": prompt},
                "parent_tool_use_id": null,
                "session_id": "",
            }))
            .await;
        loop {
            tokio::select! {
                command = self.driver.commands.recv() => match command {
                    Some(Command::Answer { id, allow }) => self.answer(id, allow).await,
                    Some(Command::Stop) | None => return self.stop().await,
                },
                line = self.process.next_line() => match line {
                    Ok(Some(line)) => {
                        if let Some(outcome) = self.handle(&line).await {
                            if timeout(GRACE, self.process.wait()).await.is_err() {
                                let _ = self.process.stop().await;
                            }
                            return outcome;
                        }
                    }
                    Ok(None) | Err(_) => return self.ended_early().await,
                },
            }
        }
    }

    /// Handles one message. Returns the outcome if it was the last one.
    async fn handle(&mut self, line: &str) -> Option<Outcome> {
        // Anything that is not a known message is skipped: the protocol is not
        // specified and grows with every release.
        let message: Value = serde_json::from_str(line).ok()?;
        match message["type"].as_str()? {
            "system" if message["subtype"] == "init" => return self.started(&message).await,
            // Messages of the CLI's own subagents are not part of the answer.
            "assistant" if message["parent_tool_use_id"].is_null() => {
                for block in blocks(&message) {
                    self.assistant_block(block).await;
                }
            }
            "user" if message["parent_tool_use_id"].is_null() => {
                for block in blocks(&message).filter(|b| b["type"] == "tool_result") {
                    self.emit(Event::ToolResult {
                        id: text(&block["tool_use_id"]),
                        output: content_text(&block["content"]),
                        is_error: block["is_error"] == true,
                    })
                    .await;
                }
            }
            "control_request" => self.control_request(&message).await,
            "rate_limit_event" => {
                let info = &message["rate_limit_info"];
                if info["status"].is_string() && info["status"] != "allowed" {
                    let message = format!(
                        "Claude plan limit ({}): {}",
                        text(&info["rateLimitType"]).replace('_', " "),
                        text(&info["status"]).replace('_', " "),
                    );
                    self.emit(Event::Notice { message }).await;
                }
            }
            "result" => return Some(outcome(&message)),
            _ => {}
        }
        None
    }

    async fn started(&mut self, message: &Value) -> Option<Outcome> {
        self.emit(Event::Started {
            model: message["model"].as_str().map(str::to_owned),
        })
        .await;
        if let Some(source) = message["apiKeySource"].as_str().filter(|s| *s != "none") {
            let message =
                format!("This run is billed to an API key ({source}), not to your subscription");
            self.emit(Event::Notice { message }).await;
        }
        // An agent without its tools would answer anyway, only worse.
        let broken: Vec<_> = array(&message["mcp_servers"])
            .filter(|s| s["status"] == "failed")
            .map(|s| text(&s["name"]))
            .collect();
        if broken.is_empty() {
            return None;
        }
        let _ = self.process.stop().await;
        Some(Outcome::Failed {
            error: format!("these tool servers did not start: {}", broken.join(", ")),
        })
    }

    async fn assistant_block(&mut self, block: &Value) {
        let event = match block["type"].as_str() {
            Some("text") => Event::Text {
                text: text(&block["text"]),
            },
            Some("tool_use") => Event::ToolCall {
                id: text(&block["id"]),
                name: text(&block["name"]),
                input: block["input"].clone(),
            },
            _ => return,
        };
        self.emit(event).await;
    }

    async fn control_request(&mut self, message: &Value) {
        let id = text(&message["request_id"]);
        let request = &message["request"];
        if request["subtype"] != "can_use_tool" {
            // Leaving it unanswered would block the run for ever.
            let _ = self
                .send(json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "error",
                        "request_id": id,
                        "error": "not supported by Staffetta",
                    },
                }))
                .await;
            return;
        }
        let tool = text(&request["tool_name"]);
        let input = request["input"].clone();
        self.pending.insert(id.clone(), input.clone());
        if self.own_tools.iter().any(|prefix| tool.starts_with(prefix)) {
            self.respond(&id, true).await;
        } else {
            self.emit(Event::PermissionRequested { id, tool, input })
                .await;
        }
    }

    async fn answer(&mut self, id: String, allow: bool) {
        if self.respond(&id, allow).await {
            self.emit(Event::PermissionAnswered { id, allowed: allow })
                .await;
        }
    }

    /// Returns false if nothing was waiting for this answer.
    async fn respond(&mut self, id: &str, allow: bool) -> bool {
        let Some(input) = self.pending.remove(id) else {
            return false;
        };
        let response = if allow {
            json!({"behavior": "allow", "updatedInput": input})
        } else {
            json!({"behavior": "deny", "message": "The user did not allow this call"})
        };
        let _ = self
            .send(json!({
                "type": "control_response",
                "response": {"subtype": "success", "request_id": id, "response": response},
            }))
            .await;
        true
    }

    /// Gives the CLI a moment to end what it is doing before it is killed.
    async fn stop(&mut self) -> Outcome {
        let interrupt = json!({
            "type": "control_request",
            "request_id": "stop",
            "request": {"subtype": "interrupt"},
        });
        if self.send(interrupt).await.is_ok() {
            let _ = timeout(GRACE, async {
                while let Ok(Some(line)) = self.process.next_line().await {
                    let message: Value = serde_json::from_str(&line).unwrap_or_default();
                    if message["type"] == "result" {
                        break;
                    }
                }
            })
            .await;
        }
        let _ = self.process.stop().await;
        Outcome::Stopped
    }

    async fn ended_early(&mut self) -> Outcome {
        let status = match timeout(GRACE, self.process.wait()).await {
            Ok(Ok(status)) => status.to_string(),
            _ => {
                let _ = self.process.stop().await;
                "no exit status".to_owned()
            }
        };
        let details = self.process.stderr_tail().await;
        let mut error = format!("Claude Code ended without a result ({status})");
        if !details.is_empty() {
            error = format!("{error}: {details}");
        }
        Outcome::Failed { error }
    }

    async fn send(&mut self, message: Value) -> std::io::Result<()> {
        self.process.write_line(&message.to_string()).await
    }

    async fn emit(&self, event: Event) {
        // A closed channel means the session was dropped: the command channel
        // is closed too, and the main loop stops the run.
        let _ = self.driver.events.send(event).await;
    }
}

fn outcome(message: &Value) -> Outcome {
    let result = text(&message["result"]);
    if message["is_error"] == true || message["subtype"] != "success" {
        let errors: Vec<_> = array(&message["errors"]).map(text).collect();
        let error = [result, errors.join("; "), text(&message["subtype"])]
            .into_iter()
            .find(|e| !e.is_empty())
            .unwrap_or_else(|| "unknown error".to_owned());
        return Outcome::Failed { error };
    }
    let usage = &message["usage"];
    let count = |name: &str| usage[name].as_u64();
    // The CLI counts new, written and read tokens apart.
    let input = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .into_iter()
    .filter_map(count)
    .reduce(|a, b| a + b);
    Outcome::Done {
        text: result,
        usage: Usage {
            input_tokens: input,
            cached_input_tokens: count("cache_read_input_tokens"),
            output_tokens: count("output_tokens"),
            estimated_cost_usd: message["total_cost_usd"].as_f64(),
        },
    }
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn blocks(message: &Value) -> impl Iterator<Item = &Value> {
    array(&message["message"]["content"])
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// Tool results are a string or a list of blocks.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        _ => array(content)
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_in_the_environment_can_replace_the_subscription() {
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDECODE",
        ] {
            assert!(ENV.hides(name, &[]), "{name}");
        }
        for name in ["CLAUDE_CONFIG_DIR", "CLAUDE_CODE_GIT_BASH_PATH"] {
            assert!(!ENV.hides(name, &[]), "{name}");
        }
    }
}
