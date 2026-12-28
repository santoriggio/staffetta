//! `read`: part of a file, with line numbers.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::workspace::{Workspace, crop};

const DEFAULT_LINES: usize = 500;
const MAX_LINES: usize = 2000;
const MAX_LINE: usize = 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    path: String,
    start: Option<usize>,
    lines: Option<usize>,
}

pub fn describe() -> (String, Value, Value) {
    (
        "Read a text file of the project, with line numbers. Passwords and keys are shown as [removed].".to_owned(),
        json!({
            "path": {"type": "string", "description": "Path from the root of the project."},
            "start": {"type": "integer", "description": "First line, counting from 1."},
            "lines": {"type": "integer", "description": "How many lines. 500 if left out, at most 2000."},
        }),
        json!(["path"]),
    )
}

pub fn run(workspace: &Workspace, arguments: &Arguments) -> Result<String, String> {
    let text = workspace.text(&workspace.find(Some(&arguments.path))?)?;
    let total = text.lines().count();
    if total == 0 {
        return Ok("The file is empty.".to_owned());
    }
    let start = arguments.start.unwrap_or(1).max(1);
    if start > total {
        return Err(format!("the file has only {total} lines"));
    }
    let count = arguments.lines.unwrap_or(DEFAULT_LINES).clamp(1, MAX_LINES);
    let end = start.saturating_add(count - 1).min(total);
    let mut answer = String::new();
    for (number, line) in (start..=end).zip(text.lines().skip(start - 1)) {
        answer.push_str(&format!("{number}\t{}\n", crop(line, MAX_LINE)));
    }
    if start > 1 || end < total {
        answer.push_str(&format!("\nLines {start} to {end} of {total}."));
    }
    Ok(answer)
}
