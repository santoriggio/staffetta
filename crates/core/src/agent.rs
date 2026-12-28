//! Agents: folders in `.staffetta/agents/` that the user writes.
//!
//! `agent.toml` holds what the whole agent shares. Each file such as
//! `1-search.md` is one prompt, and they run in the order of their numbers.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::str::FromStr;

use serde::Deserialize;

use crate::project::is_valid_name;

pub const AGENT_FILE: &str = "agent.toml";

const STARTER_FILE: &str = r#"# The orchestrator reads this to decide when to run the agent.
description = "Describe what this agent does"
# Staffetta's tools: files, read, search, knowledge.
tools = ["files", "read", "search"]
# Notes from .staffetta/knowledge that every prompt starts with.
knowledge = []
"#;

const STARTER_PROMPT: &str = "Write here what the agent has to do.\n";

/// Surrounds the settings at the top of a prompt.
const FENCE: &str = "+++";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub name: String,
    pub description: String,
    /// Tools for every prompt.
    pub tools: Vec<String>,
    /// Notes that every prompt starts with, by name.
    pub knowledge: Vec<String>,
    /// In order, and never empty.
    pub prompts: Vec<Prompt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// The name of its file without the extension, such as `1-search`.
    pub name: String,
    /// The models it was made for, best first. Empty uses the default system.
    pub models: Vec<ModelUse>,
    /// Tools for this prompt only, such as the built-in ones of its CLI.
    pub tools: Vec<String>,
    pub text: String,
}

/// A system and one of its models, written `claude/opus`. The system alone
/// leaves the model to the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub system: String,
    pub model: Option<String>,
}

impl FromStr for ModelChoice {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (system, model) = match text.split_once('/') {
            Some((system, model)) => (system, Some(model)),
            None => (text, None),
        };
        if system.is_empty() || model.is_some_and(str::is_empty) {
            return Err(format!("\"{text}\" is not in the form system/model"));
        }
        Ok(Self {
            system: system.to_owned(),
            model: model.map(str::to_owned),
        })
    }
}

impl fmt::Display for ModelChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.system)?;
        self.model
            .iter()
            .try_for_each(|model| write!(f, "/{model}"))
    }
}

/// A model with its options, written `claude/opus+effort=high`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelUse {
    pub choice: ModelChoice,
    pub options: BTreeMap<String, String>,
}

impl FromStr for ModelUse {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut parts = text.split('+');
        let choice = parts.next().unwrap_or_default().parse()?;
        let options = parts
            .map(|part| match part.split_once('=') {
                Some((name, value)) if !name.is_empty() && !value.is_empty() => {
                    Ok((name.to_owned(), value.to_owned()))
                }
                _ => Err(format!("\"{part}\" is not in the form option=value")),
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { choice, options })
    }
}

impl fmt::Display for ModelUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.choice)?;
        self.options
            .iter()
            .try_for_each(|(name, value)| write!(f, "+{name}={value}"))
    }
}

/// Everything wrong with an agent, so that it can be fixed in one go.
pub type Problems = Vec<String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentFile {
    description: String,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    knowledge: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// Short for one model, with its options below.
    model: Option<String>,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    options: BTreeMap<String, toml::Value>,
    #[serde(default)]
    tools: Vec<String>,
}

/// Names of the agents, sorted. Whether they are valid is for [`load`] to say.
pub fn list(agents_folder: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(agents_folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() && !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort_unstable();
    Ok(names)
}

pub fn load(agents_folder: &Path, name: &str) -> Result<Agent, Problems> {
    // Names also come from the command line: never leave the folder.
    if !is_valid_name(name) {
        return Err(vec![format!(
            "agent name \"{name}\" may only contain letters, digits, - and _"
        )]);
    }
    let folder = agents_folder.join(name);
    if !folder.is_dir() {
        return Err(vec![format!("there is no agent \"{name}\"")]);
    }
    let mut problems = Vec::new();
    let file = fs::read_to_string(folder.join(AGENT_FILE))
        .map_err(|error| error.to_string())
        .and_then(|text| toml::from_str::<AgentFile>(&text).map_err(|error| error.to_string()))
        .map_err(|error| problems.push(format!("{AGENT_FILE}: {error}")))
        .ok();
    let prompts = load_prompts(&folder, &mut problems);
    match file {
        Some(file) if problems.is_empty() => Ok(Agent {
            name: name.to_owned(),
            description: file.description,
            tools: file.tools,
            knowledge: file.knowledge,
            prompts,
        }),
        _ => Err(problems),
    }
}

fn load_prompts(folder: &Path, problems: &mut Problems) -> Vec<Prompt> {
    let files = match fs::read_dir(folder).and_then(Iterator::collect::<io::Result<Vec<_>>>) {
        Ok(files) => files,
        Err(error) => {
            problems.push(error.to_string());
            return Vec::new();
        }
    };
    let mut numbered = BTreeMap::new();
    for file in files {
        let file_name = file.file_name().to_string_lossy().into_owned();
        // Anything else is the user's own, such as a README.
        let Some((name, number)) = prompt_name(&file_name) else {
            continue;
        };
        if let Some(other) = numbered.insert(number, name.to_owned()) {
            problems.push(format!("{other}.md and {name}.md have the same number"));
        }
    }
    if numbered.is_empty() && problems.iter().all(|p| !p.contains("same number")) {
        problems.push("it has no prompt: add a file such as 1-start.md".to_owned());
    }
    let mut prompts = Vec::new();
    for name in numbered.into_values() {
        let file = format!("{name}.md");
        let prompt = fs::read_to_string(folder.join(&file))
            .map_err(|error| error.to_string())
            .and_then(|text| parse_prompt(&name, &text));
        match prompt {
            Ok(prompt) => prompts.push(prompt),
            Err(error) => problems.push(format!("{file}: {error}")),
        }
    }
    prompts
}

/// `1-search.md` gives `1-search` and 1.
fn prompt_name(file: &str) -> Option<(&str, u32)> {
    let name = file.strip_suffix(".md")?;
    let (number, label) = name.split_once('-')?;
    (is_valid_name(label)).then_some((name, number.parse().ok()?))
}

fn parse_prompt(name: &str, text: &str) -> Result<Prompt, String> {
    // Some editors on Windows add a mark at the start.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (settings, body) = split_settings(text)?;
    // The blank line stands for the fence, so that errors name the right line.
    let settings: Settings =
        toml::from_str(&format!("\n{settings}")).map_err(|error| error.to_string())?;
    if body.trim().is_empty() {
        return Err("the prompt is empty".to_owned());
    }
    let mut options = BTreeMap::new();
    for (option, value) in settings.options {
        let value = match value {
            toml::Value::String(text) => text,
            toml::Value::Integer(number) => number.to_string(),
            toml::Value::Float(number) => number.to_string(),
            toml::Value::Boolean(yes) => yes.to_string(),
            _ => return Err(format!("option {option} must be a single value")),
        };
        options.insert(option, value);
    }
    let mut models = settings
        .models
        .iter()
        .map(|text| text.parse())
        .collect::<Result<Vec<ModelUse>, _>>()?;
    match settings.model {
        Some(_) if !models.is_empty() => {
            return Err("write either model or models, not both".to_owned());
        }
        Some(model) => {
            let mut model: ModelUse = model.parse()?;
            model.options.extend(options);
            models.push(model);
        }
        None if !options.is_empty() => {
            return Err(
                "options need a model. With models, write them as \"claude/opus+effort=high\""
                    .to_owned(),
            );
        }
        None => {}
    }
    Ok(Prompt {
        name: name.to_owned(),
        models,
        tools: settings.tools,
        text: body.trim().to_owned(),
    })
}

/// The settings and the text after them. No settings are an empty string.
fn split_settings(text: &str) -> Result<(&str, &str), String> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or_default();
    if first.trim_end() != FENCE {
        return Ok(("", text));
    }
    let mut end = first.len();
    for line in lines {
        if line.trim_end() == FENCE {
            return Ok((&text[first.len()..end], &text[end + line.len()..]));
        }
        end += line.len();
    }
    Err(format!("the settings are not closed by {FENCE}"))
}

/// Writes the models of one prompt, leaving the rest of its file as it is.
pub fn set_models(
    agents_folder: &Path,
    agent: &str,
    prompt: &str,
    models: &[ModelUse],
) -> Result<(), String> {
    let path = agents_folder.join(agent).join(format!("{prompt}.md"));
    let explain = |error: io::Error| format!("{}: {error}", path.display());
    let text = fs::read_to_string(&path).map_err(explain)?;
    let (settings, body) = split_settings(&text)?;
    let mut settings: toml_edit::DocumentMut = settings
        .parse()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if let [model] = models {
        settings.remove("models");
        settings["model"] = toml_edit::value(model.choice.to_string());
    } else {
        settings.remove("model");
        let list: toml_edit::Array = models.iter().map(ToString::to_string).collect();
        settings["models"] = toml_edit::value(list);
    }
    match models {
        [model] if !model.options.is_empty() => {
            let table: toml_edit::InlineTable = model.options.iter().collect();
            settings["options"] = toml_edit::value(table);
        }
        _ => {
            settings.remove("options");
        }
    }
    // Written aside first, so that a crash cannot leave half a prompt.
    let new = path.with_extension("md.new");
    fs::write(&new, format!("{FENCE}\n{settings}{FENCE}\n{body}")).map_err(explain)?;
    fs::rename(&new, &path).map_err(explain)
}

/// Creates an agent to start from.
pub fn create(agents_folder: &Path, name: &str) -> Result<(), String> {
    if !is_valid_name(name) {
        return Err("use only letters, digits, - and _".to_owned());
    }
    let folder = agents_folder.join(name);
    if folder.exists() {
        return Err(format!("there is already an agent \"{name}\""));
    }
    let write = || {
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(AGENT_FILE), STARTER_FILE)?;
        fs::write(folder.join("1-start.md"), STARTER_PROMPT)
    };
    write().map_err(|error| format!("{}: {error}", folder.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(files: &[(&str, &str)]) -> Result<Agent, Problems> {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("explorer")).unwrap();
        for (name, text) in files {
            fs::write(dir.path().join("explorer").join(name), text).unwrap();
        }
        assert_eq!(list(dir.path()).unwrap(), ["explorer"]);
        load(dir.path(), "explorer")
    }

    const FILE: (&str, &str) = (
        AGENT_FILE,
        "description = \"Finds files\"\ntools = [\"search\"]\nknowledge = [\"dates\"]\n",
    );

    #[test]
    fn prompts_run_in_the_order_of_their_numbers() {
        let agent = agent(&[
            FILE,
            ("10-last.md", "Last."),
            ("2-select.md", "+++\r\nmodel = \"claude/opus\"\r\noptions = { effort = \"high\", fast = true }\r\ntools = [\"Bash\"]\r\n+++\r\nSelect.\r\n"),
            ("README.md", "For people."),
        ])
        .unwrap();
        assert_eq!(agent.description, "Finds files");
        assert_eq!(agent.tools, ["search"]);
        assert_eq!(agent.knowledge, ["dates"]);
        let [select, last] = &agent.prompts[..] else {
            panic!("{agent:?}");
        };
        assert_eq!(select.name, "2-select");
        assert_eq!(select.models.len(), 1);
        assert_eq!(select.models[0].choice.to_string(), "claude/opus");
        assert_eq!(select.models[0].options["effort"], "high");
        assert_eq!(select.models[0].options["fast"], "true");
        assert_eq!(select.tools, ["Bash"]);
        assert_eq!(select.text, "Select.");
        assert_eq!((last.name.as_str(), last.models.len()), ("10-last", 0));
    }

    #[test]
    fn all_problems_are_reported_together() {
        let problems = agent(&[
            (AGENT_FILE, "tools = []"),
            ("1-a.md", "+++\nmodle = \"x\"\n+++\nA"),
            ("2-b.md", "+++\nmodel = \"claude/\"\n+++\nB"),
            ("3-c.md", "+++\nmodel = \"claude\"\n"),
            ("4-d.md", " \n"),
        ])
        .unwrap_err()
        .join("\n");
        for expected in [
            "description",
            "1-a.md: TOML parse error at line 2",
            "2-b.md: \"claude/\" is not in the form",
            "3-c.md: the settings are not closed",
            "4-d.md: the prompt is empty",
        ] {
            assert!(problems.contains(expected), "{expected} not in {problems}");
        }
    }

    #[test]
    fn numbers_must_differ_and_there_must_be_a_prompt() {
        let same = agent(&[FILE, ("1-a.md", "A"), ("01-b.md", "B")]).unwrap_err();
        assert!(same[0].contains("same number"), "{same:?}");
        let none = agent(&[FILE, ("notes.md", "A")]).unwrap_err();
        assert!(none[0].contains("no prompt"), "{none:?}");
    }

    #[test]
    fn changing_the_models_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        create(dir.path(), "new").unwrap();
        assert!(create(dir.path(), "new").is_err());
        let file = dir.path().join("new/1-start.md");
        let set = |models: &[&str]| {
            let models: Vec<ModelUse> = models.iter().map(|m| m.parse().unwrap()).collect();
            set_models(dir.path(), "new", "1-start", &models).unwrap();
            assert_eq!(load(dir.path(), "new").unwrap().prompts[0].models, models);
        };
        set(&["cursor/fast+effort=low"]);
        set(&["cursor/fast", "claude/opus+effort=high"]);
        set(&["cursor/fast+effort=low"]);

        fs::write(
            &file,
            "+++\n# why\ntools = [\"Bash\"]\nmodel = \"x\"\noptions = { a = 1 }\n+++\nBody.\n\nEnd\n",
        )
        .unwrap();
        set(&["cursor/fast"]);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "+++\n# why\ntools = [\"Bash\"]\nmodel = \"cursor/fast\"\n+++\nBody.\n\nEnd\n"
        );
    }

    #[test]
    fn options_belong_to_a_model() {
        for settings in [
            "models = [\"claude/opus\"]\noptions = { effort = \"low\" }",
            "model = \"claude\"\nmodels = [\"cursor\"]",
            "models = [\"claude/opus+high\"]",
        ] {
            let prompt = format!("+++\n{settings}\n+++\nA");
            assert!(agent(&[FILE, ("1-a.md", &prompt)]).is_err(), "{settings}");
        }
    }

    #[test]
    fn a_name_cannot_leave_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path(), "../x").unwrap_err()[0].contains("may only"));
        assert!(load(dir.path(), "x").unwrap_err()[0].contains("no agent"));
    }
}
