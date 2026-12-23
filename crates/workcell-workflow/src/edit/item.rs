//! Inserting, removing and moving the items of a block list.

use std::ops::Range;

use serde_json::Value;

use super::doc::{Doc, ends_blank};
use super::emit;
use super::{Change, EditError, Order, Plan};
use crate::source::{NodeId, NodeKind, NodePath, Segment};

/// A block list whose items may be added and removed.
struct List {
    id: NodeId,
    items: Vec<NodeId>,
    /// The column of its dashes.
    column: usize,
}

impl List {
    fn read(doc: &Doc<'_>, at: &NodePath) -> Result<Self, EditError> {
        let id = doc.target(at)?.value;
        let NodeKind::Sequence { flow, items } = &doc.map.node(id).kind else {
            return Err(EditError::NotList { at: at.clone() });
        };
        if *flow {
            return Err(EditError::FlowList { at: at.clone() });
        }
        let dash = doc.dash(id, 0).ok_or(EditError::Unreadable)?;
        if !doc.text[doc.line_start(dash)..dash].trim().is_empty() {
            return Err(EditError::ParentDash { at: at.clone() });
        }
        Ok(Self {
            id,
            items: items.clone(),
            column: doc.column(dash),
        })
    }

    /// The whole lines of an item: its comments above, itself, and the comments indented deeper
    /// than its dash below.
    fn lines(&self, doc: &Doc<'_>, index: usize) -> Result<Range<usize>, EditError> {
        let item = *self.items.get(index).ok_or(EditError::Unreadable)?;
        let dash = doc.dash(self.id, index).ok_or(EditError::Unreadable)?;
        let floor = index
            .checked_sub(1)
            .map_or(0, |before| doc.node_end(self.items[before]));
        let start = doc.comments_start(doc.line_start(dash), self.column, floor);
        let end = doc.lines_end(doc.node_end(item));
        Ok(start..doc.after_deeper_comments(end, self.column))
    }

    /// Where an item that gets `index` goes: before the item that has it now, else after the last.
    fn point(&self, doc: &Doc<'_>, index: usize) -> Result<usize, EditError> {
        if index < self.items.len() {
            Ok(self.lines(doc, index)?.start)
        } else {
            Ok(self.lines(doc, self.items.len() - 1)?.end)
        }
    }

    /// Whether every two neighbouring items have a blank line between them.
    fn separated(&self, doc: &Doc<'_>) -> Result<bool, EditError> {
        for index in 1..self.items.len() {
            if !doc.blank_before(self.lines(doc, index)?.start) {
                return Ok(false);
            }
        }
        Ok(self.items.len() > 1)
    }

    /// `lines` of an item that gets `index`, with a blank line towards each neighbour when the
    /// items of the list are separated so. `above` is where the text the item follows ends, and
    /// `keeps` says that a blank line below the item would become part of its value.
    fn set_apart(
        &self,
        doc: &Doc<'_>,
        (index, above): (usize, usize),
        mut lines: String,
        keeps: bool,
        eol: &str,
    ) -> Result<String, EditError> {
        if !self.separated(doc)? {
            return Ok(lines);
        }
        if index < self.items.len() && !keeps && !ends_blank(&lines) {
            lines.push_str(eol);
        }
        let previous = index.checked_sub(1).map(|before| self.items[before]);
        // A blank line after `|+` text would become part of it.
        if previous.is_some_and(|item| !doc.keeps_breaks(item)) && !doc.blank_before(above) {
            lines.insert_str(0, eol);
        }
        Ok(lines)
    }

    /// The item at `index`, which must exist and hold no anchor, tag, alias or merge key, and
    /// its path.
    fn plain_item(
        &self,
        doc: &Doc<'_>,
        at: &NodePath,
        index: usize,
    ) -> Result<NodePath, EditError> {
        let mut path = at.clone();
        path.push(Segment::Index(index));
        let Some(item) = self.items.get(index) else {
            return Err(EditError::NotFound { at: path });
        };
        doc.plain_tree(*item, &path)?;
        Ok(path)
    }
}

/// The intended items and their key order of the list at `at`.
fn intended<'p>(
    plan: &'p mut Plan,
    at: &NodePath,
) -> Result<(&'p mut Vec<Value>, &'p mut Vec<Order>), EditError> {
    // Two passes, as both are reached through the plan.
    plan.order_mut(at)?;
    plan.data_mut(at)?;
    let Plan { data, order, .. } = plan;
    let data = at.segments().iter().try_fold(data, |value, segment| {
        match segment {
            Segment::Key(key) => value.get_mut(key.as_str()),
            Segment::Index(index) => value.get_mut(*index),
        }
        .ok_or(EditError::Unreadable)
    })?;
    let order = at.segments().iter().try_fold(order, |order, segment| {
        match (order, segment) {
            (Order::Map(entries), Segment::Key(name)) => entries
                .iter_mut()
                .find(|(key, _)| key == name)
                .map(|(_, order)| order),
            (Order::List(items), Segment::Index(index)) => items.get_mut(*index),
            _ => None,
        }
        .ok_or(EditError::Unreadable)
    })?;
    match (data, order) {
        (Value::Array(data), Order::List(order)) => Ok((data, order)),
        _ => Err(EditError::Unreadable),
    }
}

pub(super) fn insert(
    doc: &Doc<'_>,
    at: &NodePath,
    index: usize,
    value: &Value,
    plan: &mut Plan,
) -> Result<(), EditError> {
    let list = List::read(doc, at)?;
    if index > list.items.len() {
        return Err(EditError::IndexOutOfRange {
            at: at.clone(),
            index,
        });
    }
    let point = list.point(doc, index)?;
    let layout = doc.layout(point.saturating_sub(1));
    let lines = emit::item(value, list.column, layout);
    let lines = list.set_apart(doc, (index, point), lines, false, layout.eol)?;
    plan.changes.push(doc.insert_lines(point, lines));

    let (data, order) = intended(plan, at)?;
    data.insert(index, value.clone());
    order.insert(index, Order::of_value(value));
    Ok(())
}

pub(super) fn remove(
    doc: &Doc<'_>,
    at: &NodePath,
    index: usize,
    plan: &mut Plan,
) -> Result<(), EditError> {
    let list = List::read(doc, at)?;
    list.plain_item(doc, at, index)?;
    if list.items.len() < 2 {
        return Err(EditError::LastItem { at: at.clone() });
    }
    let lines = list.lines(doc, index)?;
    let lines = doc.with_separator(lines.start, lines.end, index == 0);
    plan.changes.push(doc.remove_lines(lines));

    let (data, order) = intended(plan, at)?;
    data.remove(index);
    order.remove(index);
    Ok(())
}

/// The lines in `range`, indented for a dash in column `to` instead of `from`, the last one
/// ending in `eol`. Empty lines stay empty.
fn reindented(doc: &Doc<'_>, range: Range<usize>, from: usize, to: usize, eol: &str) -> String {
    let mut lines = String::new();
    let mut at = range.start;
    while at < range.end {
        let next = doc.next_line(at).min(range.end);
        let line = &doc.text[at..next];
        if to >= from {
            if !line.starts_with(['\r', '\n']) {
                lines.extend(std::iter::repeat_n(' ', to - from));
            }
            lines.push_str(line);
        } else {
            // A comment may be indented less than what is taken away.
            let spaces = line.len() - line.trim_start_matches(' ').len();
            lines.push_str(&line[spaces.min(from - to)..]);
        }
        at = next;
    }
    let last = ["\r\n", "\n", "\r"]
        .into_iter()
        .find_map(|end| lines.strip_suffix(end))
        .map_or(lines.len(), str::len);
    lines.truncate(last);
    lines.push_str(eol);
    lines
}

/// The path `to` as it is after the item at `index` of the list `from` has been taken out.
fn after_removal(to: &NodePath, from: &NodePath, index: usize) -> NodePath {
    let mut segments = to.segments().to_vec();
    if segments.starts_with(from.segments())
        && let Some(Segment::Index(step)) = segments.get_mut(from.segments().len())
        && *step > index
    {
        *step -= 1;
    }
    segments.into()
}

pub(super) fn move_to(
    doc: &Doc<'_>,
    (from, index): (&NodePath, usize),
    (to, to_index): (&NodePath, usize),
    plan: &mut Plan,
) -> Result<(), EditError> {
    let source = List::read(doc, from)?;
    let item = source.plain_item(doc, from, index)?;
    if to.segments().starts_with(item.segments()) {
        return Err(EditError::IntoItself { at: item });
    }
    let target = List::read(doc, to)?;
    let same = from == to;
    if !same && source.items.len() < 2 {
        return Err(EditError::LastItem { at: from.clone() });
    }
    if to_index > target.items.len() - usize::from(same) {
        return Err(EditError::IndexOutOfRange {
            at: to.clone(),
            index: to_index,
        });
    }
    if same && to_index == index {
        return Ok(());
    }

    let range = source.lines(doc, index)?;
    // In the text as it is, the moved item still counts.
    let before = to_index + usize::from(same && to_index > index);
    let point = target.point(doc, before)?;
    let eol = doc.eol(point.saturating_sub(1));
    let lines = reindented(doc, range.clone(), source.column, target.column, eol);
    let mut removal = doc.with_separator(range.start, range.end, index == 0);
    // An item that lands where it ends takes its place between the blank lines around it.
    let above = if (range.start..=removal.end).contains(&point) {
        if point == range.end {
            removal.end = range.end;
        }
        range.start
    } else {
        point
    };
    let keeps = doc.keeps_breaks(source.items[index]);
    let mut lines = target.set_apart(doc, (before, above), lines, keeps, eol)?;
    let unended = range.end == doc.text.len() && !doc.after_break(range.end);
    let stays_last = unended
        && doc
            .text
            .get(point..range.start)
            .is_some_and(|between| between.trim().is_empty());
    if stays_last {
        // The item stays last in the text, so it has no final line break, and no blank lines are
        // left between it and what it follows now.
        lines.truncate(lines.len() - eol.len());
        plan.changes.push(Change {
            range: point..range.end,
            text: lines,
        });
    } else {
        plan.changes.push(doc.remove_lines(removal));
        plan.changes.push(doc.insert_lines(point, lines));
    }

    let (data, order) = intended(plan, from)?;
    let value = data.remove(index);
    let shape = order.remove(index);
    let (data, order) = intended(plan, &after_removal(to, from, index))?;
    data.insert(to_index, value);
    order.insert(to_index, shape);
    Ok(())
}
