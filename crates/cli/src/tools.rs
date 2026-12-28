//! Staffetta's own tools, which every CLI reaches through `staffetta tools`.

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use staffetta_core::project::ORCHESTRATOR;
use staffetta_runner::Harness;
use staffetta_tools::{Host, Tool, Toolbox, server};

#[derive(clap::Args)]
pub struct Args {
    /// The tools to offer
    #[arg(long, value_delimiter = ',', required = true)]
    allow: Vec<Tool>,
    /// Root of the project
    #[arg(long)]
    pub project: PathBuf,
    /// Where to ask for other agents
    #[arg(long)]
    desk: Option<PathBuf>,
}

pub fn serve(harness: &Harness, args: Args) -> Result<()> {
    let project = harness.project();
    let mut toolbox = Toolbox::new(project.root(), &project.knowledge_folder(), args.allow)
        .context("cannot open the project")?;
    if let Some(desk) = args.desk {
        toolbox = toolbox.with_host(MainProcess {
            desk,
            harness: harness.clone(),
        });
    }
    server::serve(&toolbox, io::stdin().lock(), io::stdout().lock())?;
    Ok(())
}

/// The Staffetta that started the CLI that started this one.
struct MainProcess {
    desk: PathBuf,
    harness: Harness,
}

impl Host for MainProcess {
    /// Agents that cannot be read are left out: `staffetta check` says why.
    /// So is the orchestrator, which is the one asking.
    fn agents(&self) -> Vec<(String, String)> {
        self.harness
            .agents()
            .unwrap_or_default()
            .into_iter()
            .filter(|name| name != ORCHESTRATOR)
            .filter_map(|name| {
                let agent = self.harness.agent(&name).ok()?;
                Some((name, agent.description))
            })
            .collect()
    }

    fn run(&self, agent: &str, request: &str) -> Result<String, String> {
        staffetta_runner::ask(&self.desk, agent, request)
    }
}
