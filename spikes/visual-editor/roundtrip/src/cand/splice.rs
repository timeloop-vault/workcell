//! Candidate 4: find byte spans with `saphyr-parser` events and splice the edit into the
//! original text. All text outside the spliced range is untouched by construction.

use saphyr_parser::ScalarStyle;

use crate::emit::{item_text, scalar_text};
use crate::ops::{Candidate, Op, Outcome};
use crate::oracle::{Kind, Oracle};

pub struct Splice;

fn replace_range(src: &str, from: usize, to: usize, with: &str) -> String {
    format!("{}{}{}", &src[..from], with, &src[to..])
}

fn quoted_for(style: ScalarStyle, value: &str) -> String {
    let plain = scalar_text(&serde_json::Value::String(value.to_owned()));
    match style {
        ScalarStyle::SingleQuoted if !value.contains('\n') => {
            format!("'{}'", value.replace('\'', "''"))
        }
        ScalarStyle::DoubleQuoted => serde_json::to_string(value).unwrap_or(plain),
        _ if value.contains('\n') => serde_json::to_string(value).unwrap_or(plain),
        _ => plain,
    }
}

impl Candidate for Splice {
    fn name(&self) -> &'static str {
        "saphyr-parser splice"
    }

    fn run(&self, src: &str, op: &Op) -> Outcome {
        let o = match Oracle::parse(src) {
            Ok(o) => o,
            Err(e) => return Outcome::Failed(e),
        };
        match op {
            Op::Identity => Outcome::text(src.to_owned()),
            Op::SetScalar { path, value } => {
                let Some(node) = o.find(path) else {
                    return Outcome::Failed("path not found".to_owned());
                };
                let Kind::Scalar { style, .. } = &node.kind else {
                    return Outcome::Failed("target is not a scalar".to_owned());
                };
                let end = o.content_end(node);
                let text = if matches!(style, ScalarStyle::Literal | ScalarStyle::Folded) {
                    // Re-emit as a literal block, indented two past the header line.
                    let (line, _) = o.lines_of(node);
                    let header = o.line_text(line);
                    let indent = header.len() - header.trim_start().len() + 2;
                    let body = value.strip_suffix('\n').unwrap_or(value);
                    let chomp = if value.ends_with('\n') { "|" } else { "|-" };
                    let mut out = format!("{chomp}\n");
                    let lines: Vec<String> = body
                        .split('\n')
                        .map(|l| {
                            if l.is_empty() {
                                String::new()
                            } else {
                                format!("{}{l}", " ".repeat(indent))
                            }
                        })
                        .collect();
                    out.push_str(&lines.join("\n"));
                    out
                } else {
                    quoted_for(*style, value)
                };
                Outcome::text(replace_range(src, node.start, end, &text))
            }
            Op::Rename { list, idx, new } => {
                let Some(key) = o.task_key(list, *idx) else {
                    return Outcome::Failed("task not found".to_owned());
                };
                let text = scalar_text(&serde_json::Value::String(new.clone()));
                Outcome::text(replace_range(src, key.start, o.content_end(key), &text))
            }
            Op::Insert { list, idx, entry } => {
                let Some(items) = o.items(list) else {
                    return Outcome::Failed("list not found".to_owned());
                };
                let Some(sample) = items.first() else {
                    return Outcome::Unsupported("empty list: no indentation to copy".to_owned());
                };
                if sample.col < 2 {
                    return Outcome::Unsupported("not a block list".to_owned());
                }
                let dash = sample.col - 2;
                let at = match o.item_region(list, *idx) {
                    Some((lead, _)) => o.line_start(lead),
                    None => match o.item_region(list, items.len() - 1) {
                        Some((_, last)) => o.line_start(last + 1),
                        None => return Outcome::Failed("no region".to_owned()),
                    },
                };
                Outcome::text(replace_range(src, at, at, &item_text(entry, dash)))
            }
            Op::Remove { list, idx } => {
                let Some((lead, last)) = o.item_region(list, *idx) else {
                    return Outcome::Failed("task not found".to_owned());
                };
                Outcome::text(replace_range(
                    src,
                    o.line_start(lead),
                    o.line_start(last + 1),
                    "",
                ))
            }
            Op::Swap { list, idx } => {
                let (Some((a0, a1)), Some((b0, b1))) =
                    (o.item_region(list, *idx), o.item_region(list, idx + 1))
                else {
                    return Outcome::Failed("tasks not found".to_owned());
                };
                let a = &src[o.line_start(a0)..o.line_start(a1 + 1)];
                let between = &src[o.line_start(a1 + 1)..o.line_start(b0)];
                let b = &src[o.line_start(b0)..o.line_start(b1 + 1)];
                let swapped = format!("{b}{between}{a}");
                Outcome::text(replace_range(
                    src,
                    o.line_start(a0),
                    o.line_start(b1 + 1),
                    &swapped,
                ))
            }
        }
    }
}
