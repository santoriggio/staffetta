//! `run_agent`: lets an agent hand work to another one.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::Host;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    agent: String,
    request: String,
}

pub fn describe(host: Option<&dyn Host>) -> (String, Value, Value) {
    let agents = host.map(Host::agents).unwrap_or_default();
    let mut description = "Run another agent and get its answer. It sees only the request, not \
                           this conversation. The user watches it work."
        .to_owned();
    if agents.is_empty() {
        description.push_str(" There are no other agents yet.");
    } else {
        description.push_str("\n\nAgents:");
        for (name, what) in &agents {
            description.push_str(&format!("\n- {name}: {what}"));
        }
    }
    let names: Vec<_> = agents.into_iter().map(|(name, _)| name).collect();
    let mut agent = json!({"type": "string", "description": "Name of the agent."});
    if !names.is_empty() {
        agent["enum"] = json!(names);
    }
    (
        description,
        json!({
            "agent": agent,
            "request": {"type": "string", "description": "What it has to do, with everything it needs to know."},
        }),
        json!(["agent", "request"]),
    )
}

pub fn run(host: Option<&dyn Host>, arguments: &Arguments) -> Result<String, String> {
    let host = host.ok_or("other agents cannot be started from here")?;
    let known = host.agents();
    if !known.iter().any(|(name, _)| *name == arguments.agent) {
        let known: Vec<_> = known.into_iter().map(|(name, _)| name).collect();
        return Err(format!(
            "there is no agent \"{}\" (there are: {})",
            arguments.agent,
            known.join(", ")
        ));
    }
    host.run(&arguments.agent, &arguments.request)
}
