//! A span tree built from `saphyr-parser` events. Used by the span-splicing candidate to find
//! byte ranges, and by the evaluator to know which lines an edit may touch.

use saphyr_parser::{Event, Parser, ScalarStyle};

use crate::ops::Seg;

pub enum Kind {
    Map(Vec<(Node, Node)>),
    Seq(Vec<Node>),
    Scalar { text: String, style: ScalarStyle },
    Alias,
}

pub struct Node {
    pub kind: Kind,
    /// Byte offsets into the source.
    pub start: usize,
    pub end: usize,
    /// Column of the start (0-based, in characters).
    pub col: usize,
}

pub struct Oracle<'a> {
    pub src: &'a str,
    pub root: Node,
    line_starts: Vec<usize>,
}

enum Frame {
    Map {
        start: usize,
        col: usize,
        items: Vec<Node>,
    },
    Seq {
        start: usize,
        col: usize,
        items: Vec<Node>,
    },
}

fn max_end(nodes: &[Node], fallback: usize) -> usize {
    nodes.iter().map(|n| n.end).max().unwrap_or(fallback)
}

impl<'a> Oracle<'a> {
    pub fn parse(src: &'a str) -> Result<Self, String> {
        let offsets: Vec<usize> = src
            .char_indices()
            .map(|(b, _)| b)
            .chain(std::iter::once(src.len()))
            .collect();
        let byte = |index: usize| offsets.get(index).copied().unwrap_or(src.len());
        let mut stack: Vec<Frame> = Vec::new();
        let mut root: Option<Node> = None;
        let place =
            |node: Node, stack: &mut Vec<Frame>, root: &mut Option<Node>| match stack.last_mut() {
                Some(Frame::Map { items, .. } | Frame::Seq { items, .. }) => items.push(node),
                None => *root = Some(node),
            };
        for event in Parser::new_from_str(src) {
            let (event, span) = event.map_err(|e| e.to_string())?;
            let start = byte(span.start.index());
            let end = byte(span.end.index());
            let col = span.start.col();
            match event {
                Event::Scalar(text, style, _, _) => {
                    let node = Node {
                        kind: Kind::Scalar {
                            text: text.into_owned(),
                            style,
                        },
                        start,
                        end,
                        col,
                    };
                    place(node, &mut stack, &mut root);
                }
                Event::Alias(_) => {
                    let node = Node {
                        kind: Kind::Alias,
                        start,
                        end,
                        col,
                    };
                    place(node, &mut stack, &mut root);
                }
                Event::MappingStart(..) => stack.push(Frame::Map {
                    start,
                    col,
                    items: vec![],
                }),
                Event::SequenceStart(..) => stack.push(Frame::Seq {
                    start,
                    col,
                    items: vec![],
                }),
                Event::MappingEnd => {
                    let Some(Frame::Map { start, col, items }) = stack.pop() else {
                        return Err("unbalanced mapping end".to_owned());
                    };
                    let flow = src[start..].starts_with('{');
                    let end = if flow { end } else { max_end(&items, start) };
                    let mut pairs = Vec::new();
                    let mut it = items.into_iter();
                    while let (Some(key), Some(value)) = (it.next(), it.next()) {
                        pairs.push((key, value));
                    }
                    place(
                        Node {
                            kind: Kind::Map(pairs),
                            start,
                            end,
                            col,
                        },
                        &mut stack,
                        &mut root,
                    );
                }
                Event::SequenceEnd => {
                    let Some(Frame::Seq { start, col, items }) = stack.pop() else {
                        return Err("unbalanced sequence end".to_owned());
                    };
                    let flow = src[start..].starts_with('[');
                    let end = if flow { end } else { max_end(&items, start) };
                    place(
                        Node {
                            kind: Kind::Seq(items),
                            start,
                            end,
                            col,
                        },
                        &mut stack,
                        &mut root,
                    );
                }
                _ => {}
            }
        }
        let root = root.ok_or("empty document")?;
        let mut line_starts = vec![0];
        line_starts.extend(src.match_indices('\n').map(|(b, _)| b + 1));
        Ok(Oracle {
            src,
            root,
            line_starts,
        })
    }

    /// 0-based line of a byte offset.
    pub fn line_of(&self, byte: usize) -> usize {
        self.line_starts
            .partition_point(|&s| s <= byte)
            .saturating_sub(1)
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.line_starts
            .get(line)
            .copied()
            .unwrap_or(self.src.len())
    }

    pub fn line_text(&self, line: usize) -> &str {
        let from = self.line_start(line);
        let to = self.line_start(line + 1);
        self.src[from..to].trim_end_matches(['\n', '\r'])
    }

    /// End of the content of a node with trailing whitespace trimmed away.
    pub fn content_end(&self, node: &Node) -> usize {
        self.src[..node.end].trim_end().len().max(node.start)
    }

    /// First and last 0-based line of a node's content.
    pub fn lines_of(&self, node: &Node) -> (usize, usize) {
        let end = self.content_end(node);
        (
            self.line_of(node.start),
            self.line_of(end.saturating_sub(1)),
        )
    }

    pub fn find(&self, path: &[Seg]) -> Option<&Node> {
        let mut cur = &self.root;
        for seg in path {
            cur = match (&cur.kind, seg) {
                (Kind::Map(pairs), Seg::K(name)) => {
                    &pairs
                        .iter()
                        .find(|(key, _)| scalar_text(key) == Some(name))?
                        .1
                }
                (Kind::Seq(items), Seg::I(n)) => items.get(*n)?,
                _ => return None,
            };
        }
        Some(cur)
    }

    /// The key node of the first (only) entry of a task mapping at `list[idx]`.
    pub fn task_key(&self, list: &[Seg], idx: usize) -> Option<&Node> {
        let Kind::Seq(items) = &self.find(list)?.kind else {
            return None;
        };
        let Kind::Map(pairs) = &items.get(idx)?.kind else {
            return None;
        };
        Some(&pairs.first()?.0)
    }

    pub fn items(&self, list: &[Seg]) -> Option<&[Node]> {
        match &self.find(list)?.kind {
            Kind::Seq(items) => Some(items),
            _ => None,
        }
    }

    /// Lines of a task in a block list, with the comment lines directly above it. 0-based,
    /// inclusive. Blank lines are not part of the region.
    pub fn item_region(&self, list: &[Seg], idx: usize) -> Option<(usize, usize)> {
        let item = self.items(list)?.get(idx)?;
        let (first, last) = self.lines_of(item);
        let mut lead = first;
        while lead > 0 && self.line_text(lead - 1).trim_start().starts_with('#') {
            lead -= 1;
        }
        Some((lead, last))
    }
}

fn scalar_text(node: &Node) -> Option<&String> {
    match &node.kind {
        Kind::Scalar { text, .. } => Some(text),
        _ => None,
    }
}
