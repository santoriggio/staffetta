//! `staffetta check`: what is wrong, before running anything.

use std::process::ExitCode;

use anyhow::Result;
use staffetta_runner::{Findings, Harness};

pub async fn run(harness: &Harness) -> Result<ExitCode> {
    println!("{} is valid", harness.project().folder().display());
    let mut valid = true;
    for name in harness.agents()? {
        let steps = harness.agent(&name).and_then(|agent| harness.steps(&agent));
        let (count, found) = match steps {
            Ok(steps) => (steps.len(), harness.check(&steps).await),
            Err(problems) => (0, broken(problems)),
        };
        let prompts = if count == 1 { "prompt" } else { "prompts" };
        valid &= report(
            &format!("agent {name}"),
            &format!(" ({count} {prompts})"),
            &found,
        );
    }
    for name in harness.flows()? {
        let found = match harness.flow(&name) {
            Ok(flow) => harness.check_flow(&flow).await,
            Err(problems) => broken(problems),
        };
        valid &= report(&format!("flow {name}"), "", &found);
    }
    for name in harness.user_tools()? {
        let found = harness.user_tool(&name).err().map(broken);
        valid &= report(&format!("tool {name}"), "", &found.unwrap_or_default());
    }
    Ok(if valid {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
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
