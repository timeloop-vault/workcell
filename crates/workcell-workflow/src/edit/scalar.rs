//! Replacing one scalar with another.

use serde_json::Value;

use super::doc::{Doc, Slot};
use super::emit::{self, Context};
use super::{Change, EditError, Plan};
use crate::source::{Node, NodeKind, NodePath, Style};

pub(super) fn replace(
    doc: &Doc<'_>,
    at: &NodePath,
    value: &Value,
    plan: &mut Plan,
) -> Result<(), EditError> {
    let found = doc.target(at)?;
    let node = doc.map.node(found.value);
    let NodeKind::Scalar { style, .. } = node.kind else {
        return Err(EditError::NotScalar { at: at.clone() });
    };
    if value.is_array() || value.is_object() {
        return Err(EditError::CollectionValue { at: at.clone() });
    }
    let slot = doc.slot(at)?;
    let old = plan.data_mut(at)?;
    // The same value keeps the text as it is written.
    if old == value {
        return Ok(());
    }
    *old = value.clone();
    plan.changes
        .push(splice(doc, node, style, slot.as_ref(), value));
    Ok(())
}

fn splice(doc: &Doc<'_>, node: &Node, style: Style, slot: Option<&Slot>, value: &Value) -> Change {
    let block = matches!(style, Style::Literal | Style::Folded);
    let absent = style == Style::Absent;
    let flow = slot.is_some_and(|slot| slot.flow);
    // A left out value goes after its colon or dash, with a space before it.
    let (start, end, lead) = match slot {
        Some(slot) if absent => {
            let lead = if slot.bare_key { ": " } else { " " };
            (slot.marker_end, slot.marker_end, lead)
        }
        _ => (node.start, node.content.end, ""),
    };
    // Block text runs to the end of its last line, and has its comment on its header line.
    let comment = if block {
        doc.comment_after(start + 1 + indicators(doc, start).len())
    } else {
        doc.comment_after(end)
    };
    let eol = doc.eol(start);

    if let (false, Some(slot), Value::String(text)) = (flow, &slot, value)
        && (block || text.contains('\n'))
    {
        let step = doc.layout(start).step;
        let content = if block {
            content_column(doc, start, node, slot.column)
        } else {
            None
        };
        let content = content.unwrap_or(slot.column + step);
        // A comment at the indentation of the text or deeper would be read as a line of it.
        let comments = deepest_comment(doc, doc.lines_end(end));
        let content = content.max(comments.map_or(0, |column| column + 1));
        let written = (style == Style::Folded)
            .then(|| emit::folded(text, slot.column, content, comment, eol))
            .flatten()
            .or_else(|| emit::literal(text, slot.column, content, comment, eol));
        if let Some(mut written) = written {
            let mut end = doc.lines_end(end);
            if written.ends_with(&format!("{eol}{eol}")) {
                end = doc.blank_end(end);
            } else if !doc.after_break(end) {
                written.truncate(written.len() - eol.len());
            }
            written.insert_str(0, lead);
            return Change {
                range: start..end,
                text: written,
            };
        }
    }

    let context = Context { flow, key: false };
    let written = match (style, value) {
        (Style::SingleQuoted, Value::String(text)) => {
            emit::single_quoted(text).unwrap_or_else(|| emit::double_quoted(text))
        }
        (Style::DoubleQuoted, Value::String(text)) => emit::double_quoted(text),
        _ => emit::scalar(value, context),
    };
    let mut written = format!("{lead}{written}");
    let mut end = end;
    if block {
        // The header's line and the lines of the text become one line.
        end = doc.lines_end(end);
        if let Some(comment) = comment {
            written = format!("{written} {comment}");
        }
        if doc.after_break(end) {
            written.push_str(eol);
        }
    }
    Change {
        range: start..end,
        text: written,
    }
}

/// The column of the deepest comment among the blank and comment lines from `from`, a line start.
fn deepest_comment(doc: &Doc<'_>, mut from: usize) -> Option<usize> {
    let mut deepest = None;
    while from < doc.text.len() {
        let next = doc.next_line(from);
        let line = &doc.text[from..next];
        let body = line.trim_start_matches(' ');
        if body.starts_with('#') {
            deepest = deepest.max(Some(line.len() - body.len()));
        } else if !body.trim().is_empty() {
            break;
        }
        from = next;
    }
    deepest
}

/// The chomping and indentation indicators after the `|` or `>` at `header`.
pub(super) fn indicators<'a>(doc: &Doc<'a>, header: usize) -> &'a str {
    let text: &'a str = doc.text;
    let rest = &text[header + 1..];
    let after = rest.trim_start_matches(|c: char| matches!(c, '+' | '-' | '0'..='9'));
    &rest[..rest.len() - after.len()]
}

/// The column the lines of existing block text are at.
fn content_column(doc: &Doc<'_>, header: usize, node: &Node, parent: usize) -> Option<usize> {
    let indicator = indicators(doc, header).chars().find_map(|c| c.to_digit(10));
    if let Some(by) = indicator {
        return usize::try_from(by).ok().map(|by| parent + by);
    }
    let line = doc.text[node.content.clone()]
        .split(['\r', '\n'])
        .next()
        .filter(|line| !line.trim().is_empty())?;
    // The content begins at its first line or at that line's first character.
    let before = &doc.text[doc.line_start(node.content.start)..node.content.start];
    let column = before.len() + line.len() - line.trim_start_matches(' ').len();
    (column > parent).then_some(column)
}
