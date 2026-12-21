//! The edit operations, the shared data model and the candidate trait.

use serde_json::{Map, Value};

/// One step of a path into the document tree.
#[derive(Clone, Debug)]
pub enum Seg {
    K(String),
    I(usize),
}

pub fn k(name: &str) -> Seg {
    Seg::K(name.to_owned())
}

pub fn i(index: usize) -> Seg {
    Seg::I(index)
}

pub type Path = Vec<Seg>;

/// What an editor asks a candidate to do. Task lists are sequences of single-key mappings.
#[derive(Clone, Debug)]
pub enum Op {
    /// Load and save, no edit.
    Identity,
    /// Replace one scalar with a string.
    SetScalar { path: Path, value: String },
    /// Rename the key of the single-entry mapping at `list[idx]`.
    Rename { list: Path, idx: usize, new: String },
    /// Insert `entry` (a single-key mapping) before `list[idx]`.
    Insert {
        list: Path,
        idx: usize,
        entry: Value,
    },
    /// Remove `list[idx]`.
    Remove { list: Path, idx: usize },
    /// Swap `list[idx]` and `list[idx + 1]`.
    Swap { list: Path, idx: usize },
}

/// What a candidate returned.
pub enum Outcome {
    /// Saved text. `applied` is set when the candidate did a different edit than asked, and
    /// `note` when it emulated the edit.
    Text {
        text: String,
        applied: Option<Op>,
        note: Option<String>,
    },
    /// The library has no API for this edit.
    Unsupported(String),
    /// The library returned an error.
    Failed(String),
}

impl Outcome {
    pub fn text(text: String) -> Self {
        Outcome::Text {
            text,
            applied: None,
            note: None,
        }
    }
}

pub trait Candidate {
    fn name(&self) -> &'static str;
    fn run(&self, src: &str, op: &Op) -> Outcome;
}

pub fn lookup<'a>(root: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path {
        cur = match (cur, seg) {
            (Value::Object(m), Seg::K(key)) => m.get(key)?,
            (Value::Array(a), Seg::I(n)) => a.get(*n)?,
            _ => return None,
        };
    }
    Some(cur)
}

pub fn lookup_mut<'a>(root: &'a mut Value, path: &[Seg]) -> Option<&'a mut Value> {
    let mut cur = root;
    for seg in path {
        cur = match (cur, seg) {
            (Value::Object(m), Seg::K(key)) => m.get_mut(key)?,
            (Value::Array(a), Seg::I(n)) => a.get_mut(*n)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// The name of the task at `list[idx]`: the single key of its mapping.
pub fn task_name(root: &Value, list: &[Seg], idx: usize) -> Option<String> {
    let item = lookup(root, list)?.as_array()?.get(idx)?;
    item.as_object()?.keys().next().cloned()
}

fn list_mut<'a>(root: &'a mut Value, list: &[Seg]) -> Result<&'a mut Vec<Value>, String> {
    lookup_mut(root, list)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "list path not found".to_owned())
}

/// Apply an operation to the plain data, giving the data a correct editor must produce.
pub fn apply_value(root: &mut Value, op: &Op) -> Result<(), String> {
    match op {
        Op::Identity => Ok(()),
        Op::SetScalar { path, value } => {
            let target = lookup_mut(root, path).ok_or("scalar path not found")?;
            *target = Value::String(value.clone());
            Ok(())
        }
        Op::Rename { list, idx, new } => {
            let item = list_mut(root, list)?
                .get_mut(*idx)
                .and_then(Value::as_object_mut)
                .ok_or("task not found")?;
            let old = std::mem::take(item);
            let mut renamed = Map::new();
            for (_, v) in old {
                renamed.insert(new.clone(), v);
            }
            *item = renamed;
            Ok(())
        }
        Op::Insert { list, idx, entry } => {
            let items = list_mut(root, list)?;
            if *idx > items.len() {
                return Err("insert index out of range".to_owned());
            }
            items.insert(*idx, entry.clone());
            Ok(())
        }
        Op::Remove { list, idx } => {
            let items = list_mut(root, list)?;
            if *idx >= items.len() {
                return Err("remove index out of range".to_owned());
            }
            items.remove(*idx);
            Ok(())
        }
        Op::Swap { list, idx } => {
            let items = list_mut(root, list)?;
            if *idx + 1 >= items.len() {
                return Err("swap index out of range".to_owned());
            }
            items.swap(*idx, *idx + 1);
            Ok(())
        }
    }
}
