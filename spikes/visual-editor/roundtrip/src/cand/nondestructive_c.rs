//! Candidate 3: `nondestructive`'s `yaml` module.
//!
//! It has no rename and no move. Rename and swap are emulated by removing the entry and
//! rebuilding it from plain data, which cannot carry comments inside the rebuilt subtree.

use nondestructive::yaml::{self, Separator, ValueMut};
use serde_json::Value;

use crate::ops::{Candidate, Op, Outcome, Seg, lookup, task_name};

pub struct Nondestructive;

fn nav<'a>(mut cur: ValueMut<'a>, path: &[Seg]) -> Option<ValueMut<'a>> {
    for seg in path {
        cur = match seg {
            Seg::K(key) => cur.into_mapping_mut()?.get_into_mut(key)?,
            Seg::I(n) => cur.into_sequence_mut()?.get_into_mut(*n)?,
        };
    }
    Some(cur)
}

/// Fill `target` from plain data.
fn build(target: ValueMut<'_>, data: &Value) {
    match data {
        Value::Object(m) => {
            let mut map = target.make_mapping();
            for (key, v) in m {
                put_in_mapping(&mut map, None, key, v);
            }
        }
        Value::Array(items) => {
            let mut seq = target.make_sequence();
            for v in items {
                let mut slot = seq.push(Separator::Auto);
                match v {
                    Value::Object(_) | Value::Array(_) => build(slot, v),
                    _ => set_leaf_or_build(&mut slot, v),
                }
            }
        }
        _ => {}
    }
}

fn set_leaf_or_build(slot: &mut ValueMut<'_>, v: &Value) {
    match v {
        Value::String(s) => slot.set_string(s),
        Value::Bool(b) => slot.set_bool(*b),
        Value::Number(n) => slot.set_string_with(n.to_string(), yaml::StringKind::Bare),
        Value::Null => slot.set_null(yaml::Null::Keyword),
        _ => {}
    }
}

fn put_in_mapping(map: &mut yaml::MappingMut<'_>, at: Option<usize>, key: &str, v: &Value) {
    let mut slot = match at {
        Some(index) => map.insert_at(index, key, Separator::Auto),
        None => map.insert(key, Separator::Auto),
    };
    match v {
        Value::Object(_) | Value::Array(_) => build(slot, v),
        _ => set_leaf_or_build(&mut slot, v),
    }
}

impl Candidate for Nondestructive {
    fn name(&self) -> &'static str {
        "nondestructive"
    }

    fn run(&self, src: &str, op: &Op) -> Outcome {
        let mut doc = match yaml::from_slice(src) {
            Ok(d) => d,
            Err(e) => return Outcome::Failed(format!("load: {e}")),
        };
        let data: Value = serde_saphyr::from_str(src).unwrap_or_default();
        let mut note = None;
        let ok = match op {
            Op::Identity => true,
            Op::SetScalar { path, value } => match nav(doc.as_mut(), path) {
                Some(mut v) => {
                    v.set_string(value);
                    true
                }
                None => false,
            },
            Op::Rename { list, idx, new } => {
                note = Some("emulated: remove + rebuild from data".to_owned());
                let name = task_name(&data, list, *idx).unwrap_or_default();
                let body = lookup(&data, list)
                    .and_then(|l| l.get(*idx))
                    .and_then(|item| item.get(&name))
                    .cloned()
                    .unwrap_or_default();
                let mut item_path = list.clone();
                item_path.push(Seg::I(*idx));
                match nav(doc.as_mut(), &item_path).and_then(ValueMut::into_mapping_mut) {
                    Some(mut m) => {
                        m.remove(&name);
                        put_in_mapping(&mut m, Some(0), new, &body);
                        true
                    }
                    None => false,
                }
            }
            Op::Insert { list, idx, entry } => {
                match nav(doc.as_mut(), list).and_then(ValueMut::into_sequence_mut) {
                    Some(mut s) => {
                        let slot = s.insert(*idx, Separator::Auto);
                        build(slot, entry);
                        true
                    }
                    None => false,
                }
            }
            Op::Remove { list, idx } => {
                match nav(doc.as_mut(), list).and_then(ValueMut::into_sequence_mut) {
                    Some(mut s) => s.remove(*idx),
                    None => false,
                }
            }
            Op::Swap { list, idx } => {
                note = Some("emulated: remove + rebuild from data".to_owned());
                let moved = lookup(&data, list).and_then(|l| l.get(idx + 1)).cloned();
                match (
                    moved,
                    nav(doc.as_mut(), list).and_then(ValueMut::into_sequence_mut),
                ) {
                    (Some(moved), Some(mut s)) => {
                        let removed = s.remove(idx + 1);
                        let slot = s.insert(*idx, Separator::Auto);
                        build(slot, &moved);
                        removed
                    }
                    _ => false,
                }
            }
        };
        if !ok {
            return Outcome::Failed("edit failed (path or API)".to_owned());
        }
        Outcome::Text {
            text: doc.to_string(),
            applied: None,
            note,
        }
    }
}
