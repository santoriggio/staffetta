//! The terminal interface: a chat with the orchestrator, and screens for the
//! agents and their models.

mod app;
mod chat;
mod input;
mod picker;
mod text;
mod theme;
mod view;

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
use staffetta_core::agent::{self, Agent, ModelChoice};
use staffetta_core::catalog::{Model, ModelOption};
use staffetta_core::flow::Flow;
use staffetta_core::project::ORCHESTRATOR;
use staffetta_runner::{Harness, Live, RunInfo};
use tokio::sync::mpsc;

use app::{Action, App, Listed};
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
}

pub async fn run(harness: Harness) -> Result<()> {
    let created = harness.project().ensure_orchestrator()?;
    let systems = harness.project().config().systems.keys().cloned().collect();
    let mut app = App::new(
        short_path(harness.project().root()),
        systems,
        list_agents(&harness),
    );
    app.set_flows(list_flows(&harness));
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
                    app.set_agents(list_agents(harness));
                    app.set_flows(list_flows(harness));
                    app.finished()
                }
            },
            Some(message) = messages.recv() => match message {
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
            Some(Action::LoadModels) => {
                app.set_agents(list_agents(harness));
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
                app.set_agents(list_agents(harness));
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
                choice,
                options,
            })) => {
                let folder = harness.project().agents_folder();
                let saved = agent::set_model(&folder, &agent, &prompt, &choice, &options);
                app.set_agents(list_agents(harness));
                app.saved(saved.map(|()| format!("{agent} {prompt} now uses {choice}.")));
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
    let agent = harness.agent(ORCHESTRATOR).map_err(problems)?;
    let info = RunInfo {
        agent: Some(ORCHESTRATOR.to_owned()),
        flow: None,
        parent: None,
        request,
        steps: harness.steps(&agent).map_err(problems)?,
    };
    harness
        .launch(info)
        .await
        .map_err(|error| error.to_string())
}

fn list_flows(harness: &Harness) -> Vec<Listed<Flow>> {
    let names = harness.flows().unwrap_or_default().into_iter();
    names
        .map(|name| {
            let flow = harness.flow(&name);
            (name, flow)
        })
        .collect()
}

fn list_agents(harness: &Harness) -> Vec<Listed<Agent>> {
    let names = harness.agents().unwrap_or_default();
    names
        .into_iter()
        .map(|name| {
            let agent = harness.agent(&name);
            (name, agent)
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
