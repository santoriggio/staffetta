//! Cursor, driven through the Agent Client Protocol (ACP): JSON-RPC, one
//! message per line.
//!
//! `docs/cli-findings.md` records how the CLI behaves and how it was checked.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::time::Duration;

use serde_json::{Value, json};
use staffetta_core::adapter::{
    Adapter, AdapterError, Answer, Command, Event, Outcome, Place, RunRequest, Session,
    SessionDriver, Usage,
};
use staffetta_core::catalog::{Model, ModelOption, OptionValue};
use staffetta_core::process::{EnvRules, Process, ProcessSpec};
use staffetta_core::project::System;
use tokio::time::timeout;

use crate::json::{array, text};

/// Without these the CLI uses the stored login, so the subscription.
const ENV: EnvRules = EnvRules {
    strip_prefixes: &[],
    strip: &[
        "CURSOR_API_KEY_FILE",
        "CURSOR_AUTH_TOKEN",
        "CURSOR_API_ENDPOINT",
    ],
    allow: &[],
};

/// The kinds of built-in tools in ACP that can change something. Cursor asks
/// before using them, so they can be refused. It never asks for reads and
/// searches in the project, so those cannot be turned off.
const TOOLS: [&str; 5] = ["edit", "delete", "move", "execute", "fetch"];

/// How long to wait for a list of models or options.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long the CLI may take to end what it is doing when asked to stop.
const GRACE: Duration = Duration::from_secs(3);

pub struct Cursor {
    command: String,
    keep_env: Vec<String>,
}

impl Cursor {
    pub fn new(system: &System) -> Self {
        Self {
            command: system.command.clone(),
            keep_env: system.keep_env.clone(),
        }
    }

    /// Starts the CLI, ready for [`Run::open`].
    fn prepare(&self, request: RunRequest) -> Result<(Session, Run), AdapterError> {
        self.check_tools(&request.builtin_tools)?;
        // The CLI saves the model and options of every session as the user's new
        // defaults. A folder of its own leaves those alone, and makes a run
        // start from the system's defaults instead of the last ones used.
        let config = request.scratch.join("cursor-config");
        fs::create_dir_all(&config)?;
        let process = ProcessSpec::new(&self.command, &request.cwd)
            .clean_env(ENV, &self.keep_env)
            .env("CURSOR_CONFIG_DIR", config)
            // Choosing to run an agent in a project is trusting it. Without
            // this the CLI refuses any folder it has not been opened in.
            .args(["--trust", "acp"])
            .start()?;
        let (session, driver) = Session::new();
        let run = Run {
            process,
            driver,
            request,
            last_id: 0,
            calls: HashMap::new(),
            pending: HashMap::new(),
            text: String::new(),
            answer: String::new(),
        };
        Ok((session, run))
    }

    /// Opens a session only to read what it offers, with `model` selected.
    async fn look(&self, place: Place<'_>, model: Option<&str>) -> Result<Value, AdapterError> {
        // The session must stay alive: dropping it stops the run.
        let (_session, mut run) = self.prepare(RunRequest {
            prompt: String::new(),
            instructions: None,
            model: None,
            options: BTreeMap::new(),
            cwd: place.cwd.to_owned(),
            builtin_tools: Vec::new(),
            tool_servers: Vec::new(),
            scratch: place.scratch.to_owned(),
        })?;
        let answer = timeout(PATIENCE, async {
            let opened = run.open().await?;
            match model {
                Some(model) => run.set(&text(&opened["sessionId"]), "model", model).await,
                None => Ok(opened),
            }
        })
        .await;
        run.close().await;
        let reason = match answer {
            Ok(Ok(answer)) => return Ok(answer),
            Ok(Err(Outcome::Failed { error })) => error,
            Ok(Err(_)) => "it was interrupted".to_owned(),
            Err(_) => "it took too long".to_owned(),
        };
        Err(AdapterError::NoAnswer {
            system: "Cursor",
            reason,
        })
    }
}

impl Adapter for Cursor {
    fn start(&self, request: RunRequest) -> Result<Session, AdapterError> {
        let (session, run) = self.prepare(request)?;
        tokio::spawn(run.drive());
        Ok(session)
    }

    fn check_tools(&self, names: &[String]) -> Result<(), AdapterError> {
        match names.iter().find(|name| !TOOLS.contains(&name.as_str())) {
            None => Ok(()),
            Some(tool) => Err(AdapterError::UnknownTool {
                system: "Cursor",
                tool: tool.clone(),
                known: TOOLS.join(", "),
            }),
        }
    }

    fn models<'a>(&'a self, place: Place<'a>) -> Answer<'a, Vec<Model>> {
        Box::pin(async move {
            let opened = self.look(place, None).await?;
            Ok(array(&opened["configOptions"])
                .filter(|option| option["id"] == "model")
                .flat_map(|option| array(&option["options"]))
                .map(|entry| Model {
                    id: text(&entry["value"]),
                    name: text(&entry["name"]),
                    full_name: None,
                    // Known only once the model is selected.
                    options: None,
                })
                .collect())
        })
    }

    fn options<'a>(&'a self, place: Place<'a>, model: &'a str) -> Answer<'a, Vec<ModelOption>> {
        Box::pin(async move {
            let selected = self.look(place, Some(model)).await?;
            Ok(array(&selected["configOptions"])
                // These two belong to the session, not to the model.
                .filter(|option| option["id"] != "model" && option["id"] != "mode")
                .map(|option| ModelOption {
                    id: text(&option["id"]),
                    name: text(&option["name"]),
                    values: array(&option["options"])
                        .map(|entry| OptionValue {
                            value: text(&entry["value"]),
                            name: text(&entry["name"]),
                        })
                        .collect(),
                    default: option["currentValue"].as_str().map(str::to_owned),
                })
                .collect())
        })
    }
}

/// A tool call that has been announced.
#[derive(Default)]
struct Call {
    title: String,
    kind: String,
    input: Value,
    /// Whether [`Event::ToolCall`] has been sent.
    shown: bool,
    refused: bool,
}

impl Call {
    fn update(&mut self, update: &Value) {
        if let Some(title) = update["title"].as_str() {
            self.title = title.to_owned();
        }
        if let Some(kind) = update["kind"].as_str() {
            self.kind = kind.to_owned();
        }
        if update["rawInput"].is_object() {
            self.input = update["rawInput"].clone();
        }
    }

    /// Name and input, in the same form as Claude Code for MCP tools.
    fn describe(&self) -> (String, Value) {
        let server = text(&self.input["providerIdentifier"]);
        if !server.is_empty() {
            let name = format!("mcp__{server}__{}", text(&self.input["toolName"]));
            return (name, self.input["args"].clone());
        }
        let empty = self.input.as_object().is_none_or(|input| input.is_empty());
        let input = if empty {
            json!({ "title": self.title })
        } else {
            self.input.clone()
        };
        (self.kind.clone(), input)
    }
}

/// A permission request and the answers it accepts.
struct Permission {
    request: Value,
    call: String,
    allow: Value,
    reject: Value,
}

struct Run {
    process: Process,
    driver: SessionDriver,
    request: RunRequest,
    last_id: u64,
    calls: HashMap<String, Call>,
    /// Permission requests waiting for the user, by the text of their id.
    pending: HashMap<String, Permission>,
    /// Text received since the last event. It arrives in tiny pieces.
    text: String,
    /// The last text shown, which at the end of the run is the answer.
    answer: String,
}

/// Why the exchange ended before its natural end.
type Interrupted = Outcome;

impl Run {
    async fn drive(mut self) {
        let outcome = self.exchange().await.unwrap_or_else(|early| early);
        if !matches!(outcome, Outcome::Stopped) {
            self.flush_text().await;
        }
        self.close().await;
        let _ = self.driver.events.send(Event::Finished { outcome }).await;
    }

    async fn close(&mut self) {
        let _ = self.process.stop().await;
        let _ = fs::remove_dir_all(self.request.scratch.join("cursor-config"));
    }

    /// Opens a session. The answer holds its id and what can be configured.
    async fn open(&mut self) -> Result<Value, Interrupted> {
        self.call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": {"name": "staffetta", "version": env!("CARGO_PKG_VERSION")},
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                    // Asks for models apart from their options.
                    "_meta": {"parameterizedModelPicker": true},
                },
            }),
        )
        .await?;
        let servers: Vec<_> = self
            .request
            .tool_servers
            .iter()
            .map(|s| json!({"name": s.name, "command": s.command, "args": s.args, "env": []}))
            .collect();
        self.call(
            "session/new",
            json!({"cwd": self.request.cwd, "mcpServers": servers}),
        )
        .await
    }

    async fn set(&mut self, session: &str, name: &str, value: &str) -> Result<Value, Interrupted> {
        self.call(
            "session/set_config_option",
            json!({"sessionId": session, "configId": name, "value": value}),
        )
        .await
    }

    async fn exchange(&mut self) -> Result<Outcome, Interrupted> {
        let session = self.open().await?;
        let id = text(&session["sessionId"]);
        let model = self.configure(&id, &session).await?;
        self.emit(Event::Started { model }).await;

        let prompt = self.prompt();
        let result = self
            .call(
                "session/prompt",
                json!({"sessionId": id, "prompt": [{"type": "text", "text": prompt}]}),
            )
            .await?;
        self.flush_text().await;
        Ok(match result["stopReason"].as_str() {
            Some("end_turn") => Outcome::Done {
                text: std::mem::take(&mut self.answer),
                usage: Usage::default(),
            },
            Some("cancelled") => Outcome::Stopped,
            reason => Outcome::Failed {
                error: format!(
                    "Cursor stopped early: {}",
                    reason.unwrap_or("no reason given").replace('_', " ")
                ),
            },
        })
    }

    /// There is no way to replace the standard instructions, nor to take away
    /// the built-in reading tools, so both go in the prompt.
    fn prompt(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(instructions) = &self.request.instructions {
            parts.push(instructions.trim().to_owned());
        }
        for server in &self.request.tool_servers {
            parts.push(format!(
                "Use the tools of the \"{}\" MCP server instead of your own whenever they can do \
                 the job: they follow the rules of this project.",
                server.name
            ));
        }
        if parts.is_empty() {
            return self.request.prompt.clone();
        }
        format!(
            "<instructions>\n{}\n</instructions>\n\n{}",
            parts.join("\n\n"),
            self.request.prompt
        )
    }

    /// Sets model and options, and returns the model in use. The model goes
    /// first because it decides which options exist.
    async fn configure(
        &mut self,
        session: &str,
        opened: &Value,
    ) -> Result<Option<String>, Interrupted> {
        let mut model = current(opened, "model");
        let wanted: Vec<(String, String)> = self
            .request
            .model
            .iter()
            .map(|model| ("model".to_owned(), model.clone()))
            .chain(self.request.options.clone())
            .collect();
        for (name, value) in wanted {
            let answer = self
                .set(session, &name, &value)
                .await
                .map_err(|early| match early {
                    Outcome::Failed { error } => Outcome::Failed {
                        error: format!("cannot set {name} to \"{value}\": {error}"),
                    },
                    other => other,
                })?;
            let actual = current(&answer, &name);
            if actual.as_ref() != Some(&value) {
                return Err(Outcome::Failed {
                    error: format!(
                        "asked for {name} \"{value}\" but Cursor uses \"{}\"",
                        actual.unwrap_or_default()
                    ),
                });
            }
            if name == "model" {
                model = actual;
            }
        }
        Ok(model)
    }

    /// Sends a request and handles everything else until its answer arrives.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Interrupted> {
        self.last_id += 1;
        let id = self.last_id;
        // Writing fails if the CLI has already quit. The reason is then in
        // what it printed, which the loop below reads.
        let _ = self
            .send(json!({"id": id, "method": method, "params": params}))
            .await;
        loop {
            tokio::select! {
                command = self.driver.commands.recv() => match command {
                    Some(Command::Answer { id, allow }) => self.answer(id, allow).await,
                    Some(Command::Stop) | None => return Err(self.stop(&params).await),
                },
                line = self.process.next_line() => {
                    let Ok(Some(line)) = line else {
                        return Err(self.ended_early().await);
                    };
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if message["method"].is_string() {
                        self.incoming(&message).await;
                    } else if message["id"] == id {
                        return match message.get("error") {
                            Some(error) => Err(Outcome::Failed { error: describe(error) }),
                            None => Ok(message["result"].clone()),
                        };
                    }
                }
            }
        }
    }

    async fn incoming(&mut self, message: &Value) {
        let params = &message["params"];
        match message["method"].as_str() {
            Some("session/update") => self.update(&params["update"]).await,
            Some("session/request_permission") => self.permission(message).await,
            _ if !message["id"].is_null() => {
                // Leaving it unanswered would block the run for ever.
                let error = json!({"code": -32601, "message": "not supported by Staffetta"});
                let _ = self
                    .send(json!({"id": message["id"], "error": error}))
                    .await;
            }
            _ => {}
        }
    }

    async fn update(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                self.text.push_str(&text(&update["content"]["text"]));
            }
            Some("tool_call" | "tool_call_update") => {
                self.flush_text().await;
                self.tool_call(update).await;
            }
            _ => {}
        }
    }

    async fn tool_call(&mut self, update: &Value) {
        let id = text(&update["toolCallId"]);
        let call = self.calls.entry(id.clone()).or_default();
        call.update(update);
        let status = text(&update["status"]);
        let ended = matches!(status.as_str(), "completed" | "failed");
        // The first message often lacks the input, so wait until it starts.
        if !call.shown && (ended || status == "in_progress") {
            call.shown = true;
            let (name, input) = call.describe();
            let id = id.clone();
            self.emit(Event::ToolCall { id, name, input }).await;
        }
        if ended {
            // Cursor reports a refused call as completed.
            let refused = self.calls.remove(&id).is_some_and(|call| call.refused);
            let output = if refused {
                "not allowed".to_owned()
            } else {
                result_text(update)
            };
            self.emit(Event::ToolResult {
                id,
                output,
                is_error: refused || status == "failed",
            })
            .await;
        }
    }

    async fn permission(&mut self, message: &Value) {
        let params = &message["params"];
        let options = &params["options"];
        let choose = |kind: &str| {
            array(options)
                .find(|option| option["kind"] == kind)
                .map(|option| json!({"outcome": "selected", "optionId": option["optionId"]}))
                .unwrap_or_else(|| json!({"outcome": "cancelled"}))
        };
        let asked = &params["toolCall"];
        let permission = Permission {
            request: message["id"].clone(),
            call: text(&asked["toolCallId"]),
            allow: choose("allow_once"),
            reject: choose("reject_once"),
        };
        let call = self.calls.entry(permission.call.clone()).or_default();
        let known_input = call.input.clone();
        call.update(asked);
        let (kind, title) = (call.kind.clone(), call.title.clone());
        if known_input.is_object() {
            call.input = known_input;
        }
        let (tool, input) = call.describe();
        if kind == "other" && self.is_own_tool(&title) {
            self.respond(permission, true).await;
        } else if TOOLS.contains(&kind.as_str()) && !self.request.builtin_tools.contains(&kind) {
            // The agent was not given this tool, so there is nothing to ask.
            self.respond(permission, false).await;
        } else {
            let key = permission.request.to_string();
            self.pending.insert(key.clone(), permission);
            let tool = if kind == "other" { title } else { tool };
            self.emit(Event::PermissionRequested {
                id: key,
                tool,
                input,
            })
            .await;
        }
    }

    /// Cursor titles the calls to MCP tools `server-tool: tool`.
    fn is_own_tool(&self, title: &str) -> bool {
        title.split_once(": ").is_some_and(|(full, tool)| {
            self.request
                .tool_servers
                .iter()
                .any(|server| full == format!("{}-{tool}", server.name))
        })
    }

    async fn answer(&mut self, key: String, allow: bool) {
        let Some(permission) = self.pending.remove(&key) else {
            return;
        };
        self.respond(permission, allow).await;
        self.emit(Event::PermissionAnswered {
            id: key,
            allowed: allow,
        })
        .await;
    }

    async fn respond(&mut self, permission: Permission, allow: bool) {
        let outcome = if allow {
            permission.allow
        } else {
            if let Some(call) = self.calls.get_mut(&permission.call) {
                call.refused = true;
            }
            permission.reject
        };
        let _ = self
            .send(json!({"id": permission.request, "result": {"outcome": outcome}}))
            .await;
    }

    /// Gives the CLI a moment to end what it is doing. The caller kills it.
    async fn stop(&mut self, params: &Value) -> Outcome {
        let cancel = json!({
            "method": "session/cancel",
            "params": {"sessionId": params["sessionId"]},
        });
        if params["sessionId"].is_string() && self.send(cancel).await.is_ok() {
            let last_id = self.last_id;
            let _ = timeout(GRACE, async {
                while let Ok(Some(line)) = self.process.next_line().await {
                    let message: Value = serde_json::from_str(&line).unwrap_or_default();
                    if message["id"] == last_id && message["method"].is_null() {
                        break;
                    }
                }
            })
            .await;
        }
        Outcome::Stopped
    }

    async fn ended_early(&mut self) -> Outcome {
        let _ = self.process.stop().await;
        let details = self.process.stderr_tail().await;
        let error = if details.is_empty() {
            "Cursor ended without a result".to_owned()
        } else {
            format!("Cursor ended without a result: {details}")
        };
        Outcome::Failed { error }
    }

    async fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.text);
        let text = text.trim();
        if !text.is_empty() {
            self.answer = text.to_owned();
            self.emit(Event::Text {
                text: text.to_owned(),
            })
            .await;
        }
    }

    async fn send(&mut self, mut message: Value) -> std::io::Result<()> {
        message["jsonrpc"] = json!("2.0");
        self.process.write_line(&message.to_string()).await
    }

    async fn emit(&self, event: Event) {
        // A closed channel means the session was dropped: the command channel
        // is closed too, and the main loop stops the run.
        let _ = self.driver.events.send(event).await;
    }
}

/// The value in use of a configuration option.
fn current(answer: &Value, name: &str) -> Option<String> {
    array(&answer["configOptions"])
        .find(|option| option["id"] == name)
        .and_then(|option| option["currentValue"].as_str())
        .map(str::to_owned)
}

/// The useful part of a JSON-RPC error is often in its data.
fn describe(error: &Value) -> String {
    let message = text(&error["message"]);
    match error["data"]["message"].as_str() {
        // Its own words do not help: this was seen with the network down.
        Some("Failed to initialize session services") => {
            "Cursor cannot reach its service. Check the connection, then `cursor-agent status`"
                .to_owned()
        }
        Some(details) => format!("{message}: {details}"),
        None => message,
    }
}

fn result_text(update: &Value) -> String {
    let content: Vec<_> = array(&update["content"])
        .filter_map(|part| part["content"]["text"].as_str())
        .collect();
    match &update["rawOutput"] {
        _ if !content.is_empty() => content.join("\n"),
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        output => output.to_string(),
    }
}
