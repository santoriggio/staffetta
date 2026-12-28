mod check;
mod log;
mod models;
mod run;
mod tools;

use std::env;
use std::io::{self, IsTerminal};
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use staffetta_core::project::Project;
use staffetta_runner::Harness;

/// A bare harness for coding agents, in your terminal.
#[derive(Parser)]
#[command(version, after_help = "Without a command, opens the interface.")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create a .staffetta folder here
    Init,
    /// Check the configuration, agents, flows and tools. Runs no model
    Check,
    /// List the models of each system and their options
    Models(models::Args),
    /// Offer Staffetta's tools to an agent, over MCP. Started by the CLIs
    #[command(hide = true)]
    Tools(tools::Args),
    /// Run one prompt
    Run(run::PromptArgs),
    /// Run one agent
    Try(run::AgentArgs),
    /// Run one flow
    Flow(run::FlowArgs),
    /// List the logged runs, newest first
    Runs,
    /// Show the log of a run
    Log {
        /// Run id, or the newest run if left out
        id: Option<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match execute(Cli::parse().command).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn execute(command: Option<Command>) -> Result<ExitCode> {
    let cwd = env::current_dir()?;
    let Some(command) = command else {
        if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
            bail!("the interface needs a terminal: see `staffetta help` for the commands");
        }
        staffetta_tui::run(Harness::new(Project::discover(&cwd)?)).await?;
        return Ok(ExitCode::SUCCESS);
    };
    if let Command::Init = command {
        let project = Project::init(&cwd)?;
        println!("Created {}", project.folder().display());
        return Ok(ExitCode::SUCCESS);
    }
    let start = match &command {
        // CLIs may start it from another folder.
        Command::Tools(args) => &args.project,
        _ => &cwd,
    };
    let project = Project::discover(start)?;
    let harness = Harness::new(project);
    let project = harness.project();
    match command {
        Command::Init => unreachable!("handled above"),
        Command::Check => return check::run(&harness).await,
        Command::Tools(args) => tools::serve(&harness, args)?,
        Command::Models(args) => models::show(&harness, args).await?,
        Command::Run(args) => return run::prompt(&harness, args).await,
        Command::Try(args) => return run::agent(&harness, args).await,
        Command::Flow(args) => return run::flow(&harness, args).await,
        Command::Runs => log::list(project)?,
        Command::Log { id } => log::show(project, id)?,
    }
    Ok(ExitCode::SUCCESS)
}
