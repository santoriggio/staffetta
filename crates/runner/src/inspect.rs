//! What an agent received, did and answered, as text.

use std::fmt::Write;
use std::io;

use staffetta_core::adapter::{Event, Outcome, Usage};
use staffetta_core::project::Project;
use staffetta_core::runlog::{self, Entry};

use crate::run::handoff;
use crate::{RunInfo, StepEvent};

/// Longest tool result shown, in characters.
const MAX_RESULT: usize = 2000;

/// Describes a logged run in Markdown.
pub fn inspect(project: &Project, id: &str) -> io::Result<String> {
    let logged = runlog::read::<RunInfo, StepEvent>(&project.runs_folder(), id)?;
    let mut text = String::new();
    let mut previous = None;
    let mut rest = &logged.entries[..];
    while let Some(first) = rest.first() {
        let name = &first.event.step;
        let count = rest.iter().take_while(|e| e.event.step == *name).count();
        let (entries, after) = rest.split_at(count);
        rest = after;
        let step = logged.run.steps.iter().find(|step| step.name == *name);
        let _ = write!(text, "# {name}");
        if let Some(step) = step {
            let _ = write!(text, " · {}", step.model_name());
            if step.is_a_guess() {
                text.push_str(" (not evaluated)");
            }
            for (option, value) in &step.options {
                let _ = write!(text, "  {option}={value}");
            }
        }
        text.push('\n');
        let _ = writeln!(text, "{}\n", summary(entries));
        if let Some(instructions) = step.and_then(|step| step.instructions.as_ref()) {
            section(&mut text, "Instructions", instructions);
        }
        let received = handoff(&logged.run.request, previous.as_ref());
        section(
            &mut text,
            "Received",
            &received.unwrap_or_else(|error| error),
        );
        let _ = writeln!(text, "## Did\n");
        for entry in entries {
            did(&mut text, &entry.event.event);
        }
        text.push('\n');
        if let Some(Event::Finished { outcome }) = entries.last().map(|e| &e.event.event) {
            match outcome {
                Outcome::Done { text: answer, .. } => {
                    section(&mut text, "Answered", answer);
                    previous = Some((name.clone(), answer.trim().to_owned()));
                }
                Outcome::Failed { error } => section(&mut text, "Failed", error),
                Outcome::Stopped => section(&mut text, "Stopped", ""),
            }
        }
    }
    Ok(text)
}

fn section(text: &mut String, title: &str, body: &str) {
    let _ = writeln!(text, "## {title}\n\n{}\n", body.trim());
}

fn summary(entries: &[Entry<StepEvent>]) -> String {
    let seconds = match entries {
        [first, .., last] => last.at.duration_since(first.at).as_secs_f64(),
        _ => 0.0,
    };
    let usage = entries.iter().find_map(|entry| match &entry.event.event {
        Event::Finished {
            outcome: Outcome::Done { usage, .. },
        } => Some(describe_usage(usage)),
        _ => None,
    });
    let calls = entries
        .iter()
        .filter(|entry| matches!(entry.event.event, Event::ToolCall { .. }));
    let mut parts = vec![
        format!("{seconds:.1}s"),
        format!("{} tool calls", calls.count()),
    ];
    parts.extend(usage.filter(|usage| !usage.is_empty()));
    parts.join(", ")
}

fn did(text: &mut String, event: &Event) {
    let _ = match event {
        Event::ToolCall { name, input, .. } => writeln!(text, "- `{name}` {input}"),
        Event::ToolResult {
            output, is_error, ..
        } => {
            let label = if *is_error { "  failed:" } else { "" };
            let shown: String = output.chars().take(MAX_RESULT).collect();
            let more = if shown.len() < output.len() {
                "\n…"
            } else {
                ""
            };
            writeln!(text, "{label}\n```\n{}{more}\n```", shown.trim_end())
        }
        Event::Text { text: said } => writeln!(text, "- said: {}", said.trim()),
        Event::PermissionRequested { tool, .. } => writeln!(text, "- asked to use `{tool}`"),
        Event::QuestionAsked { question, .. } => writeln!(text, "- asked: {question}"),
        Event::PermissionAnswered { allowed, .. } => {
            writeln!(text, "- was told {}", if *allowed { "yes" } else { "no" })
        }
        Event::Notice { message } => writeln!(text, "- notice: {message}"),
        Event::Started { .. } | Event::Finished { .. } => Ok(()),
    };
}

/// Empty if the system said nothing.
pub fn describe_usage(usage: &Usage) -> String {
    let mut parts = Vec::new();
    if let Some(tokens) = usage.input_tokens {
        parts.push(match usage.cached_input_tokens {
            Some(cached) if cached > 0 => format!("{tokens} tokens in ({cached} cached)"),
            _ => format!("{tokens} tokens in"),
        });
    }
    if let Some(tokens) = usage.output_tokens {
        parts.push(format!("{tokens} out"));
    }
    if let Some(cost) = usage.estimated_cost_usd {
        parts.push(format!("about ${cost:.4} at list price"));
    }
    parts.join(", ")
}
