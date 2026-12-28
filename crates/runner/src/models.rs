//! Which model a prompt runs on, and whether it has been evaluated there.
//!
//! A prompt lists the models it was made for. Who uses it may have none of
//! them, so there is always a way to run it on something else, and it is
//! always said.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use staffetta_core::agent::{Agent, ModelChoice, ModelUse, Problems, Prompt};
use staffetta_core::catalog::{Catalog, DEFAULT_MODEL};

use crate::{Harness, Step};

/// How a prompt did in its last eval on one model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Score {
    pub passed: usize,
    pub total: usize,
}

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.passed, self.total)
    }
}

/// Such as "evaluated 3/4".
pub fn describe_score(score: Option<Score>) -> String {
    score.map_or("not evaluated".to_owned(), |score| {
        format!("evaluated {score}")
    })
}

/// One prompt with one text on one model. Changing any of them means that the
/// eval says nothing any more.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Tried {
    prompt: String,
    /// Fingerprint of the text, notes included, and of the tools.
    instructions: String,
    model: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    tried: Tried,
    #[serde(flatten)]
    score: Score,
}

/// For each prompt of an agent, its models, best first, and how they did.
pub type Scores = Vec<Vec<(ModelUse, Option<Score>)>>;

type Records = BTreeMap<Tried, Score>;

/// The model chosen for a prompt.
struct Chosen {
    model: ModelUse,
    /// Why it is none of those the prompt lists.
    instead: Option<String>,
}

impl Step {
    fn tried(&self, catalog: &Catalog) -> Tried {
        let mut hash = Sha256::new();
        hash.update(self.instructions.as_deref().unwrap_or_default());
        for tool in &self.tools {
            hash.update([0]);
            hash.update(tool);
        }
        let hash = hash.finalize();
        Tried {
            prompt: self.name.clone(),
            instructions: hash[..8].iter().map(|b| format!("{b:02x}")).collect(),
            model: precise_name(catalog, self),
        }
    }
}

/// Short names such as "opus" move to newer models, so the precise one is
/// used if the system tells. Options left at their default do not count.
fn precise_name(catalog: &Catalog, step: &Step) -> String {
    let id = step.model.as_deref().unwrap_or(DEFAULT_MODEL);
    let known = catalog.known(&step.system, id);
    let options = known
        .and_then(|model| model.options.as_deref())
        .unwrap_or_default();
    let is_default = |name: &str, value: &str| {
        let option = options.iter().find(|option| option.id == name);
        option.is_some_and(|option| option.default.as_deref() == Some(value))
    };
    let precise = known.and_then(|model| model.full_name.as_deref());
    ModelUse {
        choice: ModelChoice {
            system: step.system.clone(),
            model: Some(precise.unwrap_or(id).to_owned()),
        },
        options: step
            .options
            .iter()
            .filter(|(name, value)| !is_default(name, value))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    }
    .to_string()
}

impl Harness {
    /// Kept apart from the results so that it can be committed: whoever gets
    /// the agent knows where it was tried.
    fn records_file(&self, agent: &str) -> PathBuf {
        self.project.evals_folder(agent).join("evaluated.json")
    }

    /// A missing or broken file means that nothing was evaluated.
    fn records(&self, agent: &str) -> Records {
        let records: Vec<Record> = fs::read(self.records_file(agent))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let records = records.into_iter();
        records.map(|record| (record.tried, record.score)).collect()
    }

    /// Remembers how the steps of an agent did together.
    pub(crate) async fn record(&self, agent: &str, scores: &[(&[Step], Score)]) -> io::Result<()> {
        if scores.is_empty() {
            return Ok(());
        }
        let mut records = self.records(agent);
        let catalog = self.catalog.lock().await;
        for (steps, score) in scores {
            for step in *steps {
                records.insert(step.tried(&catalog), *score);
            }
        }
        let records = records.into_iter();
        let records: Vec<_> = records
            .map(|(tried, score)| Record { tried, score })
            .collect();
        let file = self.records_file(agent);
        let new = file.with_extension("json.new");
        let mut text = serde_json::to_vec_pretty(&records)?;
        text.push(b'\n');
        fs::write(&new, text)?;
        fs::rename(new, file)
    }

    /// The models of each prompt of an agent, best first, with how they did.
    /// Asks nothing to any system.
    pub fn scores(&self, agent: &Agent) -> Result<Scores, Problems> {
        // Read again, because the shared one may be busy asking.
        let catalog = Catalog::open(&self.project.cache_folder());
        let records = self.records(&agent.name);
        let drafts = self.drafts(agent)?.into_iter().zip(&agent.prompts);
        let scores = drafts.map(|(draft, prompt)| {
            let models = self.wanted(prompt).into_iter();
            let scored = models.map(|model| {
                let score = records.get(&draft.on(&model).tried(&catalog));
                (model, score.copied())
            });
            scored.collect()
        });
        Ok(scores.collect())
    }

    /// The models of a prompt, or the default one.
    fn wanted(&self, prompt: &Prompt) -> Vec<ModelUse> {
        if !prompt.models.is_empty() {
            return prompt.models.clone();
        }
        let default = self.project.config().default_system();
        default.map(default_of).into_iter().collect()
    }

    /// Turns the prompts of an agent into steps, adding what they share and
    /// choosing a model that the user has.
    pub async fn steps(&self, agent: &Agent) -> Result<Vec<Step>, Problems> {
        let drafts = self.drafts(agent)?;
        let records = self.records(&agent.name);
        let mut catalog = self.catalog.lock().await;
        let mut problems = Vec::new();
        let mut steps = Vec::new();
        for (draft, prompt) in drafts.into_iter().zip(&agent.prompts) {
            match self.choose(prompt, &mut catalog).await {
                Ok(Chosen { model, instead }) => {
                    let mut step = draft.on(&model);
                    step.instead = instead;
                    step.score = records.get(&step.tried(&catalog)).copied();
                    steps.push(step);
                }
                Err(problem) => problems.push(format!("{}: {problem}", prompt.name)),
            }
        }
        if problems.is_empty() {
            Ok(steps)
        } else {
            Err(problems)
        }
    }

    /// The first model of a prompt that can be used, or else the default of
    /// the first system that answers.
    async fn choose(&self, prompt: &Prompt, catalog: &mut Catalog) -> Result<Chosen, String> {
        let wanted = self.wanted(prompt);
        let Some(first) = wanted.first() else {
            return Err("no model is given and there is no defaults.system".to_owned());
        };
        let mut reasons: Vec<String> = Vec::new();
        for model in &wanted {
            // A system that nobody declared is a mistake, not a matter of plans.
            self.adapter(&model.choice.system)?;
            match self.offers(catalog, model).await {
                Ok(()) => {
                    return Ok(Chosen {
                        model: model.clone(),
                        instead: None,
                    });
                }
                Err(reason) if reasons.contains(&reason) => {}
                Err(reason) => reasons.push(reason),
            }
        }
        let mut systems: Vec<_> = wanted.iter().map(|m| m.choice.system.as_str()).collect();
        systems.extend(self.project.config().default_system());
        systems.extend(self.project.config().systems.keys().map(String::as_str));
        for system in systems {
            let model = default_of(system);
            if self.offers(catalog, &model).await.is_ok() {
                return Ok(Chosen {
                    model,
                    instead: Some(reasons.join("; ")),
                });
            }
        }
        // Nothing answers: trying the right one gives the best explanation.
        Ok(Chosen {
            model: first.clone(),
            instead: None,
        })
    }

    /// Whether the user can use a model now. Options are not looked at: a
    /// wrong one is a mistake to correct.
    async fn offers(&self, catalog: &mut Catalog, model: &ModelUse) -> Result<(), String> {
        let ModelChoice { system, model } = &model.choice;
        let adapter = self.adapter(system)?;
        let source = self.source(system, adapter.as_ref())?;
        let one_line = |error: String| error.lines().next().unwrap_or_default().to_owned();
        catalog
            .models(source)
            .await
            .map_err(|error| one_line(error.to_string()))?;
        let checked = catalog
            .check(source, model.as_deref(), &BTreeMap::new())
            .await;
        checked.map_err(|error| one_line(error.to_string()))
    }
}

fn default_of(system: &str) -> ModelUse {
    ModelUse {
        choice: ModelChoice {
            system: system.to_owned(),
            model: None,
        },
        options: BTreeMap::new(),
    }
}

/// What to say when a step runs on a model that its prompt does not list.
pub(crate) fn notice(agent: Option<&str>, step: &Step) -> Option<String> {
    let reason = step.instead.as_ref()?;
    let agent = agent?;
    let mut text = format!(
        "{agent} {} runs on {}, {}: {reason}",
        step.name,
        step.model_name(),
        describe_score(step.score)
    );
    if step.score.is_none() {
        text.push_str(&format!(
            "\nTo evaluate it there: staffetta eval {agent} now"
        ));
    }
    Some(text)
}
