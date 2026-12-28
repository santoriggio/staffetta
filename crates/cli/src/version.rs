//! `staffetta version`: numbered copies of agents.

use anyhow::{Error, Result};
use staffetta_core::project::Project;
use staffetta_core::version;

#[derive(clap::Subcommand)]
pub enum Command {
    /// List the versions of an agent
    List { agent: String },
    /// Save an agent as it is now
    Save { agent: String },
    /// Show what changed since a version, or between two
    Diff {
        agent: String,
        /// Such as v3
        #[arg(value_parser = parse)]
        from: u32,
        /// The agent as it is now, if left out
        #[arg(value_parser = parse)]
        to: Option<u32>,
    },
    /// Put a version back in place. What is there now is saved first
    Restore {
        agent: String,
        #[arg(value_parser = parse)]
        version: u32,
    },
}

fn parse(text: &str) -> Result<u32, String> {
    let number = text.strip_prefix('v').unwrap_or(text);
    number
        .parse()
        .map_err(|_| "expected a version, such as v3".to_owned())
}

pub fn run(project: &Project, command: Command) -> Result<()> {
    match command {
        Command::List { agent } => {
            for number in version::list(project, &agent)? {
                println!("v{number}");
            }
        }
        Command::Save { agent } => {
            let (number, new) = version::save(project, &agent).map_err(Error::msg)?;
            if new {
                println!("Saved {agent} v{number}");
            } else {
                println!("Nothing has changed since v{number}");
            }
        }
        Command::Diff { agent, from, to } => {
            let changes = version::diff(project, &agent, Some(from), to).map_err(Error::msg)?;
            if changes.is_empty() {
                println!("There is no difference");
            }
            print!("{changes}");
        }
        Command::Restore { agent, version } => {
            let saved = version::restore(project, &agent, version).map_err(Error::msg)?;
            println!("{agent} is v{version} again. What it was before is v{saved}");
        }
    }
    Ok(())
}
