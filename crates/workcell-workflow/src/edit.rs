//! Edits to YAML text that leave everything they do not change byte for byte.
//!
//! An [`Edit`] names a place with a [`NodePath`] and says what to do there. [`apply`] works on YAML
//! data, not only on valid workflows, so an editor can pass through invalid states. It splices new
//! text into the old, reads the result again and returns it only when it holds exactly the intended
//! data, with the keys of every mapping in the intended order. Whatever it cannot do safely it
//! refuses with an [`EditError`].

mod doc;
mod emit;
mod item;
mod key;
mod scalar;
mod task;

use std::ops::Range;

use serde_json::Value;
use thiserror::Error;

use crate::source::{NodeId, NodeKind, NodePath, ROOT, Segment, SourceMap};
use doc::Doc;

/// One change to a YAML document.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Write another scalar where the scalar at `at` is.
    ReplaceScalar {
        /// The scalar.
        at: NodePath,
        /// The new value: null, a boolean, a number or a string.
        value: Value,
    },
    /// Give the mapping entry at `at` another key.
    RenameKey {
        /// The entry.
        at: NodePath,
        /// The new key.
        to: String,
    },
    /// Add an entry to a block mapping.
    InsertKey {
        /// The mapping.
        mapping: NodePath,
        /// The new key.
        key: String,
        /// Its value, written as block YAML.
        value: Value,
        /// The key the new entry follows; `None` puts it last.
        after: Option<String>,
    },
    /// Remove an entry of a block mapping, with the comments that belong to it.
    RemoveKey {
        /// The entry.
        at: NodePath,
    },
    /// Add an item to a block list.
    InsertItem {
        /// The list.
        list: NodePath,
        /// The index the new item gets; the length of the list puts it last.
        index: usize,
        /// The item, written as block YAML.
        item: Value,
    },
    /// Remove an item of a block list, with the comments that belong to it.
    RemoveItem {
        /// The list.
        list: NodePath,
        /// The item.
        index: usize,
    },
    /// Move an item, with the comments that belong to it, within its block list or to another.
    MoveItem {
        /// The list the item is in.
        from: NodePath,
        /// The item.
        index: usize,
        /// The list it moves to, as a path in the text before the move.
        to: NodePath,
        /// The index the item gets, counted after it has been taken out.
        to_index: usize,
    },
}

/// One replaced stretch of the original text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The bytes of the original text that are replaced; empty for an insertion.
    pub range: Range<usize>,
    /// What stands there instead.
    pub text: String,
}

/// The result of an [`Edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edited {
    /// The new text: the original with `changes` applied, and nothing else.
    pub text: String,
    /// The changes, with ranges in the original text, sorted and not overlapping.
    pub changes: Vec<Change>,
}

/// Why an [`Edit`] was refused. Nothing is changed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EditError {
    /// The text is not one valid YAML document.
    #[error("invalid YAML: {message}")]
    Yaml {
        /// What the YAML parser reported.
        message: String,
    },

    /// The places of the nodes in the text cannot be told reliably.
    #[error("the text cannot be edited: its nodes cannot be located reliably")]
    Unreadable,

    /// Nothing is at the path.
    #[error("{}: there is nothing here", place(.at))]
    NotFound {
        /// The missing place.
        at: NodePath,
    },

    /// The place is an alias, or the way to it goes through an alias or a `<<` merge.
    #[error("{}: this is an alias, or reached through an alias or a `<<` merge", place(.at))]
    ThroughAlias {
        /// The place asked for.
        at: NodePath,
    },

    /// Something that would be removed contains an alias.
    #[error("{}: contains an alias", place(.at))]
    HoldsAlias {
        /// What holds the alias.
        at: NodePath,
    },

    /// A node that is edited, holds the edit or is removed has an anchor.
    #[error("{}: has an anchor", place(.at))]
    Anchor {
        /// The anchored node.
        at: NodePath,
    },

    /// A node that is edited, holds the edit or is removed has a tag.
    #[error("{}: has a tag", place(.at))]
    Tag {
        /// The tagged node.
        at: NodePath,
    },

    /// A mapping that is edited, holds the edit or is removed has a `<<` merge key.
    #[error("{}: has a `<<` merge key", place(.at))]
    MergeKey {
        /// The mapping.
        at: NodePath,
    },

    /// Keys cannot be added to or removed from a mapping written with `{ }`.
    #[error("{}: keys cannot be added or removed in a `{{ }}` mapping", place(.at))]
    FlowCollection {
        /// The mapping.
        at: NodePath,
    },

    /// A key is written with `?`.
    #[error("{}: a key written with `?` cannot be edited", place(.at))]
    ExplicitKey {
        /// The entry, or the mapping that has such a key.
        at: NodePath,
    },

    /// A mapping is needed.
    #[error("{}: this is not a mapping", place(.at))]
    NotMapping {
        /// The place.
        at: NodePath,
    },

    /// A mapping entry is needed, and the path leads to the top or to a list item.
    #[error("{}: this is not an entry of a mapping", place(.at))]
    NotKey {
        /// The place.
        at: NodePath,
    },

    /// A scalar is needed, and the place holds a mapping or a list.
    #[error("{}: this is a mapping or a list, not a single value", place(.at))]
    NotScalar {
        /// The place.
        at: NodePath,
    },

    /// The new value of a scalar is a mapping or a list.
    #[error("{}: a single value cannot be replaced with a mapping or a list", place(.at))]
    CollectionValue {
        /// The place.
        at: NodePath,
    },

    /// The mapping already has the key.
    #[error("{}: the key `{key}` already exists", place(.at))]
    DuplicateKey {
        /// The mapping.
        at: NodePath,
        /// The key.
        key: String,
    },

    /// The entry is the only one of its mapping.
    #[error("{}: the last key of a mapping cannot be removed", place(.at))]
    LastEntry {
        /// The entry.
        at: NodePath,
    },

    /// A list is needed.
    #[error("{}: this is not a list", place(.at))]
    NotList {
        /// The place.
        at: NodePath,
    },

    /// Items cannot be inserted into, removed from or moved in a list written with `[ ]`.
    #[error("{}: items cannot be added, removed or moved in a `[ ]` list", place(.at))]
    FlowList {
        /// The list.
        at: NodePath,
    },

    /// The first item of the list is on the line of the dash that holds the list (`- - a`).
    #[error("{}: the list starts on the line of the dash that holds it (`- - `)", place(.at))]
    ParentDash {
        /// The list.
        at: NodePath,
    },

    /// The item is the only one of its list.
    #[error("{}: the last item of a list cannot be removed or moved away", place(.at))]
    LastItem {
        /// The list.
        at: NodePath,
    },

    /// An item cannot get an index past the end of the list.
    #[error("{}: index {index} is past the end of the list", place(.at))]
    IndexOutOfRange {
        /// The list.
        at: NodePath,
        /// The index asked for.
        index: usize,
    },

    /// An item cannot move into itself.
    #[error("{}: an item cannot be moved into itself", place(.at))]
    IntoItself {
        /// The item.
        at: NodePath,
    },

    /// A task is needed: a list item that is a mapping with one key, its name.
    #[error("{}: this is not a task", place(.at))]
    NotTask {
        /// The place.
        at: NodePath,
    },

    /// Another task of the list has the name.
    #[error("{}: there is already a task named `{name}`", place(.at))]
    DuplicateTask {
        /// The task list.
        at: NodePath,
        /// The name.
        name: String,
    },

    /// A task cannot be named like a `then` directive.
    #[error("a task cannot be named `{name}`: `then: {name}` is a directive")]
    ReservedName {
        /// The name.
        name: String,
    },

    /// The new text would not hold the intended data, so it is not returned.
    #[error("the edit cannot be made safely: the new text would not hold the intended data")]
    Mismatch,
}

fn place(at: &NodePath) -> String {
    if at.segments().is_empty() {
        "the top of the document".to_owned()
    } else {
        at.to_string()
    }
}

/// Apply one edit.
///
/// # Errors
///
/// Returns an [`EditError`] that says why the edit is refused.
pub fn apply(text: &str, edit: &Edit) -> Result<Edited, EditError> {
    let doc = Doc::read(text)?;
    let mut plan = Plan::new(&doc)?;
    match edit {
        Edit::ReplaceScalar { at, value } => scalar::replace(&doc, at, value, &mut plan)?,
        Edit::RenameKey { at, to } => key::rename(&doc, at, to, &mut plan)?,
        Edit::InsertKey {
            mapping,
            key,
            value,
            after,
        } => key::insert(&doc, mapping, key, value, after.as_deref(), &mut plan)?,
        Edit::RemoveKey { at } => key::remove(&doc, at, &mut plan)?,
        Edit::InsertItem { list, index, item } => {
            item::insert(&doc, list, *index, item, &mut plan)?;
        }
        Edit::RemoveItem { list, index } => item::remove(&doc, list, *index, &mut plan)?,
        Edit::MoveItem {
            from,
            index,
            to,
            to_index,
        } => item::move_to(&doc, (from, *index), (to, *to_index), &mut plan)?,
    }
    plan.finish(text)
}

/// Rename the task at `index` of the task list `list`, and every `then` of that list, those of
/// switch cases included, that names it. The directives `continue`, `exit` and `end` are never
/// rewritten.
///
/// # Errors
///
/// Returns an [`EditError`] that says why the rename is refused.
pub fn rename_task(
    text: &str,
    list: &NodePath,
    index: usize,
    new: &str,
) -> Result<Edited, EditError> {
    let doc = Doc::read(text)?;
    let mut plan = Plan::new(&doc)?;
    task::rename(&doc, list, index, new, &mut plan)?;
    plan.finish(text)
}

/// Apply edits one after the other, each on the result of the one before; all or nothing.
///
/// # Errors
///
/// Returns the [`EditError`] of the first edit that is refused.
pub fn apply_all(text: &str, edits: &[Edit]) -> Result<String, EditError> {
    edits.iter().try_fold(text.to_owned(), |text, edit| {
        apply(&text, edit).map(|edited| edited.text)
    })
}

/// What an operation wants: the changes to the text, and what the new text must then hold.
struct Plan {
    data: Value,
    /// The key order, which `data` forgets.
    order: Order,
    changes: Vec<Change>,
}

impl Plan {
    /// A plan that changes nothing yet.
    fn new(doc: &Doc<'_>) -> Result<Self, EditError> {
        Ok(Self {
            data: doc.data.clone(),
            order: Order::of_node(&doc.map, ROOT).ok_or(EditError::Unreadable)?,
            changes: Vec::new(),
        })
    }

    /// Splice the changes in and check that the result holds what was intended.
    fn finish(mut self, original: &str) -> Result<Edited, EditError> {
        // An insertion comes before a removal that starts where it is.
        self.changes
            .sort_by_key(|change| (change.range.start, change.range.end));
        let mut text = String::with_capacity(original.len());
        let mut copied = 0;
        for change in &self.changes {
            let kept = original.get(copied..change.range.start);
            text.push_str(kept.ok_or(EditError::Mismatch)?);
            text.push_str(&change.text);
            copied = change.range.end;
        }
        text.push_str(original.get(copied..).ok_or(EditError::Mismatch)?);

        let new = Doc::read(&text).map_err(|_| EditError::Mismatch)?;
        if new.data != self.data || Order::of_node(&new.map, ROOT).as_ref() != Some(&self.order) {
            return Err(EditError::Mismatch);
        }
        Ok(Edited {
            text,
            changes: self.changes,
        })
    }

    /// The intended data at a path that exists.
    fn data_mut(&mut self, at: &NodePath) -> Result<&mut Value, EditError> {
        at.segments()
            .iter()
            .try_fold(&mut self.data, |value, segment| match segment {
                Segment::Key(key) => value.get_mut(key.as_str()),
                Segment::Index(index) => value.get_mut(*index),
            })
            .ok_or(EditError::Unreadable)
    }

    /// The intended key order at a path that exists.
    fn order_mut(&mut self, at: &NodePath) -> Result<&mut Order, EditError> {
        at.segments()
            .iter()
            .try_fold(&mut self.order, |order, segment| match (order, segment) {
                (Order::Map(entries), Segment::Key(name)) => entries
                    .iter_mut()
                    .find(|(key, _)| key == name)
                    .map(|(_, order)| order),
                (Order::List(items), Segment::Index(index)) => items.get_mut(*index),
                _ => None,
            })
            .ok_or(EditError::Unreadable)
    }
}

/// The shape of a document: its lists and the keys of its mappings, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Order {
    Scalar,
    List(Vec<Order>),
    Map(Vec<(String, Order)>),
}

impl Order {
    /// As the text has it, aliases and merges followed. The recursion is as deep as the data,
    /// which serde-saphyr has limited.
    fn of_node(map: &SourceMap<'_>, id: NodeId) -> Option<Self> {
        let id = map.resolve(id);
        Some(match &map.node(id).kind {
            NodeKind::Sequence { items, .. } => Self::List(
                items
                    .iter()
                    .map(|item| Self::of_node(map, *item))
                    .collect::<Option<_>>()?,
            ),
            NodeKind::Mapping { .. } => Self::Map(
                map.entries(id)?
                    .into_iter()
                    .map(|e| Some((e.name.to_owned(), Self::of_node(map, e.value)?)))
                    .collect::<Option<_>>()?,
            ),
            NodeKind::Scalar { .. } | NodeKind::Alias { .. } => Self::Scalar,
        })
    }

    /// As the emitter writes a new value.
    fn of_value(value: &Value) -> Self {
        match value {
            Value::Array(items) => Self::List(items.iter().map(Self::of_value).collect()),
            Value::Object(object) => Self::Map(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::of_value(value)))
                    .collect(),
            ),
            _ => Self::Scalar,
        }
    }
}

#[cfg(test)]
mod tests;
