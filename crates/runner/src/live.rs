//! A run with the agents it starts, as one stream of updates.

use std::pin::Pin;

use staffetta_core::adapter::{Event, Outcome};
use staffetta_tools::Work;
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
pub(crate) enum Command {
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
        let (live, driver) = Self::new(harness, run.id());
        tokio::spawn(async move { driver.drive(run, info).await });
        Ok(live)
    }

    pub(crate) async fn start_flow(
        harness: Harness,
        name: &str,
        request: String,
    ) -> Result<Self, StartError> {
        let (flow, info, log, warnings) = harness.start_flow(name, None, request).await?;
        let (live, driver) = Self::new(harness, log.id());
        tokio::spawn(async move { driver.play(flow, info, log, warnings).await });
        Ok(live)
    }

    fn new(harness: Harness, run: &str) -> (Self, Driver) {
        let (sender, updates) = mpsc::channel(64);
        let (commands, _) = broadcast::channel(64);
        let live = Self {
            run: run.to_owned(),
            updates,
            commands: commands.clone(),
        };
        let driver = Driver {
            harness,
            updates: sender,
            commands,
        };
        (live, driver)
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

    /// Answers an [`Event::PermissionRequested`] or an
    /// [`Event::QuestionAsked`] of the given run.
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
pub(crate) struct Driver {
    pub harness: Harness,
    pub updates: mpsc::Sender<Update>,
    pub commands: broadcast::Sender<Command>,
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
                        children.spawn(async move { driver.call(&parent, call).await });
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

    async fn call(&self, parent: &str, call: Call) {
        let answer = match call.work {
            Work::Agent => self.run_agent(parent, &call.name, call.request).await,
            Work::Flow => self.run_flow(parent, &call.name, call.request).await,
        };
        let _ = call.reply.send(answer);
    }

    /// Runs an agent for the run `parent` and gives its answer.
    pub async fn run_agent(
        &self,
        parent: &str,
        name: &str,
        request: String,
    ) -> Result<String, String> {
        // A stop while it starts must not be missed.
        let mut commands = self.commands.subscribe();
        let start = async {
            let steps = self.harness.agent_steps(name).await?;
            let info = RunInfo {
                agent: Some(name.to_owned()),
                flow: None,
                parent: Some(parent.to_owned()),
                request,
                steps,
            };
            match self.harness.start(info.clone()).await {
                Ok(run) => Ok((run, info)),
                Err(error) => Err(vec![error.to_string()]),
            }
        };
        let (mut run, info) = start
            .await
            .map_err(|problems| cannot_start(name, &problems))?;
        while let Ok(command) = commands.try_recv() {
            if let Command::Stop = command {
                run.stop();
            }
        }
        answer(name, self.drive(run, info).await)
    }

    async fn run_flow(&self, parent: &str, name: &str, request: String) -> Result<String, String> {
        let parent = Some(parent.to_owned());
        let start = self.harness.start_flow(name, parent, request).await;
        let (flow, info, log, warnings) =
            start.map_err(|error| cannot_start(name, &[error.to_string()]))?;
        answer(name, self.play(flow, info, log, warnings).await)
    }
}

fn cannot_start(name: &str, problems: &[String]) -> String {
    format!("{name} cannot start: {}", problems.join("\n"))
}

fn answer(name: &str, outcome: Outcome) -> Result<String, String> {
    match outcome {
        Outcome::Done { text, .. } => Ok(text),
        Outcome::Failed { error } => Err(format!("{name} failed: {error}")),
        Outcome::Stopped => Err(format!("{name} was stopped by the user")),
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
                    let asked = tokio::task::spawn_blocking(move || {
                        crate::ask(&desk, Work::Agent, &agent, "go")
                    });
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
                } else if instructions == "echo" {
                    done(request.prompt)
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
            let model = |id: &str, full_name: &str| Model {
                id: id.to_owned(),
                name: id.to_owned(),
                full_name: Some(full_name.to_owned()),
                options: Some(Vec::new()),
            };
            let models = vec![model("default", "big-2"), model("big", "big-2")];
            Box::pin(async move { Ok(models) })
        }

        fn options<'a>(&'a self, _: Place<'a>, _: &'a str) -> Answer<'a, Vec<ModelOption>> {
            unreachable!()
        }
    }

    async fn launch(prompts: &[(&str, &str)]) -> (tempfile::TempDir, Live) {
        let (dir, harness) = project(prompts);
        let info = RunInfo {
            agent: Some("first".to_owned()),
            flow: None,
            parent: None,
            request: "x".to_owned(),
            steps: harness.agent_steps("first").await.unwrap(),
        };
        let live = harness.launch(info).await.unwrap();
        (dir, live)
    }

    async fn launch_flow(
        prompts: &[(&str, &str)],
        flow: &str,
        request: &str,
    ) -> (tempfile::TempDir, Live) {
        let (dir, harness) = project(prompts);
        let file = harness.project().folder().join("flows/f.toml");
        fs::write(file, format!("description = \"F\"\n{flow}")).unwrap();
        let live = harness.launch_flow("f", request.to_owned()).await.unwrap();
        (dir, live)
    }

    fn project(prompts: &[(&str, &str)]) -> (tempfile::TempDir, Harness) {
        let dir = tempfile::tempdir().unwrap();
        let mut harness = Harness::new(Project::init(dir.path(), None).unwrap());
        harness.adapters = |_| Some(Box::new(Fake));
        for (name, prompt) in prompts {
            let folder = harness.project().agents_folder().join(name);
            fs::create_dir(&folder).unwrap();
            let file = "description = \"A\"\ntools = [\"run_agent\"]\n";
            fs::write(folder.join("agent.toml"), file).unwrap();
            fs::write(folder.join("1-a.md"), prompt).unwrap();
        }
        (dir, harness)
    }

    /// The outcomes in order, allowing everything.
    async fn finish(live: &mut Live) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        while let Some(update) = live.next().await {
            match update {
                Update::Ended { outcome, .. } => outcomes.push(outcome),
                Update::Event {
                    run,
                    event: Event::PermissionRequested { id, .. } | Event::QuestionAsked { id, .. },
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

    const STEPS: &str = "[[steps]]\nagent = \"first\"\n\
                         [[steps]]\nagent = \"second\"\nask = \"Go on?\"\n";

    #[tokio::test]
    async fn a_flow_hands_over_from_agent_to_agent() {
        let agents = [("first", "found"), ("second", "echo")];
        let (dir, mut live) = launch_flow(&agents, STEPS, "fix it").await;
        let outcomes = finish(&mut live).await;
        assert_eq!(outcomes.len(), 3);
        let expected = "<request>\nfix it\n</request>\n\n\
                        <handoff from=\"first\">\nfound 0\n</handoff>";
        assert_eq!(text(&outcomes[2]), expected);
        let runs = dir.path().join(".staffetta/runs");
        let logged = runlog::read::<RunInfo, StepEvent>(&runs, live.id()).unwrap();
        assert_eq!(logged.run.flow.as_deref(), Some("f"));
        let last = &logged.entries.last().unwrap().event.event;
        assert!(matches!(last, Event::Finished { .. }));
    }

    #[tokio::test]
    async fn a_no_ends_the_flow() {
        let agents = [("first", "found"), ("second", "echo")];
        let (_dir, mut live) = launch_flow(&agents, STEPS, "x").await;
        let mut started = 0;
        let mut last = None;
        while let Some(update) = live.next().await {
            match update {
                Update::Started { .. } => started += 1,
                Update::Event {
                    run,
                    event: Event::QuestionAsked { id, .. },
                    ..
                } => live.answer(&run, &id, false),
                Update::Ended { outcome, .. } => last = Some(outcome),
                _ => {}
            }
        }
        assert_eq!((started, last), (2, Some(Outcome::Stopped)));
    }

    #[tokio::test]
    async fn stopping_a_flow_stops_its_agent() {
        let agents = [("first", "wait"), ("second", "echo")];
        let (_dir, mut live) = launch_flow(&agents, STEPS, "x").await;
        let mut started = 0;
        while started < 2 {
            if let Some(Update::Started { .. }) = live.next().await {
                started += 1;
            }
        }
        live.stop();
        let outcomes = finish(&mut live).await;
        assert_eq!(outcomes, [Outcome::Stopped, Outcome::Stopped]);
    }

    /// The program in `examples/`, which Cargo builds together with the tests.
    fn example() -> String {
        // Where tests are, below the build folder, depends on the version of Cargo.
        let test = std::env::current_exe().unwrap();
        let name = format!("examples/flow{}", std::env::consts::EXE_SUFFIX);
        let program = test
            .ancestors()
            .map(|folder| folder.join(&name))
            .find(|program| program.is_file())
            .expect("the example is built");
        format!("command = ['{}']", program.display())
    }

    #[tokio::test]
    async fn a_program_can_decide_what_runs() {
        let agents = [("first", "one"), ("second", "echo")];
        let (_dir, mut live) = launch_flow(&agents, &example(), "go").await;
        let outcomes = finish(&mut live).await;
        assert_eq!(text(&outcomes[2]), "\"one 0\" + \"go\", true");
    }

    #[tokio::test]
    async fn a_program_that_breaks_says_why() {
        let (_dir, mut live) = launch_flow(&[], &example(), "crash").await;
        let outcomes = finish(&mut live).await;
        let Outcome::Failed { error } = &outcomes[0] else {
            panic!("{outcomes:?}");
        };
        assert!(error.contains("something went wrong"), "{error}");
    }

    #[tokio::test]
    async fn a_flow_with_a_missing_agent_does_not_start() {
        let (_dir, harness) = project(&[("first", "x")]);
        let file = harness.project().folder().join("flows/f.toml");
        fs::write(file, format!("description = \"F\"\n{STEPS}")).unwrap();
        let error = harness.launch_flow("f", "x".to_owned()).await.unwrap_err();
        assert!(error.to_string().contains("agent second: "), "{error}");
    }

    #[tokio::test]
    async fn an_eval_compares_versions_on_every_case() {
        let (dir, harness) = project(&[("first", "good")]);
        let prompt = harness.project().agents_folder().join("first/1-a.md");
        staffetta_core::version::save(harness.project(), "first").unwrap();
        fs::write(prompt, "bad").unwrap();
        let cases = harness.project().evals_folder("first");
        fs::create_dir_all(&cases).unwrap();
        for (name, word) in [("one", "good"), ("two", "o")] {
            let case = format!("request = \"x\"\n[expect]\ncontains = [\"{word}\"]\n");
            fs::write(cases.join(format!("{name}.toml")), case).unwrap();
        }
        let plan = harness.plan_eval("first", vec![], vec![], 1).await.unwrap();
        assert_eq!(plan.calls(), 4);
        let mut running = harness.run_eval(plan);
        let mut failed = Vec::new();
        while let Some(cell) = running.next().await {
            let cell = cell.unwrap();
            if !cell.passed() {
                failed.push((cell.variant.clone(), cell.case.clone()));
            }
            let run = crate::inspect(harness.project(), &cell.run.unwrap()).unwrap();
            assert!(run.contains("## Received\n\nx\n"), "{run}");
        }
        failed.sort();
        let expected = ["one", "two"].map(|case| ("v2".to_owned(), case.to_owned()));
        assert_eq!(failed, expected);
        let results = dir.path().join(".staffetta/evals/first/results");
        assert_eq!(fs::read_dir(results).unwrap().count(), 1);

        let error = harness
            .plan_eval("first", vec!["v9".parse().unwrap()], vec![], 1)
            .await;
        assert!(error.unwrap_err()[0].contains("no version 9"));
    }

    #[tokio::test]
    async fn a_prompt_runs_on_the_first_model_the_user_has() {
        let (_dir, harness) = project(&[
            (
                "listed",
                "+++\nmodels = [\"claude/huge\", \"claude/big\"]\n+++\nx",
            ),
            ("none", "+++\nmodels = [\"claude/huge\"]\n+++\nx"),
        ]);
        let steps = harness.agent_steps("listed").await.unwrap();
        assert_eq!(steps[0].model_name(), "claude/big");
        assert!(!steps[0].is_a_guess());
        let steps = harness.agent_steps("none").await.unwrap();
        assert_eq!(steps[0].model_name(), "claude");
        assert!(steps[0].is_a_guess());

        let info = RunInfo {
            agent: Some("none".to_owned()),
            flow: None,
            parent: None,
            request: "x".to_owned(),
            steps,
        };
        let mut live = harness.launch(info).await.unwrap();
        let Some(Update::Started { warnings, .. }) = live.next().await else {
            panic!("it did not start");
        };
        assert!(warnings[0].contains("not evaluated"), "{warnings:?}");
        assert!(warnings[0].contains("huge"), "{warnings:?}");
    }

    #[tokio::test]
    async fn an_eval_counts_for_one_text_on_one_model() {
        let prompt = "+++\nmodels = [\"claude/huge\"]\n+++\nx";
        let (_dir, harness) = project(&[("first", prompt)]);
        let cases = harness.project().evals_folder("first");
        fs::create_dir_all(&cases).unwrap();
        for (name, word) in [("one", "x"), ("two", "y")] {
            let case = format!("request = \"x\"\n[expect]\ncontains = [\"{word}\"]\n");
            fs::write(cases.join(format!("{name}.toml")), case).unwrap();
        }
        let score = async |harness: &Harness| harness.agent_steps("first").await.unwrap()[0].score;
        let eval = async |only: Vec<String>| {
            let now = vec!["now".parse().unwrap()];
            let plan = harness.plan_eval("first", now, only, 1).await.unwrap();
            let mut running = harness.run_eval(plan);
            while running.next().await.is_some() {}
        };
        eval(vec!["one".to_owned()]).await;
        assert_eq!(score(&harness).await, None);
        eval(vec![]).await;
        let half = Some(crate::Score {
            passed: 1,
            total: 2,
        });
        assert_eq!(score(&harness).await, half);

        // Another name of the same model, which the agent now lists.
        let file = harness.project().agents_folder().join("first/1-a.md");
        fs::write(&file, "+++\nmodel = \"claude/big\"\n+++\nx").unwrap();
        assert_eq!(score(&harness).await, half);
        let agent = harness.agent("first").unwrap();
        assert_eq!(harness.scores(&agent).unwrap()[0][0].1, half);
        fs::write(&file, "+++\nmodel = \"claude/big\"\n+++\nz").unwrap();
        assert_eq!(score(&harness).await, None);
    }
}
