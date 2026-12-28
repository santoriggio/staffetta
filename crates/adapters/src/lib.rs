//! One adapter for each CLI that Staffetta can start.

pub mod claude;
pub mod cursor;
mod json;

use staffetta_core::adapter::Adapter;
use staffetta_core::project::{System, SystemKind};

/// The adapter for a declared system, or `None` if there is not one yet.
pub fn adapter_for(system: &System) -> Option<Box<dyn Adapter>> {
    match system.kind {
        SystemKind::ClaudeCode => Some(Box::new(claude::ClaudeCode::new(system))),
        SystemKind::CursorAgent => Some(Box::new(cursor::Cursor::new(system))),
        SystemKind::GrokBuild => None,
    }
}
