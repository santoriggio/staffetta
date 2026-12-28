//! A run in progress.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use staffetta_core::adapter::{
    Adapter, AdapterError, Event, Outcome, RunRequest, Session, ToolServer,
};
use staffetta_core::runlog::RunLog;

use crate::desk::{Call, Desk};

/// A step with all it needs to start.
pub(crate) struct Ready {
    pub name: String,
    pub adapter: Box<dyn Adapter>,
    pub model: Option<String>,
    pub options: BTreeMap<String, String>,
    pub instructions: Option<String>,
    pub builtin_tools: Vec<String>,
    pub tool_servers: Vec<ToolServer>,
}

/// An event and the step it belongs to. Also the format of the run log.
///
/// Each step ends with [`Event::Finished`]. The run goes on only after
/// [`Outcome::Done`], so the last of them is the outcome of the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepEvent {
    pub step: String,
    pub event: Event,
}

/// Dropping it stops the run.
pub(crate) struct AgentRun {
    waiting: VecDeque<Ready>,
    request: String,
    cwd: PathBuf,
    log: RunLog,
    /// What could not be checked before starting.
    pub warnings: Vec<String>,
    /// Open if some step can run other agents.
    desk: Option<Desk>,
    current: Option<(String, Session)>,
    /// Name and answer of the step before.
    previous: Option<(String, String)>,
    stopping: bool,
    ended: bool,
}

impl AgentRun {
    pub(crate) fn new(
        steps: Vec<Ready>,
        request: String,
        cwd: PathBuf,
        log: RunLog,
        desk: Option<Desk>,
        warnings: Vec<String>,
    ) -> Self {
        Self {
            waiting: steps.into(),
            request,
            cwd,
            log,
            warnings,
            desk,
            current: None,
            previous: None,
            stopping: false,
            ended: false,
        }
    }

    pub fn id(&self) -> &str {
        self.log.id()
    }

    /// The next request to run another agent. Waits for ever if there cannot
    /// be one, and can be cancelled without losing calls.
    pub fn next_call(&mut self) -> impl Future<Output = Call> + use<> {
        let calls = self.desk.as_ref().map(Desk::calls);
        async move {
            match calls {
                Some(calls) => match calls.lock().await.recv().await {
                    Some(call) => call,
                    None => std::future::pending().await,
                },
                None => std::future::pending().await,
            }
        }
    }

    /// The next event, already logged, or `None` when the run is over. Can be
    /// cancelled without losing events.
    pub async fn next_event(&mut self) -> io::Result<Option<StepEvent>> {
        if self.ended {
            return Ok(None);
        }
        let (step, event) = match &mut self.current {
            Some((step, session)) => {
                let event = session
                    .next_event()
                    .await
                    .unwrap_or_else(|| failed("it ended without an outcome".to_owned()));
                (step.clone(), event)
            }
            None => {
                let Some(ready) = self.waiting.pop_front() else {
                    self.ended = true;
                    return Ok(None);
                };
                let step = ready.name.clone();
                if self.stopping {
                    let outcome = Outcome::Stopped;
                    (step, Event::Finished { outcome })
                } else {
                    match self.start(ready) {
                        Ok(session) => {
                            self.current = Some((step, session));
                            return Box::pin(self.next_event()).await;
                        }
                        Err(error) => (step, failed(error)),
                    }
                }
            }
        };
        if let Event::Finished { outcome } = &event {
            self.current = None;
            match outcome {
                Outcome::Done { text, .. } => {
                    self.previous = Some((step.clone(), text.trim().to_owned()));
                }
                _ => self.ended = true,
            }
        }
        let event = StepEvent { step, event };
        self.log.append(&event)?;
        Ok(Some(event))
    }

    /// Answers an [`Event::PermissionRequested`].
    pub fn answer(&self, id: impl Into<String>, allow: bool) {
        if let Some((_, session)) = &self.current {
            session.answer(id, allow);
        }
    }

    /// Asks the run to stop. The last event still arrives.
    pub fn stop(&mut self) {
        // The step may be ending just now, and the next must not start.
        self.stopping = true;
        if let Some((_, session)) = &self.current {
            session.stop();
        }
    }

    fn start(&self, ready: Ready) -> Result<Session, String> {
        let explain = |error: AdapterError| error.to_string();
        let prompt = handoff(&self.request, self.previous.as_ref())?;
        // Each step has its own folder, because adapters reuse file names.
        let scratch = self.log.folder().join(&ready.name);
        fs::create_dir_all(&scratch).map_err(|error| explain(error.into()))?;
        ready
            .adapter
            .start(RunRequest {
                prompt,
                instructions: ready.instructions,
                model: ready.model,
                options: ready.options,
                cwd: self.cwd.clone(),
                builtin_tools: ready.builtin_tools,
                tool_servers: ready.tool_servers,
                scratch,
            })
            .map_err(explain)
    }
}

/// The request, then the answer of the step before. Not the conversation:
/// systems do not share one.
pub(crate) fn handoff(
    request: &str,
    previous: Option<&(String, String)>,
) -> Result<String, String> {
    match previous {
        None => Ok(request.to_owned()),
        Some((step, answer)) if answer.is_empty() => {
            Err(format!("{step} gave no answer to hand over"))
        }
        Some((step, answer)) => Ok(format!(
            "<request>\n{}\n</request>\n\n<handoff from=\"{step}\">\n{answer}\n</handoff>",
            request.trim()
        )),
    }
}

fn failed(error: String) -> Event {
    Event::Finished {
        outcome: Outcome::Failed { error },
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use staffetta_core::adapter::{Answer, Command, Place, Usage};
    use staffetta_core::catalog::{Model, ModelOption};
    use staffetta_core::runlog;

    /// Answers with its instructions as a template, where `{}` is the prompt.
    struct Fake;

    impl Adapter for Fake {
        fn start(&self, request: RunRequest) -> Result<Session, AdapterError> {
            assert!(request.scratch.is_dir());
            let (session, mut driver) = Session::new();
            let template = request.instructions.unwrap();
            tokio::spawn(async move {
                let outcome = match template.as_str() {
                    "fail" => Outcome::Failed {
                        error: "broken".to_owned(),
                    },
                    "wait" => match driver.commands.recv().await {
                        Some(Command::Answer { .. }) => unreachable!(),
                        _ => Outcome::Stopped,
                    },
                    _ => Outcome::Done {
                        text: template.replace("{}", &request.prompt),
                        usage: Usage::default(),
                    },
                };
                let _ = driver.events.send(Event::Finished { outcome }).await;
            });
            Ok(session)
        }

        fn models<'a>(&'a self, _: Place<'a>) -> Answer<'a, Vec<Model>> {
            unreachable!()
        }

        fn options<'a>(&'a self, _: Place<'a>, _: &'a str) -> Answer<'a, Vec<ModelOption>> {
            unreachable!()
        }
    }

    fn run(dir: &Path, instructions: &[&str]) -> AgentRun {
        let steps = instructions
            .iter()
            .enumerate()
            .map(|(at, text)| Ready {
                name: format!("{}-step", at + 1),
                adapter: Box::new(Fake),
                model: None,
                options: BTreeMap::new(),
                instructions: Some((*text).to_owned()),
                builtin_tools: Vec::new(),
                tool_servers: Vec::new(),
            })
            .collect();
        let log = RunLog::create(dir, &"info").unwrap();
        AgentRun::new(
            steps,
            "fix it".to_owned(),
            dir.to_owned(),
            log,
            None,
            Vec::new(),
        )
    }

    /// The outcome of each step that ran.
    async fn finish(run: &mut AgentRun) -> Vec<(String, Outcome)> {
        let mut outcomes = Vec::new();
        while let Some(StepEvent { step, event }) = run.next_event().await.unwrap() {
            if let Event::Finished { outcome } = event {
                outcomes.push((step, outcome));
            }
        }
        outcomes
    }

    #[tokio::test]
    async fn each_step_receives_the_request_and_the_answer_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut run = run(dir.path(), &["one: {}", "two", "{}"]);
        let outcomes = finish(&mut run).await;
        assert_eq!(outcomes.len(), 3);
        let answer = |at: usize| match &outcomes[at].1 {
            Outcome::Done { text, .. } => text.as_str(),
            other => panic!("{other:?}"),
        };
        assert_eq!(answer(0), "one: fix it");
        assert_eq!(
            answer(2),
            "<request>\nfix it\n</request>\n\n<handoff from=\"2-step\">\ntwo\n</handoff>"
        );
        let logged = runlog::read::<String, StepEvent>(dir.path(), run.id()).unwrap();
        assert_eq!(logged.entries.len(), 3);
        assert_eq!(logged.entries[1].event.step, "2-step");
    }

    #[tokio::test]
    async fn a_step_that_fails_or_says_nothing_ends_the_run() {
        let dir = tempfile::tempdir().unwrap();
        for (steps, ran, reason) in [
            (["fail", "never"], 1, "broken"),
            ([" ", "never"], 2, "1-step gave no answer"),
        ] {
            let outcomes = finish(&mut run(dir.path(), &steps)).await;
            assert_eq!(outcomes.len(), ran);
            let Outcome::Failed { error } = &outcomes[ran - 1].1 else {
                panic!("{outcomes:?}");
            };
            assert!(error.contains(reason), "{error}");
        }
    }

    #[tokio::test]
    async fn stopping_prevents_the_next_steps() {
        let dir = tempfile::tempdir().unwrap();
        let mut waiting = run(dir.path(), &["ok", "wait", "never"]);
        assert!(waiting.next_event().await.unwrap().is_some());
        // Between two steps.
        waiting.stop();
        let outcomes = finish(&mut waiting).await;
        assert_eq!(outcomes, [("2-step".to_owned(), Outcome::Stopped)]);
    }
}
