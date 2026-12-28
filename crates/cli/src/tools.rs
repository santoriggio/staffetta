//! Staffetta's own tools, which every CLI reaches through `staffetta tools`.

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use staffetta_core::project::Project;
use staffetta_tools::{Tool, Toolbox, server};

#[derive(clap::Args)]
pub struct Args {
    /// The tools to offer
    #[arg(long, value_delimiter = ',', required = true)]
    allow: Vec<Tool>,
    /// Root of the project
    #[arg(long)]
    pub project: PathBuf,
}

pub fn serve(project: &Project, args: Args) -> Result<()> {
    let toolbox = Toolbox::new(project.root(), &project.knowledge_folder(), args.allow)
        .context("cannot open the project")?;
    server::serve(&toolbox, io::stdin().lock(), io::stdout().lock())?;
    Ok(())
}
