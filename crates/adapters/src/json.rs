//! Lenient reading of JSON that other programs send.

use serde_json::Value;

/// The elements of a list, or nothing if it is not one.
pub fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// The text, or an empty one if it is not text.
pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}
