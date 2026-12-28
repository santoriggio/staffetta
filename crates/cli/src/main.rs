mod log;
mod models;
mod run;
mod systems;
mod tools;

use std::env;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use staffetta_core::project::Project;

/// A bare harness for coding agents, in your terminal.
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a .staffetta folder here
    Init,
    /// Check the .staffetta folder and report problems
    Check,
    /// List the models of each system and their options
    Models(models::Args),
    /// Offer Staffetta's tools to an agent, over MCP. Started by the CLIs
    #[command(hide = true)]
    Tools(tools::Args),
    /// Run one prompt and log it
    Run(run::Args),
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

async fn execute(command: Command) -> Result<ExitCode> {
    let cwd = env::current_dir()?;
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
    match command {
        Command::Init => unreachable!("handled above"),
        Command::Check => println!("{} is valid", project.folder().display()),
        Command::Tools(args) => tools::serve(&project, args)?,
        Command::Models(args) => models::show(&project, &cwd, args).await?,
        Command::Run(args) => return run::run(&project, cwd, args).await,
        Command::Runs => log::list(&project)?,
        Command::Log { id } => log::show(&project, id)?,
    }
    Ok(ExitCode::SUCCESS)
}
