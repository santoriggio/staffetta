//! The conversation: what was said and what the agents are doing.

use std::collections::HashMap;

use ratatui::text::{Line, Span};
use serde_json::Value;
use staffetta_core::adapter::{Event, Outcome};
use staffetta_runner::{RunInfo, Step, Update};

use crate::text::{clean, markdown, preview, wrap};
use crate::theme::{BOLD, Theme};

/// Calls shown for each agent. The older ones are only counted.
const SHOWN_CALLS: usize = 5;

/// How much of the conversation goes with a new message, in bytes. Systems do
/// not remember it, so every message carries what was said before.
const MAX_HISTORY: usize = 60_000;

#[derive(Debug)]
enum Entry {
    User(String),
    Block(Block),
    Note(String),
    Error(String),
}

/// What one prompt of one agent did.
#[derive(Debug)]
struct Block {
    run: String,
    step: String,
    /// `None` for the orchestrator, which speaks for itself.
    title: Option<String>,
    model: String,
    /// Nobody knows how the prompt does on this model.
    is_a_guess: bool,
    items: Vec<Item>,
    outcome: Option<Outcome>,
}

#[derive(Debug)]
enum Item {
    Text(String),
    Call {
        id: String,
        label: String,
        result: Option<String>,
    },
}

/// An answer that one agent handed over.
#[derive(Debug, Clone)]
pub struct Handoff {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Chat {
    entries: Vec<Entry>,
    /// Messages exchanged with the orchestrator: whether from the user, and
    /// the text.
    history: Vec<(bool, String)>,
    /// The run of the orchestrator, if it is working.
    root: Option<String>,
    infos: HashMap<String, RunInfo>,
    pub handoffs: Vec<Handoff>,
}

impl Chat {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.entries.push(Entry::Note(text.into()));
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.entries.push(Entry::Error(text.into()));
    }

    /// Adds a message and returns the request for the orchestrator.
    pub fn say(&mut self, text: &str) -> String {
        self.entries.push(Entry::User(text.to_owned()));
        let request = self.request(text);
        self.history.push((true, text.to_owned()));
        request
    }

    fn request(&self, text: &str) -> String {
        let mut size = 0;
        let recent: Vec<_> = self
            .history
            .iter()
            .rev()
            .take_while(|(_, said)| {
                size += said.len();
                size <= MAX_HISTORY
            })
            .collect();
        if recent.is_empty() {
            return text.to_owned();
        }
        let mut request = String::from("<conversation>\n");
        if recent.len() < self.history.len() {
            request.push_str("(older messages are left out)\n");
        }
        for (user, said) in recent.into_iter().rev() {
            let who = if *user { "user" } else { "you" };
            request.push_str(&format!("<{who}>\n{said}\n</{who}>\n"));
        }
        request.push_str("</conversation>\n\nThe user now says:\n\n");
        request.push_str(text);
        request
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::Started {
                run,
                info,
                warnings,
            } => {
                for warning in warnings {
                    self.note(warning);
                }
                if info.parent.is_none() {
                    self.root = Some(run.clone());
                }
                self.infos.insert(run, info);
            }
            Update::Event { run, step, event } => self.event(&run, &step, event),
            Update::Ended { run, outcome } => {
                if self.root.as_ref() == Some(&run) {
                    self.root = None;
                    self.infos.clear();
                    self.end(&outcome);
                }
            }
        }
    }

    fn end(&mut self, outcome: &Outcome) {
        let said = match outcome {
            Outcome::Done { text, .. } => text.clone(),
            Outcome::Failed { error } => {
                self.error(error);
                "(your answer failed)".to_owned()
            }
            Outcome::Stopped => {
                self.note("Interrupted.");
                "(the user interrupted you)".to_owned()
            }
        };
        self.history.push((false, said));
        // The agents it had started ended with it, without a word.
        for entry in &mut self.entries {
            if let Entry::Block(block) = entry {
                block.outcome.get_or_insert(Outcome::Stopped);
            }
        }
    }

    fn event(&mut self, run: &str, step: &str, event: Event) {
        match event {
            Event::Started { model } => {
                let block = self.block(run, step);
                // What it really uses, if nothing was asked for.
                if let Some(model) = model
                    && !block.model.contains('/')
                {
                    block.model = format!("{}/{model}", block.model);
                }
            }
            Event::Text { text } => self.block(run, step).items.push(Item::Text(text)),
            Event::ToolCall { id, name, input } => {
                // The agent it runs has a block of its own.
                if !name.ends_with("__run_agent") && !name.ends_with("__run_flow") {
                    let label = describe_call(&name, &input);
                    let result = None;
                    let call = Item::Call { id, label, result };
                    self.block(run, step).items.push(call);
                }
            }
            Event::ToolResult {
                id,
                output,
                is_error,
            } => {
                if let Some(result) = self.result_of(run, &id) {
                    *result = Some(describe_result(&output, is_error));
                }
            }
            Event::Notice { message } => self.note(message),
            Event::PermissionRequested { .. }
            | Event::QuestionAsked { .. }
            | Event::PermissionAnswered { .. } => {}
            Event::Finished { outcome } => {
                let is_flow = self.infos.get(run).is_some_and(|info| info.flow.is_some());
                let block = self.block(run, step);
                block.outcome = Some(outcome.clone());
                // The orchestrator has already said it, a flow has not.
                if let (true, None, Outcome::Done { text, .. }) = (is_flow, &block.title, &outcome)
                {
                    block.items.push(Item::Text(text.clone()));
                }
                if let (Some(title), Outcome::Done { text, .. }) = (&block.title, outcome) {
                    let title = title.clone();
                    self.handoffs.push(Handoff { title, text });
                }
            }
        }
    }

    /// The block for a step. What the orchestrator says after running an agent
    /// goes below that agent, so it needs a new one.
    fn block(&mut self, run: &str, step: &str) -> &mut Block {
        let is_root = self.root.as_deref() == Some(run);
        let mine = |entry: &Entry| matches!(entry, Entry::Block(block) if block.run == run && block.step == step);
        let found = if is_root {
            let last = self.entries.len().wrapping_sub(1);
            self.entries.last().is_some_and(mine).then_some(last)
        } else {
            self.entries.iter().rposition(mine)
        };
        let at = found.unwrap_or_else(|| {
            let info = self.infos.get(run);
            let title = (!is_root).then(|| title(info, step));
            let known = info.and_then(|info| info.steps.iter().find(|known| known.name == step));
            let model = known.map(Step::model_name).unwrap_or_default();
            let is_a_guess = known.is_some_and(Step::is_a_guess);
            self.entries.push(Entry::Block(Block {
                run: run.to_owned(),
                step: step.to_owned(),
                title,
                model,
                is_a_guess,
                items: Vec::new(),
                outcome: None,
            }));
            self.entries.len() - 1
        });
        match &mut self.entries[at] {
            Entry::Block(block) => block,
            _ => unreachable!("only blocks are looked for"),
        }
    }

    fn result_of(&mut self, run: &str, call: &str) -> Option<&mut Option<String>> {
        self.entries.iter_mut().rev().find_map(|entry| match entry {
            Entry::Block(block) if block.run == run => {
                block.items.iter_mut().find_map(|item| match item {
                    Item::Call { id, result, .. } if id == call => Some(result),
                    _ => None,
                })
            }
            _ => None,
        })
    }

    pub fn lines(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for entry in &self.entries {
            let new = match entry {
                Entry::User(text) => marked("> ", theme.dim, clean(text).lines().map(raw)),
                Entry::Note(text) => marked("  ", theme.dim, styled(text, theme.dim)),
                Entry::Error(text) => marked("✗ ", theme.error, styled(text, theme.error)),
                Entry::Block(block) => block.lines(theme),
            };
            if new.is_empty() {
                continue;
            }
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.extend(new.into_iter().flat_map(|line| wrap(line, width, 2)));
        }
        lines
    }
}

fn raw(line: &str) -> Line<'static> {
    Line::raw(line.to_owned())
}

fn styled(text: &str, style: ratatui::style::Style) -> impl Iterator<Item = Line<'static>> {
    clean(text)
        .lines()
        .map(|line| Line::styled(line.to_owned(), style))
        .collect::<Vec<_>>()
        .into_iter()
}

/// Puts a mark before the first line and aligns the others with it.
fn marked(
    mark: &'static str,
    style: ratatui::style::Style,
    lines: impl Iterator<Item = Line<'static>>,
) -> Vec<Line<'static>> {
    lines
        .enumerate()
        .map(|(at, line)| {
            let mark = if at == 0 { mark } else { "  " };
            let mut spans = vec![Span::styled(mark, style)];
            // A style of the whole line must not reach the mark.
            spans.extend(line.spans.into_iter().map(|span| {
                let style = line.style.patch(span.style);
                span.style(style)
            }));
            Line::from(spans)
        })
        .collect()
}

impl Block {
    fn lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let Some(title) = &self.title else {
            for item in &self.items {
                match item {
                    Item::Text(text) => {
                        lines.extend(marked("● ", BOLD, markdown(text, theme).into_iter()));
                    }
                    Item::Call { label, result, .. } => {
                        lines.push(call_line(label, result.as_deref(), theme));
                    }
                }
            }
            return lines;
        };
        let model = if self.model.is_empty() {
            String::new()
        } else {
            format!(" · {}", self.model)
        };
        lines.push(Line::from(vec![
            Span::styled("● ", theme.accent),
            Span::styled(title.clone(), BOLD),
            Span::styled(model, theme.dim),
            Span::styled(
                if self.is_a_guess {
                    " · not evaluated"
                } else {
                    ""
                },
                theme.error,
            ),
        ]));
        let calls: Vec<_> = self
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Call { label, result, .. } => Some((label, result)),
                Item::Text(_) => None,
            })
            .collect();
        let hidden = calls.len().saturating_sub(SHOWN_CALLS);
        if hidden > 0 {
            lines.push(detail(format!("{hidden} earlier calls"), theme));
        }
        for (label, result) in &calls[hidden..] {
            lines.push(call_line(label, result.as_deref(), theme));
        }
        match &self.outcome {
            None => {}
            Some(Outcome::Done { text, .. }) => {
                let text = preview(&text.replace(['*', '#', '`'], ""), 60);
                lines.push(detail(format!("done: {text}   (ctrl+o to read it)"), theme));
            }
            Some(Outcome::Failed { error }) => lines.push(Line::styled(
                format!("  ⎿  failed: {}", clean(error).replace('\n', " ")),
                theme.error,
            )),
            Some(Outcome::Stopped) => lines.push(detail("stopped".to_owned(), theme)),
        }
        lines
    }
}

fn detail(text: String, theme: &Theme) -> Line<'static> {
    Line::styled(format!("  ⎿  {text}"), theme.dim)
}

fn call_line(label: &str, result: Option<&str>, theme: &Theme) -> Line<'static> {
    match result {
        Some(result) if !result.is_empty() => detail(format!("{label:<28}  {result}"), theme),
        _ => detail(label.to_owned(), theme),
    }
}

fn title(info: Option<&RunInfo>, step: &str) -> String {
    if let Some(flow) = info.and_then(|info| info.flow.as_deref()) {
        return format!("flow {flow}");
    }
    let agent = info.and_then(|info| info.agent.as_deref()).unwrap_or("?");
    match info {
        Some(info) if info.steps.len() > 1 => format!("{agent} {step}"),
        _ => agent.to_owned(),
    }
}

/// The name of a tool and the argument that says most.
fn describe_call(name: &str, input: &Value) -> String {
    const TELLING: [&str; 8] = [
        "command",
        "pattern",
        "note",
        "search",
        "file_path",
        "path",
        "glob",
        "title",
    ];
    let name = name.strip_prefix("mcp__staffetta__").unwrap_or(name);
    let argument = TELLING
        .iter()
        .find_map(|key| input[key].as_str())
        .or_else(|| input.as_object()?.values().find_map(Value::as_str));
    match argument {
        Some(argument) => format!("{} {}", clean(name), preview(argument, 60)),
        None => clean(name),
    }
}

/// Staffetta's tools end with a line that sums up the answer.
fn describe_result(output: &str, is_error: bool) -> String {
    if is_error {
        return format!("failed: {}", preview(output, 60));
    }
    let last = output.trim_end().lines().last().unwrap_or_default();
    let sums_up = last.ends_with("files.")
        || last.starts_with("Lines ")
        || last.starts_with("No ")
        || last.contains("Use path or glob");
    if sums_up {
        preview(last.trim_end_matches('.'), 60)
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use serde_json::json;
    use staffetta_core::adapter::Usage;

    pub fn started(run: &str, agent: &str, parent: Option<&str>, steps: &[&str]) -> Update {
        let step = |name: &&str| Step {
            name: (*name).to_owned(),
            system: "claude".to_owned(),
            model: Some("opus".to_owned()),
            options: BTreeMap::new(),
            instructions: None,
            tools: Vec::new(),
            instead: None,
            score: None,
        };
        Update::Started {
            run: run.to_owned(),
            info: RunInfo {
                agent: Some(agent.to_owned()),
                flow: None,
                parent: parent.map(str::to_owned),
                request: String::new(),
                steps: steps.iter().map(step).collect(),
            },
            warnings: Vec::new(),
        }
    }

    pub fn event(run: &str, step: &str, event: Event) -> Update {
        let (run, step) = (run.to_owned(), step.to_owned());
        Update::Event { run, step, event }
    }

    fn done(text: &str) -> Outcome {
        Outcome::Done {
            text: text.to_owned(),
            usage: Usage::default(),
        }
    }

    fn say(run: &str, step: &str, text: &str) -> Update {
        let text = text.to_owned();
        event(run, step, Event::Text { text })
    }

    fn shown(chat: &Chat) -> Vec<String> {
        let lines = chat.lines(80, &Theme::new(true));
        let shown = lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned());
        shown.filter(|line| !line.is_empty()).collect()
    }

    #[test]
    fn agents_appear_between_what_the_orchestrator_says() {
        let mut chat = Chat::default();
        assert_eq!(chat.say("fix it"), "fix it");
        chat.update(started("r", "orchestrator", None, &["1-a"]));
        chat.update(say("r", "1-a", "Running **explorer**."));
        let call = |run: &str, id: &str, name: &str, input: Value| {
            let (id, name) = (id.to_owned(), name.to_owned());
            event(run, "1-a", Event::ToolCall { id, name, input })
        };
        chat.update(call(
            "r",
            "0",
            "mcp__staffetta__run_agent",
            json!({"agent": "explorer"}),
        ));
        chat.update(started("c", "explorer", Some("r"), &["1-a", "2-b"]));
        chat.update(call(
            "c",
            "1",
            "mcp__staffetta__search",
            json!({"limit": 5, "pattern": "csv"}),
        ));
        let result = Event::ToolResult {
            id: "1".to_owned(),
            output: "a.rs\n  1: csv\n\n1 matching lines in 1 files.".to_owned(),
            is_error: false,
        };
        chat.update(event("c", "1-a", result));
        let outcome = done("**Two** files\nmore");
        chat.update(event("c", "1-a", Event::Finished { outcome }));
        chat.update(say("r", "1-a", "All done."));
        chat.update(Update::Ended {
            run: "r".to_owned(),
            outcome: done("All done."),
        });
        assert_eq!(
            shown(&chat),
            [
                "> fix it",
                "● Running explorer.",
                "● explorer 1-a · claude/opus",
                "  ⎿  search csv                    1 matching lines in 1 files",
                "  ⎿  done: Two files more   (ctrl+o to read it)",
                "● All done.",
            ]
        );
        assert_eq!(chat.handoffs[0].text, "**Two** files\nmore");

        let next = chat.say("and now?");
        assert!(next.contains("<user>\nfix it\n</user>\n<you>\nAll done.\n</you>"));
        assert!(next.ends_with("The user now says:\n\nand now?"));
    }

    #[test]
    fn stopping_ends_every_block() {
        let mut chat = Chat::default();
        chat.say("go");
        chat.update(started("r", "orchestrator", None, &["1-a"]));
        chat.update(started("c", "explorer", Some("r"), &["1-a"]));
        chat.update(event("c", "1-a", Event::Started { model: None }));
        chat.update(Update::Ended {
            run: "r".to_owned(),
            outcome: Outcome::Stopped,
        });
        let shown = shown(&chat);
        assert_eq!(shown[1], "● explorer · claude/opus");
        assert_eq!(shown[2], "  ⎿  stopped");
        assert_eq!(shown[3], "  Interrupted.");
    }

    #[test]
    fn old_messages_are_left_out_of_long_conversations() {
        let mut chat = Chat::default();
        chat.say(&"a".repeat(MAX_HISTORY));
        chat.say("short");
        let request = chat.say("last");
        assert!(request.contains("(older messages are left out)"));
        assert!(request.contains("<user>\nshort\n</user>"));
        assert!(request.len() < 1000);
    }
}
