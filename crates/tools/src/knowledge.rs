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

pub fn run(notes: &Workspace, arguments: &Arguments) -> Result<String, String> {
    let Ok(folder) = notes.find(None) else {
        return Ok("There are no notes.".to_owned());
    };
    match (&arguments.note, &arguments.search) {
        (Some(_), Some(_)) => Err("give either note or search, not both".to_owned()),
        (Some(note), None) => {
            let path = notes
                .find(Some(note))
                .map_err(|_| format!("there is no note \"{note}\""))?;
            notes.text(&path)
        }
        (None, Some(pattern)) => search::run(notes, &search::Arguments::text(pattern)),
        (None, None) => {
            let mut list: Vec<_> = notes
                .walk(&folder, None)?
                .build()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
                .filter_map(|entry| {
                    let text = notes.text(entry.path()).ok()?;
                    let title = text.lines().find(|line| !line.trim().is_empty())?;
                    let title = crop(title.trim_start_matches('#').trim(), MAX_TITLE);
                    Some(format!("{}: {title}", notes.show(entry.path())))
                })
                .collect();
            if list.is_empty() {
                return Ok("There are no notes.".to_owned());
            }
            list.sort_unstable();
            Ok(list.join("\n"))
        }
    }
}
