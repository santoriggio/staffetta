//! The `.staffetta` folder at the root of a project.

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

pub const FOLDER: &str = ".staffetta";
pub const CONFIG_FILE: &str = "staffetta.toml";

/// Subfolders the user edits. `runs` and `cache` are created when needed and
/// stay out of Git.
const USER_FOLDERS: [&str; 6] = ["agents", "tools", "flows", "knowledge", "evals", "versions"];

const STARTER_CONFIG: &str = r#"# The CLIs Staffetta can start. You sign in to each one yourself:
# Staffetta never reads or stores credentials.

[systems.claude]
type = "claude-code"
command = "claude"

# [systems.cursor]
# type = "cursor-agent"
# command = "cursor-agent"

# Staffetta removes API keys from the environment of a CLI, so that a stray key
# cannot turn subscription work into pay-per-use. To let one through:
# keep_env = ["ANTHROPIC_API_KEY"]

# Models and their options are read from each CLI: see `staffetta models`.
# To use a model that a CLI accepts but does not list:
# extra_models = ["some-model"]

[defaults]
system = "claude"
"#;

/// The agent you chat with.
pub const ORCHESTRATOR: &str = "orchestrator";

const ORCHESTRATOR_FILE: &str = r#"description = "Talks with you and hands work to the other agents"
tools = ["files", "read", "search", "knowledge", "run_agent", "run_flow"]
"#;

const ORCHESTRATOR_PROMPT: &str = "\
You are the orchestrator of this project: the user talks with you.

Answer simple questions yourself, looking at the project when you need to. When
one of the agents or flows you can run fits the work better, say which one you
are running and why in one short sentence, then run it. Give it everything it needs, because
it does not see this conversation. Then tell the user what came out of it.

Never say that something was done or checked unless you or an agent did it.
Be brief. Write in the language of the user.
";

const STARTER_GITIGNORE: &str = "/runs/\n/cache/\n";

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error(
        "no {FOLDER} folder in {} or in any folder above it\nRun `staffetta init` to create one",
        .0.display()
    )]
    NotFound(PathBuf),
    #[error("{} already exists", .0.display())]
    AlreadyExists(PathBuf),
    #[error(
        "{} is for what is yours in every project\nRun `staffetta init --personal` to create it",
        .0.display()
    )]
    Personal(PathBuf),
    #[error("cannot access {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: {source}", path.display())]
    Syntax {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{} has {}", path.display(), Problems(.problems))]
    Invalid {
        path: PathBuf,
        problems: Vec<String>,
    },
}

struct Problems<'a>(&'a [String]);

impl fmt::Display for Problems<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.len() {
            1 => write!(f, "1 problem:")?,
            n => write!(f, "{n} problems:")?,
        }
        self.0.iter().try_for_each(|p| write!(f, "\n  - {p}"))
    }
}

/// Which adapter drives a system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SystemKind {
    ClaudeCode,
    CursorAgent,
    GrokBuild,
}

/// A CLI that Staffetta can start.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    #[serde(rename = "type")]
    pub kind: SystemKind,
    /// Program name or path. Never a shell line.
    pub command: String,
    /// Environment variables the CLI may see even if they look like API keys.
    #[serde(default)]
    pub keep_env: Vec<String>,
    /// Models to accept even if the CLI does not list them.
    #[serde(default)]
    pub extra_models: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    pub system: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub systems: BTreeMap<String, System>,
    #[serde(default)]
    pub defaults: Defaults,
}

impl Config {
    /// Adds what is only in the user's own configuration.
    fn complete(&mut self, personal: Config) {
        for (name, system) in personal.systems {
            self.systems.entry(name).or_insert(system);
        }
        if self.defaults.system.is_none() {
            self.defaults.system = personal.defaults.system;
        }
    }

    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.systems.is_empty() {
            problems.push("no system is declared: add a [systems.<name>] block".to_owned());
        }
        for (name, system) in &self.systems {
            // The name is used in `system/model`.
            if !is_valid_name(name) {
                problems.push(format!(
                    "system name \"{name}\" may only contain letters, digits, - and _"
                ));
            }
            if system.command.trim().is_empty() {
                problems.push(format!("systems.{name}: command is empty"));
            }
        }
        if let Some(default) = &self.defaults.system
            && !self.systems.is_empty()
            && !self.systems.contains_key(default)
        {
            let known: Vec<_> = self.systems.keys().map(String::as_str).collect();
            problems.push(format!(
                "defaults.system is \"{default}\", which is not declared (declared: {})",
                known.join(", ")
            ));
        }
        problems
    }

    /// The system used when none is asked for: the declared default, or the
    /// only one there is.
    pub fn default_system(&self) -> Option<&str> {
        match &self.defaults.system {
            Some(name) => Some(name),
            None if self.systems.len() == 1 => self.systems.keys().next().map(String::as_str),
            None => None,
        }
    }
}

impl Kind {
    fn folder(self) -> &'static str {
        match self {
            Kind::Agent => "agents",
            Kind::Flow => "flows",
            Kind::Tool => "tools",
        }
    }
}

fn is_same(folder: &Path, personal: Option<&Path>) -> bool {
    let personal = personal.and_then(|path| path.canonicalize().ok());
    personal.is_some() && folder.canonicalize().ok() == personal
}

fn read_config(path: &Path) -> Result<Config, ProjectError> {
    let text = fs::read_to_string(path).map_err(|source| ProjectError::Io {
        path: path.to_owned(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| ProjectError::Syntax {
        path: path.to_owned(),
        source: Box::new(source),
    })
}

/// Creates the user's own folder. Refuses to touch an existing one.
pub fn init_personal(folder: &Path) -> Result<(), ProjectError> {
    create_folder(folder)
}

fn create_folder(folder: &Path) -> Result<(), ProjectError> {
    let io = |path: &Path| {
        let path = path.to_owned();
        move |source| ProjectError::Io { path, source }
    };
    match fs::create_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(ProjectError::AlreadyExists(folder.to_owned()));
        }
        other => other.map_err(io(folder))?,
    }
    for name in USER_FOLDERS {
        let path = folder.join(name);
        fs::create_dir(&path).map_err(io(&path))?;
    }
    for (name, text) in [
        (CONFIG_FILE, STARTER_CONFIG),
        (".gitignore", STARTER_GITIGNORE),
    ] {
        let path = folder.join(name);
        fs::write(&path, text).map_err(io(&path))?;
    }
    Ok(())
}

/// Names become folder names and parts of commands, on every system.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Names of the `.toml` files in a folder, sorted.
pub fn list_files(folder: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut names = Vec::new();
    for entry in entries {
        let file = entry?.file_name().to_string_lossy().into_owned();
        // Hidden ones are left by editors and by macOS.
        if let Some(name) = file.strip_suffix(".toml")
            && !name.starts_with('.')
        {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

/// Reads `NAME.toml`, which holds one `what`.
pub(crate) fn load_file<T: DeserializeOwned>(
    folder: &Path,
    what: &str,
    name: &str,
) -> Result<T, Vec<String>> {
    // Names also come from the command line: never leave the folder.
    if !is_valid_name(name) {
        return Err(vec![format!(
            "{what} name \"{name}\" may only contain letters, digits, - and _"
        )]);
    }
    let text = fs::read_to_string(folder.join(format!("{name}.toml"))).map_err(|error| {
        vec![match error.kind() {
            io::ErrorKind::NotFound => format!("there is no {what} \"{name}\""),
            _ => error.to_string(),
        }]
    })?;
    toml::from_str(&text).map_err(|error| vec![error.to_string()])
}

/// The user's own folder, for every project: `~/.staffetta`, or what
/// `STAFFETTA_HOME` says. It may not exist.
pub fn personal_folder() -> Option<PathBuf> {
    match env::var_os("STAFFETTA_HOME").filter(|path| !path.is_empty()) {
        Some(path) => std::path::absolute(path).ok(),
        None => Some(env::home_dir()?.join(FOLDER)),
    }
}

/// Where something is written. The project's wins over a personal one with the
/// same name, so that a team always runs the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Project,
    Personal,
}

/// What both levels can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Agent,
    Flow,
    Tool,
}

/// Something that can be used, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub level: Level,
    /// Whether a personal one with the same name is not used.
    pub hides_personal: bool,
}

/// A project with a valid `.staffetta` folder.
#[derive(Debug, Clone)]
pub struct Project {
    root: PathBuf,
    /// `None` if the user has no folder of their own.
    personal: Option<PathBuf>,
    config: Config,
}

impl Project {
    /// Opens the project that contains `start`, looking upwards.
    pub fn discover(start: &Path, personal: Option<&Path>) -> Result<Self, ProjectError> {
        start
            .ancestors()
            .find(|dir| {
                let folder = dir.join(FOLDER);
                folder.is_dir() && !is_same(&folder, personal)
            })
            .ok_or_else(|| ProjectError::NotFound(start.to_owned()))
            .and_then(|root| Self::open(root, personal))
    }

    /// Opens the project rooted exactly at `root`.
    pub fn open(root: &Path, personal: Option<&Path>) -> Result<Self, ProjectError> {
        let path = root.join(FOLDER).join(CONFIG_FILE);
        let mut config = read_config(&path)?;
        let personal = personal.filter(|folder| folder.is_dir());
        let own = personal.map(|folder| folder.join(CONFIG_FILE));
        if let Some(own) = own.filter(|file| file.is_file()) {
            config.complete(read_config(&own)?);
        }
        let problems = config.problems();
        if !problems.is_empty() {
            return Err(ProjectError::Invalid { path, problems });
        }
        Ok(Self {
            root: root.to_owned(),
            personal: personal.map(Path::to_owned),
            config,
        })
    }

    /// Creates a starter folder. Refuses to touch an existing one.
    pub fn init(root: &Path, personal: Option<&Path>) -> Result<Self, ProjectError> {
        let folder = root.join(FOLDER);
        if personal == Some(&folder) || is_same(&folder, personal) {
            return Err(ProjectError::Personal(folder));
        }
        create_folder(&folder)?;
        let project = Self::open(root, personal)?;
        project.ensure_orchestrator()?;
        Ok(project)
    }

    /// Creates the starter orchestrator if there is none. Returns whether it
    /// did. An existing one is the user's, whatever it holds.
    pub fn ensure_orchestrator(&self) -> Result<bool, ProjectError> {
        if self.level(Kind::Agent, ORCHESTRATOR).is_some() {
            return Ok(false);
        }
        let folder = self.agents_folder().join(ORCHESTRATOR);
        let write = || {
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("agent.toml"), ORCHESTRATOR_FILE)?;
            fs::write(folder.join("1-answer.md"), ORCHESTRATOR_PROMPT)
        };
        write().map_err(|source| ProjectError::Io {
            path: folder.clone(),
            source,
        })?;
        Ok(true)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn folder(&self) -> PathBuf {
        self.root.join(FOLDER)
    }

    /// `None` if the user has no folder of their own.
    pub fn personal(&self) -> Option<&Path> {
        self.personal.as_deref()
    }

    fn folder_at(&self, level: Level) -> Option<PathBuf> {
        match level {
            Level::Project => Some(self.folder()),
            Level::Personal => self.personal.clone(),
        }
    }

    /// Where something is, or `None` if it is nowhere.
    pub fn level(&self, kind: Kind, name: &str) -> Option<Level> {
        [Level::Project, Level::Personal]
            .into_iter()
            .find(|level| self.has(*level, kind, name))
    }

    fn has(&self, level: Level, kind: Kind, name: &str) -> bool {
        self.folder_at(level).is_some_and(|folder| {
            let folder = folder.join(kind.folder());
            match kind {
                Kind::Agent => folder.join(name).is_dir(),
                Kind::Flow | Kind::Tool => folder.join(format!("{name}.toml")).is_file(),
            }
        })
    }

    /// All that can be used, sorted by name.
    pub fn list(&self, kind: Kind) -> io::Result<Vec<Found>> {
        let mut names = Vec::new();
        for level in [Level::Project, Level::Personal] {
            if let Some(folder) = self.folder_at(level) {
                let folder = folder.join(kind.folder());
                names.extend(match kind {
                    Kind::Agent => crate::agent::list(&folder)?,
                    Kind::Flow | Kind::Tool => list_files(&folder)?,
                });
            }
        }
        names.sort_unstable();
        names.dedup();
        let found = names.into_iter().filter_map(|name| {
            let level = self.level(kind, &name)?;
            let hides_personal = level == Level::Project && self.has(Level::Personal, kind, &name);
            Some(Found {
                name,
                level,
                hides_personal,
            })
        });
        Ok(found.collect())
    }

    /// The folder that holds something, such as `agents`. The project's if it
    /// is nowhere.
    pub fn folder_of(&self, kind: Kind, name: &str) -> PathBuf {
        self.home_of(kind, name).join(kind.folder())
    }

    fn home_of(&self, kind: Kind, name: &str) -> PathBuf {
        self.level(kind, name)
            .and_then(|level| self.folder_at(level))
            .unwrap_or_else(|| self.folder())
    }

    pub fn runs_folder(&self) -> PathBuf {
        self.folder().join("runs")
    }

    /// The agents of the project only.
    pub fn agents_folder(&self) -> PathBuf {
        self.folder().join("agents")
    }

    /// Cases and results of one agent, next to where it is written.
    pub fn evals_folder(&self, agent: &str) -> PathBuf {
        self.home_of(Kind::Agent, agent).join("evals").join(agent)
    }

    /// Versions of one agent, next to where it is written.
    pub fn versions_folder(&self, agent: &str) -> PathBuf {
        self.home_of(Kind::Agent, agent)
            .join("versions")
            .join(agent)
    }

    /// Notes and rules shared by every agent. The first folder wins.
    pub fn knowledge_folders(&self) -> Vec<PathBuf> {
        [Level::Project, Level::Personal]
            .into_iter()
            .filter_map(|level| Some(self.folder_at(level)?.join("knowledge")))
            .collect()
    }

    pub fn cache_folder(&self) -> PathBuf {
        self.folder().join("cache")
    }

    pub fn config(&self) -> &Config {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_with(config: &str) -> (tempfile::TempDir, Result<Project, ProjectError>) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FOLDER)).unwrap();
        fs::write(dir.path().join(FOLDER).join(CONFIG_FILE), config).unwrap();
        let project = Project::open(dir.path(), None);
        (dir, project)
    }

    #[test]
    fn init_creates_a_folder_that_opens() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::init(dir.path(), None).unwrap();
        assert_eq!(project.config().default_system(), Some("claude"));
        assert_eq!(
            project.config().systems["claude"].kind,
            SystemKind::ClaudeCode
        );
        assert!(project.folder().join("agents").is_dir());
        let ignored = fs::read_to_string(project.folder().join(".gitignore")).unwrap();
        assert!(ignored.contains("/runs/"));
    }

    #[test]
    fn the_starter_orchestrator_is_valid_and_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::init(dir.path(), None).unwrap();
        let agent = crate::agent::load(&project.agents_folder(), ORCHESTRATOR).unwrap();
        assert!(agent.tools.contains(&"run_agent".to_owned()));
        let prompt = project.agents_folder().join("orchestrator/1-answer.md");
        fs::write(&prompt, "Mine.").unwrap();
        assert!(!project.ensure_orchestrator().unwrap());
        assert_eq!(fs::read_to_string(prompt).unwrap(), "Mine.");
    }

    #[test]
    fn init_never_touches_an_existing_folder() {
        let (dir, _) = project_with("# mine");
        assert!(matches!(
            Project::init(dir.path(), None),
            Err(ProjectError::AlreadyExists(_))
        ));
        let kept = fs::read_to_string(dir.path().join(FOLDER).join(CONFIG_FILE)).unwrap();
        assert_eq!(kept, "# mine");
    }

    #[test]
    fn discover_looks_in_parent_folders() {
        let dir = tempfile::tempdir().unwrap();
        Project::init(dir.path(), None).unwrap();
        let deep = dir.path().join("src").join("deep");
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(Project::discover(&deep, None).unwrap().root(), dir.path());
    }

    #[test]
    fn discover_without_a_folder_says_how_to_create_one() {
        let dir = tempfile::tempdir().unwrap();
        let error = Project::discover(dir.path(), None).unwrap_err().to_string();
        assert!(error.contains("staffetta init"), "{error}");
    }

    #[test]
    fn an_unknown_key_is_reported_with_file_and_line() {
        let (_dir, project) = project_with(
            "[systems.claude]\ntype = \"claude-code\"\ncommand = \"claude\"\nmodle = \"opus\"\n",
        );
        let error = project.unwrap_err().to_string();
        assert!(error.contains(CONFIG_FILE), "{error}");
        assert!(error.contains("line 4"), "{error}");
        assert!(error.contains("modle"), "{error}");
    }

    #[test]
    fn an_unknown_type_lists_the_valid_ones() {
        let (_dir, project) = project_with("[systems.x]\ntype = \"gemini\"\ncommand = \"x\"\n");
        let error = project.unwrap_err().to_string();
        assert!(error.contains("claude-code"), "{error}");
    }

    #[test]
    fn all_problems_are_reported_together() {
        let (_dir, project) = project_with(
            "[systems.\"a/b\"]\ntype = \"claude-code\"\ncommand = \" \"\n[defaults]\nsystem = \"nope\"\n",
        );
        let error = project.unwrap_err().to_string();
        assert!(error.contains("3 problems"), "{error}");
        assert!(error.contains("a/b"), "{error}");
        assert!(error.contains("command is empty"), "{error}");
        assert!(error.contains("\"nope\""), "{error}");
    }

    #[test]
    fn a_folder_without_systems_is_a_problem() {
        let (_dir, project) = project_with("");
        assert!(matches!(project, Err(ProjectError::Invalid { .. })));
    }

    #[test]
    fn a_single_system_is_the_default() {
        let (_dir, project) =
            project_with("[systems.only]\ntype = \"cursor-agent\"\ncommand = \"cursor-agent\"\n");
        assert_eq!(project.unwrap().config().default_system(), Some("only"));
    }

    /// A project and a personal folder inside of it, as when it is in the home.
    fn both(files: &[&str]) -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().unwrap();
        let personal = dir.path().join(FOLDER);
        init_personal(&personal).unwrap();
        let root = dir.path().join("shop");
        fs::create_dir(&root).unwrap();
        Project::init(&root, Some(&personal)).unwrap();
        for name in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let project = Project::discover(&root, Some(&personal)).unwrap();
        (dir, project)
    }

    #[test]
    fn the_project_wins_over_the_personal_folder() {
        let (dir, project) = both(&[
            ".staffetta/agents/mine/agent.toml",
            ".staffetta/agents/both/agent.toml",
            "shop/.staffetta/agents/both/agent.toml",
            ".staffetta/flows/fix.toml",
        ]);
        let agents = project.list(Kind::Agent).unwrap();
        let found: Vec<_> = agents
            .iter()
            .map(|agent| (agent.name.as_str(), agent.level, agent.hides_personal))
            .collect();
        assert_eq!(
            found,
            [
                ("both", Level::Project, true),
                ("mine", Level::Personal, false),
                (ORCHESTRATOR, Level::Project, false),
            ]
        );
        assert_eq!(project.list(Kind::Flow).unwrap().len(), 1);
        let personal = dir.path().join(FOLDER);
        assert_eq!(project.evals_folder("mine"), personal.join("evals/mine"));
        let shared = project.folder().join("evals/both");
        assert_eq!(project.evals_folder("both"), shared);
    }

    #[test]
    fn the_home_folder_is_not_a_project() {
        let (dir, _) = both(&[]);
        let personal = dir.path().join(FOLDER);
        let outside = Project::discover(dir.path(), Some(&personal));
        assert!(matches!(outside, Err(ProjectError::NotFound(_))));
        let init = Project::init(dir.path(), Some(&personal));
        assert!(matches!(init, Err(ProjectError::Personal(_))));
    }

    #[test]
    fn personal_systems_are_added_to_the_ones_of_the_project() {
        let (dir, project) = both(&[]);
        let config = "[systems.claude]\ntype = \"claude-code\"\ncommand = \"other\"\n\
                      [systems.mine]\ntype = \"cursor-agent\"\ncommand = \"mine\"\n\
                      [defaults]\nsystem = \"mine\"\n";
        let personal = dir.path().join(FOLDER);
        fs::write(personal.join(CONFIG_FILE), config).unwrap();
        let project = Project::open(project.root(), Some(&personal)).unwrap();
        let systems = &project.config().systems;
        assert_eq!(systems["claude"].command, "claude");
        assert_eq!(systems["mine"].command, "mine");
        assert_eq!(project.config().default_system(), Some("claude"));
    }
}
