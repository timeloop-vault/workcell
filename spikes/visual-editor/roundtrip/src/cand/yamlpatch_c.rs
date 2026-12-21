//! Candidate 5: `yamlpatch` over `yamlpath` (tree-sitter-yaml, a C grammar). A fidelity
//! benchmark only: it cannot target wasm.

use yamlpatch::{Op as PatchOp, Patch, apply_yaml_patches};
use yamlpath::{Component, Document, Route};

use crate::ops::{Candidate, Op, Outcome, Path, Seg};

pub struct YamlPatch;

fn route(path: &[Seg]) -> Route<'static> {
    let parts: Vec<Component<'static>> = path
        .iter()
        .map(|s| match s {
            Seg::K(k) => Component::Key(k.clone().into()),
            Seg::I(i) => Component::Index(*i),
        })
        .collect();
    Route::from(parts)
}

fn item_path(list: &Path, idx: usize) -> Path {
    let mut p = list.clone();
    p.push(Seg::I(idx));
    p
}

fn to_yaml(v: &serde_json::Value) -> Result<yaml_serde::Value, String> {
    yaml_serde::to_value(v).map_err(|e| e.to_string())
}

impl Candidate for YamlPatch {
    fn name(&self) -> &'static str {
        "yamlpatch"
    }

    fn run(&self, src: &str, op: &Op) -> Outcome {
        let doc = match Document::new(src.to_owned()) {
            Ok(d) => d,
            Err(e) => return Outcome::Failed(format!("load: {e}")),
        };
        let mut applied = None;
        let patch = match op {
            Op::Identity => return Outcome::text(doc.source().to_owned()),
            Op::SetScalar { path, value } => Patch {
                route: route(path),
                operation: PatchOp::Replace(yaml_serde::Value::String(value.clone())),
            },
            Op::Rename { .. } => {
                return Outcome::Unsupported("no rename-key operation".to_owned());
            }
            Op::Swap { .. } => {
                return Outcome::Unsupported("no move or reorder operation".to_owned());
            }
            Op::Remove { list, idx } => Patch {
                route: route(&item_path(list, *idx)),
                operation: PatchOp::Remove,
            },
            Op::Insert { list, entry, .. } => {
                // Only `Append` exists: report the op that was really applied.
                let len = match serde_saphyr::from_str::<serde_json::Value>(src) {
                    Ok(v) => crate::ops::lookup(&v, list)
                        .and_then(|l| l.as_array())
                        .map_or(0, Vec::len),
                    Err(_) => 0,
                };
                applied = Some(Op::Insert {
                    list: list.clone(),
                    idx: len,
                    entry: entry.clone(),
                });
                match to_yaml(entry) {
                    Ok(value) => Patch {
                        route: route(list),
                        operation: PatchOp::Append { value },
                    },
                    Err(e) => return Outcome::Failed(e),
                }
            }
        };
        match apply_yaml_patches(&doc, &[patch]) {
            Ok(next) => Outcome::Text {
                text: next.source().to_owned(),
                applied,
                note: None,
            },
            Err(e) => Outcome::Failed(e.to_string()),
        }
    }
}
