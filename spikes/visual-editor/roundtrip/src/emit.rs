//! A tiny block-style YAML emitter for new entries (insert), shared by candidates that take
//! text. Not a candidate itself.

use serde_json::{Map, Value};

fn needs_quotes(s: &str) -> bool {
    if s.is_empty() || s != s.trim() {
        return true;
    }
    let first = s.chars().next().unwrap_or(' ');
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) {
        return true;
    }
    if s.contains(": ") || s.contains(" #") || s.ends_with(':') {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
    ) {
        return true;
    }
    s.parse::<f64>().is_ok()
}

/// A scalar as YAML text. Strings are plain when safe, else double-quoted.
pub fn scalar_text(v: &Value) -> String {
    match v {
        Value::String(s) if !needs_quotes(s) => s.clone(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Null => "null".to_owned(),
        other => other.to_string(),
    }
}

fn emit_map(m: &Map<String, Value>, indent: usize, out: &mut Vec<String>) {
    let pad = " ".repeat(indent);
    for (key, v) in m {
        match v {
            Value::Object(inner) if !inner.is_empty() => {
                out.push(format!("{pad}{key}:"));
                emit_map(inner, indent + 2, out);
            }
            Value::Array(items) if !items.is_empty() => {
                out.push(format!("{pad}{key}:"));
                for item in items {
                    out.push(format!("{pad}  - {}", scalar_text(item)));
                }
            }
            Value::Object(_) => out.push(format!("{pad}{key}: {{}}")),
            Value::Array(_) => out.push(format!("{pad}{key}: []")),
            scalar => out.push(format!("{pad}{key}: {}", scalar_text(scalar))),
        }
    }
}

/// A mapping as block YAML at column 0, ending in a newline.
pub fn mapping_text(entry: &Value) -> String {
    let mut lines = Vec::new();
    if let Value::Object(m) = entry {
        emit_map(m, 0, &mut lines);
    }
    lines.join("\n") + "\n"
}

/// A sequence item (`- name:` and its body) with the dash at column `dash`, ending in a newline.
pub fn item_text(entry: &Value, dash: usize) -> String {
    let mut lines = Vec::new();
    if let Value::Object(m) = entry {
        emit_map(m, dash + 2, &mut lines);
    }
    if let Some(first) = lines.first_mut() {
        let rest = first[dash + 2..].to_owned();
        *first = format!("{}- {rest}", " ".repeat(dash));
    }
    lines.join("\n") + "\n"
}
