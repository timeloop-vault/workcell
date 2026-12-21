//! Candidate 2: `yaml-edit`, a rowan lossless syntax tree with in-place edits.

use std::str::FromStr;

use yaml_edit::{Document, Mapping, Sequence};

use crate::emit::mapping_text;
use crate::ops::{Candidate, Op, Outcome, Path, Seg, task_name};

pub struct YamlEdit;

enum Cur {
    Map(Mapping),
    Seq(Sequence),
}

fn walk(doc: &Document, path: &[Seg]) -> Result<Cur, String> {
    let root = doc.as_mapping().ok_or("root is not a mapping")?;
    let mut cur = Cur::Map(root);
    for seg in path {
        let node = match (&cur, seg) {
            (Cur::Map(m), Seg::K(key)) => m.get(key.as_str()),
            (Cur::Seq(s), Seg::I(n)) => s.get(*n),
            _ => return Err("bad path segment".to_owned()),
        };
        let node = node.ok_or("path not found")?;
        cur = if let Some(m) = node.as_mapping() {
            Cur::Map(m.clone())
        } else if let Some(s) = node.as_sequence() {
            Cur::Seq(s.clone())
        } else {
            return Err("path ends at a scalar".to_owned());
        };
    }
    Ok(cur)
}

fn seq_at(doc: &Document, list: &Path) -> Result<Sequence, String> {
    match walk(doc, list)? {
        Cur::Seq(s) => Ok(s),
        Cur::Map(_) => Err("not a sequence".to_owned()),
    }
}

impl Candidate for YamlEdit {
    fn name(&self) -> &'static str {
        "yaml-edit"
    }

    fn run(&self, src: &str, op: &Op) -> Outcome {
        let doc = match Document::from_str(src) {
            Ok(d) => d,
            Err(e) => return Outcome::Failed(format!("load: {e}")),
        };
        let data: serde_json::Value = serde_saphyr::from_str(src).unwrap_or_default();
        let result: Result<(), String> = match op {
            Op::Identity => Ok(()),
            Op::SetScalar { path, value } => {
                let Some((Seg::K(last), parent)) = path.split_last() else {
                    return Outcome::Failed("scalar path must end in a key".to_owned());
                };
                match walk(&doc, parent) {
                    Ok(Cur::Map(m)) => {
                        m.set(last.as_str(), value.as_str());
                        Ok(())
                    }
                    Ok(Cur::Seq(_)) => Err("parent is a sequence".to_owned()),
                    Err(e) => Err(e),
                }
            }
            Op::Rename { list, idx, new } => {
                let name = task_name(&data, list, *idx).unwrap_or_default();
                let mut item_path = list.clone();
                item_path.push(Seg::I(*idx));
                match walk(&doc, &item_path) {
                    Ok(Cur::Map(m)) => {
                        if m.rename_key(name.as_str(), new.as_str()) {
                            Ok(())
                        } else {
                            Err("rename_key returned false".to_owned())
                        }
                    }
                    Ok(Cur::Seq(_)) => Err("item is a sequence".to_owned()),
                    Err(e) => Err(e),
                }
            }
            Op::Insert { list, idx, entry } => seq_at(&doc, list).and_then(|s| {
                let entry_doc =
                    Document::from_str(&mapping_text(entry)).map_err(|e| e.to_string())?;
                let m = entry_doc.as_mapping().ok_or("entry is not a mapping")?;
                s.insert(*idx, &m);
                Ok(())
            }),
            Op::Remove { list, idx } => seq_at(&doc, list).and_then(|s| {
                s.remove(*idx)
                    .map(|_| ())
                    .ok_or_else(|| "remove returned None".to_owned())
            }),
            Op::Swap { list, idx } => seq_at(&doc, list).and_then(|s| {
                // No move API for sequence items: remove the second and insert it first.
                let moved = s.remove(idx + 1).ok_or("remove returned None")?;
                s.insert(*idx, &moved);
                Ok(())
            }),
        };
        match result {
            Ok(()) => Outcome::text(doc.to_string()),
            Err(e) => Outcome::Failed(e),
        }
    }
}
