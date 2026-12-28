//! `staffetta run`: one prompt on one system.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::{fs, thread};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use staffetta_core::adapter::{Event, Outcome, RunRequest, Session};
use staffetta_core::catalog::{Catalog, CheckError, Source};
use staffetta_core::project::Project;
use staffetta_core::runlog::RunLog;
use tokio::sync::mpsc;

use crate::log::describe;
use crate::systems::{adapter, system};
use crate::tools;

#[derive(clap::Args)]
pub struct Args {
    /// What to ask. Read from standard input if left out
    prompt: Option<String>,
    /// System and model, such as claude/haiku. The system alone uses its default model
    #[arg(short, long, value_name = "SYSTEM[/MODEL]")]
    model: Option<String>,
    /// Option of the model, such as effort=low. Can be repeated
    #[arg(short, long = "option", value_name = "NAME=VALUE", value_parser = parse_option)]
    options: Vec<(String, String)>,
    /// File with the instructions, which replace the standard ones of the CLI
    #[arg(short, long, value_name = "FILE")]
    instructions: Option<PathBuf>,
    /// Tools the agent may use: Staffetta's (files, read, search, knowledge) and the CLI's own
    #[arg(short, long, value_name = "TOOLS", value_delimiter = ',')]
    tools: Vec<String>,
}

fn parse_option(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((name, value)) if !name.is_empty() && !value.is_empty() => {
            Ok((name.to_owned(), value.to_owned()))
        }
        _ => Err("expected NAME=VALUE".to_owned()),
    }
}

/// What was asked, as kept in the run log.
#[derive(Debug, Serialize, Deserialize)]
pub struct RunInfo {
    pub system: String,
    pub model: Option<String>,
    pub options: BTreeMap<String, String>,
    pub prompt: String,
    pub instructions: Option<String>,
    pub tools: Vec<String>,
}

pub async fn run(project: &Project, cwd: PathBuf, args: Args) -> Result<ExitCode> {
    let config = project.config();
    let (system_name, model) = match &args.model {
        Some(text) => match text.split_once('/') {
            Some((system, model)) => (system, Some(model.to_owned())),
            None => (text.as_str(), None),
        },
        None => (
            config
                .default_system()
                .context("no default system: set defaults.system or use --model")?,
            None,
        ),
    };
    let system = system(project, system_name)?;
    let adapter = adapter(system_name, system)?;

    // Whether somebody is there to answer a permission request.
    let interactive = args.prompt.is_some() && io::stdin().is_terminal();
    let prompt = match args.prompt {
        Some(prompt) => prompt,
        None => {
            let mut prompt = String::new();
            io::stdin().read_to_string(&mut prompt)?;
            prompt
        }
    };
    if prompt.trim().is_empty() {
        bail!("the prompt is empty");
    }
    let instructions = args
        .instructions
        .map(|path| {
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
        })
        .transpose()?;

    let info = RunInfo {
        system: system_name.to_owned(),
        model,
        options: args.options.into_iter().collect(),
        prompt,
        instructions,
        tools: args.tools,
    };
    let source = Source {
        name: system_name,
        system,
        adapter: adapter.as_ref(),
        cwd: &cwd,
    };
    let mut catalog = Catalog::open(&project.cache_folder());
    match catalog
        .check(source, info.model.as_deref(), &info.options)
        .await
    {
        Ok(()) => {}
        Err(CheckError::Mismatch(mismatch)) => return Err(mismatch.into()),
        // The CLI still has the last word when it starts.
        Err(CheckError::Unknown(error)) => eprintln!("model and options not checked: {error}"),
    }
    let mut log =
        RunLog::create(&project.runs_folder(), &info).context("cannot create the run log")?;
    let (tool_servers, builtin_tools) = tools::split(project, info.tools)?;
    let request = RunRequest {
        prompt: info.prompt,
        instructions: info.instructions,
        model: info.model,
        options: info.options,
        cwd,
        builtin_tools,
        tool_servers,
        scratch: log.folder().to_owned(),
    };
    eprintln!("run {}", log.id());

    let outcome = match adapter.start(request) {
        Ok(session) => follow(session, &mut log, interactive).await?,
        Err(error) => {
            let outcome = Outcome::Failed {
                error: error.to_string(),
            };
            log.append(&Event::Finished {
                outcome: outcome.clone(),
            })?;
            outcome
        }
    };
    Ok(match outcome {
        Outcome::Done { .. } => ExitCode::SUCCESS,
        Outcome::Failed { error } => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
        Outcome::Stopped => {
            eprintln!("stopped");
            ExitCode::from(130)
        }
    })
}

/// Shows and logs the events until the last one. The answer goes to standard
/// output and everything else to standard error, so the output can be piped.
async fn follow(mut session: Session, log: &mut RunLog, interactive: bool) -> Result<Outcome> {
    let (answers, mut answered) = mpsc::unbounded_channel::<(String, bool)>();
    loop {
        let event = tokio::select! {
            event = session.next_event() => event.context("the run ended without an outcome")?,
            Some((id, allow)) = answered.recv() => {
                session.answer(id, allow);
                continue;
            }
            _ = tokio::signal::ctrl_c() => {
                session.stop();
                continue;
            }
        };
        log.append(&event).context("cannot write the run log")?;
        match event {
            Event::Finished { outcome } => return Ok(outcome),
            Event::Text { text } => println!("{text}"),
            Event::PermissionRequested { id, tool, input } => {
                if interactive {
                    ask(id, format!("Allow {tool} {input}? [y/N] "), answers.clone());
                } else {
                    eprintln!("denied {tool}: nobody is here to approve it");
                    session.answer(id, false);
                }
            }
            other => {
                if let Some(line) = describe(&other) {
                    eprintln!("{line}");
                }
            }
        }
    }
}

/// Reading a line cannot be cancelled, so it has its own thread: Ctrl+C still
/// works while the question is open.
fn ask(id: String, question: String, answers: mpsc::UnboundedSender<(String, bool)>) {
    thread::spawn(move || {
        eprint!("{question}");
        let _ = io::stderr().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        let yes = matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        let _ = answers.send((id, yes));
    });
}
