//! JSON in and out keeps the binding small; plans are a few hundred nodes at most.

use wasm_bindgen::prelude::*;

fn js<T, E: std::fmt::Display>(r: Result<T, E>) -> Result<T, JsError> {
    r.map_err(|e| JsError::new(&e.to_string()))
}

#[wasm_bindgen]
pub fn analyze(input: &str) -> Result<String, JsError> {
    let r = js(querk_core::analyze(input))?;
    js(serde_json::to_string(&r))
}

#[wasm_bindgen]
pub fn diff(before: &str, after: &str) -> Result<String, JsError> {
    let (a, b) = (
        js(querk_core::parse(before))?,
        js(querk_core::parse(after))?,
    );
    js(serde_json::to_string(&querk_core::diff(&a, &b, 1.5)))
}

/// "plan_text", "plan_json", "log", "sql" or "empty".
#[wasm_bindgen]
pub fn classify(input: &str) -> String {
    js(serde_json::to_value(querk_core::classify(input)))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}
