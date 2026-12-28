//! `staffetta runs` and `staffetta log`.

use anyhow::{Context, Result};
use staffetta_core::adapter::{Event, Outcome, Usage};
use staffetta_core::project::Project;
use staffetta_core::runlog::{self, LoggedRun};

use crate::run::RunInfo;

/// Longest tool input or output shown on one line.
const PREVIEW: usize = 100;

type Logged = LoggedRun<RunInfo, Event>;

fn read(project: &Project, id: &str) -> Result<Logged> {
    runlog::read(&project.runs_folder(), id).with_context(|| format!("cannot read run {id}"))
}

fn model_name(run: &RunInfo) -> String {
    match &run.model {
        Some(model) => format!("{}/{model}", run.system),
        None => run.system.clone(),
    }
}

pub fn list(project: &Project) -> Result<()> {
    for id in runlog::list(&project.runs_folder())? {
        // One unreadable run must not hide the others.
        match read(project, &id) {
            Ok(logged) => println!(
                "{id}  {:<10}  {:<24}  {}",
                status(&logged),
                model_name(&logged.run),
                preview(&logged.run.prompt)
            ),
            Err(error) => println!("{id}  {error:#}"),
        }
    }
    Ok(())
}

fn status(logged: &Logged) -> &'static str {
    match logged.entries.last().map(|entry| &entry.event) {
        Some(Event::Finished { outcome }) => match outcome {
            Outcome::Done { .. } => "done",
            Outcome::Failed { .. } => "failed",
            Outcome::Stopped => "stopped",
        },
        _ => "unfinished",
    }
}

pub fn show(project: &Project, id: Option<String>) -> Result<()> {
    let id = match id {
        Some(id) => id,
        None => runlog::list(&project.runs_folder())?
            .into_iter()
            .next()
            .context("no run has been logged yet")?,
    };
    let Logged { run, entries } = read(project, &id)?;
    println!("run      {id}\nmodel    {}", model_name(&run));
    for (name, value) in &run.options {
        println!("option   {name}={value}");
    }
    println!("prompt   {}\n", run.prompt.trim_end());
    let start = entries.first().map(|entry| entry.at);
    for entry in &entries {
        let seconds = start.map_or(0.0, |start| entry.at.duration_since(start).as_secs_f64());
        if let Some(line) = describe(&entry.event) {
            println!("{seconds:>7.1}s  {line}");
        }
    }
    Ok(())
}

/// One line for an event, or `None` if there is nothing to say.
pub fn describe(event: &Event) -> Option<String> {
    Some(match event {
        Event::Started { model } => format!("started  {}", model.as_deref().unwrap_or("?")),
        Event::Text { text } => format!("text     {text}"),
        Event::ToolCall { name, input, .. } => {
            format!("call     {name} {}", preview(&input.to_string()))
        }
        Event::ToolResult {
            output, is_error, ..
        } => {
            let label = if *is_error { "failed" } else { "result" };
            format!("{label}   {}", preview(output))
        }
        Event::PermissionRequested { tool, .. } => format!("asked    {tool}"),
        Event::PermissionAnswered { allowed, .. } => {
            let answer = if *allowed { "allowed" } else { "denied" };
            format!("answer   {answer}")
        }
        Event::Notice { message } => format!("notice   {message}"),
        Event::Finished { outcome } => match outcome {
            Outcome::Done { usage, .. } => format!("done     {}", describe_usage(usage)),
            Outcome::Failed { error } => format!("failed   {error}"),
            Outcome::Stopped => "stopped".to_owned(),
        },
    })
}

fn describe_usage(usage: &Usage) -> String {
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

/// The start of a text, on one line.
fn preview(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(PREVIEW) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_one_line_and_never_split_a_character() {
        assert_eq!(preview("a\n  b"), "a b");
        let long = preview(&"è".repeat(PREVIEW + 1));
        assert_eq!(long.chars().count(), PREVIEW + 1);
        assert!(long.ends_with('…'));
    }
}
