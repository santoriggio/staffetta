//! Staffetta's own tools, which every CLI reaches through `staffetta tools`.

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Error, Result};
use staffetta_core::project::ORCHESTRATOR;
use staffetta_runner::Harness;
use staffetta_tools::{Custom, Host, Tool, Toolbox, Work, server};
use tokio::runtime::Handle;
use tokio::task::block_in_place;

#[derive(clap::Args)]
pub struct Args {
    /// The tools to offer
    #[arg(long, value_delimiter = ',', required = true)]
    allow: Vec<String>,
    /// Root of the project
    #[arg(long)]
    pub project: PathBuf,
    /// The user's own folder
    #[arg(long)]
    pub personal: Option<PathBuf>,
    /// Where to ask for other agents and flows
    #[arg(long)]
    desk: Option<PathBuf>,
}

pub fn serve(harness: &Harness, args: Args) -> Result<()> {
    let project = harness.project();
    let mut tools = Vec::new();
    let mut custom = Vec::new();
    for name in &args.allow {
        match name.parse::<Tool>() {
            Ok(tool) => tools.push(tool),
            Err(_) => custom.push(user_tool(harness, name)?),
        }
    }
    let mut toolbox = Toolbox::new(project.root(), &project.knowledge_folders(), tools)
        .context("cannot open the project")?
        .with_custom(custom);
    if let Some(desk) = args.desk {
        toolbox = toolbox.with_host(MainProcess {
            desk,
            harness: harness.clone(),
        });
    }
    server::serve(&toolbox, io::stdin().lock(), io::stdout().lock())?;
    Ok(())
}

fn user_tool(harness: &Harness, name: &str) -> Result<Custom> {
    let tool = harness
        .user_tool(name)
        .map_err(|problems| Error::msg(problems.join("\n")).context(format!("tool {name}")))?;
    let root = harness.project().root().to_owned();
    Ok(Custom {
        name: tool.name.clone(),
        description: tool.description.clone(),
        schema: tool.schema(),
        read_only: tool.read_only,
        // The server answers one call at a time and has nothing else to do.
        run: Box::new(move |arguments| {
            block_in_place(|| Handle::current().block_on(tool.run(arguments, &root)))
        }),
    })
}

/// The Staffetta that started the CLI that started this one.
struct MainProcess {
    desk: PathBuf,
    harness: Harness,
}

impl Host for MainProcess {
    /// Those that cannot be read are left out: `staffetta check` says why.
    /// So is the orchestrator, which is the one asking.
    fn list(&self, work: Work) -> Vec<(String, String)> {
        if work == Work::Flow {
            let names = self.harness.flows().unwrap_or_default().into_iter();
            return names
                .filter_map(|found| {
                    let flow = self.harness.flow(&found.name).ok()?;
                    Some((found.name, flow.description))
                })
                .collect();
        }
        self.harness
            .agents()
            .unwrap_or_default()
            .into_iter()
            .filter(|found| found.name != ORCHESTRATOR)
            .filter_map(|found| {
                let agent = self.harness.agent(&found.name).ok()?;
                Some((found.name, agent.description))
            })
            .collect()
    }

    fn run(&self, work: Work, name: &str, request: &str) -> Result<String, String> {
        staffetta_runner::ask(&self.desk, work, name, request)
    }
}
