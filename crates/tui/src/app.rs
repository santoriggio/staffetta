//! What the interface shows and how it reacts. It never touches the terminal
//! or the agents: it returns [`Action`]s for the main loop.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use staffetta_core::adapter::Event;
use staffetta_core::agent::{Agent, ModelChoice};
use staffetta_core::catalog::{Model, ModelOption};
use staffetta_core::flow::Flow;
use staffetta_core::project::{Found, ORCHESTRATOR};
use staffetta_runner::{Cell, Scores, Update, Variant};

use crate::chat::Chat;
use crate::evals::{Eval, State, Wish};
use crate::input::Input;
use crate::picker::{Picker, Request};
use crate::text::preview;

pub const COMMANDS: [(&str, &str); 8] = [
    ("/agents", "See the agents, their prompts and models"),
    ("/model", "Choose a model: /model [agent] [prompt]"),
    ("/flows", "See the flows"),
    ("/flow", "Run a flow: /flow name request"),
    ("/eval", "Compare versions: /eval agent [v1 v2]"),
    ("/clear", "Start a new conversation"),
    ("/help", "Show the keys"),
    ("/quit", "Leave Staffetta"),
];

const HELP: &str = "\
enter sends, alt+enter or ctrl+j adds a line
esc interrupts, ctrl+c twice leaves
up and down scroll when the box is empty, page up and page down always
ctrl+p and ctrl+n go through your messages
ctrl+o opens the last answer an agent handed over";

/// How long the first ctrl+c waits for the second.
const QUIT_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Send(String),
    RunFlow {
        name: String,
        request: String,
    },
    Stop,
    Answer {
        run: String,
        id: String,
        allow: bool,
    },
    Picker(Request),
    LoadModels,
    SaveVersion(String),
    PlanEval {
        agent: String,
        variants: Vec<Variant>,
    },
    StartEval,
    StopEval,
    /// Shows the runs of a case.
    OpenCase(String),
    Differences {
        agent: String,
        from: Option<u32>,
        to: Option<u32>,
    },
    CreateAgent(String),
    Quit,
}

#[derive(Debug)]
pub struct Permission {
    pub run: String,
    pub id: String,
    pub question: String,
}

/// Something in the `.staffetta` folder, or what is wrong with it.
pub type Listed<T> = (String, Result<T, Vec<String>>);

#[derive(Debug, Default)]
pub struct Flows {
    pub list: Vec<Listed<Flow>>,
    pub origins: HashMap<String, Found>,
    pub selected: usize,
}

#[derive(Debug, Default)]
pub struct Agents {
    pub list: Vec<Listed<Agent>>,
    pub origins: HashMap<String, Found>,
    /// The models of each prompt and how they did, for the valid ones.
    pub scores: HashMap<String, Scores>,
    pub selected: usize,
    /// The name being typed for a new agent.
    pub new_name: Option<Input>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct Reader {
    pub title: String,
    pub text: String,
    pub scroll: usize,
    /// Position among the handoffs, to move between them.
    pub handoff: Option<usize>,
}

#[derive(Debug)]
pub enum Screen {
    Chat,
    Agents,
    Flows(Flows),
    /// Shows [`App::eval`].
    Eval,
    Picker(Box<Picker>),
    Reader(Reader),
}

pub struct App {
    pub project: String,
    systems: Vec<String>,
    pub agents: Agents,
    flows: Vec<Listed<Flow>>,
    pub flow_origins: HashMap<String, Found>,
    /// The last version of each agent, and whether it has changed since.
    pub versions: HashMap<String, (u32, bool)>,
    pub eval: Option<Eval>,
    pub chat: Chat,
    pub input: Input,
    /// Lines from the bottom.
    pub scroll: usize,
    pub screen: Screen,
    /// Screens to go back to.
    behind: Vec<Screen>,
    pub working_since: Option<Instant>,
    pub queued: VecDeque<String>,
    pub permissions: VecDeque<Permission>,
    /// Whether "Yes" is selected.
    pub allow: bool,
    /// Lines of the question scrolled away.
    pub question_scroll: usize,
    sent: Vec<String>,
    /// Position in `sent` while going through it.
    recalled: Option<usize>,
    quit_asked: Option<Instant>,
}

impl App {
    pub fn new(project: String, systems: Vec<String>, agents: Vec<Listed<Agent>>) -> Self {
        let mut app = Self {
            project,
            systems,
            agents: Agents::default(),
            flows: Vec::new(),
            flow_origins: HashMap::new(),
            versions: HashMap::new(),
            eval: None,
            chat: Chat::default(),
            input: Input::default(),
            scroll: 0,
            screen: Screen::Chat,
            behind: Vec::new(),
            working_since: None,
            queued: VecDeque::new(),
            permissions: VecDeque::new(),
            allow: true,
            question_scroll: 0,
            sent: Vec::new(),
            recalled: None,
            quit_asked: None,
        };
        app.set_agents(agents);
        app
    }

    pub fn set_flows(&mut self, flows: Vec<Listed<Flow>>) {
        self.flows = flows;
    }

    pub fn set_agents(&mut self, agents: Vec<Listed<Agent>>) {
        self.agents.list = agents;
        let last = self.agents.list.len().saturating_sub(1);
        self.agents.selected = self.agents.selected.min(last);
    }

    pub fn agent(&self, name: &str) -> Option<&Agent> {
        let (_, agent) = self.agents.list.iter().find(|(known, _)| known == name)?;
        agent.as_ref().ok()
    }

    pub fn quit_asked(&self) -> bool {
        self.quit_asked.is_some_and(|at| at.elapsed() < QUIT_WINDOW)
    }

    /// Commands that start with what is written.
    pub fn suggestions(&self) -> Vec<(&'static str, &'static str)> {
        let text = self.input.text();
        if !text.starts_with('/') || text.contains(char::is_whitespace) {
            return Vec::new();
        }
        let matching = COMMANDS.into_iter();
        matching
            .filter(|(name, _)| name.starts_with(text))
            .collect()
    }

    pub fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        match &mut self.screen {
            Screen::Chat => self.input.insert(&text),
            Screen::Picker(picker) => picker.filter.insert(text.trim()),
            _ => {}
        }
    }

    /// Called several times a second.
    pub fn tick(&mut self) -> Option<Action> {
        match &mut self.screen {
            Screen::Picker(picker) => picker.tick().map(Action::Picker),
            _ => None,
        }
    }

    pub fn models_loaded(&mut self, system: &str, models: &Result<Vec<Model>, String>) {
        for screen in self.behind.iter_mut().chain([&mut self.screen]) {
            if let Screen::Picker(picker) = screen {
                picker.models_loaded(system, models.clone());
            }
        }
    }

    pub fn options_loaded(
        &mut self,
        choice: ModelChoice,
        options: Result<Vec<ModelOption>, String>,
    ) {
        if let Screen::Picker(picker) = &mut self.screen {
            picker.options_loaded(choice, options);
        }
    }

    pub fn update(&mut self, update: Update) {
        match &update {
            Update::Event {
                run,
                event: Event::PermissionRequested { id, tool, input },
                ..
            } => {
                // The tool and all it was given: that is what is approved.
                let input = match input.as_object() {
                    Some(fields) if fields.len() == 1 => {
                        let value = fields.values().next().expect("there is one");
                        value.as_str().map_or(value.to_string(), str::to_owned)
                    }
                    _ => input.to_string(),
                };
                self.permissions.push_back(Permission {
                    run: run.clone(),
                    id: id.clone(),
                    question: format!("Allow {tool}?\n{input}"),
                });
            }
            Update::Event {
                run,
                event: Event::QuestionAsked { id, question },
                ..
            } => self.permissions.push_back(Permission {
                run: run.clone(),
                id: id.clone(),
                question: question.clone(),
            }),
            Update::Ended { run, .. } => self.permissions.retain(|asked| asked.run != *run),
            _ => {}
        }
        self.chat.update(update);
    }

    /// The orchestrator is free: returns the next message, if any was waiting.
    pub fn finished(&mut self) -> Option<Action> {
        self.working_since = None;
        self.permissions.clear();
        let waiting: Vec<_> = self.queued.drain(..).collect();
        (!waiting.is_empty()).then(|| self.send(&waiting.join("\n\n")))
    }

    fn send(&mut self, text: &str) -> Action {
        self.working_since = Some(Instant::now());
        self.scroll = 0;
        Action::Send(self.chat.say(text))
    }

    fn open(&mut self, screen: Screen) {
        let before = std::mem::replace(&mut self.screen, screen);
        self.behind.push(before);
    }

    fn back(&mut self) {
        self.screen = self.behind.pop().unwrap_or(Screen::Chat);
    }

    /// The models were written to the file. The picker stays open after an
    /// alternative, because more may follow.
    pub fn saved(&mut self, result: Result<String, String>, done: bool) {
        match result {
            Ok(_) if !done => {}
            Ok(note) => {
                self.back();
                self.chat.note(note);
            }
            Err(error) => {
                self.back();
                self.chat.error(error);
            }
        }
    }

    pub fn created(&mut self, name: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.agents.new_name = None;
                self.agents.error = None;
                let at = self.agents.list.iter().position(|(known, _)| known == name);
                self.agents.selected = at.unwrap_or(0);
            }
            Err(error) => self.agents.error = Some(error),
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('c') {
            return self.interrupt_or_quit();
        }
        self.quit_asked = None;
        // Whatever is open, a waiting agent comes first.
        if !self.permissions.is_empty() {
            return self.permission_key(key);
        }
        match &mut self.screen {
            Screen::Chat => self.chat_key(key),
            Screen::Agents => self.agents_key(key),
            Screen::Eval => self.eval_key(key),
            Screen::Flows(_) => {
                self.flows_key(key);
                None
            }
            Screen::Reader(_) => {
                self.reader_key(key);
                None
            }
            Screen::Picker(picker) => match picker.key(key)? {
                Request::Close => {
                    self.back();
                    None
                }
                request => Some(Action::Picker(request)),
            },
        }
    }

    fn interrupt_or_quit(&mut self) -> Option<Action> {
        if self.working_since.is_some() && !self.quit_asked() {
            self.quit_asked = Some(Instant::now());
            return Some(Action::Stop);
        }
        if self.quit_asked() {
            return Some(Action::Quit);
        }
        self.input.take();
        self.quit_asked = Some(Instant::now());
        None
    }

    fn permission_key(&mut self, key: KeyEvent) -> Option<Action> {
        let allow = match key.code {
            KeyCode::Up | KeyCode::Down | KeyCode::Tab => {
                self.allow = !self.allow;
                return None;
            }
            KeyCode::PageUp => {
                self.question_scroll = self.question_scroll.saturating_sub(5);
                return None;
            }
            KeyCode::PageDown => {
                self.question_scroll += 5;
                return None;
            }
            KeyCode::Char('1' | 'y') => true,
            KeyCode::Char('2' | 'n') => false,
            KeyCode::Enter => self.allow,
            KeyCode::Esc => return Some(Action::Stop),
            _ => return None,
        };
        self.allow = true;
        self.question_scroll = 0;
        let Permission { run, id, .. } = self.permissions.pop_front()?;
        Some(Action::Answer { run, id, allow })
    }

    fn chat_key(&mut self, key: KeyEvent) -> Option<Action> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let newline = KeyModifiers::ALT | KeyModifiers::SHIFT;
        match key.code {
            KeyCode::Enter if key.modifiers.intersects(newline) => self.input.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Tab => {
                if let Some((name, _)) = self.suggestions().first() {
                    self.input.set(&format!("{name} "));
                }
            }
            KeyCode::Esc if self.working_since.is_some() => return Some(Action::Stop),
            KeyCode::Char('o') if control => self.read_handoff(None),
            KeyCode::Char('p') if control => self.recall(true),
            KeyCode::Char('n') if control => self.recall(false),
            KeyCode::PageUp => self.scroll += 10,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            // Terminals send these for the mouse wheel.
            KeyCode::Up if self.input.text().is_empty() => self.scroll += 1,
            KeyCode::Down if self.input.text().is_empty() => {
                self.scroll = self.scroll.saturating_sub(1);
            }
            _ => {
                self.input.key(key);
            }
        }
        None
    }

    fn submit(&mut self) -> Option<Action> {
        let text = self.input.take().trim().to_owned();
        self.recalled = None;
        if text.is_empty() {
            return None;
        }
        self.sent.push(text.clone());
        if text.starts_with('/') && !text.contains('\n') {
            return self.command(&text);
        }
        if self.working_since.is_some() {
            self.queued.push_back(text);
            return None;
        }
        Some(self.send(&text))
    }

    fn command(&mut self, text: &str) -> Option<Action> {
        let mut words = text.split_whitespace();
        let name = words.next().unwrap_or_default();
        // A beginning is enough if only one command has it.
        let is_whole = COMMANDS.iter().any(|(known, _)| *known == name);
        let mut matching = COMMANDS.iter().filter(|(known, _)| known.starts_with(name));
        let name = match (matching.next(), matching.next()) {
            (Some((known, _)), None) if !is_whole => known,
            _ => name,
        };
        match name {
            "/agents" => self.open(Screen::Agents),
            "/eval" => {
                let Some(agent) = words.next().map(str::to_owned) else {
                    if self.eval.is_some() {
                        self.open(Screen::Eval);
                    } else {
                        self.chat.error("Say which agent: /eval agent [v1 v2]");
                    }
                    return None;
                };
                if self
                    .eval
                    .as_ref()
                    .is_some_and(|e| e.state == State::Running)
                {
                    self.chat
                        .error("An eval is still running: /eval shows it, and x stops it");
                    return None;
                }
                match words.map(str::parse).collect() {
                    Ok(variants) => return Some(Action::PlanEval { agent, variants }),
                    Err(error) => self.chat.error(error),
                }
            }
            "/flows" => {
                let list = self.flows.clone();
                self.open(Screen::Flows(Flows {
                    list,
                    origins: self.flow_origins.clone(),
                    selected: 0,
                }));
            }
            "/flow" => {
                let flow = words.next().unwrap_or_default().to_owned();
                let request = words.collect::<Vec<_>>().join(" ");
                return self.run_flow(text, flow, request);
            }
            "/model" => {
                let agent = words.next().unwrap_or(ORCHESTRATOR);
                return self.pick_model(agent, words.next());
            }
            "/clear" if self.working_since.is_some() => {
                self.chat
                    .error("An agent is still working: press esc to interrupt it first");
            }
            "/clear" => self.chat = Chat::default(),
            "/help" => self.chat.note(HELP),
            "/quit" => return Some(Action::Quit),
            _ => self
                .chat
                .error(format!("There is no command {name}. Try /help")),
        }
        None
    }

    pub fn eval_planned(&mut self, plan: Result<Eval, Vec<String>>) {
        match plan {
            Ok(eval) => {
                self.eval = Some(eval);
                self.open(Screen::Eval);
            }
            Err(problems) => self.chat.error(problems.join("\n")),
        }
    }

    pub fn eval_cell(&mut self, cell: Result<Cell, String>) {
        match (cell, &mut self.eval) {
            (Ok(cell), Some(eval)) => eval.cells.push(cell),
            (Err(error), _) => self.chat.error(error),
            (Ok(_), None) => {}
        }
    }

    pub fn eval_finished(&mut self) {
        if let Some(eval) = &mut self.eval {
            eval.state = State::Done;
            let note = format!("The eval of {} is over: /eval shows it.", eval.agent);
            if !matches!(self.screen, Screen::Eval) {
                self.chat.note(note);
            }
        }
    }

    fn eval_key(&mut self, key: KeyEvent) -> Option<Action> {
        let eval = self.eval.as_mut()?;
        match eval.key(key)? {
            Wish::Back => {
                self.back();
                None
            }
            Wish::Start => {
                eval.state = State::Running;
                Some(Action::StartEval)
            }
            Wish::Stop => {
                self.eval = None;
                self.back();
                self.chat.note("The eval was not finished.");
                Some(Action::StopEval)
            }
            Wish::Open(case) => Some(Action::OpenCase(case)),
            Wish::Differences(from, to) => {
                let agent = eval.agent.clone();
                Some(Action::Differences { agent, from, to })
            }
        }
    }

    /// Opens a text to read.
    pub fn read(&mut self, title: String, text: String) {
        self.open(Screen::Reader(Reader {
            title,
            text,
            scroll: 0,
            handoff: None,
        }));
    }

    fn run_flow(&mut self, text: &str, name: String, request: String) -> Option<Action> {
        if self.working_since.is_some() {
            self.chat
                .error("An agent is still working: press esc to interrupt it first");
            return None;
        }
        if !self.flows.iter().any(|(known, _)| *known == name) {
            self.chat
                .error(format!("There is no flow \"{name}\". See /flows"));
            return None;
        }
        if request.is_empty() {
            self.chat
                .error(format!("Say what it has to do: /flow {name} request"));
            return None;
        }
        self.send(text);
        Some(Action::RunFlow { name, request })
    }

    fn flows_key(&mut self, key: KeyEvent) {
        let Screen::Flows(flows) = &mut self.screen else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.back(),
            KeyCode::Up => flows.selected = flows.selected.saturating_sub(1),
            KeyCode::Down => {
                let last = flows.list.len().saturating_sub(1);
                flows.selected = (flows.selected + 1).min(last);
            }
            KeyCode::Enter => {
                if let Some((name, Ok(_))) = flows.list.get(flows.selected) {
                    let text = format!("/flow {name} ");
                    self.back();
                    self.input.set(&text);
                }
            }
            _ => {}
        }
    }

    fn pick_model(&mut self, name: &str, prompt: Option<&str>) -> Option<Action> {
        let Some(agent) = self.agent(name).cloned() else {
            self.chat
                .error(format!("There is no valid agent \"{name}\". See /agents"));
            return None;
        };
        let at = match prompt {
            None => Some(0),
            Some(prompt) => agent.prompts.iter().position(|known| known.name == prompt),
        };
        let Some(at) = at else {
            let known: Vec<_> = agent.prompts.iter().map(|p| p.name.as_str()).collect();
            self.chat
                .error(format!("{name} has the prompts {}", known.join(", ")));
            return None;
        };
        self.open(Screen::Picker(Box::new(Picker::new(
            agent,
            at,
            &self.systems,
        ))));
        Some(Action::LoadModels)
    }

    fn recall(&mut self, older: bool) {
        let at = match (self.recalled, older) {
            (None, true) => self.sent.len().checked_sub(1),
            (None, false) => return,
            (Some(at), true) => Some(at.saturating_sub(1)),
            (Some(at), false) => Some(at + 1).filter(|at| *at < self.sent.len()),
        };
        self.recalled = at;
        self.input.set(at.map_or("", |at| &self.sent[at]));
    }

    fn read_handoff(&mut self, at: Option<usize>) {
        let handoffs = &self.chat.handoffs;
        let Some(last) = handoffs.len().checked_sub(1) else {
            self.chat.note("No agent has handed over an answer yet.");
            return;
        };
        let at = at.unwrap_or(last).min(last);
        let reader = Screen::Reader(Reader {
            title: format!("{} ({} of {})", handoffs[at].title, at + 1, last + 1),
            text: handoffs[at].text.clone(),
            scroll: 0,
            handoff: Some(at),
        });
        if let Screen::Reader(_) = self.screen {
            self.screen = reader;
        } else {
            self.open(reader);
        }
    }

    fn reader_key(&mut self, key: KeyEvent) {
        let Screen::Reader(reader) = &mut self.screen else {
            return;
        };
        let handoff = reader.handoff;
        match key.code {
            KeyCode::Up => reader.scroll = reader.scroll.saturating_sub(1),
            KeyCode::Down => reader.scroll += 1,
            KeyCode::PageUp => reader.scroll = reader.scroll.saturating_sub(10),
            KeyCode::PageDown | KeyCode::Char(' ') => reader.scroll += 10,
            KeyCode::Left => {
                if let Some(at) = handoff {
                    self.read_handoff(Some(at.saturating_sub(1)));
                }
            }
            KeyCode::Right => {
                if let Some(at) = handoff {
                    self.read_handoff(Some(at + 1));
                }
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'o') => self.back(),
            _ => {}
        }
    }

    fn agents_key(&mut self, key: KeyEvent) -> Option<Action> {
        let agents = &mut self.agents;
        if let Some(name) = &mut agents.new_name {
            match key.code {
                KeyCode::Esc => {
                    agents.new_name = None;
                    agents.error = None;
                }
                KeyCode::Enter => return Some(Action::CreateAgent(name.text().trim().to_owned())),
                _ => {
                    name.key(key);
                }
            }
            return None;
        }
        let selected = agents.list.get(agents.selected);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.back(),
            KeyCode::Up => agents.selected = agents.selected.saturating_sub(1),
            KeyCode::Down => {
                let last = agents.list.len().saturating_sub(1);
                agents.selected = (agents.selected + 1).min(last);
            }
            KeyCode::Char('n') => agents.new_name = Some(Input::default()),
            KeyCode::Char('s') => {
                if let Some((name, Ok(_))) = selected {
                    return Some(Action::SaveVersion(name.clone()));
                }
            }
            KeyCode::Char('d') => {
                let (agent, _) = selected?.clone();
                let from = Some(self.versions.get(&agent)?.0);
                let to = None;
                return Some(Action::Differences { agent, from, to });
            }
            KeyCode::Char('m') => {
                if let Some((name, Ok(_))) = selected {
                    let name = name.clone();
                    return self.pick_model(&name, None);
                }
            }
            KeyCode::Enter => {
                let (name, agent) = selected?;
                let text = match agent {
                    Ok(agent) => agent_text(agent),
                    Err(problems) => problems.join("\n"),
                };
                let name = name.clone();
                self.read(name, text);
            }
            _ => {}
        }
        None
    }

    /// The models of an agent, in short.
    pub fn models_of(agent: &Agent) -> String {
        let mut models: Vec<_> = agent
            .prompts
            .iter()
            .map(|prompt| {
                let first = prompt.models.first();
                first.map_or("default".to_owned(), |model| model.choice.to_string())
            })
            .collect();
        models.dedup();
        let count = agent.prompts.len();
        match (&models[..], count) {
            ([model], 1) => format!("1 · {model}"),
            ([model], _) => format!("{count} prompts · {model}"),
            _ => format!("{count} prompts · mixed"),
        }
    }

    pub fn waiting(&self) -> Option<String> {
        (!self.queued.is_empty()).then(|| {
            let queued: Vec<_> = self.queued.iter().map(String::as_str).collect();
            format!("next: {}", preview(&queued.join(" "), 60))
        })
    }
}

fn agent_text(agent: &Agent) -> String {
    let mut text = format!("{}\n", agent.description);
    for prompt in &agent.prompts {
        let models: Vec<_> = prompt.models.iter().map(|m| format!("`{m}`")).collect();
        let models = if models.is_empty() {
            "`default model`".to_owned()
        } else {
            models.join(", or ")
        };
        text.push_str(&format!(
            "\n# {}\n{models}\n\n{}\n",
            prompt.name, prompt.text
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use staffetta_core::adapter::Outcome;
    use staffetta_core::agent;

    fn app() -> App {
        let dir = tempfile::tempdir().unwrap();
        for name in ["explorer", ORCHESTRATOR] {
            agent::create(dir.path(), name).unwrap();
        }
        let list = ["broken", "explorer", ORCHESTRATOR]
            .map(|name| (name.to_owned(), agent::load(dir.path(), name)));
        App::new("~/shop".to_owned(), vec!["claude".to_owned()], list.into())
    }

    fn write(app: &mut App, text: &str) -> Option<Action> {
        app.paste(text);
        app.key(KeyEvent::from(KeyCode::Enter))
    }

    fn press(app: &mut App, code: KeyCode) -> Option<Action> {
        app.key(KeyEvent::from(code))
    }

    fn control(app: &mut App, c: char) -> Option<Action> {
        app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn sent(text: &str) -> Option<Action> {
        Some(Action::Send(text.to_owned()))
    }

    #[test]
    fn messages_wait_while_an_agent_works() {
        let mut app = app();
        assert_eq!(write(&mut app, "  "), None);
        assert_eq!(write(&mut app, "one"), sent("one"));
        assert_eq!(write(&mut app, "two"), None);
        assert_eq!(write(&mut app, "three"), None);
        assert_eq!(app.waiting().unwrap(), "next: two three");
        let Some(Action::Send(request)) = app.finished() else {
            panic!("nothing sent");
        };
        assert!(request.ends_with("two\n\nthree"));
        assert_eq!(app.finished(), None);
    }

    #[test]
    fn permissions_come_before_everything() {
        let mut app = app();
        write(&mut app, "go");
        write(&mut app, "/agents");
        for id in ["p", "q"] {
            app.update(Update::Event {
                run: "r".to_owned(),
                step: "1-a".to_owned(),
                event: Event::PermissionRequested {
                    id: id.to_owned(),
                    tool: "Bash".to_owned(),
                    input: serde_json::json!({"command": "rm x"}),
                },
            });
        }
        assert_eq!(app.permissions[0].question, "Allow Bash?\nrm x");
        let answer = |id: &str, allow| {
            let (run, id) = ("r".to_owned(), id.to_owned());
            Some(Action::Answer { run, id, allow })
        };
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), answer("p", false));
        // Back to "Yes" for the next one.
        assert_eq!(press(&mut app, KeyCode::Enter), answer("q", true));
        assert!(matches!(app.screen, Screen::Agents));
    }

    #[test]
    fn a_permission_goes_away_with_its_run() {
        let mut app = app();
        write(&mut app, "go");
        app.update(Update::Event {
            run: "r".to_owned(),
            step: "1-a".to_owned(),
            event: Event::PermissionRequested {
                id: "p".to_owned(),
                tool: "Bash".to_owned(),
                input: serde_json::Value::Null,
            },
        });
        app.update(Update::Ended {
            run: "r".to_owned(),
            outcome: Outcome::Stopped,
        });
        assert!(app.permissions.is_empty());
    }

    #[test]
    fn interrupting_and_leaving_take_different_keys() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        write(&mut app, "go");
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Action::Stop));
        app.finished();
        app.paste("draft");
        assert_eq!(control(&mut app, 'c'), None);
        assert_eq!(app.input.text(), "");
        assert_eq!(control(&mut app, 'c'), Some(Action::Quit));
        assert_eq!(write(&mut app, "/q"), Some(Action::Quit));
    }

    #[test]
    fn commands_open_screens() {
        let mut app = app();
        app.paste("/a");
        assert_eq!(app.suggestions()[0].0, "/agents");
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.input.text(), "/agents ");
        press(&mut app, KeyCode::Enter);
        // The first agent is broken, so it has no model to choose.
        assert_eq!(press(&mut app, KeyCode::Char('m')), None);
        press(&mut app, KeyCode::Down);
        assert_eq!(
            press(&mut app, KeyCode::Char('m')),
            Some(Action::LoadModels)
        );
        assert!(matches!(app.screen, Screen::Picker(_)));
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.screen, Screen::Agents));
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.screen, Screen::Chat));

        assert_eq!(write(&mut app, "/model"), Some(Action::LoadModels));
        press(&mut app, KeyCode::Esc);
        assert_eq!(write(&mut app, "/model explorer 9-x"), None);
        assert!(matches!(app.screen, Screen::Chat));
    }

    #[test]
    fn a_flow_runs_from_its_screen() {
        let mut app = app();
        assert_eq!(write(&mut app, "/flow fix now"), None);
        let flow = Flow {
            name: "fix".to_owned(),
            description: String::new(),
            plan: staffetta_core::flow::Plan::Steps(Vec::new()),
        };
        app.set_flows(vec![("fix".to_owned(), Ok(flow))]);
        write(&mut app, "/flows");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.input.text(), "/flow fix ");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let run = Action::RunFlow {
            name: "fix".to_owned(),
            request: "the dates".to_owned(),
        };
        assert_eq!(write(&mut app, "/flow fix the dates"), Some(run));
        // One thing at a time.
        assert_eq!(write(&mut app, "/flow fix again"), None);
    }

    #[test]
    fn an_eval_asks_before_it_starts() {
        let mut app = app();
        assert_eq!(write(&mut app, "/eval"), None);
        assert_eq!(write(&mut app, "/eval explorer best"), None);
        let plan = Action::PlanEval {
            agent: "explorer".to_owned(),
            variants: vec!["v3".parse().unwrap()],
        };
        assert_eq!(write(&mut app, "/eval explorer v3"), Some(plan));
        let mut eval = crate::evals::tests::eval();
        eval.state = State::Asking;
        app.eval_planned(Ok(eval));
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Action::StartEval));
        // It goes on while the user is back in the chat.
        press(&mut app, KeyCode::Esc);
        assert_eq!(write(&mut app, "/eval explorer v4"), None);
        app.eval_finished();
        write(&mut app, "/eval");
        assert!(matches!(app.screen, Screen::Eval));
        let open = press(&mut app, KeyCode::Enter);
        assert_eq!(open, Some(Action::OpenCase("dates".to_owned())));
    }

    #[test]
    fn earlier_messages_can_be_recalled() {
        let mut app = app();
        write(&mut app, "one");
        app.finished();
        write(&mut app, "two");
        for (key, expected) in [
            ('p', "two"),
            ('p', "one"),
            ('p', "one"),
            ('n', "two"),
            ('n', ""),
        ] {
            control(&mut app, key);
            assert_eq!(app.input.text(), expected);
        }
    }

    #[test]
    fn a_new_agent_needs_a_name() {
        let mut app = app();
        write(&mut app, "/agents");
        press(&mut app, KeyCode::Char('n'));
        for c in "qa".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let create = press(&mut app, KeyCode::Enter);
        assert_eq!(create, Some(Action::CreateAgent("qa".to_owned())));
        app.created("qa", Err("there is one".to_owned()));
        assert!(app.agents.new_name.is_some());
        app.created("qa", Ok(()));
        assert!(app.agents.new_name.is_none());
    }
}
