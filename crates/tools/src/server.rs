//! The Model Context Protocol over standard input and output: JSON-RPC, one
//! message per line. Only the part that tools need.

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

use crate::{SERVER_NAME, Toolbox};

/// Used if the client does not name one.
const PROTOCOL: &str = "2025-06-18";

/// Answers until the input ends.
pub fn serve(toolbox: &Toolbox, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => answer(toolbox, &message),
            Err(error) => Some(json!({
                "id": null,
                "error": {"code": -32700, "message": error.to_string()},
            })),
        };
        if let Some(mut answer) = answer {
            answer["jsonrpc"] = json!("2.0");
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// `None` for notifications, which want no answer.
fn answer(toolbox: &Toolbox, message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let params = &message["params"];
    let result = match message["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": toolbox.describe() }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let result = toolbox.call(name, params["arguments"].clone());
            let is_error = result.is_err();
            let text = result.unwrap_or_else(|error| error);
            json!({"content": [{"type": "text", "text": text}], "isError": is_error})
        }
        method => {
            let error = json!({"code": -32601, "message": format!("unknown method {method}")});
            return Some(json!({"id": id, "error": error}));
        }
    };
    Some(json!({"id": id, "result": result}))
}
