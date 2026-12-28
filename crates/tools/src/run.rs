//! `run_agent` and `run_flow`: let an agent hand work to others.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Host, Work};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentArguments {
    pub agent: String,
    pub request: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowArguments {
    pub flow: String,
    pub request: String,
}

fn word(work: Work) -> &'static str {
    match work {
        Work::Agent => "agent",
        Work::Flow => "flow",
    }
}

pub fn describe(work: Work, host: Option<&dyn Host>) -> (String, Value, Value) {
    let word = word(work);
    let known = host.map(|host| host.list(work)).unwrap_or_default();
    let what = match work {
        Work::Agent => "Run another agent and get its answer.",
        Work::Flow => "Run a flow, which is a series of agents, and get the last answer.",
    };
    let mut description = format!(
        "{what} It sees only the request, not this conversation. The user watches it work."
    );
    if known.is_empty() {
        description.push_str(&format!(" There are no {word}s to run yet."));
    } else {
        description.push_str("\n\nThere are:");
        for (name, what) in &known {
            description.push_str(&format!("\n- {name}: {what}"));
        }
    }
    let names: Vec<_> = known.into_iter().map(|(name, _)| name).collect();
    let mut name = json!({"type": "string", "description": format!("Name of the {word}.")});
    if !names.is_empty() {
        name["enum"] = json!(names);
    }
    let request = json!({
        "type": "string",
        "description": "What it has to do, with everything it needs to know.",
    });
    (
        description,
        json!({word: name, "request": request}),
        json!([word, "request"]),
    )
}

pub fn run(
    work: Work,
    host: Option<&dyn Host>,
    name: &str,
    request: &str,
) -> Result<String, String> {
    let word = word(work);
    let host = host.ok_or_else(|| format!("{word}s cannot be started from here"))?;
    let known = host.list(work);
    if !known.iter().any(|(known, _)| known == name) {
        let known: Vec<_> = known.into_iter().map(|(name, _)| name).collect();
        let known = known.join(", ");
        return Err(format!(
            "there is no {word} \"{name}\" (there are: {known})"
        ));
    }
    host.run(work, name, request)
}
