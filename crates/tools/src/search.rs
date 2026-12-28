//! `search`: where some text is, using the libraries behind ripgrep.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::sinks::Bytes;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder};
use ignore::WalkState;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::workspace::{Workspace, crop};

const DEFAULT_LIMIT: usize = 60;
const MAX_LIMIT: usize = 500;
/// So that one file full of matches does not hide the others.
const PER_FILE: usize = 10;
/// Files listed with only a count, after the lines shown.
const MORE_FILES: usize = 40;
const MAX_CONTEXT: usize = 10;
const MAX_LINE: usize = 240;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    literal: bool,
    context: Option<usize>,
    limit: Option<usize>,
}

impl Arguments {
    pub fn text(pattern: &str) -> Self {
        Self {
            pattern: pattern.to_owned(),
            path: None,
            glob: None,
            literal: false,
            context: Some(1),
            limit: None,
        }
    }
}

pub fn describe() -> (String, Value, Value) {
    (
        "Search the contents of the project, leaving out files that git ignores. Shows matching \
         lines grouped by file, then how many matches the remaining files have. Lower case \
         patterns match any case."
            .to_owned(),
        json!({
            "pattern": {"type": "string", "description": "Regular expression, matched line by line."},
            "path": {"type": "string", "description": "File or folder to search. The whole project if left out."},
            "glob": {"type": "string", "description": "Only matching files, such as *.rs or !*.lock."},
            "literal": {"type": "boolean", "description": "Take the pattern as plain text."},
            "context": {"type": "integer", "description": "Lines to show around each match, at most 10."},
            "limit": {"type": "integer", "description": "How many matches to show. 60 if left out, at most 500."},
        }),
        json!(["pattern"]),
    )
}

/// The matches of one file.
struct Found {
    path: PathBuf,
    /// Their line numbers, counting from 1.
    lines: Vec<usize>,
}

pub fn run(workspace: &Workspace, arguments: &Arguments) -> Result<String, String> {
    let found = search(workspace, arguments)?;
    if found.is_empty() {
        return Ok("No matches.".to_owned());
    }
    let limit = arguments.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let per_file = if found.len() == 1 { limit } else { PER_FILE };
    let context = arguments.context.unwrap_or(0).min(MAX_CONTEXT);

    let mut answer = String::new();
    let mut left = limit;
    let mut rest = Vec::new();
    for file in &found {
        let shown = file.lines.len().min(per_file).min(left);
        if shown == 0 {
            rest.push(file);
            continue;
        }
        left -= shown;
        answer.push_str(&workspace.show(&file.path));
        if shown < file.lines.len() {
            answer.push_str(&format!(" ({shown} of {} matches)", file.lines.len()));
        }
        answer.push('\n');
        match workspace.text(&file.path) {
            Ok(text) => push_lines(&mut answer, &text, &file.lines[..shown], context),
            Err(reason) => answer.push_str(&format!("  {reason}\n")),
        }
        answer.push('\n');
    }
    if !rest.is_empty() {
        answer.push_str("Not shown:\n");
        for file in rest.iter().take(MORE_FILES) {
            let (path, count) = (workspace.show(&file.path), file.lines.len());
            answer.push_str(&format!("  {path} ({count})\n"));
        }
        if rest.len() > MORE_FILES {
            answer.push_str(&format!("  and {} more files\n", rest.len() - MORE_FILES));
        }
        answer.push('\n');
    }
    let total: usize = found.iter().map(|file| file.lines.len()).sum();
    answer.push_str(&format!("{total} matching lines in {} files.", found.len()));
    Ok(answer)
}

/// Matches are written `12: text` and the lines around them `13- text`.
fn push_lines(answer: &mut String, text: &str, matches: &[usize], context: usize) {
    let wanted: BTreeSet<usize> = matches
        .iter()
        .flat_map(|line| line.saturating_sub(context).max(1)..=line + context)
        .collect();
    let lines: Vec<&str> = text.lines().collect();
    let mut previous = None;
    for number in wanted {
        let Some(line) = lines.get(number - 1) else {
            break;
        };
        if context > 0 && previous.is_some_and(|previous| previous + 1 < number) {
            answer.push_str("  ...\n");
        }
        previous = Some(number);
        let mark = if matches.binary_search(&number).is_ok() {
            ':'
        } else {
            '-'
        };
        // Without context, indentation says nothing.
        let line = if context > 0 { line } else { line.trim_start() };
        answer.push_str(&format!("  {number}{mark} {}\n", crop(line, MAX_LINE)));
    }
}

fn search(workspace: &Workspace, arguments: &Arguments) -> Result<Vec<Found>, String> {
    let matcher = RegexMatcherBuilder::new()
        .case_smart(true)
        .fixed_strings(arguments.literal)
        .line_terminator(Some(b'\n'))
        .build(&arguments.pattern)
        .map_err(|error| format!("{error}\nSet literal to search for plain text."))?;
    let from = workspace.find(arguments.path.as_deref())?;
    let found = Mutex::new(Vec::new());
    workspace
        .walk(&from, arguments.glob.as_deref())?
        .build_parallel()
        .run(|| {
            let mut searcher = SearcherBuilder::new()
                .binary_detection(BinaryDetection::quit(0))
                .line_number(true)
                .build();
            let (matcher, found) = (&matcher, &found);
            Box::new(move |entry| {
                if let Ok(entry) = entry
                    && entry.file_type().is_some_and(|kind| kind.is_file())
                    && let Some(lines) = lines(&mut searcher, matcher, entry.path())
                {
                    let path = entry.into_path();
                    found.lock().unwrap().push(Found { path, lines });
                }
                WalkState::Continue
            })
        });
    let mut found = found.into_inner().unwrap();
    // Threads finish in any order, and the same question deserves the same answer.
    found.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// A file that cannot be read has no matches: the rest still counts.
fn lines(searcher: &mut Searcher, matcher: &RegexMatcher, path: &Path) -> Option<Vec<usize>> {
    let mut lines = Vec::new();
    let sink = Bytes(|number, _| {
        lines.push(usize::try_from(number).unwrap_or(usize::MAX));
        Ok(true)
    });
    searcher.search_path(matcher, path, sink).ok()?;
    (!lines.is_empty()).then_some(lines)
}
