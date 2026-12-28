//! Choosing the model of one prompt, from the lists of every system.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use staffetta_core::agent::{Agent, ModelChoice};
use staffetta_core::catalog::{Model, ModelOption};

use crate::input::Input;

/// Asking for the options of a model takes a moment, so it waits until the
/// selection has stopped on it.
const PAUSE: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub enum Loaded<T> {
    Loading,
    Ready(T),
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Close,
    Options(ModelChoice),
    Save {
        agent: String,
        prompt: String,
        choice: ModelChoice,
        options: BTreeMap<String, String>,
    },
}

#[derive(Debug)]
pub struct Picker {
    agent: Agent,
    prompt: usize,
    /// In the order they are declared.
    systems: Vec<(String, Loaded<Vec<Model>>)>,
    pub filter: Input,
    /// Position among the models that match the filter.
    selected: usize,
    options: HashMap<(String, String), Loaded<Vec<ModelOption>>>,
    /// Options that differ from the defaults, for the selected model.
    chosen: BTreeMap<String, String>,
    /// The option being changed. `None` while choosing the model.
    option: Option<usize>,
    selected_at: Instant,
}

impl Picker {
    pub fn new(agent: Agent, prompt: usize, systems: &[String]) -> Self {
        let mut picker = Self {
            agent,
            prompt,
            systems: systems
                .iter()
                .map(|name| (name.clone(), Loaded::Loading))
                .collect(),
            filter: Input::default(),
            selected: 0,
            options: HashMap::new(),
            chosen: BTreeMap::new(),
            option: None,
            selected_at: Instant::now(),
        };
        picker.go_to_current();
        picker
    }

    pub fn title(&self) -> String {
        let prompt = &self.agent.prompts[self.prompt].name;
        format!("Model for {} · prompt {prompt}", self.agent.name)
    }

    pub fn has_more_prompts(&self) -> bool {
        self.agent.prompts.len() > 1
    }

    pub fn systems(&self) -> &[(String, Loaded<Vec<Model>>)] {
        &self.systems
    }

    pub fn option(&self) -> Option<usize> {
        self.option
    }

    pub fn current(&self) -> Option<&ModelChoice> {
        self.agent.prompts[self.prompt].model.as_ref()
    }

    pub fn models_loaded(&mut self, system: &str, models: Result<Vec<Model>, String>) {
        let before = self.selected_choice();
        if let Some((_, slot)) = self.systems.iter_mut().find(|(name, _)| name == system) {
            *slot = match models {
                Ok(models) => Loaded::Ready(models),
                Err(error) => Loaded::Failed(error),
            };
        }
        // A list above the selection moves it: stay on the same model, or on
        // the one in use when it arrives.
        let current = self.current().cloned();
        match current {
            Some(current) if before.is_none() || current.system == system => self.go_to_current(),
            _ => {
                let at = before.and_then(|before| self.position(&before));
                self.selected = at.unwrap_or(0);
            }
        }
    }

    pub fn options_loaded(
        &mut self,
        choice: ModelChoice,
        options: Result<Vec<ModelOption>, String>,
    ) {
        let key = (choice.system, choice.model.unwrap_or_default());
        let options = match options {
            Ok(options) => Loaded::Ready(options),
            Err(error) => Loaded::Failed(error),
        };
        self.options.insert(key, options);
    }

    /// Models that match the filter, with their system.
    pub fn matching(&self) -> Vec<(&str, &Model)> {
        let wanted = self.filter.text().to_lowercase();
        self.systems
            .iter()
            .filter_map(|(name, models)| match models {
                Loaded::Ready(models) => Some((name, models)),
                _ => None,
            })
            .flat_map(|(name, models)| models.iter().map(move |model| (name.as_str(), model)))
            .filter(|(name, model)| {
                format!("{name}/{} {}", model.id, model.name)
                    .to_lowercase()
                    .contains(&wanted)
            })
            .collect()
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn selected_choice(&self) -> Option<ModelChoice> {
        let (system, model) = *self.matching().get(self.selected)?;
        Some(ModelChoice {
            system: system.to_owned(),
            model: Some(model.id.clone()),
        })
    }

    /// The options of the selected model.
    pub fn options(&self) -> Option<Loaded<&[ModelOption]>> {
        let (system, model) = *self.matching().get(self.selected)?;
        if let Some(options) = &model.options {
            return Some(Loaded::Ready(options));
        }
        let key = (system.to_owned(), model.id.clone());
        Some(match self.options.get(&key) {
            Some(Loaded::Ready(options)) => Loaded::Ready(options),
            Some(Loaded::Failed(error)) => Loaded::Failed(error.clone()),
            Some(Loaded::Loading) | None => Loaded::Loading,
        })
    }

    /// The value in use of an option. `None` if only the system knows it.
    pub fn value<'a>(&'a self, option: &'a ModelOption) -> Option<&'a str> {
        let chosen = self.chosen.get(&option.id).or(option.default.as_ref());
        chosen.map(String::as_str)
    }

    fn position(&self, choice: &ModelChoice) -> Option<usize> {
        self.matching().iter().position(|(system, model)| {
            let id = choice.model.as_deref().unwrap_or("default");
            *system == choice.system && (model.id == id || model.full_name.as_deref() == Some(id))
        })
    }

    fn go_to_current(&mut self) {
        let prompt = &self.agent.prompts[self.prompt];
        self.chosen = prompt.options.clone();
        let at = prompt.model.as_ref().and_then(|model| self.position(model));
        self.selected = at.unwrap_or(0);
        self.selected_at = Instant::now();
    }

    fn select(&mut self, at: usize) {
        let last = self.matching().len().saturating_sub(1);
        self.selected = at.min(last);
        self.selected_at = Instant::now();
        // Options of one model mean nothing for another.
        let is_current = self.current().and_then(|now| self.position(now)) == Some(self.selected);
        self.chosen = if is_current {
            self.agent.prompts[self.prompt].options.clone()
        } else {
            BTreeMap::new()
        };
    }

    /// Called often: asks for options once the selection has stopped.
    pub fn tick(&mut self) -> Option<Request> {
        if self.selected_at.elapsed() < PAUSE {
            return None;
        }
        self.ask_options()
    }

    fn ask_options(&mut self) -> Option<Request> {
        let (system, model) = *self.matching().get(self.selected)?;
        let key = (system.to_owned(), model.id.clone());
        if model.options.is_some() || self.options.contains_key(&key) {
            return None;
        }
        let choice = self.selected_choice()?;
        self.options.insert(key, Loaded::Loading);
        Some(Request::Options(choice))
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Request> {
        let count = match self.options() {
            Some(Loaded::Ready(options)) => options.len(),
            _ => 0,
        };
        match (key.code, self.option) {
            (KeyCode::Esc, Some(_)) => self.option = None,
            (KeyCode::Esc, None) if !self.filter.text().is_empty() => {
                self.filter.take();
                self.go_to_current();
            }
            (KeyCode::Esc, None) => return Some(Request::Close),
            (KeyCode::Up, Some(0)) => self.option = None,
            (KeyCode::Up, Some(at)) => self.option = Some(at - 1),
            (KeyCode::Down, Some(at)) => self.option = Some((at + 1).min(count.max(1) - 1)),
            (KeyCode::Left, Some(at)) => self.change(at, false),
            (KeyCode::Right, Some(at)) => self.change(at, true),
            (KeyCode::Enter, None) if count > 0 => self.option = Some(0),
            (KeyCode::Enter, None) if matches!(self.options(), Some(Loaded::Loading)) => {
                return self.ask_options();
            }
            (KeyCode::Enter, _) => return self.save(),
            (KeyCode::Up, None) => self.select(self.selected.saturating_sub(1)),
            (KeyCode::Down, None) => self.select(self.selected + 1),
            (KeyCode::PageUp, None) => self.select(self.selected.saturating_sub(10)),
            (KeyCode::PageDown, None) => self.select(self.selected + 10),
            (KeyCode::Tab, None) => {
                self.prompt = (self.prompt + 1) % self.agent.prompts.len();
                self.go_to_current();
            }
            (_, None) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                let before = self.filter.text().len();
                if self.filter.key(key) && self.filter.text().len() != before {
                    self.select(0);
                }
            }
            _ => {}
        }
        None
    }

    fn change(&mut self, at: usize, forward: bool) {
        let Some(Loaded::Ready(options)) = self.options() else {
            return;
        };
        let Some(option) = options.get(at) else {
            return;
        };
        let now = self.value(option);
        let position = option
            .values
            .iter()
            .position(|known| Some(known.value.as_str()) == now);
        let next = match (position, forward) {
            (None, true) => Some(0),
            (None, false) => None,
            (Some(at), true) => Some((at + 1).min(option.values.len() - 1)),
            // Before the first value there is "whatever the system uses", if
            // it does not say what that is.
            (Some(0), false) if option.default.is_none() => None,
            (Some(at), false) => Some(at.saturating_sub(1)),
        };
        let id = option.id.clone();
        let value = next.map(|at| option.values[at].value.clone());
        let is_default = value == option.default;
        match value {
            Some(value) if !is_default => {
                self.chosen.insert(id, value);
            }
            _ => {
                self.chosen.remove(&id);
            }
        }
    }

    fn save(&self) -> Option<Request> {
        Some(Request::Save {
            agent: self.agent.name.clone(),
            prompt: self.agent.prompts[self.prompt].name.clone(),
            choice: self.selected_choice()?,
            options: self.chosen.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use staffetta_core::agent::Prompt;
    use staffetta_core::catalog::OptionValue;

    fn model(id: &str, options: Option<Vec<ModelOption>>) -> Model {
        Model {
            id: id.to_owned(),
            name: id.to_uppercase(),
            full_name: None,
            options,
        }
    }

    fn effort(default: Option<&str>) -> ModelOption {
        ModelOption {
            id: "effort".to_owned(),
            name: "Effort".to_owned(),
            values: ["low", "high"].map(OptionValue::unnamed).to_vec(),
            default: default.map(str::to_owned),
        }
    }

    fn picker() -> Picker {
        let prompt = |name: &str, model: Option<&str>| Prompt {
            name: name.to_owned(),
            model: model.map(|text| text.parse().unwrap()),
            options: BTreeMap::new(),
            tools: Vec::new(),
            text: "x".to_owned(),
        };
        let agent = Agent {
            name: "explorer".to_owned(),
            description: String::new(),
            tools: Vec::new(),
            knowledge: Vec::new(),
            prompts: vec![prompt("1-a", Some("cursor/fast")), prompt("2-b", None)],
        };
        let mut picker = Picker::new(agent, 0, &["claude".to_owned(), "cursor".to_owned()]);
        let cursor = vec![model("auto", None), model("fast", None)];
        picker.models_loaded("cursor", Ok(cursor));
        let claude = vec![
            model("opus", Some(vec![effort(None)])),
            model("haiku", Some(vec![])),
        ];
        picker.models_loaded("claude", Ok(claude));
        picker
    }

    fn press(picker: &mut Picker, codes: &[KeyCode]) -> Option<Request> {
        let press = |code: &KeyCode| picker.key(KeyEvent::from(*code));
        codes.iter().map(press).last().flatten()
    }

    fn selected(picker: &Picker) -> String {
        picker.selected_choice().unwrap().to_string()
    }

    #[test]
    fn it_opens_on_the_model_in_use_whatever_loads_first() {
        let mut picker = picker();
        assert_eq!(selected(&picker), "cursor/fast");
        press(&mut picker, &[KeyCode::Tab]);
        assert!(picker.title().ends_with("2-b"));
        assert_eq!(selected(&picker), "claude/opus");
    }

    #[test]
    fn typing_narrows_the_list() {
        let mut picker = picker();
        press(&mut picker, &[KeyCode::Char('h'), KeyCode::Char('a')]);
        assert_eq!(selected(&picker), "claude/haiku");
        // No options, so it is saved at once.
        assert_eq!(
            press(&mut picker, &[KeyCode::Enter]),
            Some(Request::Save {
                agent: "explorer".to_owned(),
                prompt: "1-a".to_owned(),
                choice: "claude/haiku".parse().unwrap(),
                options: BTreeMap::new(),
            })
        );
        assert_eq!(press(&mut picker, &[KeyCode::Esc]), None);
        assert_eq!(selected(&picker), "cursor/fast");
        assert_eq!(press(&mut picker, &[KeyCode::Esc]), Some(Request::Close));
    }

    #[test]
    fn only_changed_options_are_saved() {
        let mut picker = picker();
        let choice: ModelChoice = "cursor/fast".parse().unwrap();
        assert_eq!(
            press(&mut picker, &[KeyCode::Enter]),
            Some(Request::Options(choice.clone()))
        );
        picker.options_loaded(choice, Ok(vec![effort(Some("high"))]));
        let saved = |request: Option<Request>| match request {
            Some(Request::Save { options, .. }) => options,
            other => panic!("{other:?}"),
        };
        let changed = press(
            &mut picker,
            &[KeyCode::Enter, KeyCode::Left, KeyCode::Enter],
        );
        assert_eq!(saved(changed)["effort"], "low");
        let back = press(&mut picker, &[KeyCode::Right, KeyCode::Enter]);
        assert!(saved(back).is_empty());
    }

    #[test]
    fn an_unknown_default_can_be_restored() {
        let mut picker = picker();
        press(&mut picker, &[KeyCode::Tab, KeyCode::Enter, KeyCode::Right]);
        assert_eq!(picker.chosen["effort"], "low");
        press(&mut picker, &[KeyCode::Left]);
        assert!(picker.chosen.is_empty());
    }
}
