//! Playing a flow: a list of steps, or a program that talks in JSON lines.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use staffetta_core::adapter::{Event, Outcome, Usage};
use staffetta_core::flow::{Flow, FlowStep, Plan};
use staffetta_core::runlog::RunLog;
use staffetta_core::tool;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::live::{Command, Driver, Update};
use crate::run::handoff;
use crate::{RunInfo, StepEvent};

/// A flow has no steps of its own in the log.
const STEP: &str = "flow";

/// How long a stopped flow has to close its agents.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// What a program tells Staffetta, one per line.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum FromProgram {
    /// Runs an agent. Several can run at the same time.
    Run {
        id: Value,
        agent: String,
        request: String,
    },
    /// Asks the user for a yes or a no.
    Ask { id: Value, question: String },
    /// Shows something to the user.
    Say { text: String },
    /// Ends the flow with its answer.
    Done { text: String },
}

/// What Staffetta tells a program.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ToProgram<'a> {
    Start {
        request: &'a str,
    },
    /// The answer of an agent or, without text, of the user.
    Answer {
        id: Value,
        ok: bool,
        text: String,
    },
}

/// Why a flow ended before its end.
enum End {
    Failed(String),
    Stopped,
}

impl From<String> for End {
    fn from(error: String) -> Self {
        End::Failed(error)
    }
}

type Reply = oneshot::Sender<bool>;

/// What the plan uses to reach the outside.
#[derive(Clone)]
struct Stage {
    driver: Driver,
    run: String,
    events: mpsc::Sender<(Event, Option<Reply>)>,
    stopping: Arc<AtomicBool>,
}

impl Driver {
    /// Boxed because it starts agents, which are driven like this one.
    pub fn play(
        &self,
        flow: Flow,
        info: RunInfo,
        mut log: RunLog,
        warnings: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Outcome> + Send + '_>> {
        Box::pin(async move {
            let run = log.id().to_owned();
            let mut commands = self.commands.subscribe();
            let (sender, mut events) = mpsc::channel(16);
            let stage = Stage {
                driver: self.clone(),
                run: run.clone(),
                events: sender,
                stopping: Arc::default(),
            };
            let stopping = stage.stopping.clone();
            let request = info.request.clone();
            let started = Update::Started {
                run: run.clone(),
                info,
                warnings,
            };
            let _ = self.updates.send(started).await;

            let mut plan = Box::pin(async move { stage.play(flow.plan, &request).await });
            let mut questions: HashMap<String, Reply> = HashMap::new();
            let mut limit = None;
            let ended = loop {
                let (event, reply) = tokio::select! {
                    // What was said before the end comes first.
                    biased;
                    () = self.updates.closed() => return Outcome::Stopped,
                    command = commands.recv() => match command {
                        Ok(Command::Answer { run: to, id, allow }) if to == run => {
                            let Some(reply) = questions.remove(&id) else { continue };
                            let _ = reply.send(allow);
                            (Event::PermissionAnswered { id, allowed: allow }, None)
                        }
                        Ok(Command::Stop) => {
                            stopping.store(true, Ordering::Relaxed);
                            questions.clear();
                            limit.get_or_insert(Instant::now() + STOP_LIMIT);
                            continue;
                        }
                        _ => continue,
                    },
                    Some(event) = events.recv() => event,
                    ended = &mut plan => break ended,
                    () = async { tokio::time::sleep_until(limit.unwrap()).await },
                        if limit.is_some() => break Err(End::Stopped),
                };
                if let (Event::QuestionAsked { id, .. }, Some(reply)) = (&event, reply) {
                    // Without it the plan sees that nobody will answer.
                    if !stopping.load(Ordering::Relaxed) {
                        questions.insert(id.clone(), reply);
                    }
                }
                if let Err(error) = self.report(&mut log, event).await {
                    break Err(End::Failed(format!("cannot write the run log: {error}")));
                }
            };
            // Stops what is left of it.
            drop(plan);
            while let Ok((event, _)) = events.try_recv() {
                let _ = self.report(&mut log, event).await;
            }
            let outcome = match ended {
                _ if stopping.load(Ordering::Relaxed) => Outcome::Stopped,
                Ok(text) => Outcome::Done {
                    text,
                    usage: Usage::default(),
                },
                Err(End::Failed(error)) => Outcome::Failed { error },
                Err(End::Stopped) => Outcome::Stopped,
            };
            let finished = Event::Finished {
                outcome: outcome.clone(),
            };
            let _ = self.report(&mut log, finished).await;
            let ended = Update::Ended {
                run,
                outcome: outcome.clone(),
            };
            let _ = self.updates.send(ended).await;
            outcome
        })
    }

    async fn report(&self, log: &mut RunLog, event: Event) -> io::Result<()> {
        let step = STEP.to_owned();
        let event = StepEvent { step, event };
        log.append(&event)?;
        let StepEvent { step, event } = event;
        let run = log.id().to_owned();
        let _ = self.updates.send(Update::Event { run, step, event }).await;
        Ok(())
    }
}

impl Stage {
    async fn play(self, plan: Plan, request: &str) -> Result<String, End> {
        match plan {
            Plan::Steps(steps) => self.steps(steps, request).await,
            Plan::Program(command) => self.program(&command, request).await,
        }
    }

    /// Each agent receives the request and the answer of the one before.
    async fn steps(&self, steps: Vec<FlowStep>, request: &str) -> Result<String, End> {
        let mut previous: Option<(String, String)> = None;
        for (at, step) in steps.into_iter().enumerate() {
            if let Some(question) = step.ask
                && !self.ask(at.to_string(), question).await?
            {
                return Err(End::Stopped);
            }
            let request = handoff(request, previous.as_ref())?;
            let answer = self.run(&step.agent, request).await??;
            previous = Some((step.agent, answer.trim().to_owned()));
        }
        Ok(previous.map(|(_, answer)| answer).unwrap_or_default())
    }

    async fn program(&self, command: &[String], request: &str) -> Result<String, End> {
        let mut program = tool::start(command, self.driver.harness.project().root())?;
        let mut working = JoinSet::new();
        let mut answer = Some(ToProgram::Start { request });
        loop {
            if let Some(answer) = answer.take() {
                let line = serde_json::to_string(&answer).expect("text can be written as JSON");
                // If it has ended, reading says so with its errors.
                let _ = program.write_line(&line).await;
            }
            let line = tokio::select! {
                line = program.next_line() => line.map_err(|error| error.to_string())?,
                Some(done) = working.join_next() => {
                    answer = Some(done.map_err(|error| error.to_string())??);
                    continue;
                }
            };
            let Some(line) = line else {
                let _ = program.wait().await;
                let errors = program.stderr_tail().await;
                let error = format!("the program ended without saying \"done\"\n{errors}");
                return Err(End::Failed(error.trim_end().to_owned()));
            };
            if line.trim().is_empty() {
                continue;
            }
            let message = serde_json::from_str(&line).map_err(|error| {
                format!("the program wrote a line that is not a message ({error}): {line}")
            })?;
            let stage = self.clone();
            match message {
                FromProgram::Run { id, agent, request } => {
                    working.spawn(async move {
                        let (ok, text) = match stage.run(&agent, request).await? {
                            Ok(text) => (true, text),
                            Err(error) => (false, error),
                        };
                        Ok::<_, End>(ToProgram::Answer { id, ok, text })
                    });
                }
                FromProgram::Ask { id, question } => {
                    working.spawn(async move {
                        let ok = stage.ask(id.to_string(), question).await?;
                        let text = String::new();
                        Ok(ToProgram::Answer { id, ok, text })
                    });
                }
                FromProgram::Say { text } => self.send(Event::Text { text }, None).await,
                FromProgram::Done { text } => return Ok(text),
            }
        }
    }

    async fn send(&self, event: Event, reply: Option<Reply>) {
        let _ = self.events.send((event, reply)).await;
    }

    async fn ask(&self, id: String, question: String) -> Result<bool, End> {
        let (reply, answer) = oneshot::channel();
        self.send(Event::QuestionAsked { id, question }, Some(reply))
            .await;
        answer.await.map_err(|_| End::Stopped)
    }

    /// The outer error ends the flow. The inner one is the agent's.
    async fn run(&self, agent: &str, request: String) -> Result<Result<String, String>, End> {
        if self.stopping.load(Ordering::Relaxed) {
            return Err(End::Stopped);
        }
        Ok(self.driver.run_agent(&self.run, agent, request).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_look_as_documented() {
        let answer = ToProgram::Answer {
            id: Value::from(1),
            ok: true,
            text: "x".to_owned(),
        };
        assert_eq!(
            serde_json::to_string(&answer).unwrap(),
            r#"{"type":"answer","id":1,"ok":true,"text":"x"}"#
        );
        let run = r#"{"type":"run","id":"a","agent":"b","request":"c"}"#;
        assert!(matches!(
            serde_json::from_str(run),
            Ok(FromProgram::Run { .. })
        ));
    }
}
