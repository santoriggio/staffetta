//! Staffetta's own tools, which every CLI reaches through `staffetta tools`.

use std::env;
use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use staffetta_core::adapter::ToolServer;
use staffetta_core::project::Project;
use staffetta_tools::{SERVER_NAME, Tool, Toolbox, server};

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

/// Splits the names given for an agent between Staffetta's tools and the
/// built-in ones of the CLI, which keep the CLI's names.
pub fn split(project: &Project, names: Vec<String>) -> Result<(Vec<ToolServer>, Vec<String>)> {
    let (own, builtin): (Vec<_>, Vec<_>) = names
        .into_iter()
        .partition(|name| name.parse::<Tool>().is_ok());
    if own.is_empty() {
        return Ok((Vec::new(), builtin));
    }
    let root = project
        .root()
        .to_str()
        .context("the path of the project is not valid text")?;
    let server = ToolServer {
        name: SERVER_NAME.to_owned(),
        command: env::current_exe()?,
        args: vec![
            "tools".to_owned(),
            "--project".to_owned(),
            root.to_owned(),
            "--allow".to_owned(),
            own.join(","),
        ],
    };
    Ok((vec![server], builtin))
}
