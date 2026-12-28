//! The terminal interface: a chat with the orchestrator, and screens for the
//! agents and their models.

mod app;
mod chat;
mod evals;
mod input;
mod picker;
mod text;
mod theme;
mod view;

use std::collections::HashMap;
use std::env;
use std::io;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event as TerminalEvent, EventStream, KeyEventKind,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::supports_keyboard_enhancement;
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use staffetta_core::agent::{self, ModelChoice};
use staffetta_core::catalog::{Model, ModelOption};
use staffetta_core::project::{Found, Kind, ORCHESTRATOR};
use staffetta_core::version;
use staffetta_runner::{Cell, EvalPlan, Evaluation, Harness, Live, RunInfo, inspect};
use tokio::sync::mpsc;

use app::{Action, App};
use evals::Eval;
use picker::Request;
use theme::Theme;

/// How often the screen changes by itself, for the clock and the options.
const TICK: Duration = Duration::from_millis(150);

/// How long leaving waits for the agents to stop.
const QUIT_LIMIT: Duration = Duration::from_secs(5);

/// Answers from work done aside, so that the interface never waits.
enum Message {
    Started(Result<Live, String>),
    Models(String, Result<Vec<Model>, String>),
    Options(ModelChoice, Result<Vec<ModelOption>, String>),
    Planned(Result<EvalPlan, Vec<String>>),
}

pub async fn run(harness: Harness) -> Result<()> {
    let created = harness.project().ensure_orchestrator()?;
    let systems = harness.project().config().systems.keys().cloned().collect();
    let mut app = App::new(short_path(harness.project().root()), systems, Vec::new());
    refresh(&mut app, &harness);
    if created {
        app.chat.note(format!(
            "Created .staffetta/agents/{ORCHESTRATOR}/: it is yours to edit."
        ));
    }

    let mut terminal = ratatui::init();
    // Without it shift+enter cannot be told from enter.
    let enhanced = supports_keyboard_enhancement().unwrap_or(false);
    execute!(io::stdout(), EnableBracketedPaste)?;
    if enhanced {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        execute!(io::stdout(), PushKeyboardEnhancementFlags(flags))?;
    }
    let result = event_loop(&mut terminal, &harness, app).await;
    if enhanced {
        let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

async fn event_loop(terminal: &mut DefaultTerminal, harness: &Harness, mut app: App) -> Result<()> {
    let theme = Theme::detect();
    let mut keys = EventStream::new();
    let (sender, mut messages) = mpsc::unbounded_channel();
    let mut live: Option<Live> = None;
    // An eval that waits for a yes, and one that is running.
    let mut plan: Option<EvalPlan> = None;
    let mut evaluation: Option<Evaluation> = None;
    // Set if the user interrupts a run that is still starting.
    let mut stop_at_start = false;
    let mut tick = tokio::time::interval(TICK);
    loop {
        terminal.draw(|frame| view::draw(&mut app, &theme, frame))?;
        let action = tokio::select! {
            event = keys.next() => match event {
                None => return Ok(()),
                Some(event) => match event? {
                    TerminalEvent::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
                    TerminalEvent::Paste(text) => {
                        app.paste(&text);
                        None
                    }
                    _ => None,
                },
            },
            update = next_update(&mut live) => match update {
                Some(update) => {
                    app.update(update);
                    None
                }
                None => {
                    live = None;
                    // Agents may have changed files, their own included.
                    refresh(&mut app, harness);
                    app.finished()
                }
            },
            cell = next_cell(&mut evaluation) => {
                match cell {
                    Some(cell) => app.eval_cell(cell),
                    None => {
                        evaluation = None;
                        refresh(&mut app, harness);
                        app.eval_finished();
                    }
                }
                None
            }
            Some(message) = messages.recv() => match message {
                Message::Planned(planned) => {
                    app.versions = list_versions(harness);
                    match planned {
                        Ok(planned) => {
                            for warning in &planned.warnings {
                                app.chat.note(warning);
                            }
                            app.eval_planned(Ok(Eval::new(&planned)));
                            plan = Some(planned);
                        }
                        Err(problems) => app.eval_planned(Err(problems)),
                    }
                    None
                }
                Message::Started(Ok(started)) => {
                    if stop_at_start {
                        started.stop();
                    }
                    live = Some(started);
                    None
                }
                Message::Started(Err(error)) => {
                    app.chat.error(error);
                    app.finished()
                }
                Message::Models(system, models) => {
                    app.models_loaded(&system, &models);
                    None
                }
                Message::Options(choice, options) => {
                    app.options_loaded(choice, options);
                    None
                }
            },
            _ = tick.tick() => app.tick(),
        };
        match action {
            None => {}
            Some(Action::Quit) => {
                if let Some(live) = &mut live {
                    // Gives the CLIs time to close, so none is left behind.
                    live.stop();
                    let end = async { while live.next().await.is_some() {} };
                    let _ = tokio::time::timeout(QUIT_LIMIT, end).await;
                }
                return Ok(());
            }
            Some(Action::Stop) => match &live {
                Some(live) => live.stop(),
                None => stop_at_start = true,
            },
            Some(Action::Answer { run, id, allow }) => {
                if let Some(live) = &live {
                    live.answer(&run, &id, allow);
                }
            }
            Some(Action::Send(request)) => {
                stop_at_start = false;
                let (harness, sender) = (harness.clone(), sender.clone());
                tokio::spawn(async move {
                    let _ = sender.send(Message::Started(start(&harness, request).await));
                });
            }
            Some(Action::RunFlow { name, request }) => {
                stop_at_start = false;
                let (harness, sender) = (harness.clone(), sender.clone());
                tokio::spawn(async move {
                    let started = harness.launch_flow(&name, request).await;
                    let started = started.map_err(|error| error.to_string());
                    let _ = sender.send(Message::Started(started));
                });
            }
            Some(Action::PlanEval { agent, variants }) => {
                let (harness, sender) = (harness.clone(), sender.clone());
                tokio::spawn(async move {
                    let plan = harness.plan_eval(&agent, variants, Vec::new(), 1).await;
                    let _ = sender.send(Message::Planned(plan));
                });
            }
            Some(Action::StartEval) => {
                evaluation = plan.take().map(|plan| harness.run_eval(plan));
            }
            Some(Action::StopEval) => {
                plan = None;
                evaluation = None;
            }
            Some(Action::OpenCase(case)) => {
                let text = describe_case(harness, &app, &case);
                app.read(case, text);
            }
            Some(Action::Differences { agent, from, to }) => {
                let changes = version::diff(harness.project(), &agent, from, to);
                let text = match changes {
                    Ok(changes) if changes.is_empty() => "There is no difference.".to_owned(),
                    Ok(changes) => format!("```\n{changes}```"),
                    Err(error) => error,
                };
                app.read(format!("What changed in {agent}"), text);
            }
            Some(Action::SaveVersion(name)) => {
                if let Err(error) = version::save(harness.project(), &name) {
                    app.chat.error(error);
                }
                app.versions = list_versions(harness);
            }
            Some(Action::LoadModels) => {
                refresh(&mut app, harness);
                for system in harness.project().config().systems.keys().cloned() {
                    let (harness, sender) = (harness.clone(), sender.clone());
                    tokio::spawn(async move {
                        let models = harness.models(&system).await;
                        let _ = sender.send(Message::Models(system, models));
                    });
                }
            }
            Some(Action::CreateAgent(name)) => {
                let result = agent::create(&harness.project().agents_folder(), &name);
                refresh(&mut app, harness);
                app.created(&name, result);
            }
            Some(Action::Picker(Request::Close)) => {}
            Some(Action::Picker(Request::Options(choice))) => {
                let (harness, sender) = (harness.clone(), sender.clone());
                tokio::spawn(async move {
                    let model = choice.model.clone().unwrap_or_default();
                    let options = harness.options(&choice.system, &model).await;
                    let _ = sender.send(Message::Options(choice, options));
                });
            }
            Some(Action::Picker(Request::Save {
                agent,
                prompt,
                models,
                done,
            })) => {
                let folder = harness.project().folder_of(Kind::Agent, &agent);
                let saved = agent::set_models(&folder, &agent, &prompt, &models);
                refresh(&mut app, harness);
                let names: Vec<_> = models.iter().map(ToString::to_string).collect();
                let note = format!("{agent} {prompt} now uses {}.", names.join(", or "));
                app.saved(saved.map(|()| note), done);
            }
        }
    }
}

async fn next_update(live: &mut Option<Live>) -> Option<staffetta_runner::Update> {
    match live {
        Some(live) => live.next().await,
        None => std::future::pending().await,
    }
}

async fn start(harness: &Harness, request: String) -> Result<Live, String> {
    let problems =
        |problems: Vec<String>| format!("The orchestrator has problems:\n{}", problems.join("\n"));
    let steps = harness.agent_steps(ORCHESTRATOR).await;
    let info = RunInfo {
        agent: Some(ORCHESTRATOR.to_owned()),
        flow: None,
        parent: None,
        request,
        steps: steps.map_err(problems)?,
    };
    harness
        .launch(info)
        .await
        .map_err(|error| error.to_string())
}

async fn next_cell(evaluation: &mut Option<Evaluation>) -> Option<Result<Cell, String>> {
    match evaluation {
        Some(evaluation) => evaluation.next().await,
        None => std::future::pending().await,
    }
}

/// What every version did on a case.
fn describe_case(harness: &Harness, app: &App, case: &str) -> String {
    let cells = app.eval.iter().flat_map(|eval| &eval.cells);
    let mut text = String::new();
    for cell in cells.filter(|cell| cell.case == case) {
        let word = if cell.passed() { "pass" } else { "fail" };
        text.push_str(&format!("# {}: {word}\n\n", cell.variant));
        for wrong in &cell.wrong {
            text.push_str(&format!("- {wrong}\n"));
        }
        if let Some(run) = &cell.run {
            let run = inspect(harness.project(), run);
            text.push_str(&run.unwrap_or_else(|error| error.to_string()));
        }
        text.push('\n');
    }
    if text.is_empty() {
        text.push_str("No run of this case is over yet.");
    }
    text
}

/// Reads again all that is in the `.staffetta` folders.
fn refresh(app: &mut App, harness: &Harness) {
    let found = harness.agents().unwrap_or_default();
    let agents: Vec<_> = found
        .iter()
        .map(|found| (found.name.clone(), harness.agent(&found.name)))
        .collect();
    let valid = agents.iter().filter_map(|(_, agent)| agent.as_ref().ok());
    app.agents.scores = valid
        .filter_map(|agent| Some((agent.name.clone(), harness.scores(agent).ok()?)))
        .collect();
    app.set_agents(agents);
    app.agents.origins = by_name(found);
    app.versions = list_versions(harness);

    let found = harness.flows().unwrap_or_default();
    let flows = found.iter().map(|found| {
        let flow = harness.flow(&found.name);
        (found.name.clone(), flow)
    });
    app.set_flows(flows.collect());
    app.flow_origins = by_name(found);
}

fn by_name(found: Vec<Found>) -> HashMap<String, Found> {
    let named = found.into_iter().map(|found| (found.name.clone(), found));
    named.collect()
}

/// The last version of each agent, and whether it has changed since.
fn list_versions(harness: &Harness) -> HashMap<String, (u32, bool)> {
    let project = harness.project();
    let found = harness.agents().unwrap_or_default().into_iter();
    found
        .filter_map(|Found { name, .. }| {
            let last = version::list(project, &name).ok()?.pop()?;
            let changes = version::diff(project, &name, Some(last), None).ok()?;
            Some((name, (last, !changes.is_empty())))
        })
        .collect()
}

/// With `~` for the home folder.
fn short_path(path: &Path) -> String {
    let inside = env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned));
    match inside {
        Some(inside) => Path::new("~").join(inside).display().to_string(),
        None => path.display().to_string(),
    }
}
