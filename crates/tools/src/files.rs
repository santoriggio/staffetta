//! `files`: which files exist.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::workspace::Workspace;

const DEFAULT_LIMIT: usize = 200;
const MAX_LIMIT: usize = 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    path: Option<String>,
    glob: Option<String>,
    limit: Option<usize>,
}

pub fn describe() -> (String, Value, Value) {
    (
        "List the files of the project, leaving out those that git ignores.".to_owned(),
        json!({
            "path": {"type": "string", "description": "Folder to list. The whole project if left out."},
            "glob": {"type": "string", "description": "Only matching files, such as *.rs or src/**/test_*.py."},
            "limit": {"type": "integer", "description": "How many to show. 200 if left out, at most 1000."},
        }),
        json!([]),
    )
}

pub fn run(workspace: &Workspace, arguments: &Arguments) -> Result<String, String> {
    let from = workspace.find(arguments.path.as_deref())?;
    let limit = arguments.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let mut files: Vec<_> = workspace
        .walk(&from, arguments.glob.as_deref())?
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(|entry| workspace.show(entry.path()))
        .collect();
    if files.is_empty() {
        return Ok("No files.".to_owned());
    }
    files.sort_unstable();
    let total = files.len();
    files.truncate(limit);
    let mut answer = files.join("\n");
    if total > limit {
        answer.push_str(&format!(
            "\n\n{limit} of {total} files. Use path or glob to see fewer."
        ));
    }
    Ok(answer)
}
