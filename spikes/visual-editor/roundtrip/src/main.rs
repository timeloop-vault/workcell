//! Throwaway spike: can a workflow YAML file be loaded, edited and saved without losing
//! comments, key order and formatting? Runs the repo's workflow fixtures plus a commented
//! sample through several candidate approaches and prints what each one loses.

mod cand;
mod emit;
mod eval;
mod ops;
mod oracle;
mod probe;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path as FsPath, PathBuf};

use serde_json::{Value, json};

use crate::eval::{Verdict, evaluate};
use crate::ops::{Candidate, Op, Outcome, Path, i, k};

struct Case {
    id: &'static str,
    what: &'static str,
    op: Op,
}

fn path(parts: &[&str]) -> Path {
    parts
        .iter()
        .map(|p| p.parse::<usize>().map_or_else(|_| k(p), i))
        .collect()
}

fn inserted_entry() -> Value {
    json!({ "inserted": { "set": { "note": "hello", "count": 2 } } })
}

/// The cases for one file. Targets are chosen per file because the fixtures differ.
fn cases(file: &str) -> Vec<Case> {
    let (scalar, value, remove, swap, nested) = match file {
        "minimal.yaml" => (
            path(&["do", "0", "plan", "with", "prompt"]),
            "Write a better plan.",
            1,
            0,
            None,
        ),
        "dataflow.yaml" => (
            path(&["do", "1", "implement", "with", "cwd"]),
            "/repo",
            1,
            0,
            None,
        ),
        "nested.yaml" => (
            path(&["do", "0", "first", "with", "prompt"]),
            "changed",
            1,
            0,
            Some(path(&[
                "do", "1", "outer", "do", "0", "inner-a", "with", "prompt",
            ])),
        ),
        "full.yaml" => (
            path(&["do", "2", "pause", "wait"]),
            "PT45S",
            3,
            2,
            Some(path(&[
                "do", "8", "retrying", "try", "0", "flaky", "with", "prompt",
            ])),
        ),
        _ => (
            // commented.yaml
            path(&["do", "2", "pause", "wait"]),
            "PT45S",
            0,
            3,
            Some(path(&[
                "do",
                "4",
                "each-file",
                "do",
                "0",
                "check",
                "with",
                "prompt",
            ])),
        ),
    };
    let list = path(&["do"]);
    // Not `gate` in full.yaml: another task names it in `then`, so the engine rejects its removal.
    let mid = if file == "full.yaml" { 3 } else { 1 };
    let mut out = vec![
        Case {
            id: "a",
            what: "identity",
            op: Op::Identity,
        },
        Case {
            id: "b",
            what: "edit one scalar",
            op: Op::SetScalar {
                path: scalar,
                value: value.to_owned(),
            },
        },
    ];
    if file == "commented.yaml" {
        out.push(Case {
            id: "b2",
            what: "edit a block-scalar prompt",
            op: Op::SetScalar {
                path: path(&["do", "0", "plan", "with", "prompt"]),
                value: "Plan carefully.\nThen summarize.\n".to_owned(),
            },
        });
        out.push(Case {
            id: "b3",
            what: "edit a single-quoted scalar",
            op: Op::SetScalar {
                path: path(&["document", "name"]),
                value: "renamed-sample".to_owned(),
            },
        });
    }
    out.push(Case {
        id: "c",
        what: "rename a task",
        op: Op::Rename {
            list: list.clone(),
            idx: mid,
            new: "renamed".to_owned(),
        },
    });
    out.push(Case {
        id: "d",
        what: "insert a task mid-list",
        op: Op::Insert {
            list: list.clone(),
            idx: mid,
            entry: inserted_entry(),
        },
    });
    out.push(Case {
        id: "e",
        what: "remove a task",
        op: Op::Remove {
            list: list.clone(),
            idx: remove,
        },
    });
    out.push(Case {
        id: "f",
        what: "swap two tasks",
        op: Op::Swap { list, idx: swap },
    });
    if let Some(p) = nested {
        out.push(Case {
            id: "g",
            what: "edit in a nested body",
            op: Op::SetScalar {
                path: p,
                value: "changed".to_owned(),
            },
        });
    }
    out
}

fn candidates() -> Vec<Box<dyn Candidate>> {
    vec![
        Box::new(cand::serde_value::SerdeValue),
        Box::new(cand::yaml_edit_c::YamlEdit),
        Box::new(cand::nondestructive_c::Nondestructive),
        Box::new(cand::splice::Splice),
        Box::new(cand::yamlpatch_c::YamlPatch),
    ]
}

fn fixture_dir() -> PathBuf {
    FsPath::new(env!("CARGO_MANIFEST_DIR")).join("../../../crates/workcell-workflow/tests/fixtures")
}

fn load_inputs() -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut names: Vec<PathBuf> = std::fs::read_dir(fixture_dir())
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    names.sort();
    for p in names {
        if p.extension().is_some_and(|e| e == "yaml") {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            files.push((name, std::fs::read_to_string(&p).unwrap_or_default()));
        }
    }
    let sample = FsPath::new(env!("CARGO_MANIFEST_DIR")).join("samples/commented.yaml");
    files.push((
        "commented.yaml".to_owned(),
        std::fs::read_to_string(sample).unwrap_or_default(),
    ));
    files
}

fn run_guarded(c: &dyn Candidate, src: &str, op: &Op) -> Outcome {
    catch_unwind(AssertUnwindSafe(|| c.run(src, op))).unwrap_or_else(|payload| {
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default();
        Outcome::Failed(format!("panic: {msg}"))
    })
}

fn matrix() {
    let inputs = load_inputs();
    for c in candidates() {
        println!("\n=== {} ===", c.name());
        let mut details = Vec::new();
        let mut totals = std::collections::BTreeMap::<&'static str, usize>::new();
        println!(
            "{:<4} {:<30} {}",
            "case",
            "what",
            inputs
                .iter()
                .map(|(n, _)| format!("{n:<14}"))
                .collect::<String>()
        );
        let ids = ["a", "b", "b2", "b3", "c", "d", "e", "f", "g"];
        for id in ids {
            let mut row = String::new();
            let mut what = "";
            let mut any = false;
            for (name, src) in &inputs {
                let all = cases(name);
                let Some(case) = all.iter().find(|x| x.id == id) else {
                    row.push_str(&format!("{:<14}", "-"));
                    continue;
                };
                any = true;
                what = case.what;
                let outcome = run_guarded(c.as_ref(), src, &case.op);
                let verdict = evaluate(src, &outcome, &case.op);
                *totals.entry(verdict.label()).or_default() += 1;
                row.push_str(&format!("{:<14}", verdict.label()));
                if !matches!(verdict, Verdict::Identical) && !verdict.detail().is_empty() {
                    details.push(format!(
                        "  {id} {name}: {}: {}",
                        verdict.label(),
                        verdict.detail()
                    ));
                }
            }
            if any {
                println!("{id:<4} {what:<30} {row}");
            }
        }
        println!("totals: {totals:?}");
        println!("details:");
        for d in details {
            println!("{d}");
        }
    }
}

fn show_diff(cand: &str, case_id: &str, file: &str) {
    let inputs = load_inputs();
    let Some((_, src)) = inputs.iter().find(|(n, _)| n == file) else {
        println!("no such file");
        return;
    };
    let Some(c) = candidates().into_iter().find(|c| c.name().contains(cand)) else {
        println!("no such candidate");
        return;
    };
    let Some(case) = cases(file).into_iter().find(|x| x.id == case_id) else {
        println!("no such case");
        return;
    };
    let outcome = run_guarded(c.as_ref(), src, &case.op);
    let verdict = evaluate(src, &outcome, &case.op);
    println!(
        "{} / {case_id} / {file}: {} {}",
        c.name(),
        verdict.label(),
        verdict.detail()
    );
    if let Outcome::Text { text, .. } = &outcome {
        let diff = similar::TextDiff::from_lines(src.as_str(), text.as_str());
        print!(
            "{}",
            diff.unified_diff()
                .context_radius(2)
                .header("input", "output")
        );
    }
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag, cand, case, file] if flag == "--diff" => show_diff(cand, case, file),
        [flag] if flag == "--probe" => probe::run(),
        _ => {
            probe::run();
            matrix();
        }
    }
}
