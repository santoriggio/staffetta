//! Tools that the user writes: files in `.staffetta/tools/` that describe a
//! program. It receives the arguments as JSON on standard input, and what it
//! prints is the answer.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent::Problems;
use crate::process::{Process, ProcessSpec};
use crate::project::load_file;

/// Longest answer given to an agent, in bytes.
const MAX_ANSWER: usize = 50_000;

#[derive(Debug, Clone, PartialEq)]
pub struct UserTool {
    pub name: String,
    pub description: String,
    /// A program and its arguments, started from the root of the project.
    pub command: Vec<String>,
    pub parameters: BTreeMap<String, Parameter>,
    pub timeout: Duration,
    /// Whether it changes nothing, which lets CLIs run it without asking.
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    #[serde(rename = "type", default)]
    pub kind: Kind,
    pub description: String,
    #[serde(default = "yes")]
    pub required: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    String,
    Integer,
    Number,
    Boolean,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolFile {
    description: String,
    command: Vec<String>,
    #[serde(default)]
    parameters: BTreeMap<String, Parameter>,
    #[serde(default = "a_minute")]
    timeout_seconds: u64,
    #[serde(default)]
    read_only: bool,
}

fn yes() -> bool {
    true
}

fn a_minute() -> u64 {
    60
}

pub fn load(tools_folder: &Path, name: &str) -> Result<UserTool, Problems> {
    let file: ToolFile = load_file(tools_folder, "tool", name)?;
    if file.command.is_empty() {
        return Err(vec!["command is empty".to_owned()]);
    }
    Ok(UserTool {
        name: name.to_owned(),
        description: file.description,
        command: file.command,
        parameters: file.parameters,
        timeout: Duration::from_secs(file.timeout_seconds),
        read_only: file.read_only,
    })
}

impl UserTool {
    /// The arguments it takes, as a JSON Schema.
    pub fn schema(&self) -> Value {
        let properties: serde_json::Map<_, _> = self
            .parameters
            .iter()
            .map(|(name, parameter)| {
                let kind = match parameter.kind {
                    Kind::String => "string",
                    Kind::Integer => "integer",
                    Kind::Number => "number",
                    Kind::Boolean => "boolean",
                };
                let schema = json!({"type": kind, "description": parameter.description});
                (name.clone(), schema)
            })
            .collect();
        let required = self.parameters.iter().filter(|(_, p)| p.required);
        let required: Vec<_> = required.map(|(name, _)| name).collect();
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }

    /// Runs the program. Errors are for the agent.
    pub async fn run(&self, arguments: &Value, root: &Path) -> Result<String, String> {
        run(&self.command, &arguments.to_string(), root, self.timeout)
            .await
            .map_err(|error| format!("{} failed: {error}", self.name))
    }
}

/// Runs a program of the user's to the end and gives what it prints.
pub(crate) async fn run(
    command: &[String],
    input: &str,
    root: &Path,
    limit: Duration,
) -> Result<String, String> {
    let mut process = start(command, root)?;
    let answer = async {
        // A program that ignores its input may be gone already.
        let _ = process.write_line(input).await;
        process.close_stdin();
        let mut answer = String::new();
        let mut cut = false;
        while let Some(line) = process.next_line().await.map_err(|e| e.to_string())? {
            // Goes on reading, or the program would never end.
            if answer.len() + line.len() < MAX_ANSWER {
                answer.push_str(&line);
                answer.push('\n');
            } else {
                cut = true;
            }
        }
        if cut {
            answer.push_str("(the answer was too long: the rest is left out)\n");
        }
        let status = process.wait().await.map_err(|e| e.to_string())?;
        if status.success() {
            return Ok(answer);
        }
        let errors = process.stderr_tail().await;
        Err(format!("{status}\n{answer}{errors}"))
    };
    tokio::time::timeout(limit, answer)
        .await
        .unwrap_or_else(|_| Err(format!("it took more than {} seconds", limit.as_secs())))
}

/// Starts a program of the user's from the root of the project.
pub fn start(command: &[String], root: &Path) -> Result<Process, String> {
    let (program, arguments) = command.split_first().ok_or("the command is empty")?;
    ProcessSpec::new(program, root)
        .args(arguments)
        .start()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_tool_is_described_to_agents() {
        let dir = tempfile::tempdir().unwrap();
        let text = r#"
            description = "Finds issues"
            command = ["issues"]
            [parameters.query]
            description = "Words to find"
            [parameters.limit]
            type = "integer"
            description = "How many"
            required = false
        "#;
        fs::write(dir.path().join("issues.toml"), text).unwrap();
        let tool = load(dir.path(), "issues").unwrap();
        let schema = tool.schema();
        assert_eq!(schema["required"], json!(["query"]));
        assert_eq!(schema["properties"]["limit"]["type"], "integer");
        assert!(!tool.read_only);
        assert_eq!(tool.timeout, Duration::from_secs(60));
    }

    /// Every system that builds Rust has cargo.
    fn cargo(arguments: &[&str]) -> UserTool {
        let command = std::iter::once(env!("CARGO")).chain(arguments.iter().copied());
        UserTool {
            name: "cargo".to_owned(),
            description: String::new(),
            command: command.map(str::to_owned).collect(),
            parameters: BTreeMap::new(),
            timeout: Duration::from_secs(60),
            read_only: true,
        }
    }

    #[tokio::test]
    async fn the_answer_is_what_the_program_prints() {
        let dir = tempfile::tempdir().unwrap();
        let answer = cargo(&["--version"]).run(&json!({}), dir.path()).await;
        assert!(answer.unwrap().starts_with("cargo "));
        let error = cargo(&["no-such-command"])
            .run(&json!({}), dir.path())
            .await;
        let error = error.unwrap_err();
        assert!(error.contains("cargo failed"), "{error}");
        assert!(error.contains("no-such-command"), "{error}");
    }
}
