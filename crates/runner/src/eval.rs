//! Trying versions of an agent on the same cases.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use staffetta_core::adapter::{Event, Outcome, Usage};
use staffetta_core::agent::{ModelChoice, Problems};
use staffetta_core::eval::{self, Case};
use staffetta_core::project::list_files;
use staffetta_core::{runlog, version};
use staffetta_tools::Tool;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::{Findings, Harness, RunInfo, Score, Step, Update, starts_others};

/// How many runs go at the same time, if they cannot disturb each other.
const TOGETHER: usize = 3;

/// What to try: a version of the agent, possibly with another model or other
/// options for all of its prompts. Written `v3`, `claude/opus`, `effort=low`,
/// or several of them joined by `+`. Without a version it is the agent as it
/// is now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Variant {
    pub version: Option<u32>,
    pub model: Option<ModelChoice>,
    pub options: BTreeMap<String, String>,
}

impl FromStr for Variant {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut variant = Self::default();
        for part in text.split('+') {
            let version = part
                .strip_prefix('v')
                .and_then(|number| number.parse().ok());
            if version.is_some() {
                variant.version = version;
            } else if let Some((name, value)) = part.split_once('=') {
                variant.options.insert(name.to_owned(), value.to_owned());
            } else if part.contains('/') {
                variant.model = Some(part.parse()?);
            } else if part != "now" {
                return Err(format!(
                    "\"{part}\" is not a version (v3), a model (claude/opus), an option \
                     (effort=low) or \"now\""
                ));
            }
        }
        Ok(variant)
    }
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.version {
            Some(number) => write!(f, "v{number}")?,
            None => f.write_str("now")?,
        }
        if let Some(model) = &self.model {
            write!(f, "+{model}")?;
        }
        self.options
            .iter()
            .try_for_each(|(name, value)| write!(f, "+{name}={value}"))
    }
}

/// An eval that is ready to run.
#[derive(Debug)]
pub struct EvalPlan {
    pub agent: String,
    pub cases: Vec<Case>,
    /// Every one has a version, so results can always be traced back.
    pub variants: Vec<(Variant, Vec<Step>)>,
    /// How many times each case runs.
    pub times: usize,
    pub warnings: Vec<String>,
    /// Whether some tool could change the project.
    pub can_write: bool,
    /// Whether no case was left out.
    every_case: bool,
}

impl EvalPlan {
    /// How many times a model is started.
    pub fn calls(&self) -> usize {
        let prompts: usize = self.variants.iter().map(|(_, steps)| steps.len()).sum();
        prompts * self.cases.len() * self.times
    }
}

/// How one run of one case went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    pub case: String,
    pub variant: String,
    /// `None` if it could not start.
    pub run: Option<String>,
    /// What was wrong. Empty if it passed.
    pub wrong: Vec<String>,
    pub seconds: f64,
    pub usage: Usage,
}

impl Cell {
    pub fn passed(&self) -> bool {
        self.wrong.is_empty()
    }
}

/// The file kept in `.staffetta/evals/<agent>/results/`.
#[derive(Serialize)]
struct Results<'a> {
    agent: &'a str,
    variants: Vec<String>,
    times: usize,
    cells: &'a [Cell],
}

/// An eval in progress. Dropping it stops it.
#[derive(Debug)]
pub struct Evaluation {
    cells: mpsc::Receiver<Result<Cell, String>>,
}

impl Evaluation {
    /// The next result, in no order, or `None` at the end. An error means that
    /// the results could not be written.
    pub async fn next(&mut self) -> Option<Result<Cell, String>> {
        self.cells.recv().await
    }
}

impl Harness {
    pub fn cases(&self, agent: &str) -> std::io::Result<Vec<String>> {
        list_files(&self.project.evals_folder(agent))
    }

    /// Prepares an eval without running any model. The agent as it is now is
    /// saved as a version, if it is not one already. No variants stand for the
    /// last two versions, and no cases for all of them.
    pub async fn plan_eval(
        &self,
        agent: &str,
        mut variants: Vec<Variant>,
        cases: Vec<String>,
        times: usize,
    ) -> Result<EvalPlan, Problems> {
        let one = |problem: String| vec![problem];
        let (now, _) = version::save(&self.project, agent).map_err(one)?;
        if variants.is_empty() {
            let known = version::list(&self.project, agent).map_err(|e| one(e.to_string()))?;
            let last = &known[known.len().saturating_sub(2)..];
            variants.extend(last.iter().map(|number| Variant {
                version: Some(*number),
                ..Variant::default()
            }));
        }
        let folder = self.project.evals_folder(agent);
        let every_case = cases.is_empty();
        let names = if every_case {
            self.cases(agent).map_err(|e| one(e.to_string()))?
        } else {
            cases
        };
        if names.is_empty() {
            return Err(one(format!(
                "{agent} has no cases yet: write one in {}, such as dates.toml",
                folder.display()
            )));
        }
        let mut problems = Vec::new();
        let mut warnings = Vec::new();
        let mut cases = Vec::new();
        for name in names {
            match eval::load(&folder, &name) {
                Ok(case) => cases.push(case),
                Err(found) => problems.push(format!("case {name}: {}", found.join("\n"))),
            }
        }
        let mut ready: Vec<(Variant, Vec<Step>)> = Vec::new();
        for mut variant in variants {
            variant.version.get_or_insert(now);
            if ready.iter().any(|(known, _)| *known == variant) {
                continue;
            }
            let steps = match version::load(&self.project, agent, variant.version) {
                Ok(agent) => self.steps(&agent).await,
                Err(problems) => Err(problems),
            };
            let mut steps = match steps {
                Ok(steps) => steps,
                Err(found) => {
                    problems.push(format!("{variant}: {}", found.join("\n")));
                    continue;
                }
            };
            for step in &mut steps {
                if let Some(ModelChoice { system, model }) = &variant.model {
                    system.clone_into(&mut step.system);
                    step.model.clone_from(model);
                    // They belong to the model it had.
                    step.options.clear();
                    step.instead = None;
                }
                step.options.extend(variant.options.clone());
                if let Some(reason) = &step.instead {
                    let (name, model) = (&step.name, step.model_name());
                    warnings.push(format!("{variant}: {name} runs on {model}: {reason}"));
                }
            }
            let found: Findings = self.check(&steps).await;
            let named = |text: String| format!("{variant}: {text}");
            problems.extend(found.problems.into_iter().map(named));
            warnings.extend(found.warnings.into_iter().map(named));
            ready.push((variant, steps));
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let mut tools = ready
            .iter()
            .flat_map(|(_, steps)| steps)
            .flat_map(|s| &s.tools);
        let can_write = tools.any(|tool| self.can_write(tool));
        Ok(EvalPlan {
            agent: agent.to_owned(),
            cases,
            variants: ready,
            times: times.max(1),
            warnings,
            can_write,
            every_case,
        })
    }

    fn can_write(&self, tool: &str) -> bool {
        match tool.parse::<Tool>() {
            Ok(_) => starts_others(tool),
            // The CLI's own tools are not ours to judge.
            Err(_) => !self.user_tool(tool).is_ok_and(|tool| tool.read_only),
        }
    }

    /// Runs an eval. Nobody is asked anything: what needs a permission is
    /// denied. Must be called inside a Tokio runtime.
    pub fn run_eval(&self, plan: EvalPlan) -> Evaluation {
        let (sender, cells) = mpsc::channel(16);
        let harness = self.clone();
        tokio::spawn(async move {
            let together = if plan.can_write { 1 } else { TOGETHER };
            let turns = Arc::new(Semaphore::new(together));
            let mut runs = JoinSet::new();
            for _ in 0..plan.times {
                for case in &plan.cases {
                    for (variant, steps) in &plan.variants {
                        let info = RunInfo {
                            agent: Some(plan.agent.clone()),
                            flow: None,
                            parent: None,
                            request: case.request.clone(),
                            steps: steps.clone(),
                        };
                        let (harness, turns) = (harness.clone(), turns.clone());
                        let (case, variant) = (case.clone(), variant.to_string());
                        runs.spawn(async move {
                            let _turn = turns.acquire_owned().await;
                            harness.try_case(&case, variant, info).await
                        });
                    }
                }
            }
            let mut done = Vec::new();
            loop {
                let cell = tokio::select! {
                    // Nobody is watching: leaving stops what is running.
                    () = sender.closed() => return,
                    cell = runs.join_next() => match cell {
                        Some(cell) => cell,
                        None => break,
                    },
                };
                let cell = cell.map_err(|error| error.to_string());
                done.extend(cell.clone().ok());
                let _ = sender.send(cell).await;
            }
            if let Err(error) = harness.write_results(&plan, &done).await {
                let error = format!("cannot write the results: {error}");
                let _ = sender.send(Err(error)).await;
            }
        });
        Evaluation { cells }
    }

    async fn try_case(&self, case: &Case, variant: String, info: RunInfo) -> Cell {
        let start = Instant::now();
        let mut cell = Cell {
            case: case.name.clone(),
            variant,
            run: None,
            wrong: Vec::new(),
            seconds: 0.0,
            usage: Usage::default(),
        };
        let mut live = match self.launch(info).await {
            Ok(live) => live,
            Err(error) => {
                cell.wrong.push(error.to_string());
                return cell;
            }
        };
        cell.run = Some(live.id().to_owned());
        let mut outcome = Outcome::Stopped;
        while let Some(update) = live.next().await {
            match update {
                Update::Event { run, event, .. } => match event {
                    Event::PermissionRequested { id, .. } | Event::QuestionAsked { id, .. } => {
                        live.answer(&run, &id, false);
                    }
                    Event::Finished {
                        outcome: Outcome::Done { usage, .. },
                    } => add(&mut cell.usage, &usage),
                    _ => {}
                },
                Update::Ended { run, outcome: last } if run == live.id() => outcome = last,
                _ => {}
            }
        }
        // Without the time that the checks take.
        cell.seconds = start.elapsed().as_secs_f64();
        cell.wrong = match outcome {
            Outcome::Done { text, .. } => case.judge(&text, self.project.root()).await,
            Outcome::Failed { error } => vec![error],
            Outcome::Stopped => vec!["it was stopped".to_owned()],
        };
        cell
    }

    async fn write_results(&self, plan: &EvalPlan, cells: &[Cell]) -> std::io::Result<()> {
        let folder = self.project.evals_folder(&plan.agent).join("results");
        fs::create_dir_all(&folder)?;
        let results = Results {
            agent: &plan.agent,
            variants: plan.variants.iter().map(|(v, _)| v.to_string()).collect(),
            times: plan.times,
            cells,
        };
        let file = folder.join(format!("{}.json", runlog::new_id()));
        fs::write(file, serde_json::to_vec_pretty(&results)?)?;
        if !plan.every_case {
            // A part says little of the whole.
            return Ok(());
        }
        let mut scores = Vec::new();
        for (variant, steps) in &plan.variants {
            let name = variant.to_string();
            let cells = cells.iter().filter(|cell| cell.variant == name);
            let score = Score {
                passed: cells.clone().filter(|cell| cell.passed()).count(),
                total: cells.clone().count(),
            };
            // Nothing was tried if it could not start.
            if score.total > 0 && cells.into_iter().all(|cell| cell.run.is_some()) {
                scores.push((&steps[..], score));
            }
        }
        self.record(&plan.agent, &scores).await
    }
}

/// Seconds and tokens of all the runs of a variant.
pub fn totals(cells: &[Cell], variant: &str) -> (f64, Usage) {
    let mut seconds = 0.0;
    let mut usage = Usage::default();
    for cell in cells.iter().filter(|cell| cell.variant == variant) {
        seconds += cell.seconds;
        add(&mut usage, &cell.usage);
    }
    (seconds, usage)
}

/// Adds up what each prompt used. What a system does not say stays unknown.
fn add(total: &mut Usage, more: &Usage) {
    fn sum<T: std::ops::Add<Output = T> + Copy>(total: &mut Option<T>, more: Option<T>) {
        if let Some(more) = more {
            *total = Some(total.map_or(more, |total| total + more));
        }
    }
    sum(&mut total.input_tokens, more.input_tokens);
    sum(&mut total.cached_input_tokens, more.cached_input_tokens);
    sum(&mut total.output_tokens, more.output_tokens);
    sum(&mut total.estimated_cost_usd, more.estimated_cost_usd);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_are_written_as_they_are_read() {
        for text in ["now", "v3", "v3+claude/opus+effort=low", "now+cursor/auto"] {
            assert_eq!(text.parse::<Variant>().unwrap().to_string(), text);
        }
        let model: Variant = "claude/opus".parse().unwrap();
        assert_eq!(model.to_string(), "now+claude/opus");
        assert!("best".parse::<Variant>().is_err());
    }
}
