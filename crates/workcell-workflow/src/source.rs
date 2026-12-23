//! Where each node of a YAML document sits in its text.
//!
//! serde-saphyr alone decides what is accepted and what the data is. The [`SourceMap`] is built
//! only from text serde-saphyr has accepted, so its depth and alias limits already hold, and
//! [`SourceMap::matches`] says whether this second reading of the text agrees with the data.
//!
//! Nodes live in one flat list and every walk over them is a loop, so nesting depth costs no stack.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;

use serde_json::Value;
use serde_saphyr::granit_parser::{Event, Parser, ScalarStyle, Span as EventSpan, StructureStyle};

use crate::parse::yaml_options;

const BOM: char = '\u{feff}';

/// A place in a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// Byte offset from the start of the text, a byte order mark included.
    pub offset: usize,
    /// Line, starting at 1. `\n`, `\r\n` and `\r` each end a line.
    pub line: usize,
    /// Column, starting at 1, counted in characters. A byte order mark takes no column.
    pub column: usize,
}

/// A stretch of a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// The first position of the stretch.
    pub start: Position,
    /// The position just after the stretch.
    pub end: Position,
}

/// One step from a node to a node inside it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Segment {
    /// The entry of a mapping with this key.
    Key(String),
    /// The item of a list at this index, starting at 0.
    Index(usize),
}

/// The way from the root of a document to a node. The empty path is the root.
///
/// It displays in the slash form of the error messages, such as `/do/1/build/with`. That form is
/// not escaped, so a key that contains `/` reads like two keys; the segments stay exact.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct NodePath(Vec<Segment>);

impl NodePath {
    /// The path of the root.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The segments, from the root down.
    #[must_use]
    pub fn segments(&self) -> &[Segment] {
        &self.0
    }

    /// Add one segment at the end.
    pub fn push(&mut self, segment: Segment) {
        self.0.push(segment);
    }
}

impl From<Vec<Segment>> for NodePath {
    fn from(segments: Vec<Segment>) -> Self {
        Self(segments)
    }
}

impl FromIterator<Segment> for NodePath {
    fn from_iter<I: IntoIterator<Item = Segment>>(segments: I) -> Self {
        Self(segments.into_iter().collect())
    }
}

impl fmt::Display for NodePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for segment in &self.0 {
            match segment {
                Segment::Key(key) => write!(f, "/{key}")?,
                Segment::Index(index) => write!(f, "/{index}")?,
            }
        }
        Ok(())
    }
}

/// Index of a node in its [`SourceMap`].
pub(crate) type NodeId = usize;

/// The top node of a document.
pub(crate) const ROOT: NodeId = 0;

/// How a scalar is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
    /// Nothing is written: the value after `key:` or `-` is left out.
    Absent,
}

/// One `key: value` of a mapping.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub key: NodeId,
    pub value: NodeId,
    /// The key is `<<`, so the value's entries are merged into this mapping.
    pub merge: bool,
}

#[derive(Debug)]
pub(crate) enum NodeKind {
    Scalar {
        style: Style,
        /// The text after quoting, folding and block rules.
        value: String,
    },
    Sequence {
        flow: bool,
        items: Vec<NodeId>,
    },
    Mapping {
        flow: bool,
        entries: Vec<Entry>,
    },
    Alias {
        /// The anchored node; never an alias itself.
        target: NodeId,
    },
}

#[derive(Debug)]
pub(crate) struct Node {
    pub kind: NodeKind,
    /// The parser's id of the anchor on this node.
    pub anchor: Option<usize>,
    pub tagged: bool,
    /// The bytes of the content: quotes and flow brackets included, anchor, tag and block header
    /// not, and nothing after the last character that belongs to the node.
    pub content: Range<usize>,
    /// The byte where the node really starts, counting anchor, tag and the `|` or `>` header.
    pub start: usize,
}

/// Which side of a mapping entry to locate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Key,
    Value,
}

/// What a [`NodePath`] leads to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found {
    /// The key of the last segment; `None` for the root and for a list item.
    pub key: Option<NodeId>,
    /// The node as written there, which may be an alias.
    pub value: NodeId,
    /// The way there goes through an alias or a merge, so the text is defined somewhere else.
    pub indirect: bool,
}

/// An entry as the data sees it, merges applied.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DataEntry<'m> {
    pub name: &'m str,
    pub key: NodeId,
    pub value: NodeId,
    pub merged: bool,
}

/// The nodes of one YAML document with their places in the text.
#[derive(Debug)]
pub(crate) struct SourceMap<'a> {
    text: &'a str,
    nodes: Vec<Node>,
    /// The byte where each line starts; the first line starts after a byte order mark.
    lines: Vec<usize>,
}

impl<'a> SourceMap<'a> {
    /// Index the first document of `text`. `None` when the text has no document or the parser
    /// rejects it, which cannot happen for one workflow document serde-saphyr has accepted.
    pub(crate) fn build(text: &'a str) -> Option<Self> {
        let mut builder = Builder {
            text,
            nodes: Vec::new(),
            open: Vec::new(),
            anchors: HashMap::new(),
            cursor: if text.starts_with(BOM) {
                BOM.len_utf8()
            } else {
                0
            },
        };
        for event in Parser::new_from_str(text) {
            let (event, span) = event.ok()?;
            if matches!(event, Event::DocumentEnd { .. }) {
                break;
            }
            builder.event(event, span)?;
        }
        if builder.nodes.is_empty() || !builder.open.is_empty() {
            return None;
        }
        Some(Self {
            text,
            nodes: builder.nodes,
            lines: line_starts(text),
        })
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    /// How many nodes there are; their ids are those below this number.
    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The byte where each line starts.
    pub(crate) fn line_starts(&self) -> &[usize] {
        &self.lines
    }

    /// The node an alias stands for; any other node is returned as it is.
    pub(crate) fn resolve(&self, id: NodeId) -> NodeId {
        match self.nodes[id].kind {
            NodeKind::Alias { target } => target,
            _ => id,
        }
    }

    /// The entries of a mapping as the data has them: its own keys first, then those merged in
    /// with `<<`, the first definition of a name winning. `None` when the node is not a mapping or
    /// a key is not a scalar.
    pub(crate) fn entries(&self, id: NodeId) -> Option<Vec<DataEntry<'_>>> {
        let id = self.resolve(id);
        let mut found = Vec::new();
        let mut names = HashSet::new();
        let mut visited = HashSet::new();
        let mut sources = vec![id];
        while let Some(source) = sources.pop() {
            if !visited.insert(source) {
                continue;
            }
            let NodeKind::Mapping { entries, .. } = &self.nodes[source].kind else {
                // A merge of something else than a mapping adds nothing.
                if source == id {
                    return None;
                }
                continue;
            };
            let mut merges = Vec::new();
            for entry in entries {
                if entry.merge {
                    let value = self.resolve(entry.value);
                    match &self.nodes[value].kind {
                        NodeKind::Sequence { items, .. } => {
                            merges.extend(items.iter().map(|item| self.resolve(*item)));
                        }
                        _ => merges.push(value),
                    }
                    continue;
                }
                let NodeKind::Scalar { value: name, .. } =
                    &self.nodes[self.resolve(entry.key)].kind
                else {
                    return None;
                };
                if names.insert(name.as_str()) {
                    found.push(DataEntry {
                        name,
                        key: entry.key,
                        value: entry.value,
                        merged: source != id,
                    });
                }
            }
            // A stack: reversed, so the first merge and all it merges come next.
            sources.extend(merges.into_iter().rev());
        }
        Some(found)
    }

    /// Follow `path` from the root.
    pub(crate) fn find(&self, path: &NodePath) -> Option<Found> {
        let mut found = Found {
            key: None,
            value: ROOT,
            indirect: false,
        };
        for segment in path.segments() {
            let here = self.resolve(found.value);
            found.indirect |= here != found.value;
            match segment {
                Segment::Key(name) => {
                    let entry = self.entries(here)?.into_iter().find(|e| e.name == name)?;
                    found.key = Some(entry.key);
                    found.value = entry.value;
                    found.indirect |= entry.merged;
                }
                Segment::Index(index) => {
                    let NodeKind::Sequence { items, .. } = &self.nodes[here].kind else {
                        return None;
                    };
                    found.key = None;
                    found.value = *items.get(*index)?;
                }
            }
        }
        Some(found)
    }

    /// The span of the key or value at `path`, where its text is defined: aliases and merges are
    /// followed. `None` when the path leads nowhere, or has no key and the key is asked for.
    pub(crate) fn locate(&self, path: &NodePath, part: Part) -> Option<Span> {
        let found = self.find(path)?;
        let id = match part {
            Part::Key => found.key?,
            Part::Value => found.value,
        };
        Some(self.span(self.nodes[self.resolve(id)].content.clone()))
    }

    /// Lines and columns for a range of bytes that starts and ends on character boundaries.
    pub(crate) fn span(&self, range: Range<usize>) -> Span {
        Span {
            start: self.position(range.start),
            end: self.position(range.end),
        }
    }

    fn position(&self, offset: usize) -> Position {
        let line = self.lines.partition_point(|start| *start <= offset).max(1);
        let start = self.lines[line - 1].min(offset);
        Position {
            offset,
            line,
            column: self.text[start..offset].chars().count() + 1,
        }
    }

    /// Whether `value` is the data this text holds: the same keys, lengths and scalars, with
    /// aliases and merges followed. Tagged scalars are not compared.
    pub(crate) fn matches(&self, value: &Value) -> bool {
        let mut pending = vec![(ROOT, value)];
        while let Some((id, value)) = pending.pop() {
            let id = self.resolve(id);
            let node = &self.nodes[id];
            match &node.kind {
                NodeKind::Scalar { .. } if node.tagged => {}
                NodeKind::Scalar { style, value: text } => {
                    if !scalar_matches(*style, text, value) {
                        return false;
                    }
                }
                NodeKind::Sequence { items, .. } => {
                    let Value::Array(array) = value else {
                        return false;
                    };
                    if array.len() != items.len() {
                        return false;
                    }
                    pending.extend(items.iter().copied().zip(array));
                }
                NodeKind::Mapping { .. } => {
                    let (Value::Object(object), Some(entries)) = (value, self.entries(id)) else {
                        return false;
                    };
                    if object.len() != entries.len() {
                        return false;
                    }
                    for entry in entries {
                        let Some(value) = object.get(entry.name) else {
                            return false;
                        };
                        pending.push((entry.value, value));
                    }
                }
                // `resolve` never returns an alias.
                NodeKind::Alias { .. } => return false,
            }
        }
        true
    }
}

fn scalar_matches(style: Style, text: &str, value: &Value) -> bool {
    match (style, value) {
        (Style::Absent, value) => value.is_null(),
        (Style::Plain, Value::String(string)) => {
            // `true` or `12` written plain is not a string.
            // Text folded over lines is never one of those, and cannot be read again as one
            // line.
            string == text
                && (text.contains('\n')
                    || !matches!(
                        resolve_plain(text),
                        Some(Value::Null | Value::Bool(_) | Value::Number(_))
                    ))
        }
        (_, Value::String(string)) => string == text,
        (Style::Plain, value) => resolve_plain(text).as_ref() == Some(value),
        _ => false,
    }
}

/// What serde-saphyr reads a plain scalar as.
fn resolve_plain(text: &str) -> Option<Value> {
    // As a list item, so that text such as `...` is not taken as a document marker.
    let list: Vec<Value> =
        serde_saphyr::from_str_with_options(&format!("- {text}"), yaml_options()).ok()?;
    list.into_iter().next()
}

/// The empty span at a line and column (both from 1, the column in characters) that serde-saphyr
/// reported. A place past the end of the text becomes its end.
pub(crate) fn point(text: &str, line: u64, column: u64) -> Span {
    let lines = line_starts(text);
    let index = usize::try_from(line.saturating_sub(1)).unwrap_or(usize::MAX);
    let start = lines.get(index).copied().unwrap_or(text.len());
    let before = usize::try_from(column.saturating_sub(1)).unwrap_or(usize::MAX);
    let offset = text[start..]
        .char_indices()
        .nth(before)
        .map_or(text.len(), |(at, _)| start + at);
    let map = SourceMap {
        text,
        nodes: Vec::new(),
        lines,
    };
    map.span(offset..offset)
}

fn line_starts(text: &str) -> Vec<usize> {
    let first = if text.starts_with(BOM) {
        BOM.len_utf8()
    } else {
        0
    };
    let bytes = text.as_bytes();
    let mut lines = vec![first];
    lines.extend(bytes.iter().enumerate().filter_map(|(at, byte)| {
        let ends_line = *byte == b'\n' || (*byte == b'\r' && bytes.get(at + 1) != Some(&b'\n'));
        ends_line.then_some(at + 1)
    }));
    lines
}

struct Open {
    id: NodeId,
    /// A mapping's key that still waits for its value.
    key: Option<NodeId>,
}

struct Builder<'a> {
    text: &'a str,
    nodes: Vec<Node>,
    open: Vec<Open>,
    anchors: HashMap<usize, NodeId>,
    /// The end of the last text taken by a node. Between it and the next node there are only
    /// spaces, comments, indicators, directives and that node's anchor, tag and block header.
    cursor: usize,
}

impl Builder<'_> {
    fn event(&mut self, event: Event<'_>, span: EventSpan) -> Option<()> {
        let at = span.start.byte_offset()?..span.end.byte_offset()?;
        match event {
            Event::Scalar {
                value,
                style,
                anchor_id,
                tag,
                ..
            } => self.scalar(value.into_owned(), style, anchor_id, tag.is_some(), at)?,
            Event::Alias { anchor_id, .. } => {
                let target = *self.anchors.get(&anchor_id)?;
                self.cursor = self.cursor.max(at.end);
                self.add(NodeKind::Alias { target }, 0, false, at.clone(), at.start);
            }
            Event::SequenceStart {
                style,
                anchor_id,
                tag,
                ..
            } => {
                let kind = NodeKind::Sequence {
                    flow: style == StructureStyle::Flow,
                    items: Vec::new(),
                };
                self.collection(kind, style, anchor_id, tag.is_some(), at);
            }
            Event::MappingStart {
                style,
                anchor_id,
                tag,
                ..
            } => {
                let kind = NodeKind::Mapping {
                    flow: style == StructureStyle::Flow,
                    entries: Vec::new(),
                };
                self.collection(kind, style, anchor_id, tag.is_some(), at);
            }
            Event::SequenceEnd { .. } | Event::MappingEnd { .. } => self.close(at)?,
            _ => {}
        }
        Some(())
    }

    fn scalar(
        &mut self,
        value: String,
        style: ScalarStyle,
        anchor: usize,
        tagged: bool,
        at: Range<usize>,
    ) -> Option<()> {
        let style = match style {
            ScalarStyle::Plain { implicit: true, .. } => Style::Absent,
            ScalarStyle::Plain { .. } => Style::Plain,
            ScalarStyle::SingleQuoted { .. } => Style::SingleQuoted,
            ScalarStyle::DoubleQuoted { .. } => Style::DoubleQuoted,
            ScalarStyle::Literal { .. } => Style::Literal,
            ScalarStyle::Folded { .. } => Style::Folded,
            // A style the parser adds later: no index rather than a wrong one.
            _ => return None,
        };
        let block = matches!(style, Style::Literal | Style::Folded);
        let props = if block || anchor != 0 || tagged {
            self.next_property(self.cursor, at.end.max(at.start))
        } else {
            None
        };
        let item = if style == Style::Absent {
            self.absent_item(at.start)
        } else {
            None
        };
        let content = if let Some(end) = item {
            end..end
        } else if block {
            let empty = value.trim_matches('\n').is_empty();
            self.block_content(at, empty)
        } else if style == Style::Absent && self.text[at.start..].starts_with(':') {
            // The parser puts a missing value on the colon; it belongs just after it.
            at.start + 1..at.start + 1
        } else {
            at
        };
        let start = props.unwrap_or(content.start);
        self.cursor = self.cursor.max(content.end);
        let kind = NodeKind::Scalar { style, value };
        self.add(kind, anchor, tagged, content, start);
        Some(())
    }

    /// Where a left out item of a block list belongs: after its own `-` and its anchor and tag.
    /// The parser puts it at the next token, which may be lines below. `None` when the value at
    /// `parsed` is not such an item.
    fn absent_item(&self, parsed: usize) -> Option<usize> {
        let list = &self.nodes[self.open.last()?.id];
        let NodeKind::Sequence { flow: false, items } = &list.kind else {
            return None;
        };
        let dash = if items.is_empty() {
            list.content.start
        } else {
            self.next_dash(self.cursor, parsed)?
        };
        let mut end = dash + 1;
        while let Some(property) = self.next_property(end, parsed) {
            let rest = &self.text[property..];
            end = property + rest.find([' ', '\t', '\r', '\n']).unwrap_or(rest.len());
        }
        Some(end)
    }

    /// The parser's span of a block scalar starts at its first line with text and runs into the
    /// indentation of whatever comes next. `empty` says the value has no text, only line breaks.
    fn block_content(&self, at: Range<usize>, empty: bool) -> Range<usize> {
        let raw = &self.text[at.clone()];
        let header = self.block_header(at.start);
        let keep = header.is_some_and(|header| {
            self.text[header + 1..]
                .chars()
                .take_while(|c| matches!(c, '+' | '-' | '0'..='9'))
                .any(|c| c == '+')
        });
        let unindented = at.start + raw.trim_end_matches([' ', '\t']).len();
        let written = raw.trim_end().len();
        if empty || written == 0 {
            // No text at all: the content begins on the line after the header.
            let after_header = header.map_or(at.start, |header| {
                let rest = &self.text[header..];
                rest.find(['\r', '\n']).map_or(self.text.len(), |end| {
                    let breaks = if rest[end..].starts_with("\r\n") {
                        2
                    } else {
                        1
                    };
                    header + end + breaks
                })
            });
            // Kept text holds the blank lines after the header, and nothing else: a comment or
            // the indentation of the next node is not part of it.
            let end = if keep {
                let tail = self.text.get(after_header..unindented).unwrap_or_default();
                let blank = &tail[..tail.len() - tail.trim_start().len()];
                after_header + blank.rfind(['\r', '\n']).map_or(0, |last| last + 1)
            } else {
                after_header
            };
            return after_header..end;
        }
        let end = if keep {
            unindented
        } else {
            let line = raw[written..].find(['\r', '\n']);
            at.start + line.map_or(raw.len(), |line| written + line)
        };
        at.start..end
    }

    /// The `|` or `>` of the block scalar whose text starts at `content`.
    fn block_header(&self, content: usize) -> Option<usize> {
        let mut from = self.cursor;
        loop {
            let found = self.next_property(from, self.text.len())?;
            let rest = &self.text[found..];
            if rest.starts_with(['|', '>']) {
                return (found <= content).then_some(found);
            }
            // Skip an anchor or a tag.
            from = found + rest.find([' ', '\t', '\r', '\n'])?;
        }
    }

    /// The first anchor, tag or block header from `from` up to `to`, comments and directives
    /// skipped.
    fn next_property(&self, from: usize, to: usize) -> Option<usize> {
        let bytes = self.text.as_bytes();
        let mut at = from;
        while at < to.min(bytes.len()) {
            match bytes[at] {
                b'&' | b'!' | b'|' | b'>' => return Some(at),
                b'#' | b'%' => {
                    while at < bytes.len() && !matches!(bytes[at], b'\r' | b'\n') {
                        at += 1;
                    }
                }
                _ => at += 1,
            }
        }
        None
    }

    /// The first `-` of a block list from `from` up to and including `to`.
    fn next_dash(&self, from: usize, to: usize) -> Option<usize> {
        let bytes = self.text.as_bytes();
        let mut at = from;
        while at <= to && at < bytes.len() {
            match bytes[at] {
                b'#' | b'%' => {
                    while at < bytes.len() && !matches!(bytes[at], b'\r' | b'\n') {
                        at += 1;
                    }
                }
                // An anchor or a tag, which may contain `-`.
                b'&' | b'!' => {
                    while at < bytes.len() && !bytes[at].is_ascii_whitespace() {
                        at += 1;
                    }
                }
                b'-' if bytes[at..].starts_with(b"---") => at += 3,
                b'-' => return Some(at),
                _ => at += 1,
            }
        }
        None
    }

    fn collection(
        &mut self,
        kind: NodeKind,
        style: StructureStyle,
        anchor: usize,
        tagged: bool,
        at: Range<usize>,
    ) {
        let props = if anchor != 0 || tagged {
            self.next_property(self.cursor, at.start)
        } else {
            None
        };
        let mut begin = at.start;
        // A list that is not the first item of its list still has that list's dash ahead.
        if style != StructureStyle::Flow
            && matches!(kind, NodeKind::Sequence { .. })
            && let Some(open) = self.open.last()
            && let NodeKind::Sequence { flow: false, items } = &self.nodes[open.id].kind
            && !items.is_empty()
            && let Some(dash) = self.next_dash(self.cursor, at.start)
        {
            self.cursor = dash + 1;
        }
        if style == StructureStyle::Flow {
            self.cursor = self.cursor.max(at.end);
        } else if matches!(kind, NodeKind::Sequence { .. }) {
            // A list at its key's own indentation starts after the first dash, not on it.
            if let Some(dash) = self.next_dash(self.cursor, at.start) {
                begin = dash;
                self.cursor = dash + 1;
            }
        } else if props.is_some() {
            // So that the first key does not take these for its own.
            self.cursor = self.cursor.max(at.start);
        }
        let start = props.unwrap_or(begin);
        let id = self.add(kind, anchor, tagged, begin..begin, start);
        self.open.push(Open { id, key: None });
    }

    /// Set the end of the innermost collection. A block collection ends with its last child: the
    /// parser's end event sits at the next token.
    fn close(&mut self, at: Range<usize>) -> Option<()> {
        let id = self.open.pop()?.id;
        let node = &self.nodes[id];
        let last = match &node.kind {
            NodeKind::Sequence { flow, items } => (
                *flow,
                items.last().map(|item| self.nodes[*item].content.end),
            ),
            NodeKind::Mapping { flow, entries } => (
                *flow,
                entries.last().map(|entry| {
                    let key = self.nodes[entry.key].content.end;
                    key.max(self.nodes[entry.value].content.end)
                }),
            ),
            NodeKind::Scalar { .. } | NodeKind::Alias { .. } => return None,
        };
        // A pair such as `[a: 1]` is a flow mapping without brackets.
        let end = match last {
            (true, _) if !at.is_empty() => at.end,
            (_, last) => last.unwrap_or(node.content.start),
        };
        self.cursor = self.cursor.max(end);
        self.nodes[id].content.end = end;
        Some(())
    }

    /// Store a node and hang it into the innermost open collection.
    fn add(
        &mut self,
        kind: NodeKind,
        anchor: usize,
        tagged: bool,
        content: Range<usize>,
        start: usize,
    ) -> NodeId {
        let id = self.nodes.len();
        let anchor = (anchor != 0).then_some(anchor);
        if let Some(anchor) = anchor {
            self.anchors.insert(anchor, id);
        }
        self.nodes.push(Node {
            kind,
            anchor,
            tagged,
            content,
            start,
        });
        if let Some(open) = self.open.last_mut() {
            let key = open.key.take();
            let merge = key.is_some_and(|key| is_merge_key(&self.nodes[key], self.text));
            match &mut self.nodes[open.id].kind {
                NodeKind::Sequence { items, .. } => items.push(id),
                NodeKind::Mapping { entries, .. } => match key {
                    Some(key) => entries.push(Entry {
                        key,
                        value: id,
                        merge,
                    }),
                    None => open.key = Some(id),
                },
                NodeKind::Scalar { .. } | NodeKind::Alias { .. } => {}
            }
        }
        id
    }
}

/// A plain `<<`, or one tagged `!!merge`. A quoted or otherwise tagged `<<` is an ordinary key.
fn is_merge_key(node: &Node, text: &str) -> bool {
    let NodeKind::Scalar { style, value } = &node.kind else {
        return false;
    };
    if value != "<<" {
        return false;
    }
    if !node.tagged {
        return *style == Style::Plain;
    }
    let written = &text[node.start..node.content.start];
    written
        .split_whitespace()
        .any(|word| word == "!!merge" || word == "!<tag:yaml.org,2002:merge>")
}

#[cfg(test)]
mod tests;
