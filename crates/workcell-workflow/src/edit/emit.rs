//! New YAML text for values and keys.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::parse::yaml_options;

/// How new text is indented and broken into lines.
#[derive(Clone, Copy, Debug)]
pub(super) struct Layout {
    /// The columns a nested mapping or block text is indented by.
    pub step: usize,
    /// The columns a list is indented by under its key; 0 puts the dashes under the key.
    pub list_step: usize,
    pub eol: &'static str,
}

/// Where a scalar on one line stands.
#[derive(Clone, Copy, Debug)]
pub(super) struct Context {
    pub flow: bool,
    pub key: bool,
}

pub(super) const BLOCK_VALUE: Context = Context {
    flow: false,
    key: false,
};

/// Words YAML 1.1 reads as booleans or null.
const YAML_11_WORDS: &[&str] = &["y", "n", "yes", "no", "on", "off", "true", "false", "null"];

/// The lines of `key: value` in a block mapping at `column`, each ending in a line break. The
/// recursion is as deep as `value`.
pub(super) fn entry(key: &str, value: &Value, column: usize, layout: Layout) -> String {
    let context = Context {
        flow: false,
        key: true,
    };
    let head = format!("{:column$}{}:", "", string(key, context));
    match value {
        Value::Object(object) if !object.is_empty() => {
            let body = mapping(object, column + layout.step, layout);
            format!("{head}{}{body}", layout.eol)
        }
        Value::Array(items) if !items.is_empty() => {
            let body = list(items, column + layout.list_step, layout);
            format!("{head}{}{body}", layout.eol)
        }
        scalar => format!("{head} {}", value_after_marker(scalar, column, layout)),
    }
}

/// The lines of one `- value` of a block list at `column`.
pub(super) fn item(value: &Value, column: usize, layout: Layout) -> String {
    let head = format!("{:column$}-", "");
    match value {
        Value::Object(object) if !object.is_empty() => {
            // The first key shares the line of the dash.
            let body = mapping(object, column + 2, layout);
            format!("{head} {}", &body[column + 2..])
        }
        Value::Array(items) if !items.is_empty() => {
            // Not `- -`, which cannot be edited item by item.
            let body = list(items, column + 2, layout);
            format!("{head}{}{body}", layout.eol)
        }
        scalar => format!("{head} {}", value_after_marker(scalar, column, layout)),
    }
}

fn mapping(object: &Map<String, Value>, column: usize, layout: Layout) -> String {
    object
        .iter()
        .map(|(key, value)| entry(key, value, column, layout))
        .collect()
}

fn list(items: &[Value], column: usize, layout: Layout) -> String {
    items
        .iter()
        .map(|value| item(value, column, layout))
        .collect()
}

/// A scalar or an empty collection that follows a `:` or `-` in `column`, with its line breaks.
fn value_after_marker(value: &Value, column: usize, layout: Layout) -> String {
    if let Value::String(text) = value
        && text.contains('\n')
        && let Some(block) = literal(text, column, column + layout.step, None, layout.eol)
    {
        return block;
    }
    format!("{}{}", scalar(value, BLOCK_VALUE), layout.eol)
}

/// A value on one line.
pub(super) fn scalar(value: &Value, context: Context) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(boolean) => boolean.to_string(),
        Value::Number(number) => {
            let mut text = number.to_string();
            // `1e300` is a float to some readers only with a point.
            if let Some(exponent) = text.find('e')
                && !text.contains('.')
            {
                text.insert_str(exponent, ".0");
            }
            text
        }
        Value::String(text) => string(text, context),
        Value::Array(_) => "[]".to_owned(),
        Value::Object(_) => "{}".to_owned(),
    }
}

/// A string, plain when it reads back as that string and else in double quotes.
pub(super) fn string(text: &str, context: Context) -> String {
    if reads_plain(text, context) {
        text.to_owned()
    } else {
        double_quoted(text)
    }
}

/// A character that only an escape in double quotes can write safely.
fn is_special(c: char) -> bool {
    (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

fn reads_plain(text: &str, context: Context) -> bool {
    if text.is_empty()
        || text.trim() != text
        || text.chars().any(|c| is_special(c) || c == '\t')
        || YAML_11_WORDS
            .iter()
            .any(|word| text.eq_ignore_ascii_case(word))
        || text == "<<"
        || text.starts_with("---")
        || text.starts_with("...")
    {
        return false;
    }
    let read = |yaml: String| {
        serde_saphyr::from_str_with_options::<Value>(&yaml, yaml_options()).unwrap_or_default()
    };
    let expected = Value::String(text.to_owned());
    let as_value = if context.flow {
        read(format!("[{text}]")) == Value::Array(vec![expected])
    } else {
        read(format!("k: {text}"))
            == Value::Object([("k".to_owned(), expected)].into_iter().collect())
    };
    let as_key = || {
        let zero: Map<String, Value> = [(text.to_owned(), Value::from(0))].into_iter().collect();
        let yaml = if context.flow {
            format!("{{{text}: 0}}")
        } else {
            format!("{text}: 0")
        };
        read(yaml) == Value::Object(zero)
    };
    as_value && (!context.key || as_key())
}

pub(super) fn double_quoted(text: &str) -> String {
    let mut quoted = String::from('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if is_special(c) => {
                // Writing to a string cannot fail.
                let _ = write!(quoted, "\\u{:04X}", u32::from(c));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// `text` in single quotes; `None` when only double quotes can write it.
pub(super) fn single_quoted(text: &str) -> Option<String> {
    (!text.chars().any(is_special)).then(|| format!("'{}'", text.replace('\'', "''")))
}

/// `text` as `|` block text: the header, with `comment` after it, and the lines at column
/// `content`, under a node in column `parent`. Every line ends in a line break. `None` when a
/// block cannot hold the text.
pub(super) fn literal(
    text: &str,
    parent: usize,
    content: usize,
    comment: Option<&str>,
    eol: &str,
) -> Option<String> {
    let lines = text.trim_end_matches('\n').split('\n').collect();
    block('|', text, lines, parent, content, comment, eol)
}

/// `text` as `>` folded text; `None` when folding would not give it back.
pub(super) fn folded(
    text: &str,
    parent: usize,
    content: usize,
    comment: Option<&str>,
    eol: &str,
) -> Option<String> {
    let mut lines = Vec::new();
    // Between two lines that fold, one break of the value takes a blank line more.
    let mut folds = false;
    for line in text.trim_end_matches('\n').split('\n') {
        if !line.is_empty() {
            let indented = line.starts_with([' ', '\t']);
            if folds && !indented {
                lines.push("");
            }
            folds = !indented;
        }
        lines.push(line);
    }
    let written = block('>', text, lines, parent, content, comment, eol)?;
    let probe = format!("{:parent$}k: {written}", "");
    let read: Value = serde_saphyr::from_str_with_options(&probe, yaml_options()).ok()?;
    (read.get("k").and_then(Value::as_str) == Some(text)).then_some(written)
}

fn block(
    indicator: char,
    text: &str,
    lines: Vec<&str>,
    parent: usize,
    content: usize,
    comment: Option<&str>,
    eol: &str,
) -> Option<String> {
    let trailing = text.len() - text.trim_end_matches('\n').len();
    if trailing == text.len() || text.chars().any(|c| c != '\n' && is_special(c)) {
        return None;
    }
    let mut written = indicator.to_string();
    // The indentation cannot be read off a first line that starts with a space.
    let first = lines.iter().find(|line| !line.is_empty());
    if first.is_some_and(|line| line.starts_with([' ', '\t'])) {
        let by = content
            .checked_sub(parent)
            .filter(|by| (1..=9).contains(by));
        written.push_str(&by?.to_string());
    }
    match trailing {
        0 => written.push('-'),
        1 => {}
        _ => written.push('+'),
    }
    if let Some(comment) = comment {
        written.push(' ');
        written.push_str(comment);
    }
    written.push_str(eol);
    let kept = std::iter::repeat_n("", trailing.saturating_sub(1));
    for line in lines.into_iter().chain(kept) {
        if !line.is_empty() {
            // Writing to a string cannot fail.
            let _ = write!(written, "{:content$}{line}", "");
        }
        written.push_str(eol);
    }
    Some(written)
}
