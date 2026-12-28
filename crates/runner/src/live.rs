//! A run with the agents it starts, as one stream of updates.

use std::pin::Pin;

use staffetta_core::adapter::{Event, Outcome};
use tokio::sync::{broadcast, mpsc};

use crate::desk::Call;
use crate::run::AgentRun;
use crate::{Harness, RunInfo, StartError, StepEvent};

/// Something that happened in a run, or in one of the agents it started.
#[derive(Debug)]
pub enum Update {
    Started {
        run: String,
        info: RunInfo,
        /// What could not be checked.
        warnings: Vec<String>,
    },
    Event {
        run: String,
        step: String,
        event: Event,
    },
    /// The last update of a run. The one of the first run ends the stream.
    Ended { run: String, outcome: Outcome },
}

#[derive(Debug, Clone)]
enum Command {
    Answer {
        run: String,
        id: String,
        allow: bool,
    },
    Stop,
}

/// Dropping it stops everything.
#[derive(Debug)]
pub struct Live {
    run: String,
    updates: mpsc::Receiver<Update>,
    commands: broadcast::Sender<Command>,
}

impl Live {
    pub(crate) async fn start(harness: Harness, info: RunInfo) -> Result<Self, StartError> {
        let run = harness.start(info.clone()).await?;
        let (sender, updates) = mpsc::channel(64);
        let (commands, _) = broadcast::channel(64);
        let live = Self {
            run: run.id().to_owned(),
            updates,
            commands: commands.clone(),
        };
        tokio::spawn(async move {
            Driver {
                harness,
                updates: sender,
                commands,
            }
            .drive(run, info)
            .await;
        });
        Ok(live)
    }

    /// The id of the first run.
    pub fn id(&self) -> &str {
        &self.run
    }

    /// The next update, or `None` when everything is over. Can be cancelled
    /// without losing updates.
    pub async fn next(&mut self) -> Option<Update> {
        self.updates.recv().await
    }

    /// Answers an [`Event::PermissionRequested`] of the given run.
    pub fn answer(&self, run: &str, id: &str, allow: bool) {
        let _ = self.commands.send(Command::Answer {
            run: run.to_owned(),
            id: id.to_owned(),
            allow,
        });
    }

    /// Asks everything to stop. The last updates still arrive.
    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }
}

#[derive(Clone)]
struct Driver {
    harness: Harness,
    updates: mpsc::Sender<Update>,
    commands: broadcast::Sender<Command>,
}

impl Driver {
    /// Boxed because a run can start others.
    fn drive(
        &self,
        mut run: AgentRun,
        info: RunInfo,
    ) -> Pin<Box<dyn Future<Output = Outcome> + Send + '_>> {
        Box::pin(async move {
            let id = run.id().to_owned();
            let mut commands = self.commands.subscribe();
            let started = Update::Started {
                run: id.clone(),
                info,
                warnings: std::mem::take(&mut run.warnings),
            };
            let _ = self.updates.send(started).await;
            let mut outcome = Outcome::Stopped;
            // Dropped, and so stopped, together with this run.
            let mut children = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    // Nobody is watching any more.
                    () = self.updates.closed() => return Outcome::Stopped,
                    command = commands.recv() => match command {
                        Ok(Command::Answer { run: to, id: request, allow }) if to == id => {
                            run.answer(request, allow);
                        }
                        Ok(Command::Stop) => run.stop(),
                        _ => {}
                    },
                    call = run.next_call() => {
                        let driver = self.clone();
                        let parent = id.clone();
                        children.spawn(async move { driver.child(parent, call).await });
                    }
                    event = run.next_event() => match event {
                        Ok(Some(StepEvent { step, event })) => {
                            if let Event::Finished { outcome: last } = &event {
                                outcome = last.clone();
                            }
                            let run = id.clone();
                            let _ = self.updates.send(Update::Event { run, step, event }).await;
                        }
                        Ok(None) => break,
                        Err(error) => {
                            let error = format!("cannot write the run log: {error}");
                            outcome = Outcome::Failed { error };
                            break;
                        }
                    }
                }
            }
            // Before saying that this run is over.
            children.shutdown().await;
            let ended = Update::Ended {
                run: id,
                outcome: outcome.clone(),
            };
            let _ = self.updates.send(ended).await;
            outcome
        })
    }

    async fn child(&self, parent: String, call: Call) {
        // A stop while it starts must not be missed.
        let mut commands = self.commands.subscribe();
        let start = async {
            let agent = self.harness.agent(&call.agent)?;
            let info = RunInfo {
                agent: Some(call.agent.clone()),
                parent: Some(parent),
                request: call.request.clone(),
                steps: self.harness.steps(&agent)?,
            };
            match self.harness.start(info.clone()).await {
                Ok(run) => Ok((run, info)),
                Err(error) => Err(vec![error.to_string()]),
            }
        };
        let answer = match start.await {
            Err(problems) => Err(format!(
                "{} cannot start: {}",
                call.agent,
                problems.join("\n")
            )),
            Ok((mut run, info)) => {
                while let Ok(command) = commands.try_recv() {
                    if let Command::Stop = command {
                        run.stop();
                    }
                }
                match self.drive(run, info).await {
                    Outcome::Done { text, .. } => Ok(text),
                    Outcome::Failed { error } => Err(format!("{} failed: {error}", call.agent)),
                    Outcome::Stopped => Err(format!("{} was stopped by the user", call.agent)),
                }
            }
        };
        let _ = call.reply.send(answer);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use staffetta_core::adapter::{
        Adapter, AdapterError, Answer, Command as SessionCommand, Place, RunRequest, Session, Usage,
    };
    use staffetta_core::catalog::{Model, ModelOption};
    use staffetta_core::project::Project;
    use staffetta_core::runlog;

    /// Follows its instructions: `run X` runs the agent X and repeats its
    /// answer, `ask` wants a permission, `wait` waits to be stopped.
    struct Fake;

    impl Adapter for Fake {
        fn start(&self, request: RunRequest) -> Result<Session, AdapterError> {
            let (session, mut driver) = Session::new();
            tokio::spawn(async move {
                let instructions = request.instructions.unwrap();
                let done = |text: String| Outcome::Done {
                    text,
                    usage: Usage::default(),
                };
                let outcome = if let Some(agent) = instructions.strip_prefix("run ") {
                    let args = &request.tool_servers[0].args;
                    let at = args.iter().position(|arg| arg == "--desk").unwrap();
                    let desk = PathBuf::from(&args[at + 1]);
                    let agent = agent.to_owned();
                    let asked =
                        tokio::task::spawn_blocking(move || crate::ask(&desk, &agent, "go"));
                    tokio::select! {
                        answer = asked => match answer.unwrap() {
                            Ok(text) => done(format!("it said: {text}")),
                            Err(error) => done(format!("problem: {error}")),
                        },
                        _ = driver.commands.recv() => Outcome::Stopped,
                    }
                } else if instructions == "ask" {
                    let event = Event::PermissionRequested {
                        id: "p".to_owned(),
                        tool: "Bash".to_owned(),
                        input: serde_json::Value::Null,
                    };
                    driver.events.send(event).await.unwrap();
                    match driver.commands.recv().await {
                        Some(SessionCommand::Answer { allow, .. }) => done(allow.to_string()),
                        _ => Outcome::Stopped,
                    }
                } else if instructions == "wait" {
                    driver.commands.recv().await;
                    Outcome::Stopped
                } else {
                    done(format!("{instructions} {}", request.tool_servers.len()))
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

    async fn launch(prompts: &[(&str, &str)]) -> (tempfile::TempDir, Live) {
        let dir = tempfile::tempdir().unwrap();
        let mut harness = Harness::new(Project::init(dir.path()).unwrap());
        harness.adapters = |_| Some(Box::new(Fake));
        for (name, prompt) in prompts {
            let folder = harness.project().agents_folder().join(name);
            fs::create_dir(&folder).unwrap();
            let file = "description = \"A\"\ntools = [\"run_agent\"]\n";
            fs::write(folder.join("agent.toml"), file).unwrap();
            fs::write(folder.join("1-a.md"), prompt).unwrap();
        }
        let info = RunInfo {
            agent: Some("first".to_owned()),
            parent: None,
            request: "x".to_owned(),
            steps: harness.steps(&harness.agent("first").unwrap()).unwrap(),
        };
        let live = harness.launch(info).await.unwrap();
        (dir, live)
    }

    /// The outcomes in order, allowing everything.
    async fn finish(live: &mut Live) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        while let Some(update) = live.next().await {
            match update {
                Update::Ended { outcome, .. } => outcomes.push(outcome),
                Update::Event {
                    run,
                    event: Event::PermissionRequested { id, .. },
                    ..
                } => live.answer(&run, &id, true),
                _ => {}
            }
        }
        outcomes
    }

    fn text(outcome: &Outcome) -> &str {
        match outcome {
            Outcome::Done { text, .. } => text,
            other => panic!("not done: {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_agent_gets_the_answer_of_the_one_it_starts() {
        // The second has no tool left, so it cannot start others.
        let (dir, mut live) = launch(&[("first", "run second"), ("second", "hello")]).await;
        let outcomes = finish(&mut live).await;
        assert_eq!(text(&outcomes[0]), "hello 0");
        assert_eq!(text(&outcomes[1]), "it said: hello 0");
        let runs = dir.path().join(".staffetta/runs");
        let ids = runlog::list(&runs).unwrap();
        assert_eq!(ids.len(), 2);
        let parents = ids.iter().filter(|id| {
            let logged = runlog::read::<RunInfo, StepEvent>(&runs, id).unwrap();
            logged.run.parent.as_deref() == Some(live.id())
        });
        assert_eq!(parents.count(), 1);
    }

    #[tokio::test]
    async fn permissions_reach_the_agent_that_asked() {
        let (_dir, mut live) = launch(&[("first", "run second"), ("second", "ask")]).await;
        assert_eq!(text(&finish(&mut live).await[1]), "it said: true");
    }

    #[tokio::test]
    async fn a_missing_agent_is_an_answer_too() {
        let (_dir, mut live) = launch(&[("first", "run nobody")]).await;
        let outcomes = finish(&mut live).await;
        assert!(text(&outcomes[0]).contains("no agent \"nobody\""));
    }

    #[tokio::test]
    async fn stopping_reaches_every_agent() {
        let (_dir, mut live) = launch(&[("first", "run second"), ("second", "wait")]).await;
        let mut started = 0;
        while started < 2 {
            if let Some(Update::Started { .. }) = live.next().await {
                started += 1;
            }
        }
        live.stop();
        let outcomes = finish(&mut live).await;
        assert_eq!(outcomes.last(), Some(&Outcome::Stopped));
    }
}
