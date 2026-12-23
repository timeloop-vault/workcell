//! Renaming a task and the `then`s that name it.

use serde_json::Value;

use super::doc::Doc;
use super::{EditError, Plan, key, scalar};
use crate::source::{NodeKind, NodePath, Segment};

/// The values of `then` that are not the name of a task.
const DIRECTIVES: [&str; 3] = ["continue", "exit", "end"];

/// The name of a task: the only key of its list item.
fn name(task: &Value) -> Option<&str> {
    let object = task.as_object().filter(|object| object.len() == 1)?;
    object.keys().next().map(String::as_str)
}

fn join(path: &NodePath, segments: impl IntoIterator<Item = Segment>) -> NodePath {
    path.segments().iter().cloned().chain(segments).collect()
}

fn key_of(name: &str) -> Segment {
    Segment::Key(name.to_owned())
}

/// The places of the `then`s of the task list `tasks`, found at `list`, that say `target`.
fn references(list: &NodePath, tasks: &[Value], target: &str) -> Vec<NodePath> {
    let says = |body: &Value| body.get("then").and_then(Value::as_str) == Some(target);
    let mut found = Vec::new();
    for (index, task) in tasks.iter().enumerate() {
        for (task_name, body) in task.as_object().into_iter().flatten() {
            let at = join(list, [Segment::Index(index), key_of(task_name)]);
            if says(body) {
                found.push(join(&at, [key_of("then")]));
            }
            let cases = body.get("switch").and_then(Value::as_array);
            for (number, case) in cases.into_iter().flatten().enumerate() {
                for (case_name, body) in case.as_object().into_iter().flatten() {
                    if says(body) {
                        let case = [
                            key_of("switch"),
                            Segment::Index(number),
                            key_of(case_name),
                            key_of("then"),
                        ];
                        found.push(join(&at, case));
                    }
                }
            }
        }
    }
    found
}

pub(super) fn rename(
    doc: &Doc<'_>,
    list: &NodePath,
    index: usize,
    new: &str,
    plan: &mut Plan,
) -> Result<(), EditError> {
    let id = doc.target(list)?.value;
    if !matches!(doc.map.node(id).kind, NodeKind::Sequence { .. }) {
        return Err(EditError::NotList { at: list.clone() });
    }
    let tasks = plan
        .data_mut(list)?
        .as_array()
        .ok_or(EditError::Unreadable)?
        .clone();
    let at = join(list, [Segment::Index(index)]);
    let Some(task) = tasks.get(index) else {
        return Err(EditError::NotFound { at });
    };
    let Some(old) = name(task) else {
        return Err(EditError::NotTask { at });
    };
    if DIRECTIVES.contains(&new) {
        return Err(EditError::ReservedName {
            name: new.to_owned(),
        });
    }
    if old == new {
        return Ok(());
    }
    if tasks.iter().any(|task| name(task) == Some(new)) {
        return Err(EditError::DuplicateTask {
            at: list.clone(),
            name: new.to_owned(),
        });
    }
    // The references first: their paths hold the old name.
    if !DIRECTIVES.contains(&old) {
        for reference in references(list, &tasks, old) {
            scalar::replace(doc, &reference, &Value::from(new), plan)?;
        }
    }
    key::rename(doc, &join(&at, [key_of(old)]), new, plan)
}
