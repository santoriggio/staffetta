//! What happened in each run, kept locally in `.staffetta/runs/<id>/`.
//!
//! `run.json` says what was asked. `events.jsonl` has one event per line, so a
//! run that was interrupted can still be read up to its last event.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const RUN_FILE: &str = "run.json";
const EVENTS_FILE: &str = "events.jsonl";

/// An event with the time it was logged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry<E> {
    pub at: Timestamp,
    pub event: E,
}

/// The log of a run in progress.
#[derive(Debug)]
pub struct RunLog {
    id: String,
    folder: PathBuf,
    events: File,
}

impl RunLog {
    /// Starts a log. `run` describes what is about to run.
    pub fn create(runs_folder: &Path, run: &impl Serialize) -> io::Result<Self> {
        fs::create_dir_all(runs_folder)?;
        let (id, folder) = loop {
            let id = new_id();
            let folder = runs_folder.join(&id);
            match fs::create_dir(&folder) {
                Ok(()) => break (id, folder),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        fs::write(folder.join(RUN_FILE), serde_json::to_vec_pretty(run)?)?;
        let events = File::options()
            .create_new(true)
            .append(true)
            .open(folder.join(EVENTS_FILE))?;
        Ok(Self { id, folder, events })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Where the run may keep its own files.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn append(&mut self, event: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(&Entry {
            at: Timestamp::now(),
            event,
        })?;
        line.push(b'\n');
        self.events.write_all(&line)
    }
}

/// Sortable by time, and valid as a folder name on every system.
pub fn new_id() -> String {
    let suffix: String = std::iter::repeat_with(fastrand::lowercase)
        .take(4)
        .collect();
    format!("{}-{suffix}", Timestamp::now().strftime("%Y%m%d-%H%M%S"))
}

/// A run read back from disk.
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedRun<R, E> {
    pub run: R,
    pub entries: Vec<Entry<E>>,
}

/// Ids of the logged runs, newest first.
pub fn list(runs_folder: &Path) -> io::Result<Vec<String>> {
    let folders = match fs::read_dir(runs_folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut ids = Vec::new();
    for folder in folders {
        let folder = folder?;
        if folder.path().join(RUN_FILE).is_file() {
            ids.extend(folder.file_name().into_string().ok());
        }
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    Ok(ids)
}

pub fn read<R: DeserializeOwned, E: DeserializeOwned>(
    runs_folder: &Path,
    id: &str,
) -> io::Result<LoggedRun<R, E>> {
    // Ids come from the command line: never leave the runs folder.
    if !crate::project::is_valid_name(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("\"{id}\" is not a run id"),
        ));
    }
    let folder = runs_folder.join(id);
    let run = serde_json::from_slice(&fs::read(folder.join(RUN_FILE))?)?;
    let text = fs::read_to_string(folder.join(EVENTS_FILE))?;
    let mut entries = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        match serde_json::from_str(line) {
            Ok(entry) => entries.push(entry),
            // The last line may be cut if Staffetta was killed while writing.
            Err(_) if lines.peek().is_none() && !text.ends_with('\n') => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(LoggedRun { run, entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Run = LoggedRun<String, u32>;

    #[test]
    fn reads_back_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RunLog::create(dir.path(), &"asked").unwrap();
        log.append(&1).unwrap();
        log.append(&2).unwrap();
        // Readable while the run is still going.
        let logged: Run = read(dir.path(), log.id()).unwrap();
        assert_eq!(logged.run, "asked");
        assert_eq!(logged.entries.len(), 2);
        assert_eq!(logged.entries[1].event, 2);
    }

    #[test]
    fn a_cut_last_line_is_ignored_but_a_broken_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = RunLog::create(dir.path(), &"asked").unwrap();
        log.append(&1).unwrap();
        log.events.write_all(b"{\"at\":\"2026").unwrap();
        let logged: Run = read(dir.path(), log.id()).unwrap();
        assert_eq!(logged.entries.len(), 1);
        log.events.write_all(b"\n").unwrap();
        assert!(read::<String, u32>(dir.path(), log.id()).is_err());
    }

    #[test]
    fn lists_newest_first_and_skips_other_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list(&dir.path().join("missing")).unwrap().is_empty());
        for id in ["20260101-000000-aaaa", "20270101-000000-aaaa", "other"] {
            fs::create_dir(dir.path().join(id)).unwrap();
        }
        for id in ["20260101-000000-aaaa", "20270101-000000-aaaa"] {
            fs::write(dir.path().join(id).join(RUN_FILE), "1").unwrap();
        }
        assert_eq!(
            list(dir.path()).unwrap(),
            ["20270101-000000-aaaa", "20260101-000000-aaaa"]
        );
    }

    #[test]
    fn an_id_cannot_leave_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let error = read::<String, u32>(dir.path(), "../secret").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
