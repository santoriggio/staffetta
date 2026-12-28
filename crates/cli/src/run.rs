//! `staffetta run` and `staffetta try`.

use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::{fs, thread};

use anyhow::{Context, Error, Result, bail};
use staffetta_core::adapter::{Event, Outcome};
use staffetta_core::agent::ModelChoice;
use staffetta_runner::{AgentRun, Harness, RunInfo, Step, StepEvent};
use tokio::sync::mpsc;

use crate::log::{describe, model_name};

#[derive(clap::Args)]
pub struct PromptArgs {
    /// What to ask. Read from standard input if left out
    prompt: Option<String>,
    /// System and model, such as claude/haiku. The system alone uses its default model
    #[arg(short, long, value_name = "SYSTEM[/MODEL]")]
    model: Option<ModelChoice>,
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

#[derive(clap::Args)]
pub struct AgentArgs {
    /// Name of the agent
    agent: String,
    /// What to ask. Read from standard input if left out
    request: Option<String>,
    /// Run only this prompt of the agent, such as 2-select
    #[arg(long, value_name = "PROMPT")]
    only: Option<String>,
}

fn parse_option(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((name, value)) if !name.is_empty() && !value.is_empty() => {
            Ok((name.to_owned(), value.to_owned()))
        }
        _ => Err("expected NAME=VALUE".to_owned()),
    }
}

pub async fn prompt(harness: &Harness, args: PromptArgs) -> Result<ExitCode> {
    let choice = match args.model {
        Some(choice) => choice,
        None => ModelChoice {
            system: harness
                .project()
                .config()
                .default_system()
                .context("no default system: set defaults.system or use --model")?
                .to_owned(),
            model: None,
        },
    };
    let instructions = args
        .instructions
        .map(|path| {
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
        })
        .transpose()?;
    let step = Step {
        name: "prompt".to_owned(),
        system: choice.system,
        model: choice.model,
        options: args.options.into_iter().collect(),
        instructions,
        tools: args.tools,
    };
    start(harness, None, args.prompt, vec![step]).await
}

pub async fn agent(harness: &Harness, args: AgentArgs) -> Result<ExitCode> {
    let mut steps = harness
        .agent(&args.agent)
        .and_then(|agent| harness.steps(&agent))
        .map_err(|problems| Error::msg(problems.join("\n")))?;
    if let Some(only) = args.only {
        let known: Vec<_> = steps.iter().map(|step| step.name.clone()).collect();
        steps.retain(|step| step.name == only);
        if steps.is_empty() {
            bail!(
                "{} has no prompt \"{only}\" (it has: {})",
                args.agent,
                known.join(", ")
            );
        }
    }
    start(harness, Some(args.agent), args.request, steps).await
}

async fn start(
    harness: &Harness,
    agent: Option<String>,
    request: Option<String>,
    steps: Vec<Step>,
) -> Result<ExitCode> {
    // Whether somebody is there to answer a permission request.
    let interactive = request.is_some() && io::stdin().is_terminal();
    let request = match request {
        Some(request) => request,
        None => {
            let mut request = String::new();
            io::stdin().read_to_string(&mut request)?;
            request
        }
    };
    if request.trim().is_empty() {
        bail!("the request is empty");
    }
    let info = RunInfo {
        agent,
        request,
        steps,
    };
    let run = harness.start(info.clone()).await?;
    for warning in &run.warnings {
        eprintln!("{warning}");
    }
    eprintln!("run {}", run.id());
    Ok(match follow(run, &info.steps, interactive).await? {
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

/// Shows the events until the last one. The answer of the last step goes to
/// standard output and everything else to standard error, so the output can be
/// piped.
async fn follow(mut run: AgentRun, steps: &[Step], interactive: bool) -> Result<Outcome> {
    let (answers, mut answered) = mpsc::unbounded_channel::<(String, bool)>();
    let mut shown_step = None;
    let mut last = None;
    loop {
        let next = tokio::select! {
            next = run.next_event() => next.context("cannot write the run log")?,
            Some((id, allow)) = answered.recv() => {
                run.answer(id, allow);
                continue;
            }
            _ = tokio::signal::ctrl_c() => {
                run.stop();
                continue;
            }
        };
        let Some(StepEvent { step, event }) = next else {
            return last.context("the run ended without an outcome");
        };
        if steps.len() > 1 && shown_step.as_ref() != Some(&step) {
            if let Some(step) = steps.iter().find(|known| known.name == step) {
                eprintln!("\n{}  {}", step.name, model_name(step));
            }
            shown_step = Some(step);
        }
        match event {
            Event::Finished { outcome } => last = Some(outcome),
            Event::Text { text } if run.is_last_step() => println!("{text}"),
            Event::Text { text } => eprintln!("{text}"),
            Event::PermissionRequested { id, tool, input } => {
                if interactive {
                    ask(id, format!("Allow {tool} {input}? [y/N] "), answers.clone());
                } else {
                    eprintln!("denied {tool}: nobody is here to approve it");
                    run.answer(id, false);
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
