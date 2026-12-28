//! `staffetta run` and `staffetta try`.

use std::collections::HashMap;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::{fs, thread};

use anyhow::{Context, Error, Result, bail};
use staffetta_core::adapter::{Event, Outcome};
use staffetta_core::agent::ModelChoice;
use staffetta_runner::{Harness, Live, RunInfo, Step, Update};
use tokio::sync::mpsc;

use crate::log::describe;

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

#[derive(clap::Args)]
pub struct FlowArgs {
    /// Name of the flow
    flow: String,
    /// What to ask. Read from standard input if left out
    request: Option<String>,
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
        instead: None,
        score: None,
    };
    start(harness, None, args.prompt, vec![step]).await
}

pub async fn agent(harness: &Harness, args: AgentArgs) -> Result<ExitCode> {
    let mut steps = harness
        .agent_steps(&args.agent)
        .await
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

pub async fn flow(harness: &Harness, args: FlowArgs) -> Result<ExitCode> {
    let (request, interactive) = read_request(args.request)?;
    let live = harness.launch_flow(&args.flow, request).await?;
    finish(live, interactive).await
}

async fn start(
    harness: &Harness,
    agent: Option<String>,
    request: Option<String>,
    steps: Vec<Step>,
) -> Result<ExitCode> {
    let (request, interactive) = read_request(request)?;
    let info = RunInfo {
        agent,
        flow: None,
        parent: None,
        request,
        steps,
    };
    finish(harness.launch(info).await?, interactive).await
}

/// The request, and whether somebody is there to answer a question.
fn read_request(request: Option<String>) -> Result<(String, bool)> {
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
    Ok((request, interactive))
}

async fn finish(live: Live, interactive: bool) -> Result<ExitCode> {
    Ok(match follow(live, interactive).await? {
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

/// Shows the updates until the last one. The answer of the last step goes to
/// standard output and everything else to standard error, so the output can be
/// piped.
async fn follow(mut live: Live, interactive: bool) -> Result<Outcome> {
    let (answers, mut answered) = mpsc::unbounded_channel::<Answer>();
    let mut runs: HashMap<String, RunInfo> = HashMap::new();
    let mut shown = None;
    loop {
        let update = tokio::select! {
            update = live.next() => update.context("the run ended without an outcome")?,
            Some(Answer { run, id, allow }) = answered.recv() => {
                live.answer(&run, &id, allow);
                continue;
            }
            _ = tokio::signal::ctrl_c() => {
                live.stop();
                continue;
            }
        };
        let (run, step, event) = match update {
            Update::Started {
                run,
                info,
                warnings,
            } => {
                for warning in &warnings {
                    eprintln!("{warning}");
                }
                eprintln!("run {run}");
                runs.insert(run, info);
                continue;
            }
            Update::Ended { run, outcome } if run == live.id() => {
                // Its answer came from an agent or from its program.
                if let (Some(_), Outcome::Done { text, .. }) = (&runs[&run].flow, &outcome) {
                    println!("{text}");
                }
                return Ok(outcome);
            }
            Update::Ended { .. } => continue,
            Update::Event { run, step, event } => (run, step, event),
        };
        let info = &runs[&run];
        let position = info.steps.iter().position(|known| known.name == step);
        let now = Some((run.clone(), step));
        if (info.steps.len() > 1 || runs.len() > 1) && shown != now {
            if let Some(step) = position.map(|at| &info.steps[at]) {
                let agent = info.agent.as_deref().unwrap_or_default();
                let mark = if step.is_a_guess() {
                    ", not evaluated"
                } else {
                    ""
                };
                eprintln!("\n{agent} {}  {}{}", step.name, step.model_name(), mark);
            }
            shown = now;
        }
        let is_answer = run == live.id() && position.is_some_and(|at| at + 1 == info.steps.len());
        match event {
            Event::Text { text } if is_answer => println!("{text}"),
            Event::Text { text } => eprintln!("{text}"),
            Event::Finished { .. } => {}
            Event::PermissionRequested { id, tool, input } => {
                if interactive {
                    let question = format!("Allow {tool} {input}? [y/N] ");
                    ask(run, id, question, answers.clone());
                } else {
                    eprintln!("denied {tool}: nobody is here to approve it");
                    live.answer(&run, &id, false);
                }
            }
            Event::QuestionAsked { id, question } => {
                if interactive {
                    let question = format!("{question} [y/N] ");
                    ask(run, id, question, answers.clone());
                } else {
                    eprintln!("{question} No: nobody is here to answer");
                    live.answer(&run, &id, false);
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

struct Answer {
    run: String,
    id: String,
    allow: bool,
}

/// Reading a line cannot be cancelled, so it has its own thread: Ctrl+C still
/// works while the question is open.
fn ask(run: String, id: String, question: String, answers: mpsc::UnboundedSender<Answer>) {
    thread::spawn(move || {
        eprint!("{question}");
        let _ = io::stderr().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        let allow = matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        let _ = answers.send(Answer { run, id, allow });
    });
}
