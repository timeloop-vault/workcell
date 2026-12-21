//! Compare saved text with the input and with the expected data, and name what was lost.

use serde_json::Value;
use similar::{Algorithm, ChangeTag, TextDiff};

use crate::ops::{Op, Outcome, apply_value};
use saphyr_parser::ScalarStyle;

use crate::oracle::{Kind, Oracle};

#[derive(Debug, Clone)]
pub enum Verdict {
    Identical,
    Minimal(String),
    Lossy(String),
    Unsupported(String),
    Corrupt(String),
    Error(String),
}

impl Verdict {
    pub fn label(&self) -> &'static str {
        match self {
            Verdict::Identical => "identical",
            Verdict::Minimal(_) => "minimal-diff",
            Verdict::Lossy(_) => "lossy",
            Verdict::Unsupported(_) => "unsupported",
            Verdict::Corrupt(_) => "corrupt",
            Verdict::Error(_) => "error",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Verdict::Identical => "",
            Verdict::Minimal(d)
            | Verdict::Lossy(d)
            | Verdict::Unsupported(d)
            | Verdict::Corrupt(d)
            | Verdict::Error(d) => d,
        }
    }
}

#[derive(Debug, Clone)]
struct Comment {
    line: usize,
    text: String,
    own_line: bool,
    anchor: String,
}

fn key_prefix(code: &str) -> String {
    let t = code.trim();
    if let Some(p) = t.find(": ") {
        t[..=p].to_owned()
    } else {
        t.to_owned()
    }
}

/// Split a line into code and comment. A `#` starts a comment when it is outside quotes and
/// at the start or after a space.
fn split_comment(line: &str) -> (&str, Option<&str>) {
    let (mut single, mut double, mut prev_space, mut escaped) = (false, false, true, false);
    for (i, c) in line.char_indices() {
        if double && escaped {
            escaped = false;
        } else if double && c == '\\' {
            escaped = true;
        } else if c == '"' && !single {
            double = !double;
        } else if c == '\'' && !double {
            single = !single;
        } else if c == '#' && !single && !double && prev_space {
            return (&line[..i], Some(&line[i..]));
        }
        prev_space = c == ' ' || c == '\t';
    }
    (line, None)
}

fn comments(src: &str) -> Vec<Comment> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let (code, comment) = split_comment(line);
        let Some(comment) = comment else { continue };
        let own_line = code.trim().is_empty();
        let anchor = if own_line {
            lines[n + 1..]
                .iter()
                .map(|l| split_comment(l).0)
                .find(|c| !c.trim().is_empty())
                .map_or_else(|| "<eof>".to_owned(), key_prefix)
        } else {
            key_prefix(code)
        };
        out.push(Comment {
            line: n,
            text: comment.trim_end().to_owned(),
            own_line,
            anchor,
        });
    }
    out
}

fn count(lines: &[&str], pred: impl Fn(&str) -> bool) -> usize {
    lines.iter().filter(|l| pred(l)).count()
}

fn chars(lines: &[&str], c: char) -> usize {
    lines.iter().map(|l| l.matches(c).count()).sum()
}

fn is_block_header(l: &str) -> bool {
    let (code, _) = split_comment(l);
    let t = code.trim_end();
    ["|", ">", "|-", ">-", "|+", ">+"]
        .iter()
        .any(|h| t.ends_with(&format!(": {h}")) || t == *h)
}

fn indents(lines: &[&str]) -> String {
    let mut set: Vec<usize> = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("- "))
        .map(|l| l.len() - l.trim_start().len())
        .collect();
    set.sort_unstable();
    set.dedup();
    format!("{set:?}")
}

fn facts(old: &[&str], new: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cmp = |name: &str, a: String, b: String| {
        if a != b {
            out.push(format!("{name} {a}->{b}"));
        }
    };
    cmp(
        "blank lines",
        count(old, |l| l.trim().is_empty()).to_string(),
        count(new, |l| l.trim().is_empty()).to_string(),
    );
    cmp(
        "single quotes",
        chars(old, '\'').to_string(),
        chars(new, '\'').to_string(),
    );
    cmp(
        "double quotes",
        chars(old, '"').to_string(),
        chars(new, '"').to_string(),
    );
    cmp(
        "flow `{`",
        chars(old, '{').to_string(),
        chars(new, '{').to_string(),
    );
    cmp(
        "flow `[`",
        chars(old, '[').to_string(),
        chars(new, '[').to_string(),
    );
    cmp(
        "block scalars",
        count(old, is_block_header).to_string(),
        count(new, is_block_header).to_string(),
    );
    cmp("list-dash indents", indents(old), indents(new));
    out
}

struct Lines {
    deleted: Vec<usize>,
    inserted: Vec<usize>,
}

fn diff_lines(old: &str, new: &str) -> Lines {
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Patience)
        .diff_lines(old, new);
    let mut lines = Lines {
        deleted: vec![],
        inserted: vec![],
    };
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Delete => lines.deleted.extend(change.old_index()),
            ChangeTag::Insert => lines.inserted.extend(change.new_index()),
            ChangeTag::Equal => {}
        }
    }
    lines
}

/// Lines (0-based, inclusive range) an edit is allowed to rewrite.
fn allowed_region(o: &Oracle<'_>, op: &Op) -> Option<(usize, usize)> {
    match op {
        Op::Identity | Op::Insert { .. } => None,
        Op::SetScalar { path, .. } => o.find(path).map(|n| o.lines_of(n)),
        Op::Rename { list, idx, .. } => o.task_key(list, *idx).map(|n| o.lines_of(n)),
        Op::Remove { list, idx } => o.item_region(list, *idx),
        Op::Swap { list, idx } => {
            let a = o.item_region(list, *idx)?;
            let b = o.item_region(list, idx + 1)?;
            Some((a.0, b.1))
        }
    }
}

fn rename_pair(src: &str, op: &Op) -> Option<(String, String)> {
    let Op::Rename { list, idx, new } = op else {
        return None;
    };
    let data: Value = serde_saphyr::from_str(src).ok()?;
    let old = crate::ops::task_name(&data, list, *idx)?;
    Some((old, new.clone()))
}

fn to_s(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn judge(src: &str, text: &str, op: &Op) -> Verdict {
    let Ok(input): Result<Value, _> = serde_saphyr::from_str(src) else {
        return Verdict::Error("input does not parse".to_owned());
    };
    let mut expected = input.clone();
    if let Err(e) = apply_value(&mut expected, op) {
        return Verdict::Error(e);
    }
    let output: Value = match serde_saphyr::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            let msg = e.to_string();
            return Verdict::Corrupt(format!(
                "re-parse failed: {}",
                msg.lines().next().unwrap_or("")
            ));
        }
    };
    if output != expected {
        return Verdict::Corrupt("re-parsed data differs from the expected edited data".to_owned());
    }
    if let Err(e) = engine_check(text)
        && engine_check(src).is_ok()
    {
        return Verdict::Corrupt(format!("engine rejects the output: {e}"));
    }
    if text == src && matches!(op, Op::Identity) {
        return Verdict::Identical;
    }
    let Ok(oracle) = Oracle::parse(src) else {
        return Verdict::Error("oracle failed on input".to_owned());
    };
    let src_lines: Vec<&str> = src.lines().collect();
    let out_lines: Vec<&str> = text.lines().collect();
    let d = diff_lines(src, text);
    let region = allowed_region(&oracle, op);
    let in_region = |l: usize| region.is_some_and(|(a, b)| l >= a && l <= b);
    let blank = |l: &str| l.trim().is_empty();
    let collateral: Vec<usize> = d
        .deleted
        .iter()
        .copied()
        .filter(|&l| !in_region(l) && !blank(src_lines[l]))
        .collect();
    let added: Vec<usize> = d
        .inserted
        .iter()
        .copied()
        .filter(|&l| !blank(out_lines[l]))
        .collect();
    let mut problems: Vec<String> = Vec::new();
    if to_s(&output) != to_s(&expected) {
        problems.push("key order changed".to_owned());
    }

    // Comments: every input comment outside the removed region must survive with the same
    // anchor. Comments in the removed region must be gone.
    let rename = rename_pair(src, op);
    let removed_region = matches!(op, Op::Remove { .. }).then_some(region).flatten();
    let mut expect: Vec<Comment> = comments(src)
        .into_iter()
        .filter(|c| !removed_region.is_some_and(|(a, b)| c.line >= a && c.line <= b))
        .collect();
    if let Some((old, new)) = &rename {
        for c in &mut expect {
            c.anchor = c.anchor.replace(&format!("- {old}:"), &format!("- {new}:"));
        }
    }
    let mut pool = comments(text);
    let mut unmatched = Vec::new();
    for c in expect {
        let exact =
            |g: &Comment| g.text == c.text && g.own_line == c.own_line && g.anchor == c.anchor;
        if let Some(p) = pool.iter().position(exact) {
            pool.remove(p);
        } else {
            unmatched.push(c);
        }
    }
    let (mut lost, mut detached) = (0, 0);
    for c in unmatched {
        if let Some(p) = pool.iter().position(|g| g.text == c.text) {
            pool.remove(p);
            detached += 1;
        } else {
            lost += 1;
        }
    }
    let extra = pool.len();
    if lost > 0 {
        problems.push(format!("{lost} comment(s) dropped"));
    }
    if detached > 0 {
        problems.push(format!(
            "{detached} comment(s) moved to another line or task"
        ));
    }
    if extra > 0 {
        problems.push(format!("{extra} comment(s) left behind or duplicated"));
    }

    // Line-level damage.
    let (max_added, min_added) = match op {
        Op::Identity => (0, 0),
        Op::SetScalar { .. } | Op::Rename { .. } => (region.map_or(1, |(a, b)| b - a + 1) + 2, 1),
        Op::Insert { .. } => (8, 1),
        Op::Remove { .. } => (0, 0),
        Op::Swap { .. } => (region.map_or(0, |(a, b)| b - a + 1), 1),
    };
    if !collateral.is_empty() {
        problems.push(format!(
            "rewrote {} untouched non-blank line(s) (-{} +{} lines in all)",
            collateral.len(),
            d.deleted.len(),
            d.inserted.len()
        ));
        let old: Vec<&str> = collateral.iter().map(|&l| src_lines[l]).collect();
        let new: Vec<&str> = d.inserted.iter().map(|&l| out_lines[l]).collect();
        problems.extend(facts(&old, &new));
    } else if added.len() > max_added || added.len() < min_added {
        problems.push(format!(
            "wrote {} non-blank line(s), expected {min_added}..={max_added}",
            added.len()
        ));
    }
    if collateral.is_empty()
        && let Op::Insert { list, .. } = op
        && let (Some(items), Some(&first)) = (
            oracle.items(list),
            d.inserted.iter().find(|&&l| !blank(out_lines[l])),
        )
        && let Some(sibling) = items.first()
    {
        let line = out_lines[first];
        let indent = line.len() - line.trim_start().len();
        if sibling.col >= 2 && (!line.trim_start().starts_with("- ") || indent != sibling.col - 2) {
            problems.push(format!(
                "inserted item starts at indent {indent}, siblings at {}",
                sibling.col - 2
            ));
        }
    }
    if let Op::SetScalar { path, .. } = op
        && let (Some(before), Ok(after)) = (oracle.find(path), Oracle::parse(text))
        && let (Kind::Scalar { style: s0, .. }, Some(Kind::Scalar { style: s1, .. })) =
            (&before.kind, after.find(path).map(|n| &n.kind))
        && s0 != s1
        && !matches!(s0, ScalarStyle::Plain)
    {
        problems.push(format!("edited scalar changed style {s0:?}->{s1:?}"));
    }
    if problems.is_empty() {
        let blanks = (
            count(&src_lines, |l| l.trim().is_empty()),
            count(&out_lines, |l| l.trim().is_empty()),
        );
        let note = format!("-{} +{} lines", d.deleted.len(), d.inserted.len());
        if blanks.0 != blanks.1 && !matches!(op, Op::Remove { .. }) {
            Verdict::Minimal(format!("{note}, blank lines {}->{}", blanks.0, blanks.1))
        } else {
            Verdict::Minimal(note)
        }
    } else {
        Verdict::Lossy(problems.join("; "))
    }
}

pub fn evaluate(src: &str, outcome: &Outcome, op: &Op) -> Verdict {
    match outcome {
        Outcome::Unsupported(why) => Verdict::Unsupported(why.clone()),
        Outcome::Failed(why) => Verdict::Error(why.clone()),
        Outcome::Text {
            text,
            applied,
            note,
        } => {
            let effective = applied.as_ref().unwrap_or(op);
            let mut verdict = judge(src, text, effective);
            let mut extras = Vec::new();
            if applied.is_some() {
                extras.push("did append, not the asked insert".to_owned());
            }
            if let Some(n) = note {
                extras.push(n.clone());
            }
            if !extras.is_empty() {
                let tail = format!(" [{}]", extras.join("; "));
                verdict = match verdict {
                    Verdict::Minimal(d) => Verdict::Minimal(d + &tail),
                    Verdict::Lossy(d) => Verdict::Lossy(d + &tail),
                    other => other,
                };
            }
            verdict
        }
    }
}

/// Parse with the real engine when built with `--features engine`.
#[cfg(feature = "engine")]
pub fn engine_check(text: &str) -> Result<(), String> {
    workcell_engine::parse_workflow(text)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(not(feature = "engine"))]
pub fn engine_check(_text: &str) -> Result<(), String> {
    Ok(())
}
