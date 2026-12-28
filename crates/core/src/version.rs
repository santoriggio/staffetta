//! Numbered copies of agents, in `.staffetta/versions/<agent>/<number>/`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use similar::TextDiff;

use crate::agent::{self, Agent, Problems};
use crate::project::{Project, is_valid_name};

/// The files of an agent, by name.
type Files = BTreeMap<String, Vec<u8>>;

/// Numbers of the saved versions, in order.
pub fn list(project: &Project, agent: &str) -> io::Result<Vec<u32>> {
    let entries = match fs::read_dir(project.versions_folder().join(agent)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut numbers = Vec::new();
    for entry in entries {
        numbers.extend(
            entry?
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok()),
        );
    }
    numbers.sort_unstable();
    Ok(numbers)
}

/// Loads an agent as it was in a version, or as it is now.
pub fn load(project: &Project, agent: &str, version: Option<u32>) -> Result<Agent, Problems> {
    let Some(version) = version else {
        return agent::load(&project.agents_folder(), agent);
    };
    folder(project, agent, Some(version)).map_err(|error| vec![error])?;
    let folder = project.versions_folder().join(agent);
    let mut loaded = agent::load(&folder, &version.to_string())?;
    agent.clone_into(&mut loaded.name);
    Ok(loaded)
}

/// Saves the agent as it is now. Returns the number of the version, and whether
/// it is new: an agent that has not changed keeps its last one.
pub fn save(project: &Project, agent: &str) -> Result<(u32, bool), String> {
    let now = files(&folder(project, agent, None)?)?;
    let last = list(project, agent).map_err(|e| e.to_string())?.pop();
    if let Some(last) = last
        && files(&folder(project, agent, Some(last))?)? == now
    {
        return Ok((last, false));
    }
    let number = last.unwrap_or(0) + 1;
    let target = project.versions_folder().join(agent);
    write(&target.join(number.to_string()), &now)?;
    Ok((number, true))
}

/// Puts a version back in place. What was there is saved first, and its number
/// is returned.
pub fn restore(project: &Project, agent: &str, version: u32) -> Result<u32, String> {
    let old = files(&folder(project, agent, Some(version))?)?;
    let (saved, _) = save(project, agent)?;
    let target = folder(project, agent, None)?;
    // Only what the copy holds is touched: anything else is not an agent's.
    for name in files(&target)?
        .keys()
        .filter(|name| !old.contains_key(*name))
    {
        fs::remove_file(target.join(name)).map_err(|e| format!("{name}: {e}"))?;
    }
    write(&target, &old)?;
    Ok(saved)
}

/// What changed between two versions, where `None` is the agent as it is now.
/// Empty if nothing did.
pub fn diff(
    project: &Project,
    agent: &str,
    from: Option<u32>,
    to: Option<u32>,
) -> Result<String, String> {
    let old = files(&folder(project, agent, from)?)?;
    let new = files(&folder(project, agent, to)?)?;
    let mut names: Vec<_> = old.keys().chain(new.keys()).collect();
    names.sort_unstable();
    names.dedup();
    let text = |files: &Files, name: &str| {
        let bytes = files.get(name).map_or(&[][..], Vec::as_slice);
        String::from_utf8_lossy(bytes).into_owned()
    };
    let mut changes = String::new();
    for name in names {
        let (old, new) = (text(&old, name), text(&new, name));
        if old != new {
            let diff = TextDiff::from_lines(&old, &new);
            changes.push_str(&diff.unified_diff().header(name, name).to_string());
        }
    }
    Ok(changes)
}

fn folder(project: &Project, agent: &str, version: Option<u32>) -> Result<PathBuf, String> {
    // Names also come from the command line: never leave the folder.
    if !is_valid_name(agent) {
        return Err(format!("\"{agent}\" is not the name of an agent"));
    }
    let (folder, missing) = match version {
        None => (
            project.agents_folder().join(agent),
            format!("there is no agent \"{agent}\""),
        ),
        Some(number) => (
            project
                .versions_folder()
                .join(agent)
                .join(number.to_string()),
            format!("{agent} has no version {number}"),
        ),
    };
    if folder.is_dir() {
        Ok(folder)
    } else {
        Err(missing)
    }
}

/// Only the files that make an agent: its settings and its texts.
fn files(folder: &Path) -> Result<Files, String> {
    let read = || {
        let mut files = Files::new();
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_text = name.ends_with(".md") || name.ends_with(".toml");
            if is_text && !name.starts_with('.') && entry.path().is_file() {
                files.insert(name, fs::read(entry.path())?);
            }
        }
        Ok(files)
    };
    read().map_err(|error: io::Error| format!("{}: {error}", folder.display()))
}

fn write(folder: &Path, files: &Files) -> Result<(), String> {
    let write = || {
        fs::create_dir_all(folder)?;
        for (name, bytes) in files {
            fs::write(folder.join(name), bytes)?;
        }
        Ok(())
    };
    write().map_err(|error: io::Error| format!("{}: {error}", folder.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_saved_compared_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::init(dir.path()).unwrap();
        agent::create(&project.agents_folder(), "a").unwrap();
        let folder = project.agents_folder().join("a");
        let prompt = folder.join("1-start.md");
        fs::write(&prompt, "one\ntwo\n").unwrap();
        fs::write(folder.join("data.bin"), "mine").unwrap();
        assert_eq!(save(&project, "a"), Ok((1, true)));
        assert_eq!(save(&project, "a"), Ok((1, false)));

        fs::write(&prompt, "one\n2\n").unwrap();
        fs::write(folder.join("2-more.md"), "more").unwrap();
        let changes = diff(&project, "a", Some(1), None).unwrap();
        assert!(changes.contains("-two\n+2\n"), "{changes}");
        assert!(changes.contains("2-more.md"), "{changes}");

        // The change was not saved, so restoring saves it.
        assert_eq!(restore(&project, "a", 1), Ok(2));
        assert_eq!(fs::read_to_string(&prompt).unwrap(), "one\ntwo\n");
        assert!(!folder.join("2-more.md").exists());
        assert!(folder.join("data.bin").exists());
        assert_eq!(list(&project, "a").unwrap(), [1, 2]);
        let second = load(&project, "a", Some(2)).unwrap();
        assert_eq!((second.name.as_str(), second.prompts.len()), ("a", 2));

        for wrong in ["b", "../a", ""] {
            assert!(save(&project, wrong).is_err());
        }
        assert!(restore(&project, "a", 9).is_err());
    }
}
