//! `staffetta models`: what each system offers.

use anyhow::{Context, Error, Result};
use staffetta_core::catalog::{Catalog, Model, Source};
use staffetta_runner::Harness;

#[derive(clap::Args)]
pub struct Args {
    /// Show one system, or one model with its options
    #[arg(value_name = "SYSTEM[/MODEL]")]
    choice: Option<String>,
    /// Ask the systems again instead of using the last answer
    #[arg(long)]
    refresh: bool,
}

pub async fn show(harness: &Harness, args: Args) -> Result<()> {
    let project = harness.project();
    let mut catalog = Catalog::open(&project.cache_folder());
    let (only, model) = match args.choice.as_deref() {
        Some(choice) => match choice.split_once('/') {
            Some((system, model)) => (Some(system), Some(model)),
            None => (Some(choice), None),
        },
        None => (None, None),
    };
    let names: Vec<&str> = match only {
        Some(name) => vec![name],
        None => project
            .config()
            .systems
            .keys()
            .map(String::as_str)
            .collect(),
    };
    for (at, name) in names.iter().enumerate() {
        let system = harness.system(name).map_err(Error::msg)?;
        let adapter = harness.adapter(name).map_err(Error::msg)?;
        let source = Source {
            name,
            system,
            adapter: adapter.as_ref(),
            cwd: project.root(),
        };
        if args.refresh {
            catalog.forget(name);
        }
        if let Some(model) = model {
            let model = catalog
                .model(source, model)
                .await?
                .with_context(|| format!("{name} does not offer the model \"{model}\""))?;
            println!("{name}/{}  {}", model.id, model.name);
            print_options(model);
            return Ok(());
        }
        if at > 0 {
            println!();
        }
        println!("{name}  (from {})", system.command);
        // One system that does not answer must not hide the others.
        match catalog.models(source).await {
            Ok(models) => {
                let width = models.iter().map(|m| m.id.len()).max().unwrap_or(0);
                for model in models {
                    println!("  {:width$}  {}", model.id, model.name);
                }
            }
            Err(error) => println!("  {error}"),
        }
        for extra in &system.extra_models {
            println!("  {extra}  (added by you)");
        }
    }
    Ok(())
}

/// The default value is in brackets, as in the model picker.
fn print_options(model: &Model) {
    let options = model.options.as_deref().unwrap_or_default();
    if options.is_empty() {
        println!("  no options");
    }
    let width = options.iter().map(|o| o.id.len()).max().unwrap_or(0);
    for option in options {
        let values: Vec<_> = option
            .values
            .iter()
            .map(|v| match &option.default {
                Some(default) if *default == v.value => format!("[{}]", v.value),
                _ => v.value.clone(),
            })
            .collect();
        println!("  {:width$}  {}", option.id, values.join("  "));
    }
}
