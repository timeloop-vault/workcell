//! A document being edited: what it refuses, where its lines and markers are, how it is laid out.

use std::ops::Range;

use serde_json::Value;

use super::emit::Layout;
use super::scalar;
use super::{Change, EditError};
use crate::parse::yaml_options;
use crate::source::{Found, NodeId, NodeKind, NodePath, Segment, SourceMap, Style};

/// The indentation step of a file that shows none.
const STEP: usize = 2;

/// Whether the last of `lines`, each ending in a line break, is empty.
pub(super) fn ends_blank(lines: &str) -> bool {
    let body = lines
        .strip_suffix("\r\n")
        .or_else(|| lines.strip_suffix(['\n', '\r']));
    body.is_some_and(|body| body.ends_with(['\n', '\r']))
}

pub(super) struct Doc<'a> {
    pub text: &'a str,
    pub map: SourceMap<'a>,
    pub data: Value,
}

/// The place of a node in the collection that holds it.
pub(super) struct Slot {
    /// The collection is written with `[ ]` or `{ }`.
    pub flow: bool,
    /// The column of the node's key or dash, from 0: the indentation its block text is under.
    pub column: usize,
    /// The byte after the `:` or `-` that leads to the node; after the key when a `{ }` mapping
    /// leaves the colon out.
    pub marker_end: usize,
    /// The colon is left out.
    pub bare_key: bool,
}

impl<'a> Doc<'a> {
    pub(super) fn read(text: &'a str) -> Result<Self, EditError> {
        let data: Value =
            serde_saphyr::from_str_with_options(text, yaml_options()).map_err(|err| {
                EditError::Yaml {
                    message: err.without_snippet().to_string(),
                }
            })?;
        let map = SourceMap::build(text).filter(|map| map.matches(&data));
        let map = map.ok_or(EditError::Unreadable)?;
        Ok(Self { text, map, data })
    }

    // ---- what is refused ----

    /// The node at `at`, when it may be edited: it is written there, and neither it nor anything
    /// around it has an anchor, a tag, an alias or a merge key.
    pub(super) fn target(&self, at: &NodePath) -> Result<Found, EditError> {
        let missing = || EditError::NotFound { at: at.clone() };
        let found = self.map.find(at).ok_or_else(missing)?;
        let alias = matches!(self.map.node(found.value).kind, NodeKind::Alias { .. });
        if found.indirect || alias {
            return Err(EditError::ThroughAlias { at: at.clone() });
        }
        for length in 0..=at.segments().len() {
            let prefix: NodePath = at.segments()[..length].iter().cloned().collect();
            let step = self.map.find(&prefix).ok_or_else(missing)?;
            for id in step.key.into_iter().chain([step.value]) {
                self.plain_node(id, &prefix)?;
            }
        }
        Ok(found)
    }

    /// Refuse a node with an anchor, a tag or a merge key.
    fn plain_node(&self, id: NodeId, at: &NodePath) -> Result<(), EditError> {
        let node = self.map.node(id);
        let at = || at.clone();
        if node.anchor.is_some() {
            return Err(EditError::Anchor { at: at() });
        }
        if node.tagged {
            return Err(EditError::Tag { at: at() });
        }
        match &node.kind {
            NodeKind::Mapping { entries, .. } if entries.iter().any(|entry| entry.merge) => {
                Err(EditError::MergeKey { at: at() })
            }
            _ => Ok(()),
        }
    }

    /// Refuse a node, found at `at`, that holds an anchor, a tag, an alias or a merge key
    /// anywhere inside it.
    pub(super) fn plain_tree(&self, id: NodeId, at: &NodePath) -> Result<(), EditError> {
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            self.plain_node(id, at)?;
            match &self.map.node(id).kind {
                NodeKind::Sequence { items, .. } => pending.extend(items),
                NodeKind::Mapping { entries, .. } => {
                    pending.extend(entries.iter().flat_map(|e| [e.key, e.value]));
                }
                NodeKind::Alias { .. } => return Err(EditError::HoldsAlias { at: at.clone() }),
                NodeKind::Scalar { .. } => {}
            }
        }
        Ok(())
    }

    /// Where the node at `at` sits; `None` for the top node. Refuses a `?` key.
    pub(super) fn slot(&self, at: &NodePath) -> Result<Option<Slot>, EditError> {
        let Some((last, parents)) = at.segments().split_last() else {
            return Ok(None);
        };
        let parents: NodePath = parents.iter().cloned().collect();
        let missing = || EditError::NotFound { at: at.clone() };
        let parent = self.map.find(&parents).ok_or_else(missing)?.value;
        let flow = matches!(
            self.map.node(parent).kind,
            NodeKind::Sequence { flow: true, .. } | NodeKind::Mapping { flow: true, .. }
        );
        let slot = match last {
            Segment::Key(_) => {
                let key = self.map.find(at).and_then(|found| found.key);
                let key = key.ok_or_else(missing)?;
                let start = self.map.node(key).content.start;
                let colon = self.colon_end(key, flow);
                let question = !flow && self.text[self.line_start(start)..start].contains('?');
                if question || (!flow && colon.is_none()) {
                    return Err(EditError::ExplicitKey { at: at.clone() });
                }
                Slot {
                    flow,
                    column: self.column(start),
                    marker_end: colon.unwrap_or(self.map.node(key).content.end),
                    bare_key: colon.is_none(),
                }
            }
            Segment::Index(index) => {
                // A `[ ]` list has no dashes, and none of its items is absent.
                let dash = if flow {
                    let start = self.map.find(at).ok_or_else(missing)?.value;
                    self.map.node(start).content.start
                } else {
                    self.dash(parent, *index).ok_or(EditError::Unreadable)?
                };
                Slot {
                    flow,
                    column: self.column(dash),
                    marker_end: dash + 1,
                    bare_key: false,
                }
            }
        };
        Ok(Some(slot))
    }

    // ---- markers and ends ----

    /// The column a key is written in: that of its anchor or tag when one stands before it on its
    /// line.
    pub(super) fn key_column(&self, key: NodeId) -> usize {
        let node = self.map.node(key);
        let start = node.content.start;
        if node.start >= self.line_start(start) {
            self.column(node.start)
        } else {
            self.column(start)
        }
    }

    /// The byte after the colon that follows a key.
    fn colon_end(&self, key: NodeId, flow: bool) -> Option<usize> {
        let end = self.map.node(key).content.end;
        let rest = &self.text[end..];
        let after = if flow {
            rest.trim_start()
        } else {
            rest.trim_start_matches([' ', '\t'])
        };
        after
            .starts_with(':')
            .then(|| end + rest.len() - after.len() + 1)
    }

    /// The `-` of an item of a block list.
    pub(super) fn dash(&self, list: NodeId, index: usize) -> Option<usize> {
        let node = self.map.node(list);
        let NodeKind::Sequence { items, .. } = &node.kind else {
            return None;
        };
        let mut dash = node.content.start;
        for item in items.iter().take(index) {
            let mut at = self.map.node(*item).content.end.max(dash + 1);
            loop {
                let rest = self.text.get(at..)?;
                match rest.chars().next()? {
                    '-' => break,
                    '#' => at += rest.find(['\r', '\n'])?,
                    other => at += other.len_utf8(),
                }
            }
            dash = at;
        }
        Some(dash)
    }

    fn is_absent(&self, id: NodeId) -> bool {
        matches!(
            self.map.node(id).kind,
            NodeKind::Scalar {
                style: Style::Absent,
                ..
            }
        )
    }

    /// The byte after the last character of a node. A block mapping whose last value is left out
    /// ends at its colon.
    pub(super) fn node_end(&self, mut id: NodeId) -> usize {
        loop {
            let node = self.map.node(id);
            match &node.kind {
                NodeKind::Mapping {
                    flow: false,
                    entries,
                } => match entries.last() {
                    Some(entry) if self.is_absent(entry.value) => {
                        return self.entry_end(entry.key, entry.value);
                    }
                    Some(entry) => id = entry.value,
                    None => return node.content.end,
                },
                NodeKind::Sequence { flow: false, items } => match items.last() {
                    Some(item) => id = *item,
                    None => return node.content.end,
                },
                _ => return node.content.end,
            }
        }
    }

    /// The byte after the last character of a `key: value`.
    pub(super) fn entry_end(&self, key: NodeId, value: NodeId) -> usize {
        if self.is_absent(value) {
            let end = self.map.node(key).content.end;
            self.colon_end(key, false).unwrap_or(end)
        } else {
            self.node_end(value)
        }
    }

    /// Whether the node at `id` ends in `|+` or `>+` text, whose value holds every line break up
    /// to what follows it.
    pub(super) fn keeps_breaks(&self, mut id: NodeId) -> bool {
        loop {
            let node = self.map.node(id);
            let last = match &node.kind {
                NodeKind::Mapping {
                    flow: false,
                    entries,
                } => entries.last().map(|entry| entry.value),
                NodeKind::Sequence { flow: false, items } => items.last().copied(),
                NodeKind::Scalar {
                    style: Style::Literal | Style::Folded,
                    ..
                } => return scalar::indicators(self, node.start).contains('+'),
                _ => None,
            };
            let Some(last) = last else {
                return false;
            };
            id = last;
        }
    }

    // ---- lines ----

    /// The number of the line, from 0, that holds `offset`.
    fn line(&self, offset: usize) -> usize {
        let lines = self.map.line_starts();
        lines
            .partition_point(|start| *start <= offset)
            .saturating_sub(1)
    }

    pub(super) fn line_start(&self, offset: usize) -> usize {
        self.map.line_starts()[self.line(offset)].min(offset)
    }

    /// The start of the next line, or the end of the text.
    pub(super) fn next_line(&self, offset: usize) -> usize {
        let lines = self.map.line_starts();
        lines
            .get(self.line(offset) + 1)
            .copied()
            .unwrap_or(self.text.len())
    }

    /// Whether a line break ends just before `offset`.
    pub(super) fn after_break(&self, offset: usize) -> bool {
        self.text[..offset].ends_with(['\r', '\n'])
    }

    /// The end of the lines of something whose text ends at `end`, the last line break included.
    pub(super) fn lines_end(&self, end: usize) -> usize {
        if self.after_break(end) {
            end
        } else {
            self.next_line(end)
        }
    }

    /// The end of the blank lines that start at `from`, the start of a line.
    pub(super) fn blank_end(&self, mut from: usize) -> usize {
        while from < self.text.len() {
            let next = self.next_line(from);
            if !self.text[from..next].trim().is_empty() {
                break;
            }
            from = next;
        }
        from
    }

    /// Whether there is a line before `at`, a line start or the end of the text, and it is blank.
    pub(super) fn blank_before(&self, at: usize) -> bool {
        at > self.map.line_starts()[0] && self.text[self.line_start(at - 1)..at].trim().is_empty()
    }

    /// The lines `from..end` of something that is removed, and the blank lines after it when blank
    /// lines stand before it too, so that one of the two separators goes with it. Those after the
    /// `first` of its list or mapping go in any case, so none is left at the head.
    pub(super) fn with_separator(&self, from: usize, end: usize, first: bool) -> Range<usize> {
        if first || self.blank_before(from) {
            from..self.blank_end(end)
        } else {
            from..end
        }
    }

    /// The column, from 0 and in characters, of `offset`.
    pub(super) fn column(&self, offset: usize) -> usize {
        self.text[self.line_start(offset)..offset].chars().count()
    }

    /// The line break used at `offset`: that of its line, else of the line before.
    pub(super) fn eol(&self, offset: usize) -> &'static str {
        let line = self.line(offset);
        let lines = self.map.line_starts();
        [Some(line + 1), Some(line)]
            .into_iter()
            .flatten()
            .filter_map(|next| lines.get(next).filter(|_| next > 0))
            .map(|start| &self.text[..*start])
            .find_map(|before| {
                ["\r\n", "\n", "\r"]
                    .into_iter()
                    .find(|eol| before.ends_with(eol))
            })
            .unwrap_or("\n")
    }

    /// The comment on the line from `from` on, when that is all there is.
    pub(super) fn comment_after(&self, from: usize) -> Option<&'a str> {
        let text: &'a str = self.text;
        let rest = text[from..].split(['\r', '\n']).next()?.trim();
        rest.starts_with('#').then_some(rest)
    }

    /// Whether the line that starts at `start` is a comment, and at which column.
    fn comment_line(&self, start: usize) -> Option<usize> {
        let line = &self.text[start..self.next_line(start)];
        let body = line.trim_start_matches(' ');
        body.starts_with('#').then(|| line.len() - body.len())
    }

    /// The start of the comment lines that belong to what begins on the line at `line_start` in
    /// `column`: those directly above it at its column. Nothing before `floor` is taken.
    pub(super) fn comments_start(&self, line_start: usize, column: usize, floor: usize) -> usize {
        let mut start = line_start;
        while let Some(line) = self.line(start).checked_sub(1) {
            let above = self.map.line_starts()[line];
            if above < floor || self.comment_line(above) != Some(column) {
                break;
            }
            start = above;
        }
        start
    }

    /// From `point`, the start of a line, past the comment lines indented deeper than `column`:
    /// they belong to what is above.
    pub(super) fn after_deeper_comments(&self, mut point: usize, column: usize) -> usize {
        while point < self.text.len() && self.comment_line(point).is_some_and(|at| at > column) {
            point = self.next_line(point);
        }
        point
    }

    // ---- changes of whole lines ----

    /// Insert `lines`, whole lines each with its line break, at `point`, a line start or the end
    /// of the text.
    pub(super) fn insert_lines(&self, point: usize, mut lines: String) -> Change {
        // The break the lines were written with, which need not be the one before `point`.
        let eol = ["\r\n", "\n", "\r"]
            .into_iter()
            .find(|eol| lines.ends_with(eol))
            .unwrap_or_default();
        // A blank last line is part of a `|+` value, so blank lines that follow would join it.
        // A blank line that only separates is followed by none.
        let kept = ends_blank(&lines);
        let end = if kept { self.blank_end(point) } else { point };
        if point == self.text.len() && !self.after_break(point) {
            if !kept {
                lines.truncate(lines.len() - eol.len());
            }
            lines.insert_str(0, eol);
        }
        Change {
            range: point..end,
            text: lines,
        }
    }

    /// Remove the whole lines in `range`. A text without a final line break stays without one:
    /// the break before the lines goes too, and so do the blank lines above them.
    pub(super) fn remove_lines(&self, mut range: Range<usize>) -> Change {
        if range.end == self.text.len() && !self.after_break(range.end) {
            let kept = self.text[..range.start].trim_end().len();
            // The first break after the last text that stays; spaces on that line stay too.
            let line_break = self.text[kept..range.start].find(['\r', '\n']);
            range.start = line_break.map_or(range.start, |at| kept + at);
        }
        Change {
            range,
            text: String::new(),
        }
    }

    // ---- layout ----

    /// How the file indents, read from the first nested mapping and the first nested list.
    pub(super) fn layout(&self, near: usize) -> Layout {
        let mut step = None;
        let mut list_step = None;
        for id in 0..self.map.node_count() {
            let NodeKind::Mapping {
                flow: false,
                entries,
            } = &self.map.node(id).kind
            else {
                continue;
            };
            for entry in entries {
                let key = self.key_column(entry.key);
                let value = self.map.node(entry.value);
                let column = self.column(value.content.start);
                match value.kind {
                    NodeKind::Mapping { flow: false, .. } => {
                        step = step.or_else(|| column.checked_sub(key).filter(|by| *by > 0));
                    }
                    NodeKind::Sequence { flow: false, .. } => {
                        list_step = list_step.or_else(|| column.checked_sub(key));
                    }
                    _ => {}
                }
            }
        }
        Layout {
            step: step.unwrap_or(STEP),
            list_step: list_step.unwrap_or(STEP),
            eol: self.eol(near),
        }
    }
}
