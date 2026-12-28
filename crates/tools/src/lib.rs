//! Tools that Staffetta offers to agents, and the server they reach them by.

mod files;
mod knowledge;
mod read;
mod search;
mod secrets;
pub mod server;
mod workspace;

use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use serde::de::DeserializeOwned;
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
}

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::Files, Tool::Read, Tool::Search, Tool::Knowledge];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Files => "files",
            Tool::Read => "read",
            Tool::Search => "search",
            Tool::Knowledge => "knowledge",
        }
    }

    /// What the agent is told about the tool.
    fn describe(self) -> Value {
        let (description, properties, required) = match self {
            Tool::Files => files::describe(),
            Tool::Read => read::describe(),
            Tool::Search => search::describe(),
            Tool::Knowledge => knowledge::describe(),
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
            "annotations": {"readOnlyHint": true},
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
    notes: Workspace,
}

impl Toolbox {
    pub fn new(project: &Path, notes: &Path, tools: Vec<Tool>) -> io::Result<Self> {
        Ok(Self {
            tools,
            project: Workspace::project(project)?,
            notes: Workspace::notes(notes),
        })
    }

    fn describe(&self) -> Vec<Value> {
        self.tools.iter().map(|tool| tool.describe()).collect()
    }

    /// Errors are for the agent, so they say what to do instead.
    fn call(&self, name: &str, arguments: Value) -> Result<String, String> {
        let tool: Tool = name.parse()?;
        if !self.tools.contains(&tool) {
            return Err(format!("you were not given the tool \"{name}\""));
        }
        match tool {
            Tool::Files => files::run(&self.project, &parse(arguments)?),
            Tool::Read => read::run(&self.project, &parse(arguments)?),
            Tool::Search => search::run(&self.project, &parse(arguments)?),
            Tool::Knowledge => knowledge::run(&self.notes, &parse(arguments)?),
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
