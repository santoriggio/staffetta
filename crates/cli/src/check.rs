//! `staffetta check`: what is wrong, before running anything.

use std::process::ExitCode;

use anyhow::Result;
use staffetta_runner::{Findings, Harness};

pub async fn run(harness: &Harness) -> Result<ExitCode> {
    println!("{} is valid", harness.project().folder().display());
    let mut code = ExitCode::SUCCESS;
    for name in harness.agents()? {
        let steps = harness.agent(&name).and_then(|agent| harness.steps(&agent));
        let (count, found) = match steps {
            Ok(steps) => (steps.len(), harness.check(&steps).await),
            Err(problems) => {
                let warnings = Vec::new();
                (0, Findings { problems, warnings })
            }
        };
        if found.problems.is_empty() {
            let prompts = if count == 1 { "prompt" } else { "prompts" };
            println!("agent {name} is valid ({count} {prompts})");
        } else {
            println!("agent {name} has problems:");
            code = ExitCode::FAILURE;
        }
        for problem in found.problems.iter().chain(&found.warnings) {
            println!("  - {}", problem.trim_end().replace('\n', "\n    "));
        }
    }
    Ok(code)
}
