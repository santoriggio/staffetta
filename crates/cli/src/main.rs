use std::env;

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
}

fn main() -> Result<()> {
    let cwd = env::current_dir()?;
    match Cli::parse().command {
        Command::Init => {
            let project = Project::init(&cwd)?;
            println!("Created {}", project.folder().display());
        }
        Command::Check => {
            let project = Project::discover(&cwd)?;
            println!("{} is valid", project.folder().display());
        }
    }
    Ok(())
}
