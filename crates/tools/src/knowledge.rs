//! `knowledge`: the notes and rules shared by every agent.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::search;
use crate::workspace::{Workspace, crop};

const MAX_TITLE: usize = 120;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    note: Option<String>,
    search: Option<String>,
}

pub fn describe() -> (String, Value, Value) {
    (
        "Read the team's notes and rules for this project. Without arguments, lists them."
            .to_owned(),
        json!({
            "note": {"type": "string", "description": "Name of the note to read, as listed."},
            "search": {"type": "string", "description": "Regular expression to look for in every note."},
        }),
        json!([]),
    )
}

/// The first folder wins over the others.
pub fn run(folders: &[Workspace], arguments: &Arguments) -> Result<String, String> {
    let folders = folders.iter().filter(|notes| notes.find(None).is_ok());
    match (&arguments.note, &arguments.search) {
        (Some(_), Some(_)) => Err("give either note or search, not both".to_owned()),
        (Some(note), None) => {
            let mut found = folders.filter_map(|notes| Some((notes, notes.find(Some(note)).ok()?)));
            let (notes, path) = found
                .next()
                .ok_or_else(|| format!("there is no note \"{note}\""))?;
            notes.text(&path)
        }
        (None, Some(pattern)) => {
            let arguments = search::Arguments::text(pattern);
            let answers = folders.map(|notes| search::run(notes, &arguments));
            let mut answers = answers.collect::<Result<Vec<_>, _>>()?;
            // One "nothing found" is enough, and only if it is true.
            let nothing = |answer: &String| answer.starts_with("No ");
            if answers.iter().any(|answer| !nothing(answer)) {
                answers.retain(|answer| !nothing(answer));
            } else {
                answers.truncate(1);
            }
            Ok(if answers.is_empty() {
                "There are no notes.".to_owned()
            } else {
                answers.join("\n\n")
            })
        }
        (None, None) => {
            let mut list = Vec::new();
            for notes in folders {
                list.extend(titles(notes)?);
            }
            if list.is_empty() {
                return Ok("There are no notes.".to_owned());
            }
            list.sort_unstable();
            Ok(list.join("\n"))
        }
    }
}

fn titles(notes: &Workspace) -> Result<Vec<String>, String> {
    let files = notes
        .walk(&notes.find(None)?, None)?
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()));
    let titles = files.filter_map(|entry| {
        let text = notes.text(entry.path()).ok()?;
        let title = text.lines().find(|line| !line.trim().is_empty())?;
        let title = crop(title.trim_start_matches('#').trim(), MAX_TITLE);
        Some(format!("{}: {title}", notes.show(entry.path())))
    });
    Ok(titles.collect())
}
