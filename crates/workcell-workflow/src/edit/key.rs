//! Renaming, inserting and removing the keys of a mapping.

use serde_json::{Map, Value};

use super::doc::Doc;
use super::emit::{self, Context};
use super::{Change, EditError, Order, Plan};
use crate::source::{Entry, NodeId, NodeKind, NodePath, Segment, Style};

type Obj = Map<String, Value>;

/// The mapping and the name of the entry at `at`.
fn split(at: &NodePath) -> Result<(NodePath, &str), EditError> {
    match at.segments().split_last() {
        Some((Segment::Key(name), parents)) => Ok((parents.iter().cloned().collect(), name)),
        _ => Err(EditError::NotKey { at: at.clone() }),
    }
}

/// The entries of the block mapping at `at`, whose keys may be added and removed.
fn block_entries<'d>(
    doc: &'d Doc<'_>,
    at: &NodePath,
    id: NodeId,
) -> Result<&'d [Entry], EditError> {
    let NodeKind::Mapping { flow, entries } = &doc.map.node(id).kind else {
        return Err(EditError::NotMapping { at: at.clone() });
    };
    if *flow {
        return Err(EditError::FlowCollection { at: at.clone() });
    }
    for name in names(doc, id) {
        let mut entry = at.clone();
        entry.push(Segment::Key(name.to_owned()));
        // Refuses a `?` key.
        doc.slot(&entry)?;
    }
    Ok(entries)
}

/// The keys of a mapping, in the order of the text.
fn names<'d>(doc: &'d Doc<'_>, mapping: NodeId) -> Vec<&'d str> {
    let entries = doc.map.entries(mapping).unwrap_or_default();
    entries.into_iter().map(|entry| entry.name).collect()
}

/// The intended data and key order of the mapping at `at`.
fn intended<'p>(
    plan: &'p mut Plan,
    at: &NodePath,
    change_data: impl FnOnce(&mut Obj),
) -> Result<&'p mut Vec<(String, Order)>, EditError> {
    change_data(
        plan.data_mut(at)?
            .as_object_mut()
            .ok_or(EditError::Unreadable)?,
    );
    match plan.order_mut(at)? {
        Order::Map(order) => Ok(order),
        _ => Err(EditError::Unreadable),
    }
}

pub(super) fn rename(
    doc: &Doc<'_>,
    at: &NodePath,
    to: &str,
    plan: &mut Plan,
) -> Result<(), EditError> {
    let (parents, name) = split(at)?;
    let found = doc.target(at)?;
    let slot = doc.slot(at)?.ok_or(EditError::Unreadable)?;
    let key = found.key.ok_or(EditError::Unreadable)?;
    if name == to {
        return Ok(());
    }
    let mapping = doc.map.find(&parents).ok_or(EditError::Unreadable)?.value;
    if names(doc, mapping).contains(&to) {
        return Err(EditError::DuplicateKey {
            at: parents,
            key: to.to_owned(),
        });
    }
    let node = doc.map.node(key);
    let NodeKind::Scalar { style, .. } = node.kind else {
        return Err(EditError::Unreadable);
    };
    let context = Context {
        flow: slot.flow,
        key: true,
    };
    let text = match style {
        Style::SingleQuoted => emit::single_quoted(to).unwrap_or_else(|| emit::double_quoted(to)),
        Style::DoubleQuoted => emit::double_quoted(to),
        _ => emit::string(to, context),
    };
    plan.changes.push(Change {
        range: node.content.clone(),
        text,
    });
    let order = intended(plan, &parents, |object| {
        if let Some(value) = object.remove(name) {
            object.insert(to.to_owned(), value);
        }
    })?;
    for (key, _) in order.iter_mut().filter(|(key, _)| key == name) {
        to.clone_into(key);
    }
    Ok(())
}

pub(super) fn insert(
    doc: &Doc<'_>,
    mapping: &NodePath,
    key: &str,
    value: &Value,
    after: Option<&str>,
    plan: &mut Plan,
) -> Result<(), EditError> {
    let id = doc.target(mapping)?.value;
    let entries = block_entries(doc, mapping, id)?;
    let names = names(doc, id);
    if names.contains(&key) {
        return Err(EditError::DuplicateKey {
            at: mapping.clone(),
            key: key.to_owned(),
        });
    }
    let index = match after {
        None => entries.len().checked_sub(1).ok_or(EditError::Unreadable)?,
        Some(after) => names
            .iter()
            .position(|name| *name == after)
            .ok_or_else(|| {
                let mut at = mapping.clone();
                at.push(Segment::Key(after.to_owned()));
                EditError::NotFound { at }
            })?,
    };
    let previous = entries.get(index).ok_or(EditError::Unreadable)?;
    let first = entries.first().ok_or(EditError::Unreadable)?;
    let column = doc.key_column(first.key);
    let end = doc.entry_end(previous.key, previous.value);
    let point = doc.after_deeper_comments(doc.lines_end(end), column);
    let layout = doc.layout(point.saturating_sub(1));
    let lines = emit::entry(key, value, column, layout);
    plan.changes.push(doc.insert_lines(point, lines));

    let order = intended(plan, mapping, |object| {
        object.insert(key.to_owned(), value.clone());
    })?;
    order.insert(index + 1, (key.to_owned(), Order::of_value(value)));
    Ok(())
}

pub(super) fn remove(doc: &Doc<'_>, at: &NodePath, plan: &mut Plan) -> Result<(), EditError> {
    let (parents, name) = split(at)?;
    let found = doc.target(at)?;
    let key = found.key.ok_or(EditError::Unreadable)?;
    let mapping = doc.map.find(&parents).ok_or(EditError::Unreadable)?.value;
    let entries = block_entries(doc, &parents, mapping)?;
    if entries.len() < 2 {
        return Err(EditError::LastEntry { at: at.clone() });
    }
    doc.plain_tree(found.value, at)?;
    let index = entries
        .iter()
        .position(|entry| entry.key == key)
        .ok_or(EditError::Unreadable)?;

    let start = doc.map.node(key).content.start;
    let line = doc.line_start(start);
    // Comments indented deeper than the key belong to its value and go with it.
    let end = doc.lines_end(doc.entry_end(key, found.value));
    let end = doc.after_deeper_comments(end, doc.column(start));
    if doc.text[line..start].trim().is_empty() {
        let floor = index.checked_sub(1).map_or(0, |before| {
            let before = entries[before];
            doc.entry_end(before.key, before.value)
        });
        let from = doc.comments_start(line, doc.column(start), floor);
        plan.changes
            .push(doc.remove_lines(doc.with_separator(from, end, index == 0)));
    } else {
        // The first key of a list item shares the dash's line: what follows moves up to it.
        let rest = &doc.text[end..];
        let next = end + rest.len() - rest.trim_start().len();
        plan.changes.push(Change {
            range: start..next,
            text: String::new(),
        });
    }

    let order = intended(plan, &parents, |object| {
        object.remove(name);
    })?;
    order.retain(|(key, _)| key != name);
    Ok(())
}
