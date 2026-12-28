//! Finding declared systems by name.

use anyhow::{Context, Result, bail};
use staffetta_adapters::adapter_for;
use staffetta_core::adapter::Adapter;
use staffetta_core::project::{Project, System};

pub fn system<'a>(project: &'a Project, name: &str) -> Result<&'a System> {
    let systems = &project.config().systems;
    let Some(system) = systems.get(name) else {
        let known: Vec<_> = systems.keys().map(String::as_str).collect();
        bail!(
            "no system is called \"{name}\" (declared: {})",
            known.join(", ")
        );
    };
    Ok(system)
}

pub fn adapter(name: &str, system: &System) -> Result<Box<dyn Adapter>> {
    adapter_for(system).with_context(|| format!("Staffetta cannot start \"{name}\" yet"))
}
