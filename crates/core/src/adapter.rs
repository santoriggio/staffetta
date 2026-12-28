//! What every adapter offers, whatever CLI is behind it.
//!
//! An adapter turns a [`RunRequest`] into a [`Session`]: a stream of
//! [`Event`]s that always ends with [`Event::Finished`].

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::catalog::{Model, ModelOption};
use crate::process::ProcessError;

/// One prompt to run.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub prompt: String,
    /// Replaces the CLI's standard instructions. `None` keeps them.
    pub instructions: Option<String>,
    /// As the system names it. `None` leaves the choice to the system.
    pub model: Option<String>,
    /// Options of the model, such as `effort`. The names come from the system.
    pub options: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// The CLI's own tools the agent may use, by the CLI's names.
    pub builtin_tools: Vec<String>,
    /// Tools offered by Staffetta. Their calls need no approval.
    pub tool_servers: Vec<ToolServer>,
    /// A folder of this run, where the adapter may write files.
    pub scratch: PathBuf,
}

/// An MCP server the CLI starts and talks to over standard input and output.
#[derive(Debug, Clone)]
pub struct ToolServer {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// Something that happened during a run. Also the format of the run log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// The CLI is ready. `model` is what it actually uses.
    Started {
        model: Option<String>,
    },
    /// A piece of the answer, complete enough to show.
    Text {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        id: String,
        output: String,
        is_error: bool,
    },
    /// The run waits until [`Session::answer`] is called with this `id`.
    PermissionRequested {
        id: String,
        tool: String,
        input: serde_json::Value,
    },
    /// A flow wants a yes or a no. It is answered like a permission.
    QuestionAsked {
        id: String,
        question: String,
    },
    PermissionAnswered {
        id: String,
        allowed: bool,
    },
    /// Something the user should know that is not an error.
    Notice {
        message: String,
    },
    /// Always the last event, and the only one of its kind.
    Finished {
        outcome: Outcome,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Done {
        /// The final answer, which is what the next step receives.
        text: String,
        usage: Usage,
    },
    Failed {
        error: String,
    },
    Stopped,
}

/// What a run consumed. A system that does not report a figure leaves it out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// An estimate at list price, not what a subscription is charged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("cannot prepare the run: {0}")]
    Io(#[from] io::Error),
    #[error("{system} could not answer: {reason}")]
    NoAnswer {
        system: &'static str,
        reason: String,
    },
    #[error("{system} has no option \"{option}\"")]
    UnknownOption {
        system: &'static str,
        option: String,
    },
    #[error("{system} has no built-in tool \"{tool}\" (it has: {known})")]
    UnknownTool {
        system: &'static str,
        tool: String,
        known: String,
    },
}

pub trait Adapter: Send + Sync {
    /// Starts a run. Must be called inside a Tokio runtime.
    fn start(&self, request: RunRequest) -> Result<Session, AdapterError>;

    /// Rejects built-in tools that the CLI is known not to have.
    fn check_tools(&self, _names: &[String]) -> Result<(), AdapterError> {
        Ok(())
    }

    /// The models of the user's account. Runs no model.
    fn models<'a>(&'a self, place: Place<'a>) -> Answer<'a, Vec<Model>>;

    /// The options of one model. Called only for models listed without them.
    fn options<'a>(&'a self, place: Place<'a>, model: &'a str) -> Answer<'a, Vec<ModelOption>>;
}

/// Where a CLI runs when it is only asked a question.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub cwd: &'a Path,
    /// An existing folder where the adapter may write files.
    pub scratch: &'a Path,
}

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;

/// What the user can tell a run while it goes on.
#[derive(Debug)]
pub enum Command {
    Answer { id: String, allow: bool },
    Stop,
}

/// A run in progress. Dropping it stops the run.
#[derive(Debug)]
pub struct Session {
    events: mpsc::Receiver<Event>,
    commands: mpsc::UnboundedSender<Command>,
}

/// The adapter's end of a [`Session`].
#[derive(Debug)]
pub struct SessionDriver {
    pub events: mpsc::Sender<Event>,
    /// Closed when the session is dropped, which means stop.
    pub commands: mpsc::UnboundedReceiver<Command>,
}

impl Session {
    pub fn new() -> (Self, SessionDriver) {
        let (event_sender, events) = mpsc::channel(64);
        let (commands, command_receiver) = mpsc::unbounded_channel();
        let driver = SessionDriver {
            events: event_sender,
            commands: command_receiver,
        };
        (Self { events, commands }, driver)
    }

    /// The next event, or `None` after [`Event::Finished`].
    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Answers an [`Event::PermissionRequested`].
    pub fn answer(&self, id: impl Into<String>, allow: bool) {
        // Fails only if the run has just ended, when the answer is moot.
        let _ = self.commands.send(Command::Answer {
            id: id.into(),
            allow,
        });
    }

    /// Asks the run to stop. [`Event::Finished`] still arrives.
    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }
}
