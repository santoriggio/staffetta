//! `staffetta check`: what is wrong, before running anything.

use std::process::ExitCode;

use anyhow::Result;
use staffetta_core::project::{Found, Level};
use staffetta_runner::{Findings, Harness, describe_score};

pub async fn run(harness: &Harness) -> Result<ExitCode> {
    println!("{} is valid", harness.project().folder().display());
    let mut valid = true;
    if let Some(personal) = harness.project().personal() {
        println!("{} is used too", personal.display());
    }
    for agent in harness.agents()? {
        let (steps, found) = match harness.agent_steps(&agent.name).await {
            Ok(steps) => {
                let found = harness.check(&steps).await;
                (steps, found)
            }
            Err(problems) => (Vec::new(), broken(problems)),
        };
        let count = steps.len();
        let prompts = if count == 1 { "prompt" } else { "prompts" };
        let details = format!(" ({count} {prompts}){}", origin(&agent));
        valid &= report(&format!("agent {}", agent.name), &details, &found);
        for step in &steps {
            let score = describe_score(step.score);
            let instead = step.instead.as_ref();
            let instead = instead.map(|reason| format!(", because {reason}"));
            let (name, model) = (&step.name, step.model_name());
            println!("  {name}: {model}, {score}{}", instead.unwrap_or_default());
        }
    }
    for flow in harness.flows()? {
        let name = &flow.name;
        let found = match harness.flow(name) {
            Ok(flow) => harness.check_flow(&flow).await,
            Err(problems) => broken(problems),
        };
        valid &= report(&format!("flow {name}"), origin(&flow), &found);
    }
    for tool in harness.user_tools()? {
        let name = &tool.name;
        let found = harness.user_tool(name).err().map(broken);
        valid &= report(
            &format!("tool {name}"),
            origin(&tool),
            &found.unwrap_or_default(),
        );
    }
    Ok(if valid {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Where it comes from, if that may surprise.
fn origin(found: &Found) -> &'static str {
    match found.level {
        Level::Personal => ", personal",
        Level::Project if found.hides_personal => ", used instead of your personal one",
        Level::Project => "",
    }
}

fn broken(problems: Vec<String>) -> Findings {
    Findings {
        problems,
        warnings: Vec::new(),
    }
}

/// Returns whether it is valid.
fn report(what: &str, details: &str, found: &Findings) -> bool {
    let valid = found.problems.is_empty();
    if valid {
        println!("{what} is valid{details}");
    } else {
        println!("{what} has problems:");
    }
    for problem in found.problems.iter().chain(&found.warnings) {
        println!("  - {}", problem.trim_end().replace('\n', "\n    "));
    }
    valid
}
