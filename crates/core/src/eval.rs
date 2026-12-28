//! Cases to try an agent on: files in `.staffetta/evals/<agent>/`.

use std::path::Path;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;

use crate::agent::Problems;
use crate::project::load_file;
use crate::tool;

/// Longest time a check program can take.
const CHECK_LIMIT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct Case {
    pub name: String,
    pub request: String,
    checks: Checks,
}

/// What makes an answer good. All of it has to hold.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checks {
    /// Texts the answer must have. Case does not matter.
    #[serde(default)]
    contains: Vec<String>,
    /// Texts it must not have.
    #[serde(default)]
    lacks: Vec<String>,
    /// A regular expression.
    matches: Option<String>,
    /// A program that receives the answer on standard input and succeeds if it
    /// is good.
    #[serde(default)]
    command: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    request: String,
    expect: Checks,
}

pub fn load(cases_folder: &Path, name: &str) -> Result<Case, Problems> {
    let CaseFile { request, expect } = load_file(cases_folder, "case", name)?;
    if let Some(pattern) = &expect.matches {
        Regex::new(pattern).map_err(|error| vec![format!("matches: {error}")])?;
    }
    if expect.contains.is_empty()
        && expect.lacks.is_empty()
        && expect.matches.is_none()
        && expect.command.is_empty()
    {
        return Err(vec![
            "[expect] needs contains, lacks, matches or command".to_owned(),
        ]);
    }
    Ok(Case {
        name: name.to_owned(),
        request,
        checks: expect,
    })
}

impl Case {
    /// What is wrong with an answer. Empty if it is good.
    pub async fn judge(&self, answer: &str, root: &Path) -> Vec<String> {
        let Checks {
            contains,
            lacks,
            matches,
            command,
        } = &self.checks;
        let lower = answer.to_lowercase();
        let has = |text: &&String| lower.contains(&text.to_lowercase());
        let mut wrong = Vec::new();
        for text in contains.iter().filter(|text| !has(text)) {
            wrong.push(format!("it does not contain \"{text}\""));
        }
        for text in lacks.iter().filter(has) {
            wrong.push(format!("it contains \"{text}\""));
        }
        if let Some(pattern) = matches
            && !Regex::new(pattern).is_ok_and(|regex| regex.is_match(answer))
        {
            wrong.push(format!("it does not match {pattern}"));
        }
        if !command.is_empty() {
            let checked = tool::run(command, answer, root, CHECK_LIMIT).await;
            wrong.extend(checked.err().map(|error| error.trim().to_owned()));
        }
        wrong
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[tokio::test]
    async fn every_check_has_to_hold() {
        let dir = tempfile::tempdir().unwrap();
        let text = "request = \"x\"\n[expect]\ncontains = [\"Dates.rs\"]\nlacks = [\"lib.rs\"]\nmatches = '^\\S+$'\n";
        fs::write(dir.path().join("a.toml"), text).unwrap();
        let case = load(dir.path(), "a").unwrap();
        assert!(case.judge("src/dates.rs", dir.path()).await.is_empty());
        assert_eq!(case.judge("see lib.rs", dir.path()).await.len(), 3);

        for bad in ["[expect]\n", "[expect]\nmatches = '('\n", ""] {
            fs::write(dir.path().join("b.toml"), format!("request = \"x\"\n{bad}")).unwrap();
            assert!(load(dir.path(), "b").is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_program_can_judge() {
        let dir = tempfile::tempdir().unwrap();
        for (argument, good) in [("--version", true), ("no-such-command", false)] {
            let checks = Checks {
                command: vec![env!("CARGO").to_owned(), argument.to_owned()],
                ..Checks::default()
            };
            let case = Case {
                name: String::new(),
                request: String::new(),
                checks,
            };
            assert_eq!(case.judge("x", dir.path()).await.is_empty(), good);
        }
    }
}
