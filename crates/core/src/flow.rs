//! Flows: files in `.staffetta/flows/` that say which agents work, in which
//! order.
//!
//! A flow is either a list of steps or a program of the user's, which decides
//! as it goes.

use std::path::Path;

use serde::Deserialize;

use crate::agent::Problems;
use crate::project::load_file;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flow {
    pub name: String,
    pub description: String,
    pub plan: Plan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Never empty.
    Steps(Vec<FlowStep>),
    /// A program and its arguments, started from the root of the project.
    Program(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowStep {
    pub agent: String,
    /// What to ask the user before this step. A no ends the flow.
    pub ask: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowFile {
    description: String,
    #[serde(default)]
    steps: Vec<FlowStep>,
    #[serde(default)]
    command: Vec<String>,
}

pub fn load(flows_folder: &Path, name: &str) -> Result<Flow, Problems> {
    let file: FlowFile = load_file(flows_folder, "flow", name)?;
    let plan = match (file.steps.is_empty(), file.command.is_empty()) {
        (false, true) => Plan::Steps(file.steps),
        (true, false) => Plan::Program(file.command),
        (true, true) => return Err(vec!["it needs [[steps]] or a command".to_owned()]),
        (false, false) => return Err(vec!["it has both [[steps]] and a command".to_owned()]),
    };
    Ok(Flow {
        name: name.to_owned(),
        description: file.description,
        plan,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::project::list_files;

    #[test]
    fn a_flow_has_steps_or_a_program() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let text = format!("description = \"x\"\n{text}");
            fs::write(dir.path().join(name), text).unwrap();
        };
        let steps = "[[steps]]\nagent = \"a\"\n[[steps]]\nagent = \"b\"\nask = \"Go on?\"\n";
        write("list.toml", steps);
        write("own.toml", "command = [\"python3\", \"x.py\"]\n");
        write("none.toml", "");
        write("both.toml", &format!("command = [\"x\"]\n{steps}"));
        write("notes.md", "");
        let names = list_files(dir.path()).unwrap();
        assert_eq!(names, ["both", "list", "none", "own"]);

        let Plan::Steps(steps) = load(dir.path(), "list").unwrap().plan else {
            panic!("not a list");
        };
        assert_eq!(steps[1].ask.as_deref(), Some("Go on?"));
        let own = load(dir.path(), "own").unwrap().plan;
        assert_eq!(own, Plan::Program(vec!["python3".into(), "x.py".into()]));
        for bad in ["none", "both", "missing", "../list"] {
            assert!(load(dir.path(), bad).is_err(), "{bad}");
        }
    }
}
