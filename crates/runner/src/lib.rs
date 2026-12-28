//! Runs agents: one prompt after the other, each on its own system.
//!
//! The command line and the terminal interface both start agents through a
//! [`Harness`].

mod desk;
mod eval;
mod flow;
mod inspect;
mod live;
mod models;
mod run;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use staffetta_adapters::adapter_for;
use staffetta_core::adapter::{Adapter, ToolServer};
use staffetta_core::agent::{self, Agent, ModelUse, Problems};
use staffetta_core::catalog::{Catalog, CheckError, Model, ModelOption, Source};
use staffetta_core::flow::{self as flow_file, Flow, Plan};
use staffetta_core::project::{Found, Kind, Project, System};
use staffetta_core::runlog::RunLog;
use staffetta_core::tool::{self, UserTool};
use staffetta_tools::{SERVER_NAME, Tool};
use tokio::sync::Mutex;

use desk::Desk;
use run::AgentRun;

pub use desk::ask;
pub use eval::{Cell, EvalPlan, Evaluation, Variant, totals};
pub use inspect::{describe_usage, inspect};
pub use live::{Live, Update};
pub use models::{Score, Scores, describe_score};
pub use run::StepEvent;

/// One prompt, ready to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub name: String,
    pub system: String,
    pub model: Option<String>,
    pub options: BTreeMap<String, String>,
    /// `None` keeps the standard ones of the CLI.
    pub instructions: Option<String>,
    pub tools: Vec<String>,
    /// Why the model is none of those the prompt lists, if so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
    /// How the prompt did on this model. `None` if it was not evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<Score>,
}

/// A step without its model.
struct Draft {
    name: String,
    instructions: String,
    tools: Vec<String>,
}

impl Draft {
    fn on(&self, model: &ModelUse) -> Step {
        Step {
            name: self.name.clone(),
            system: model.choice.system.clone(),
            model: model.choice.model.clone(),
            options: model.options.clone(),
            instructions: Some(self.instructions.clone()),
            tools: self.tools.clone(),
            instead: None,
            score: None,
        }
    }
}

impl Step {
    /// The system, and the model if one was chosen.
    pub fn model_name(&self) -> String {
        match &self.model {
            Some(model) => format!("{}/{model}", self.system),
            None => self.system.clone(),
        }
    }

    /// Whether nobody knows how the prompt does on this model, which is not
    /// one of its own.
    pub fn is_a_guess(&self) -> bool {
        self.instead.is_some() && self.score.is_none()
    }
}

/// What was asked, as kept in the run log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    /// `None` for a prompt given on the command line.
    pub agent: Option<String>,
    /// Set for a flow, which has no steps: its agents have runs of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    /// The run that started this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub request: String,
    pub steps: Vec<Step>,
}

/// What a check found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// These would make a run fail.
    pub problems: Problems,
    /// These could not be checked.
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{}", .0.join("\n"))]
    Problems(Problems),
    #[error("cannot log the run: {0}")]
    Io(#[from] io::Error),
}

/// Starts agents in one project.
#[derive(Debug, Clone)]
pub struct Harness {
    project: Project,
    /// Replaced in tests.
    adapters: fn(&System) -> Option<Box<dyn Adapter>>,
    /// Shared, so that a system is asked only once.
    catalog: Arc<Mutex<Catalog>>,
}

impl Harness {
    pub fn new(project: Project) -> Self {
        let catalog = Catalog::open(&project.cache_folder());
        Self {
            project,
            adapters: adapter_for,
            catalog: Arc::new(Mutex::new(catalog)),
        }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn system(&self, name: &str) -> Result<&System, String> {
        let systems = &self.project.config().systems;
        systems.get(name).ok_or_else(|| {
            let known: Vec<_> = systems.keys().map(String::as_str).collect();
            format!(
                "no system is called \"{name}\" (declared: {})",
                known.join(", ")
            )
        })
    }

    pub fn adapter(&self, name: &str) -> Result<Box<dyn Adapter>, String> {
        (self.adapters)(self.system(name)?)
            .ok_or_else(|| format!("Staffetta cannot start \"{name}\" yet"))
    }

    pub fn agents(&self) -> io::Result<Vec<Found>> {
        self.project.list(Kind::Agent)
    }

    pub fn agent(&self, name: &str) -> Result<Agent, Problems> {
        agent::load(&self.project.folder_of(Kind::Agent, name), name)
    }

    pub fn flows(&self) -> io::Result<Vec<Found>> {
        self.project.list(Kind::Flow)
    }

    pub fn flow(&self, name: &str) -> Result<Flow, Problems> {
        flow_file::load(&self.project.folder_of(Kind::Flow, name), name)
    }

    /// The tools the user wrote.
    pub fn user_tools(&self) -> io::Result<Vec<Found>> {
        self.project.list(Kind::Tool)
    }

    pub fn user_tool(&self, name: &str) -> Result<UserTool, Problems> {
        if name.parse::<Tool>().is_ok() {
            return Err(vec![format!(
                "Staffetta already has a tool \"{name}\": choose another name"
            )]);
        }
        tool::load(&self.project.folder_of(Kind::Tool, name), name)
    }

    /// The prompts of an agent with what they share, before choosing a model.
    fn drafts(&self, agent: &Agent) -> Result<Vec<Draft>, Problems> {
        let mut problems = Vec::new();
        let mut notes = String::new();
        for name in &agent.knowledge {
            match read_note(&self.project.knowledge_folders(), name) {
                Ok(text) => {
                    let text = text.trim();
                    notes.push_str(&format!("\n\n<note name=\"{name}\">\n{text}\n</note>"));
                }
                Err(problem) => problems.push(problem),
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let drafts = agent.prompts.iter().map(|prompt| {
            let mut tools = agent.tools.clone();
            tools.extend(prompt.tools.iter().cloned());
            tools.sort_unstable();
            tools.dedup();
            Draft {
                name: prompt.name.clone(),
                instructions: format!("{}{notes}", prompt.text),
                tools,
            }
        });
        Ok(drafts.collect())
    }

    /// The models a system offers.
    pub async fn models(&self, system: &str) -> Result<Vec<Model>, String> {
        let adapter = self.adapter(system)?;
        let mut catalog = self.catalog.lock().await;
        let models = catalog.models(self.source(system, adapter.as_ref())?).await;
        models.map(<[_]>::to_vec).map_err(|error| error.to_string())
    }

    /// The options of one model.
    pub async fn options(&self, system: &str, model: &str) -> Result<Vec<ModelOption>, String> {
        let adapter = self.adapter(system)?;
        let mut catalog = self.catalog.lock().await;
        let source = self.source(system, adapter.as_ref())?;
        let model = catalog.model(source, model).await;
        let model = model.map_err(|error| error.to_string())?;
        Ok(model
            .and_then(|model| model.options.clone())
            .unwrap_or_default())
    }

    fn source<'a>(&'a self, name: &'a str, adapter: &'a dyn Adapter) -> Result<Source<'a>, String> {
        Ok(Source {
            name,
            system: self.system(name)?,
            adapter,
            cwd: self.project.root(),
        })
    }

    /// Looks for anything that would make the steps fail. Runs no model.
    pub async fn check(&self, steps: &[Step]) -> Findings {
        let mut catalog = self.catalog.lock().await;
        let mut found = Findings::default();
        for step in steps {
            let name = &step.name;
            let (system, adapter) = match (self.system(&step.system), self.adapter(&step.system)) {
                (Ok(system), Ok(adapter)) => (system, adapter),
                (Err(problem), _) | (_, Err(problem)) => {
                    found.problems.push(format!("{name}: {problem}"));
                    continue;
                }
            };
            let (own, builtin) = self.split_tools(&step.tools);
            for tool in own.iter().filter(|name| name.parse::<Tool>().is_err()) {
                if let Err(problems) = self.user_tool(tool) {
                    let problems = problems.join("\n");
                    found
                        .problems
                        .push(format!("{name}: tool {tool}: {problems}"));
                }
            }
            if let Err(error) = adapter.check_tools(&builtin) {
                found.problems.push(format!("{name}: {error}"));
            }
            let source = Source {
                name: &step.system,
                system,
                adapter: adapter.as_ref(),
                cwd: self.project.root(),
            };
            match catalog
                .check(source, step.model.as_deref(), &step.options)
                .await
            {
                Ok(()) => {}
                Err(CheckError::Mismatch(error)) => {
                    found.problems.push(format!("{name}: {error}"));
                }
                Err(CheckError::Unknown(error)) => found
                    .warnings
                    .push(format!("{name}: model and options not checked: {error}")),
            }
        }
        found
    }

    /// The steps of an agent, ready to run.
    pub async fn agent_steps(&self, name: &str) -> Result<Vec<Step>, Problems> {
        self.steps(&self.agent(name)?).await
    }

    /// Checks a flow and the agents in its list. A program is not run, so what
    /// it would ask for is unknown.
    pub async fn check_flow(&self, flow: &Flow) -> Findings {
        let mut found = Findings::default();
        let Plan::Steps(steps) = &flow.plan else {
            return found;
        };
        let mut agents: Vec<_> = steps.iter().map(|step| &step.agent).collect();
        agents.sort_unstable();
        agents.dedup();
        for name in agents {
            let checked = match self.agent_steps(name).await {
                Ok(steps) => self.check(&steps).await,
                Err(problems) => Findings {
                    problems,
                    warnings: Vec::new(),
                },
            };
            let named = |text: String| format!("agent {name}: {text}");
            found
                .problems
                .extend(checked.problems.into_iter().map(named));
            found
                .warnings
                .extend(checked.warnings.into_iter().map(named));
        }
        found
    }

    /// Checks and starts a flow. Must be called inside a Tokio runtime.
    pub async fn launch_flow(&self, name: &str, request: String) -> Result<Live, StartError> {
        Live::start_flow(self.clone(), name, request).await
    }

    async fn start_flow(
        &self,
        name: &str,
        parent: Option<String>,
        request: String,
    ) -> Result<(Flow, RunInfo, RunLog, Vec<String>), StartError> {
        let flow = self.flow(name).map_err(StartError::Problems)?;
        let Findings { problems, warnings } = self.check_flow(&flow).await;
        if !problems.is_empty() {
            return Err(StartError::Problems(problems));
        }
        let info = RunInfo {
            agent: None,
            flow: Some(name.to_owned()),
            parent,
            request,
            steps: Vec::new(),
        };
        let log = RunLog::create(&self.project.runs_folder(), &info)?;
        Ok((flow, info, log, warnings))
    }

    /// Checks and starts a run. Must be called inside a Tokio runtime.
    pub async fn launch(&self, info: RunInfo) -> Result<Live, StartError> {
        Live::start(self.clone(), info).await
    }

    async fn start(&self, mut info: RunInfo) -> Result<AgentRun, StartError> {
        if info.parent.is_some() {
            // One level is enough, and agents cannot call each other for ever.
            for step in &mut info.steps {
                step.tools.retain(|tool| !starts_others(tool));
            }
        }
        let Findings {
            problems,
            mut warnings,
        } = self.check(&info.steps).await;
        if !problems.is_empty() {
            return Err(StartError::Problems(problems));
        }
        let agent = info.agent.as_deref();
        let notices = info.steps.iter().filter_map(|s| models::notice(agent, s));
        warnings.extend(notices);
        let log = RunLog::create(&self.project.runs_folder(), &info)?;
        let mut tools = info.steps.iter().flat_map(|step| &step.tools);
        let desk = if tools.any(|tool| starts_others(tool)) {
            Some(Desk::open(log.folder()).await?)
        } else {
            None
        };
        let mut steps = Vec::new();
        for step in &info.steps {
            let adapter = self
                .adapter(&step.system)
                .map_err(|problem| StartError::Problems(vec![problem]))?;
            let (own, builtin) = self.split_tools(&step.tools);
            steps.push(run::Ready {
                name: step.name.clone(),
                adapter,
                model: step.model.clone(),
                options: step.options.clone(),
                instructions: step.instructions.clone(),
                builtin_tools: builtin,
                tool_servers: self.tool_servers(&own, log.folder())?,
            });
        }
        let cwd = self.project.root().to_owned();
        Ok(AgentRun::new(steps, info.request, cwd, log, desk, warnings))
    }

    /// Staffetta itself, which every CLI starts to reach the tools.
    fn tool_servers(&self, tools: &[String], run_folder: &Path) -> io::Result<Vec<ToolServer>> {
        if tools.is_empty() {
            return Ok(Vec::new());
        }
        let text = |path: &Path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other("the path of the project is not valid text"))
        };
        let mut args = ["tools", "--allow", &tools.join(",")]
            .map(str::to_owned)
            .to_vec();
        args.extend(["--project".to_owned(), text(self.project.root())?]);
        if let Some(folder) = self.project.personal() {
            args.extend(["--personal".to_owned(), text(folder)?]);
        }
        if tools.iter().any(|tool| starts_others(tool)) {
            args.extend(["--desk".to_owned(), text(&desk::address_file(run_folder))?]);
        }
        Ok(vec![ToolServer {
            name: SERVER_NAME.to_owned(),
            command: env::current_exe()?,
            args,
        }])
    }

    /// Splits tool names between what Staffetta offers, the user's included,
    /// and the CLI's own.
    fn split_tools(&self, names: &[String]) -> (Vec<String>, Vec<String>) {
        let users = self.user_tools().unwrap_or_default();
        names.iter().cloned().partition(|name| {
            name.parse::<Tool>().is_ok() || users.iter().any(|tool| tool.name == *name)
        })
    }
}

fn starts_others(tool: &str) -> bool {
    matches!(tool.parse(), Ok(Tool::RunAgent | Tool::RunFlow))
}

/// The extension can be left out. The first folder wins.
fn read_note(folders: &[PathBuf], name: &str) -> Result<String, String> {
    let inside = Path::new(name)
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !inside {
        return Err(format!("\"{name}\" is not the name of a note"));
    }
    let mut files = folders
        .iter()
        .flat_map(|folder| [folder.join(name), folder.join(format!("{name}.md"))]);
    files
        .find_map(|file| fs::read_to_string(file).ok())
        .ok_or_else(|| format!("there is no note \"{name}\" in {}", folders[0].display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness(files: &[(&str, &str)]) -> (tempfile::TempDir, Harness) {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::init(dir.path(), None).unwrap();
        for (name, text) in files {
            let path = project.folder().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let project = Project::open(project.root(), None).unwrap();
        (dir, Harness::new(project))
    }

    #[tokio::test]
    async fn steps_share_tools_and_knowledge() {
        let (_dir, harness) = harness(&[
            (
                "agents/a/agent.toml",
                "description = \"A\"\ntools = [\"search\"]\nknowledge = [\"dates\"]\n",
            ),
            ("agents/a/1-one.md", "One."),
            (
                "agents/a/2-two.md",
                "+++\nmodel = \"cursor/fast\"\ntools = [\"edit\", \"search\"]\n+++\nTwo.",
            ),
            ("knowledge/dates.md", "Use UTC.\n"),
            (
                "staffetta.toml",
                "[systems.claude]\ntype = \"claude-code\"\ncommand = \"no-such-cli\"\n\
                 [systems.cursor]\ntype = \"cursor-agent\"\ncommand = \"no-such-cli\"\n\
                 [defaults]\nsystem = \"claude\"\n",
            ),
        ]);
        let steps = harness.agent_steps("a").await.unwrap();
        let note = "\n\n<note name=\"dates\">\nUse UTC.\n</note>";
        assert_eq!(steps[0].system, "claude");
        assert_eq!(steps[0].instructions, Some(format!("One.{note}")));
        assert_eq!(steps[1].system, "cursor");
        assert_eq!(steps[1].model.as_deref(), Some("fast"));
        assert_eq!(steps[1].instructions, Some(format!("Two.{note}")));
        assert_eq!(steps[1].tools, ["edit", "search"]);
    }

    #[tokio::test]
    async fn missing_notes_are_a_problem() {
        let (_dir, harness) = harness(&[
            (
                "agents/a/agent.toml",
                "description = \"A\"\nknowledge = [\"nope\", \"../staffetta.toml\"]\n",
            ),
            ("agents/a/1-one.md", "One."),
        ]);
        let problems = harness.agent_steps("a").await.unwrap_err();
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[tokio::test]
    async fn a_run_with_problems_does_not_start() {
        let (dir, harness) = harness(&[]);
        let step = |system: &str| Step {
            name: "1-a".to_owned(),
            system: system.to_owned(),
            model: None,
            options: BTreeMap::new(),
            instructions: None,
            tools: Vec::new(),
            instead: None,
            score: None,
        };
        assert_eq!(harness.check(&[step("claude")]).await, Findings::default());
        let info = RunInfo {
            agent: None,
            flow: None,
            parent: None,
            request: "x".to_owned(),
            steps: vec![step("claude"), step("other")],
        };
        let error = harness.launch(info).await.err().unwrap().to_string();
        assert!(error.contains("no system is called \"other\""), "{error}");
        assert!(!dir.path().join(".staffetta/runs").exists());
    }
}
