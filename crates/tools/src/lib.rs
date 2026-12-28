//! Tools that Staffetta offers to agents, and the server they reach them by.

mod files;
mod knowledge;
mod read;
mod run;
mod search;
mod secrets;
pub mod server;
mod workspace;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use workspace::Workspace;

/// The name agents see in front of every tool.
pub const SERVER_NAME: &str = "staffetta";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Files,
    Read,
    Search,
    Knowledge,
    RunAgent,
    RunFlow,
}

/// What starts other agents, outside of this process.
pub trait Host {
    /// Names and descriptions of what can be started.
    fn list(&self, work: Work) -> Vec<(String, String)>;

    /// Runs one to the end and gives its answer.
    fn run(&self, work: Work, name: &str, request: &str) -> Result<String, String>;
}

/// What an agent can hand work to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    Agent,
    Flow,
}

/// Takes the arguments. Errors are for the agent.
pub type Runner = dyn Fn(&Value) -> Result<String, String>;

/// A tool from outside of this crate.
pub struct Custom {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub schema: Value,
    pub read_only: bool,
    pub run: Box<Runner>,
}

impl Tool {
    pub const ALL: [Tool; 6] = [
        Tool::Files,
        Tool::Read,
        Tool::Search,
        Tool::Knowledge,
        Tool::RunAgent,
        Tool::RunFlow,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Files => "files",
            Tool::Read => "read",
            Tool::Search => "search",
            Tool::Knowledge => "knowledge",
            Tool::RunAgent => "run_agent",
            Tool::RunFlow => "run_flow",
        }
    }

    /// What the agent is told about the tool.
    fn describe(self, host: Option<&dyn Host>) -> Value {
        let (description, properties, required) = match self {
            Tool::Files => files::describe(),
            Tool::Read => read::describe(),
            Tool::Search => search::describe(),
            Tool::Knowledge => knowledge::describe(),
            Tool::RunAgent => run::describe(Work::Agent, host),
            Tool::RunFlow => run::describe(Work::Flow, host),
        };
        json!({
            "name": self.name(),
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": !matches!(self, Tool::RunAgent | Tool::RunFlow)},
        })
    }
}

impl fmt::Display for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Tool {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|tool| tool.name() == name)
            .ok_or_else(|| {
                let known = Self::ALL.map(Tool::name).join(", ");
                format!("Staffetta has no tool \"{name}\" (it has: {known})")
            })
    }
}

/// The tools one agent was given, on one project.
pub struct Toolbox {
    tools: Vec<Tool>,
    project: Workspace,
    /// The first folder wins over the others.
    notes: Vec<Workspace>,
    host: Option<Box<dyn Host>>,
    custom: Vec<Custom>,
}

impl Toolbox {
    pub fn new(project: &Path, notes: &[PathBuf], tools: Vec<Tool>) -> io::Result<Self> {
        Ok(Self {
            tools,
            project: Workspace::project(project)?,
            notes: Workspace::notes(notes),
            host: None,
            custom: Vec::new(),
        })
    }

    pub fn with_custom(mut self, custom: Vec<Custom>) -> Self {
        self.custom = custom;
        self
    }

    /// Needed by [`Tool::RunAgent`] and [`Tool::RunFlow`].
    pub fn with_host(mut self, host: impl Host + 'static) -> Self {
        self.host = Some(Box::new(host));
        self
    }

    fn describe(&self) -> Vec<Value> {
        let host = self.host.as_deref();
        let own = self.tools.iter().map(|tool| tool.describe(host));
        let custom = self.custom.iter().map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.schema,
                "annotations": {"readOnlyHint": tool.read_only},
            })
        });
        own.chain(custom).collect()
    }

    /// Errors are for the agent, so they say what to do instead.
    fn call(&self, name: &str, arguments: Value) -> Result<String, String> {
        if let Some(custom) = self.custom.iter().find(|custom| custom.name == name) {
            let arguments = if arguments.is_null() {
                json!({})
            } else {
                arguments
            };
            return (custom.run)(&arguments);
        }
        let tool: Tool = name.parse()?;
        if !self.tools.contains(&tool) {
            return Err(format!("you were not given the tool \"{name}\""));
        }
        match tool {
            Tool::Files => files::run(&self.project, &parse(arguments)?),
            Tool::Read => read::run(&self.project, &parse(arguments)?),
            Tool::Search => search::run(&self.project, &parse(arguments)?),
            Tool::Knowledge => knowledge::run(&self.notes, &parse(arguments)?),
            Tool::RunAgent => {
                let run::AgentArguments { agent, request } = parse(arguments)?;
                run::run(Work::Agent, self.host.as_deref(), &agent, &request)
            }
            Tool::RunFlow => {
                let run::FlowArguments { flow, request } = parse(arguments)?;
                run::run(Work::Flow, self.host.as_deref(), &flow, &request)
            }
        }
    }
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, String> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    serde_json::from_value(arguments).map_err(|error| format!("wrong arguments: {error}"))
}
