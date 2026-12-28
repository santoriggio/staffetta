//! Which models each system offers, and with which options.
//!
//! Nothing here is written by hand: every list comes from a CLI, for the
//! user's own account. The last answers are kept in `.staffetta/cache/`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::adapter::{Adapter, AdapterError, Place};
use crate::process::fingerprint;
use crate::project::System;

/// Accounts gain and lose models without the CLI changing.
const MAX_AGE: SignedDuration = SignedDuration::from_hours(24);

/// How similar a name must be to be suggested, from 0 to 1.
const SIMILAR: f64 = 0.8;

/// The model to look at when a prompt names none. Every system so far has it.
pub const DEFAULT_MODEL: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    /// What goes in a prompt after the system's name.
    pub id: String,
    pub name: String,
    /// The precise model behind a short name, if the system tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_name: Option<String>,
    /// `None` until the system has been asked for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ModelOption>>,
}

/// Something that can be chosen for a model, such as effort or context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub values: Vec<OptionValue>,
    /// `None` if the system does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionValue {
    pub value: String,
    pub name: String,
}

impl OptionValue {
    pub fn unnamed(value: &str) -> Self {
        Self {
            value: value.to_owned(),
            name: value.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Listing {
    asked_at: Timestamp,
    /// Of the CLI that answered.
    cli: Option<String>,
    models: Vec<Model>,
}

/// Why a model or an option cannot be used.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Mismatch {
    #[error("{system} does not offer the model \"{model}\"{}\nSee `staffetta models {system}`", suggest(.similar))]
    Model {
        system: String,
        model: String,
        similar: Vec<String>,
    },
    #[error("{model} has no option \"{option}\" (it has: {known})")]
    Option {
        model: String,
        option: String,
        known: String,
    },
    #[error("{model} does not accept {option} \"{value}\" (it accepts: {known})")]
    Value {
        model: String,
        option: String,
        value: String,
        known: String,
    },
}

fn suggest(similar: &[String]) -> String {
    if similar.is_empty() {
        return String::new();
    }
    format!(". Did you mean {}?", similar.join(" or "))
}

#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// The choice is wrong.
    #[error(transparent)]
    Mismatch(#[from] Mismatch),
    /// The system cannot tell whether it is wrong.
    #[error(transparent)]
    Unknown(#[from] AdapterError),
}

/// A declared system together with what is needed to ask it.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub name: &'a str,
    pub system: &'a System,
    pub adapter: &'a dyn Adapter,
    pub cwd: &'a Path,
}

/// The models of every system, asked when needed and remembered.
#[derive(Debug)]
pub struct Catalog {
    folder: PathBuf,
    listings: BTreeMap<String, Listing>,
}

impl Catalog {
    /// A missing or unreadable cache is an empty one: it can always be rebuilt.
    pub fn open(cache_folder: &Path) -> Self {
        let listings = fs::read(cache_folder.join("models.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            folder: cache_folder.to_owned(),
            listings,
        }
    }

    /// Forgets a system, so that it is asked again.
    pub fn forget(&mut self, name: &str) {
        self.listings.remove(name);
    }

    pub async fn models(&mut self, source: Source<'_>) -> Result<&[Model], AdapterError> {
        let cli = fingerprint(&source.system.command, source.cwd);
        let fresh = self.listings.get(source.name).is_some_and(|listing| {
            listing.cli == cli && Timestamp::now().duration_since(listing.asked_at) < MAX_AGE
        });
        if !fresh {
            let scratch = Scratch::new(&self.folder)?;
            let models = source.adapter.models(scratch.place(source)).await?;
            let listing = Listing {
                asked_at: Timestamp::now(),
                cli,
                models,
            };
            self.listings.insert(source.name.to_owned(), listing);
            self.save()?;
        }
        Ok(&self.listings[source.name].models)
    }

    /// What is remembered of a model, without asking.
    pub fn known(&self, system: &str, id: &str) -> Option<&Model> {
        let models = &self.listings.get(system)?.models;
        models.iter().find(|model| model.id == id)
    }

    /// One model with its options, or `None` if the system does not list it.
    pub async fn model(
        &mut self,
        source: Source<'_>,
        id: &str,
    ) -> Result<Option<&Model>, AdapterError> {
        let models = self.models(source).await?;
        let Some(at) = models.iter().position(|m| m.id == id).or_else(|| {
            models
                .iter()
                .position(|m| m.full_name.as_deref() == Some(id))
        }) else {
            return Ok(None);
        };
        if models[at].options.is_none() {
            let id = models[at].id.clone();
            let scratch = Scratch::new(&self.folder)?;
            let options = source.adapter.options(scratch.place(source), &id).await?;
            self.listing(source.name).models[at].options = Some(options);
            self.save()?;
        }
        Ok(Some(&self.listings[source.name].models[at]))
    }

    /// Checks a choice before a run, so that no CLI can quietly change it.
    pub async fn check(
        &mut self,
        source: Source<'_>,
        model: Option<&str>,
        options: &BTreeMap<String, String>,
    ) -> Result<(), CheckError> {
        let id = match model {
            Some(id) if source.system.extra_models.iter().any(|extra| extra == id) => return Ok(()),
            Some(id) => id,
            None if options.is_empty() => return Ok(()),
            None => DEFAULT_MODEL,
        };
        if let Some(found) = self.model(source, id).await? {
            return Ok(check_options(found, options)?);
        }
        if model.is_none() {
            // Nothing says which model it would be, so the CLI decides.
            return Ok(());
        }
        Err(Mismatch::Model {
            system: source.name.to_owned(),
            model: id.to_owned(),
            similar: similar(id, self.models(source).await?),
        }
        .into())
    }

    fn listing(&mut self, name: &str) -> &mut Listing {
        self.listings.get_mut(name).expect("the system was asked")
    }

    fn save(&self) -> io::Result<()> {
        // Another Staffetta may be reading, so the file is replaced whole.
        let path = self.folder.join("models.json");
        let new = self
            .folder
            .join(format!("models.json.{}", std::process::id()));
        fs::write(&new, serde_json::to_vec_pretty(&self.listings)?)?;
        fs::rename(new, path)
    }
}

/// A folder for one question, removed at the end. Each process has its own.
struct Scratch(PathBuf);

impl Scratch {
    fn new(cache_folder: &Path) -> io::Result<Self> {
        let folder = cache_folder.join(format!("ask-{}", std::process::id()));
        fs::create_dir_all(&folder)?;
        Ok(Self(folder))
    }

    fn place<'a>(&'a self, source: Source<'a>) -> Place<'a> {
        Place {
            cwd: source.cwd,
            scratch: &self.0,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_options(model: &Model, chosen: &BTreeMap<String, String>) -> Result<(), Mismatch> {
    let known = model.options.as_deref().unwrap_or_default();
    for (id, value) in chosen {
        let Some(option) = known.iter().find(|option| option.id == *id) else {
            return Err(Mismatch::Option {
                model: model.id.clone(),
                option: id.clone(),
                known: match known {
                    [] => "none".to_owned(),
                    known => join(known.iter().map(|option| &option.id)),
                },
            });
        };
        if !option.values.iter().any(|known| known.value == *value) {
            return Err(Mismatch::Value {
                model: model.id.clone(),
                option: id.clone(),
                value: value.clone(),
                known: join(option.values.iter().map(|known| &known.value)),
            });
        }
    }
    Ok(())
}

fn join<'a>(names: impl Iterator<Item = &'a String>) -> String {
    names.cloned().collect::<Vec<_>>().join(", ")
}

fn similar(wanted: &str, models: &[Model]) -> Vec<String> {
    let mut scored: Vec<_> = models
        .iter()
        .map(|model| (strsim::jaro_winkler(wanted, &model.id), &model.id))
        .filter(|(score, _)| *score >= SIMILAR)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored
        .into_iter()
        .take(3)
        .map(|(_, id)| id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::adapter::{Answer, RunRequest, Session};
    use crate::project::SystemKind;

    /// Lists two models and counts how often it is asked.
    #[derive(Default)]
    struct Fake {
        models: AtomicUsize,
        options: AtomicUsize,
        broken: bool,
    }

    impl Fake {
        fn asked(&self) -> (usize, usize) {
            (
                self.models.load(Ordering::Relaxed),
                self.options.load(Ordering::Relaxed),
            )
        }
    }

    impl Adapter for Fake {
        fn start(&self, _: RunRequest) -> Result<Session, AdapterError> {
            unreachable!("the catalog runs no prompt")
        }

        fn models<'a>(&'a self, _: Place<'a>) -> Answer<'a, Vec<Model>> {
            self.models.fetch_add(1, Ordering::Relaxed);
            let model = |id: &str, full_name: Option<&str>| Model {
                id: id.to_owned(),
                name: id.to_uppercase(),
                full_name: full_name.map(str::to_owned),
                options: None,
            };
            let answer = if self.broken {
                Err(AdapterError::NoAnswer {
                    system: "Fake",
                    reason: "not signed in".to_owned(),
                })
            } else {
                Ok(vec![
                    model("opus", Some("vendor-opus-9")),
                    model("plain", None),
                ])
            };
            Box::pin(async { answer })
        }

        fn options<'a>(&'a self, _: Place<'a>, model: &'a str) -> Answer<'a, Vec<ModelOption>> {
            self.options.fetch_add(1, Ordering::Relaxed);
            let effort = ModelOption {
                id: "effort".to_owned(),
                name: "Effort".to_owned(),
                values: ["low", "high"].map(OptionValue::unnamed).to_vec(),
                default: Some("high".to_owned()),
            };
            Box::pin(async move {
                Ok(if model == "opus" {
                    vec![effort]
                } else {
                    vec![]
                })
            })
        }
    }

    struct Setup {
        dir: tempfile::TempDir,
        system: System,
        fake: Fake,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cli = dir
                .path()
                .join(if cfg!(windows) { "cli.exe" } else { "cli" });
            // Any executable file will do: only its fingerprint is read.
            fs::copy(std::env::current_exe().unwrap(), &cli).unwrap();
            Self {
                system: System {
                    kind: SystemKind::ClaudeCode,
                    command: cli.to_str().unwrap().to_owned(),
                    keep_env: Vec::new(),
                    extra_models: vec!["secret".to_owned()],
                },
                dir,
                fake: Fake::default(),
            }
        }

        fn source(&self) -> Source<'_> {
            Source {
                name: "fake",
                system: &self.system,
                adapter: &self.fake,
                cwd: self.dir.path(),
            }
        }

        fn catalog(&self) -> Catalog {
            Catalog::open(&self.dir.path().join("cache"))
        }

        async fn check(&self, model: &str, options: &[(&str, &str)]) -> Result<(), CheckError> {
            let options = options
                .iter()
                .map(|(id, value)| ((*id).to_owned(), (*value).to_owned()))
                .collect();
            self.catalog()
                .check(self.source(), Some(model), &options)
                .await
        }
    }

    #[tokio::test]
    async fn answers_are_remembered_across_restarts() {
        let setup = Setup::new();
        for _ in 0..2 {
            let mut catalog = setup.catalog();
            let model = catalog.model(setup.source(), "opus").await.unwrap();
            assert_eq!(model.unwrap().options.as_ref().unwrap()[0].id, "effort");
        }
        assert_eq!(setup.fake.asked(), (1, 1));
        let mut catalog = setup.catalog();
        catalog.forget("fake");
        catalog.models(setup.source()).await.unwrap();
        assert_eq!(setup.fake.asked(), (2, 1));
    }

    #[tokio::test]
    async fn an_updated_cli_is_asked_again() {
        let setup = Setup::new();
        setup.catalog().models(setup.source()).await.unwrap();
        fs::write(&setup.system.command, "a new version").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&setup.system.command, PermissionsExt::from_mode(0o755)).unwrap();
        }
        setup.catalog().models(setup.source()).await.unwrap();
        assert_eq!(setup.fake.asked().0, 2);
    }

    #[tokio::test]
    async fn a_broken_cache_is_rebuilt() {
        let setup = Setup::new();
        fs::create_dir(setup.dir.path().join("cache")).unwrap();
        fs::write(setup.dir.path().join("cache/models.json"), "{").unwrap();
        assert_eq!(
            setup.catalog().models(setup.source()).await.unwrap().len(),
            2
        );
    }

    #[tokio::test]
    async fn valid_choices_pass() {
        let setup = Setup::new();
        setup.check("opus", &[("effort", "low")]).await.unwrap();
        setup.check("vendor-opus-9", &[]).await.unwrap();
        setup.check("plain", &[]).await.unwrap();
        setup.check("secret", &[("anything", "x")]).await.unwrap();
    }

    #[tokio::test]
    async fn wrong_choices_explain_what_is_possible() {
        let setup = Setup::new();
        for (model, options, expected) in [
            ("opsu", &[][..], "Did you mean opus?"),
            ("plain", &[("effort", "low")][..], "it has: none"),
            ("opus", &[("context", "1m")][..], "it has: effort"),
            ("opus", &[("effort", "max")][..], "it accepts: low, high"),
        ] {
            let error = setup.check(model, options).await.unwrap_err();
            assert!(matches!(error, CheckError::Mismatch(_)));
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn a_silent_system_is_not_a_wrong_choice() {
        let mut setup = Setup::new();
        setup.fake.broken = true;
        let error = setup.check("opus", &[]).await.unwrap_err();
        assert!(matches!(error, CheckError::Unknown(_)));
    }
}
