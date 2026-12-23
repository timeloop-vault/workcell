//! Every edit at every place of every fixture, through the public API, checked without the help of
//! the library: the data with an ordered reading of the text of its own, the comments with a model
//! of its own that goes by indentation.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::ops::Range;

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use serde_saphyr::granit_parser::{Event, Parser, StructureStyle};
use workcell_workflow::edit::{Edit, EditError, Edited, apply, rename_task};
use workcell_workflow::{NodePath, Segment, parse_workflow_located};

const FIXTURES: [(&str, &str); 5] = [
    ("commented", include_str!("fixtures/commented.yaml")),
    ("dataflow", include_str!("fixtures/dataflow.yaml")),
    ("full", include_str!("fixtures/full.yaml")),
    ("minimal", include_str!("fixtures/minimal.yaml")),
    ("nested", include_str!("fixtures/nested.yaml")),
];

const FORMS: [&str; 4] = ["LF", "CRLF", "byte order mark", "no final line break"];

const BOM: char = '\u{feff}';

// ---- the data, with the order of the keys ----

#[derive(Clone, Debug, PartialEq)]
enum Tree {
    Scalar(Value),
    List(Vec<Tree>),
    Map(Vec<(String, Tree)>),
}

impl<'de> Deserialize<'de> for Tree {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Any;
        impl<'de> Visitor<'de> for Any {
            type Value = Tree;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("YAML data")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Tree, E> {
                Ok(Tree::Scalar(v.into()))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Tree, E> {
                Ok(Tree::Scalar(v.into()))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Tree, E> {
                Ok(Tree::Scalar(v.into()))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Tree, E> {
                Ok(Tree::Scalar(v.into()))
            }

            fn visit_str<E>(self, v: &str) -> Result<Tree, E> {
                Ok(Tree::Scalar(v.into()))
            }

            fn visit_unit<E>(self) -> Result<Tree, E> {
                Ok(Tree::Scalar(Value::Null))
            }

            fn visit_none<E>(self) -> Result<Tree, E> {
                Ok(Tree::Scalar(Value::Null))
            }

            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Tree, D::Error> {
                Tree::deserialize(d)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Tree, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Tree::List(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tree, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Tree::Map(entries))
            }
        }
        deserializer.deserialize_any(Any)
    }
}

fn read(text: &str) -> Tree {
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    options.duplicate_keys = serde_saphyr::options::DuplicateKeyPolicy::Error;
    serde_saphyr::from_str_with_options(text, options).unwrap_or_else(|err| panic!("{err}\n{text}"))
}

impl Tree {
    /// A new value as block YAML holds it: the keys as `serde_json` sorts them.
    fn of(value: &Value) -> Self {
        match value {
            Value::Array(items) => Self::List(items.iter().map(Self::of).collect()),
            Value::Object(object) => Self::Map(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::of(value)))
                    .collect(),
            ),
            scalar => Self::Scalar(scalar.clone()),
        }
    }

    fn at(&self, path: &[Segment]) -> &Tree {
        path.iter()
            .fold(self, |tree, segment| match (tree, segment) {
                (Self::Map(entries), Segment::Key(name)) => {
                    &entries.iter().find(|(key, _)| key == name).unwrap().1
                }
                (Self::List(items), Segment::Index(index)) => &items[*index],
                _ => panic!("no {segment:?}"),
            })
    }

    fn at_mut(&mut self, path: &[Segment]) -> &mut Tree {
        path.iter()
            .fold(self, |tree, segment| match (tree, segment) {
                (Self::Map(entries), Segment::Key(name)) => {
                    &mut entries.iter_mut().find(|(key, _)| key == name).unwrap().1
                }
                (Self::List(items), Segment::Index(index)) => &mut items[*index],
                _ => panic!("no {segment:?}"),
            })
    }

    fn list_mut(&mut self, path: &[Segment]) -> &mut Vec<Tree> {
        match self.at_mut(path) {
            Self::List(items) => items,
            other => panic!("not a list: {other:?}"),
        }
    }

    fn map_mut(&mut self, path: &[Segment]) -> &mut Vec<(String, Tree)> {
        match self.at_mut(path) {
            Self::Map(entries) => entries,
            other => panic!("not a mapping: {other:?}"),
        }
    }

    /// Every node with its path, from the top down.
    fn walk(&self, path: &mut Vec<Segment>, found: &mut Vec<Vec<Segment>>) {
        found.push(path.clone());
        let children: Vec<(Segment, &Tree)> = match self {
            Self::Scalar(_) => Vec::new(),
            Self::List(items) => items
                .iter()
                .enumerate()
                .map(|(index, item)| (Segment::Index(index), item))
                .collect(),
            Self::Map(entries) => entries
                .iter()
                .map(|(key, value)| (Segment::Key(key.clone()), value))
                .collect(),
        };
        for (segment, child) in children {
            path.push(segment);
            child.walk(path, found);
            path.pop();
        }
    }
}

// ---- where things are written ----

#[derive(Clone, Copy, Default)]
struct Info {
    /// The collection here is written with `[ ]` or `{ }`.
    flow: bool,
    /// The byte where the key of this entry starts.
    key: usize,
    /// The byte after the key.
    key_end: usize,
    /// The byte where the node starts.
    start: usize,
    /// The byte after a scalar.
    end: usize,
}

fn index_node<'a>(
    events: &mut impl Iterator<Item = (Event<'a>, Range<usize>)>,
    first: (Event<'a>, Range<usize>),
    path: &mut Vec<Segment>,
    found: &mut HashMap<Vec<Segment>, Info>,
) {
    let (event, span) = first;
    let info = found.entry(path.clone()).or_default();
    (info.start, info.end) = (span.start, span.end);
    match event {
        Event::SequenceStart { style, .. } => {
            found.get_mut(path).unwrap().flow = style == StructureStyle::Flow;
            for index in 0.. {
                let next = events.next().unwrap();
                if matches!(next.0, Event::SequenceEnd { .. }) {
                    break;
                }
                path.push(Segment::Index(index));
                index_node(events, next, path, found);
                path.pop();
            }
        }
        Event::MappingStart { style, .. } => {
            found.get_mut(path).unwrap().flow = style == StructureStyle::Flow;
            loop {
                let (event, key) = events.next().unwrap();
                let Event::Scalar { value: name, .. } = event else {
                    assert!(matches!(event, Event::MappingEnd { .. }), "{event:?}");
                    break;
                };
                path.push(Segment::Key(name.into_owned()));
                let info = found.entry(path.clone()).or_default();
                (info.key, info.key_end) = (key.start, key.end);
                let next = events.next().unwrap();
                index_node(events, next, path, found);
                path.pop();
            }
        }
        _ => {}
    }
}

/// A fixture, with `\n` line breaks, and what the checks need to know about it.
struct Fixture {
    name: &'static str,
    text: String,
    tree: Tree,
    paths: Vec<Vec<Segment>>,
    info: HashMap<Vec<Segment>, Info>,
    tags: Vec<String>,
    anchors: BTreeMap<String, Anchor>,
}

fn tags_of(line: &str) -> Option<String> {
    let start = line.find("[c")?;
    let end = start + line[start..].find(']')?;
    Some(line[start..=end].to_owned())
}

fn fixtures() -> Vec<Fixture> {
    FIXTURES
        .iter()
        .map(|(name, text)| {
            let text = text.replace("\r\n", "\n");
            let tree = read(&text);
            let mut paths = Vec::new();
            tree.walk(&mut Vec::new(), &mut paths);
            let info = info_of(&text);
            let tags = text.lines().filter_map(tags_of).collect();
            let anchors = anchors(&text);
            Fixture {
                name,
                text,
                tree,
                paths,
                info,
                tags,
                anchors,
            }
        })
        .collect()
}

fn form(text: &str, form: &str) -> String {
    match form {
        "CRLF" => text.replace('\n', "\r\n"),
        "byte order mark" => format!("{BOM}{text}"),
        "no final line break" => text.strip_suffix('\n').unwrap().to_owned(),
        _ => text.to_owned(),
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Where everything in `text`, which has no byte order mark, is written.
fn info_of(text: &str) -> HashMap<Vec<Segment>, Info> {
    let mut events = Parser::new_from_str(text)
        .map(|event| event.unwrap())
        .map(|(event, span)| {
            let start = span.start.byte_offset().unwrap();
            (event, start..span.end.byte_offset().unwrap())
        })
        .skip_while(|(event, _)| !matches!(event, Event::MappingStart { .. }));
    let first = events.next().unwrap();
    let mut info = HashMap::new();
    index_node(&mut events, first, &mut Vec::new(), &mut info);
    info
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count()
}

/// The lines of what starts on line `first` under column `column`: the comments directly above
/// at that column when `above`, the line, and what is indented deeper. A list may stand in the
/// column of its key.
fn block(lines: &[&str], first: usize, column: usize, above: bool, key: bool) -> (usize, usize) {
    let mut from = first;
    while above
        && from > 0
        && lines[from - 1].trim_start().starts_with('#')
        && indent(lines[from - 1]) == column
    {
        from -= 1;
    }
    let mut to = first + 1;
    for (number, line) in lines.iter().enumerate().skip(first + 1) {
        let body = line.trim_start();
        if body.is_empty() {
            continue;
        }
        if indent(line) > column || (key && indent(line) == column && body.starts_with('-')) {
            to = number + 1;
        } else if !(key && indent(line) == column && body.starts_with('#')) {
            break;
        }
    }
    (from, to)
}

/// The lines of a text, split once, as much is asked of them.
struct Lines<'a> {
    lines: Vec<&'a str>,
    /// The byte each line starts at.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        let starts = text.split_inclusive('\n').scan(0, |next, line| {
            let start = *next;
            *next += line.len();
            Some(start)
        });
        Self {
            lines: text.lines().collect(),
            starts: starts.collect(),
        }
    }

    /// The number of the line that holds `offset`.
    fn of(&self, offset: usize) -> usize {
        self.starts.partition_point(|start| *start <= offset) - 1
    }

    /// The line of the `-` of the item whose node starts at `offset`.
    fn dash(&self, offset: usize) -> usize {
        let lines = &self.lines;
        let mut dash = self.of(offset);
        while !lines[dash].trim_start().starts_with('-') {
            dash -= 1;
        }
        // A list or a mapping in an item may start below a `-` of its own.
        while dash > 0
            && lines[dash - 1].trim() == "-"
            && indent(lines[dash - 1]) < indent(lines[dash])
        {
            dash -= 1;
        }
        dash
    }

    fn item_block(&self, offset: usize) -> (usize, usize) {
        let dash = self.dash(offset);
        block(&self.lines, dash, indent(self.lines[dash]), true, false)
    }
}

fn item_block(text: &str, info: &HashMap<Vec<Segment>, Info>, path: &[Segment]) -> (usize, usize) {
    Lines::new(text).item_block(info[path].start)
}

// ---- what comments are attached to ----

/// Where a comment stands, by the path of what it goes with.
#[derive(Clone, Debug, PartialEq)]
enum Anchor {
    /// After the text of the line that starts this.
    On(Vec<Segment>),
    /// Directly above this, in its column.
    Above(Vec<Segment>),
    /// Deeper in than the dash of this item, among or below its lines.
    Inside(Vec<Segment>),
    /// Set apart, before this.
    Before(Vec<Segment>),
    /// Set apart, at the end.
    End,
}

/// The anchor of every tagged comment of `text`, which has no byte order mark.
fn anchors(text: &str) -> BTreeMap<String, Anchor> {
    let info = info_of(text);
    let split = Lines::new(text);
    let lines = &split.lines;
    // What each line starts, the outermost of them; and the lines of every block item.
    let mut heads = BTreeMap::<usize, &Vec<Segment>>::new();
    let mut items = Vec::new();
    for (path, at) in &info {
        let line = match path.split_last() {
            Some((Segment::Key(_), _)) => split.of(at.key),
            Some((Segment::Index(_), list)) if !info[list].flow => {
                let dash = split.dash(at.start);
                let (_, to) = split.item_block(at.start);
                items.push((path, dash, to, indent(lines[dash])));
                dash
            }
            _ => continue,
        };
        let head = heads.entry(line).or_insert(path);
        // `info` has no fixed order, so of equal lengths the first on the line wins.
        if (path.len(), at.start) < (head.len(), info[*head].start) {
            *head = path;
        }
    }
    let comment = |line: &str| line.trim_start().starts_with('#');
    let mut found = BTreeMap::new();
    for (number, line) in lines.iter().enumerate() {
        let Some(tag) = tags_of(line) else { continue };
        let anchor = if comment(line) {
            let column = indent(line);
            let next = (number + 1..lines.len()).find(|next| !comment(lines[*next]));
            let below = next
                .filter(|next| !is_blank(lines[*next]) && indent(lines[*next]) == column)
                .and_then(|next| heads.get(&next));
            let around = items
                .iter()
                .filter(|(_, from, to, at)| (*from..*to).contains(&number) && *at < column)
                .max_by_key(|(path, ..)| path.len());
            match (below, around) {
                (Some(path), _) => Anchor::Above((*path).clone()),
                (None, Some((path, ..))) => Anchor::Inside((*path).clone()),
                (None, None) => heads
                    .range(number..)
                    .next()
                    .map_or(Anchor::End, |(_, path)| Anchor::Before((*path).clone())),
            }
        } else {
            Anchor::On((*heads.range(..=number).next_back().unwrap().1).clone())
        };
        found.insert(tag, anchor);
    }
    found
}

/// `lines` without the blank lines that stand before or after an item of a block list.
fn without_item_separators(text: &str) -> Vec<&str> {
    let info = info_of(text);
    let split = Lines::new(text);
    let blocks: Vec<(usize, usize)> = info
        .iter()
        .filter(|(path, _)| {
            matches!(path.split_last(), Some((Segment::Index(_), list)) if !info[list].flow)
        })
        .map(|(_, at)| split.item_block(at.start))
        .collect();
    let lines = split.lines;
    let mut kept = Vec::new();
    for (number, line) in lines.iter().enumerate() {
        let next = (number..lines.len()).find(|at| !is_blank(lines[*at]));
        let after = (0..number)
            .rfind(|at| !is_blank(lines[*at]))
            .map_or(0, |at| at + 1);
        let separates = blocks
            .iter()
            .any(|(from, to)| next == Some(*from) || after == *to);
        if !(is_blank(line) && separates) {
            kept.push(*line);
        }
    }
    kept
}

// ---- what an edit may touch ----

/// The last scalar a value ends in.
fn last_scalar(tree: &Tree) -> Option<&Value> {
    match tree {
        Tree::Scalar(value) => Some(value),
        Tree::List(items) => items.last().and_then(last_scalar),
        Tree::Map(entries) => entries.last().and_then(|(_, value)| last_scalar(value)),
    }
}

/// Whether new block text for `value` would keep the blank lines after it.
fn keeps(value: &Value) -> bool {
    last_scalar(&Tree::of(value))
        .and_then(Value::as_str)
        .is_some_and(|text| text.ends_with("\n\n"))
}

impl Fixture {
    fn offset_of_line(&self, line: usize) -> usize {
        self.text
            .split_inclusive('\n')
            .take(line)
            .map(str::len)
            .sum()
    }

    fn blank_line(&self, line: usize) -> bool {
        self.text.lines().nth(line).is_some_and(is_blank)
    }

    /// The bytes of the lines `from..to`, and of the blank lines around them.
    fn with_blank_lines(&self, (mut from, mut to): (usize, usize)) -> Range<usize> {
        while from > 0 && self.blank_line(from - 1) {
            from -= 1;
        }
        while self.blank_line(to) {
            to += 1;
        }
        self.offset_of_line(from)..self.offset_of_line(to)
    }

    /// Where new lines go at the start of line `line`, the blank lines there included when the
    /// new text keeps them.
    fn insertion(&self, line: usize, keeps: bool) -> Range<usize> {
        let mut to = line;
        while keeps && self.blank_line(to) {
            to += 1;
        }
        self.offset_of_line(line)..self.offset_of_line(to)
    }

    /// Where an item goes that gets `index` in a list of `len` items.
    fn item_point(&self, list: &[Segment], index: usize, len: usize) -> usize {
        if index < len {
            self.item_block(&child(list, Segment::Index(index))).0
        } else {
            self.item_block(&child(list, Segment::Index(len - 1))).1
        }
    }

    fn key_token(&self, at: &[Segment]) -> Range<usize> {
        self.info[at].key..self.info[at].key_end
    }

    /// The bytes a new value for the scalar at `at` may replace: the scalar, and for text of
    /// more than one line, old or new, the rest of its lines.
    fn scalar_window(&self, at: &[Segment], value: &Value) -> Range<usize> {
        let Info { start, end, .. } = self.info[at];
        let (last, parent) = at.split_last().unwrap();
        if self.info[parent].flow {
            return start..end;
        }
        let marker = match last {
            Segment::Key(_) => {
                let key_end = self.info[at].key_end;
                key_end + self.text[key_end..].find(':').unwrap() + 1
            }
            Segment::Index(_) => {
                let line = Lines::new(&self.text).dash(start);
                let offset = self.offset_of_line(line);
                offset + self.text[offset..].find('-').unwrap() + 1
            }
        };
        let rest = self.text[marker..].trim_start_matches(' ');
        let block_text = rest.starts_with(['|', '>']);
        let multi_line = value.as_str().is_some_and(|text| text.contains('\n'));
        if !block_text && !multi_line {
            return if start == end {
                marker..marker
            } else {
                start..end
            };
        }
        let from = if block_text {
            self.text.len() - rest.len()
        } else if start == end {
            marker
        } else {
            start
        };
        let line = line_of(&self.text, marker);
        let mut to = if block_text {
            let column = match last {
                Segment::Key(_) => {
                    let key = self.info[at].key;
                    key - self.offset_of_line(line_of(&self.text, key))
                }
                Segment::Index(_) => indent(self.text.lines().nth(line).unwrap()),
            };
            let lines: Vec<&str> = self.text.lines().collect();
            block(&lines, line, column, false, false).1
        } else {
            line_of(&self.text, end.max(marker)) + 1
        };
        let header = rest.lines().next().unwrap_or_default();
        let kept = block_text && header.split('#').next().unwrap().contains('+');
        while (kept || keeps(value)) && self.blank_line(to) {
            to += 1;
        }
        from..self.offset_of_line(to)
    }

    /// The `then`s of the task list that name `old`.
    fn then_paths(&self, list: &[Segment], old: &str) -> Vec<Vec<Segment>> {
        let then = Segment::Key("then".to_owned());
        let switch = Segment::Key("switch".to_owned());
        self.paths
            .iter()
            .filter(|path| {
                let Some(rest) = path.strip_prefix(list) else {
                    return false;
                };
                let direct = rest.len() == 3 && rest[2] == then;
                let case = rest.len() == 6 && rest[2] == switch && rest[5] == then;
                (direct || case) && *self.tree.at(path) == Tree::Scalar(old.into())
            })
            .cloned()
            .collect()
    }

    /// The bytes of the text that `op`, which succeeds, may change.
    fn may_touch(&self, op: &Op) -> Vec<Range<usize>> {
        match op {
            Op::Edit(Edit::ReplaceScalar { at, value }) => {
                let at = at.segments();
                if *self.tree.at(at) == Tree::Scalar(value.clone()) {
                    Vec::new()
                } else {
                    vec![self.scalar_window(at, value)]
                }
            }
            Op::Edit(Edit::RenameKey { at, to }) => {
                let at = at.segments();
                if matches!(at.last(), Some(Segment::Key(name)) if name == to) {
                    Vec::new()
                } else {
                    vec![self.key_token(at)]
                }
            }
            Op::Edit(Edit::InsertKey {
                mapping,
                value,
                after,
                ..
            }) => {
                let map = mapping.segments();
                let Tree::Map(entries) = self.tree.at(map) else {
                    unreachable!()
                };
                let before = after.as_ref().unwrap_or(&entries.last().unwrap().0);
                let at = child(map, Segment::Key(before.clone()));
                vec![self.insertion(self.key_block(&at).1, keeps(value))]
            }
            Op::Edit(Edit::RemoveKey { at }) => {
                let at = at.segments();
                let key = self.info[at].key;
                let (from, to) = self.key_block(at);
                let line = self.offset_of_line(line_of(&self.text, key));
                if self.text[line..key].trim().is_empty() {
                    vec![self.with_blank_lines((from, to))]
                } else {
                    let after = self.offset_of_line(to);
                    let rest = &self.text[after..];
                    std::iter::once(key..after + rest.len() - rest.trim_start().len()).collect()
                }
            }
            Op::Edit(Edit::InsertItem { list, index, item }) => {
                let list = list.segments();
                let Tree::List(items) = self.tree.at(list) else {
                    unreachable!()
                };
                let line = self.item_point(list, *index, items.len());
                vec![self.insertion(line, keeps(item))]
            }
            Op::Edit(Edit::RemoveItem { list, index }) => {
                let item = child(list.segments(), Segment::Index(*index));
                vec![self.with_blank_lines(self.item_block(&item))]
            }
            Op::Edit(Edit::MoveItem {
                from,
                index,
                to,
                to_index,
            }) => {
                if from == to && index == to_index {
                    return Vec::new();
                }
                let item = child(from.segments(), Segment::Index(*index));
                let Tree::List(items) = self.tree.at(to.segments()) else {
                    unreachable!()
                };
                // In the text as it is, the moved item still counts.
                let before = to_index + usize::from(from == to && to_index > index);
                let point = self.item_point(to.segments(), before, items.len());
                vec![
                    self.with_blank_lines(self.item_block(&item)),
                    self.insertion(point, false),
                ]
            }
            Op::RenameTask(list, index, new) => {
                let list = list.segments();
                let Tree::List(tasks) = self.tree.at(list) else {
                    unreachable!()
                };
                let old = only_key(&tasks[*index]).unwrap();
                if old == new {
                    return Vec::new();
                }
                let task = child(list, Segment::Index(*index));
                let mut windows = vec![self.key_token(&child(&task, Segment::Key(old.to_owned())))];
                windows.extend(self.then_paths(list, old).iter().map(|path| {
                    let Info { start, end, .. } = self.info[path];
                    start..end
                }));
                windows
            }
        }
    }

    /// `windows` of the text as it is in `form`, which gives `text`; sorted and merged.
    fn in_form(&self, windows: &[Range<usize>], form: &str, text: &str) -> Vec<Range<usize>> {
        let shift = |offset: usize| match form {
            "CRLF" => offset + line_of(&self.text, offset),
            "byte order mark" => offset + BOM.len_utf8(),
            _ => offset.min(text.len()),
        };
        let mut shifted: Vec<Range<usize>> = windows
            .iter()
            .map(|window| {
                let (mut start, end) = (shift(window.start), shift(window.end));
                // What goes at the end takes the line break before it along.
                if form == "no final line break" && end == text.len() {
                    start = text[..start].trim_end().len();
                }
                start..end
            })
            .collect();
        shifted.sort_by_key(|window| (window.start, window.end));
        let mut merged: Vec<Range<usize>> = Vec::new();
        for window in shifted {
            match merged.last_mut() {
                Some(last) if window.start <= last.end => last.end = last.end.max(window.end),
                _ => merged.push(window),
            }
        }
        merged
    }

    /// The anchor `anchor` of the text as it is, after `op`.
    fn follow(&self, op: &Op, anchor: &Anchor) -> Anchor {
        let to = |path: &[Segment]| self.follow_path(op, path);
        match anchor {
            Anchor::On(path) => Anchor::On(to(path)),
            Anchor::Above(path) => Anchor::Above(to(path)),
            Anchor::Inside(path) => Anchor::Inside(to(path)),
            // What is set apart before a removed key is then before the one that follows it.
            Anchor::Before(path) => match op {
                Op::Edit(Edit::RemoveKey { at }) if path == at.segments() => {
                    let (name, map) = path.split_last().unwrap();
                    let Tree::Map(entries) = self.tree.at(map) else {
                        unreachable!()
                    };
                    let index = entries
                        .iter()
                        .position(|(key, _)| Segment::Key(key.clone()) == *name)
                        .unwrap();
                    let next = entries[index + 1].0.clone();
                    Anchor::Before(child(map, Segment::Key(next)))
                }
                _ => Anchor::Before(to(path)),
            },
            Anchor::End => Anchor::End,
        }
    }

    fn follow_path(&self, op: &Op, path: &[Segment]) -> Vec<Segment> {
        let renamed = |at: &[Segment], new: &str| {
            let mut path = path.to_vec();
            if path.starts_with(at) {
                path[at.len() - 1] = Segment::Key(new.to_owned());
            }
            path
        };
        match op {
            Op::Edit(Edit::RenameKey { at, to }) => renamed(at.segments(), to),
            Op::Edit(Edit::InsertItem { list, index, .. }) => {
                after_insertion(path, list.segments(), *index)
            }
            Op::Edit(Edit::RemoveItem { list, index }) => {
                after_removal(path, list.segments(), *index)
            }
            Op::Edit(Edit::MoveItem {
                from,
                index,
                to,
                to_index,
            }) => {
                let (from, to) = (from.segments(), to.segments());
                let item = child(from, Segment::Index(*index));
                let list = after_removal(to, from, *index);
                match path.strip_prefix(item.as_slice()) {
                    Some(rest) => {
                        let mut moved = child(&list, Segment::Index(*to_index));
                        moved.extend_from_slice(rest);
                        moved
                    }
                    None => after_insertion(&after_removal(path, from, *index), &list, *to_index),
                }
            }
            Op::RenameTask(list, index, new) => {
                let task = child(list.segments(), Segment::Index(*index));
                let old = only_key(self.tree.at(&task)).unwrap();
                renamed(&child(&task, Segment::Key(old.to_owned())), new)
            }
            Op::Edit(
                Edit::ReplaceScalar { .. } | Edit::InsertKey { .. } | Edit::RemoveKey { .. },
            ) => path.to_vec(),
        }
    }
}

/// Whether `result` is `original` with nothing changed outside `windows`.
fn only_touched(original: &str, result: &str, windows: &[Range<usize>]) -> bool {
    let (Some(first), Some(last)) = (windows.first(), windows.last()) else {
        return original == result;
    };
    let (head, tail) = (&original[..first.start], &original[last.end..]);
    if !result.starts_with(head) {
        return false;
    }
    let mut at = head.len();
    for pair in windows.windows(2) {
        let between = &original[pair[0].end..pair[1].start];
        let Some(found) = result[at..].find(between) else {
            return false;
        };
        at += found + between.len();
    }
    result[at..].ends_with(tail)
}

/// For each two neighbouring items of a list, whether a blank line stands between them.
fn gaps(text: &str, info: &HashMap<Vec<Segment>, Info>, list: &[Segment], len: usize) -> Vec<bool> {
    let split = Lines::new(text);
    (1..len)
        .map(|index| {
            let (from, _) = split.item_block(info[&child(list, Segment::Index(index))].start);
            is_blank(split.lines[from - 1])
        })
        .collect()
}

impl Fixture {
    fn item_block(&self, path: &[Segment]) -> (usize, usize) {
        item_block(&self.text, &self.info, path)
    }

    fn key_block(&self, path: &[Segment]) -> (usize, usize) {
        let offset = self.info[path].key;
        let line_start = self.text[..offset].rfind('\n').map_or(0, |at| at + 1);
        let before = &self.text[line_start..offset];
        let column = before.chars().count();
        let own_line = before.trim().is_empty();
        let first = line_of(&self.text, offset);
        let lines: Vec<&str> = self.text.lines().collect();
        block(&lines, first, column, own_line, true)
    }

    /// The lines left when `from..to` are removed: the blank lines after them go too when blank
    /// lines stand before them as well, or when they are the `first` of their list or mapping.
    fn without(&self, (from, mut to): (usize, usize), first: bool) -> Vec<String> {
        let lines: Vec<&str> = self.text.lines().collect();
        if first || (from > 0 && is_blank(lines[from - 1])) {
            while to < lines.len() && is_blank(lines[to]) {
                to += 1;
            }
        }
        lines[..from]
            .iter()
            .chain(&lines[to..])
            .map(|line| (*line).to_owned())
            .collect()
    }

    /// The lines left when the entry at `path` is removed. The first key of a list item shares
    /// the line of the dash, and what follows moves up to it.
    fn without_key(&self, path: &[Segment], first: bool) -> Vec<String> {
        let (from, to) = self.key_block(path);
        let offset = self.info[path].key;
        let line_start = self.text[..offset].rfind('\n').map_or(0, |at| at + 1);
        let before = &self.text[line_start..offset];
        if before.trim().is_empty() {
            return self.without((from, to), first);
        }
        let lines: Vec<&str> = self.text.lines().collect();
        let next = (to..lines.len()).find(|line| !is_blank(lines[*line]));
        let next = next.unwrap();
        let mut left: Vec<String> = lines[..from].iter().map(|l| (*l).to_owned()).collect();
        left.push(format!("{before}{}", lines[next].trim_start()));
        left.extend(lines[next + 1..].iter().map(|l| (*l).to_owned()));
        left
    }

    /// How the blank lines of the list an item gets into should be afterwards.
    fn apart(&self, list: &[Segment], now_at: Vec<Segment>, len: usize, kept: bool) -> Blank {
        let Tree::List(items) = self.tree.at(list) else {
            unreachable!()
        };
        let before = gaps(&self.text, &self.info, list, items.len());
        if !before.is_empty() && before.iter().all(|gap| *gap) {
            Blank::Apart { list: now_at, len }
        } else if kept {
            // The blank line a `|+` value ends in looks like a separator.
            Blank::Unchecked
        } else {
            let most = before.iter().filter(|gap| **gap).count();
            Blank::NotAdded {
                list: now_at,
                len,
                most,
            }
        }
    }

    fn tags_in(&self, (from, to): (usize, usize)) -> Vec<String> {
        self.text
            .lines()
            .take(to)
            .skip(from)
            .filter_map(tags_of)
            .collect()
    }
}

// ---- operations and what they should do ----

#[derive(Clone, Debug)]
enum Op {
    Edit(Edit),
    RenameTask(NodePath, usize, String),
}

/// What the blank lines should be like.
enum Blank {
    Unchecked,
    /// Exactly these lines are left.
    Lines(Vec<String>),
    /// Every two neighbours in the list are set apart.
    Apart {
        list: Vec<Segment>,
        len: usize,
    },
    /// No more neighbours in the list are set apart than before.
    NotAdded {
        list: Vec<Segment>,
        len: usize,
        most: usize,
    },
}

struct Wanted {
    tree: Tree,
    /// The comments that go with what is removed.
    removed: Vec<String>,
    /// The lines of an item that is moved, which stay together.
    moved: Option<(usize, usize)>,
    blank: Blank,
}

fn path(segments: &[Segment]) -> NodePath {
    segments.iter().cloned().collect()
}

fn child(segments: &[Segment], segment: Segment) -> Vec<Segment> {
    let mut segments = segments.to_vec();
    segments.push(segment);
    segments
}

/// The path `to` as it is after the item at `index` of `from` is gone.
fn after_removal(to: &[Segment], from: &[Segment], index: usize) -> Vec<Segment> {
    let mut segments = to.to_vec();
    if segments.starts_with(from)
        && let Some(Segment::Index(step)) = segments.get_mut(from.len())
        && *step > index
    {
        *step -= 1;
    }
    segments
}

/// The path `to` as it is after an item got the index `index` in `list`.
fn after_insertion(to: &[Segment], list: &[Segment], index: usize) -> Vec<Segment> {
    let mut segments = to.to_vec();
    if segments.starts_with(list)
        && let Some(Segment::Index(step)) = segments.get_mut(list.len())
        && *step >= index
    {
        *step += 1;
    }
    segments
}

fn rename_entry(tree: &mut Tree, map: &[Segment], old: &str, new: &str) {
    for (key, _) in tree.map_mut(map) {
        if key == old {
            new.clone_into(key);
        }
    }
}

fn set_then(body: &mut Tree, old: &str, new: &str) {
    if let Tree::Map(entries) = body {
        for (key, value) in entries {
            if key == "then" && *value == Tree::Scalar(old.into()) {
                *value = Tree::Scalar(new.into());
            }
        }
    }
}

/// The one key of a mapping that has one key.
fn only_key(tree: &Tree) -> Option<&str> {
    match tree {
        Tree::Map(entries) if entries.len() == 1 => Some(&entries[0].0),
        _ => None,
    }
}

impl Fixture {
    fn flow(&self, path: &[Segment]) -> bool {
        self.info[path].flow
    }

    /// What the operation should give: the new data, or the name of the refusal.
    // One arm per operation: splitting them would only scatter the model.
    #[allow(clippy::too_many_lines)]
    fn wanted(&self, op: &Op) -> Result<Wanted, &'static str> {
        let mut wanted = Wanted {
            tree: self.tree.clone(),
            removed: Vec::new(),
            moved: None,
            blank: Blank::Unchecked,
        };
        match op {
            Op::Edit(Edit::ReplaceScalar { at, value }) => {
                let at = at.segments();
                if !matches!(self.tree.at(at), Tree::Scalar(_)) {
                    return Err("NotScalar");
                }
                if value.is_object() || value.is_array() {
                    return Err("CollectionValue");
                }
                *wanted.tree.at_mut(at) = Tree::Scalar(value.clone());
            }
            Op::Edit(Edit::RenameKey { at, to }) => {
                let (Some(Segment::Key(name)), map) = (
                    at.segments().last(),
                    &at.segments()[..at.segments().len() - 1],
                ) else {
                    return Err("NotKey");
                };
                if name != to && wanted.tree.map_mut(map).iter().any(|(key, _)| key == to) {
                    return Err("DuplicateKey");
                }
                rename_entry(&mut wanted.tree, map, name, to);
            }
            Op::Edit(Edit::InsertKey {
                mapping,
                key,
                value,
                after,
            }) => {
                let map = mapping.segments();
                if !matches!(self.tree.at(map), Tree::Map(_)) {
                    return Err("NotMapping");
                }
                if self.flow(map) {
                    return Err("FlowCollection");
                }
                let entries = wanted.tree.map_mut(map);
                if entries.iter().any(|(name, _)| name == key) {
                    return Err("DuplicateKey");
                }
                let index = after.as_ref().map_or(entries.len(), |after| {
                    1 + entries.iter().position(|(name, _)| name == after).unwrap()
                });
                entries.insert(index, (key.clone(), Tree::of(value)));
            }
            Op::Edit(Edit::RemoveKey { at }) => {
                let at = at.segments();
                let Some((Segment::Key(name), map)) = at.split_last() else {
                    return Err("NotKey");
                };
                if self.flow(map) {
                    return Err("FlowCollection");
                }
                let entries = wanted.tree.map_mut(map);
                if entries.len() < 2 {
                    return Err("LastEntry");
                }
                let first = entries[0].0 == *name;
                entries.retain(|(key, _)| key != name);
                wanted.removed = self.tags_in(self.key_block(at));
                wanted.blank = Blank::Lines(self.without_key(at, first));
            }
            Op::Edit(Edit::InsertItem { list, index, item }) => {
                let list = list.segments();
                if !matches!(self.tree.at(list), Tree::List(_)) {
                    return Err("NotList");
                }
                if self.flow(list) {
                    return Err("FlowList");
                }
                let items = wanted.tree.list_mut(list);
                if *index > items.len() {
                    return Err("IndexOutOfRange");
                }
                items.insert(*index, Tree::of(item));
                let kept = item.as_str().is_some_and(|text| text.ends_with("\n\n"));
                wanted.blank = self.apart(list, list.to_vec(), items.len(), kept);
            }
            Op::Edit(Edit::RemoveItem { list, index }) => {
                let list = list.segments();
                if !matches!(self.tree.at(list), Tree::List(_)) {
                    return Err("NotList");
                }
                if self.flow(list) {
                    return Err("FlowList");
                }
                let items = wanted.tree.list_mut(list);
                if items.len() < 2 {
                    return Err("LastItem");
                }
                items.remove(*index);
                let item = child(list, Segment::Index(*index));
                wanted.removed = self.tags_in(self.item_block(&item));
                wanted.blank = Blank::Lines(self.without(self.item_block(&item), *index == 0));
            }
            Op::Edit(Edit::MoveItem {
                from,
                index,
                to,
                to_index,
            }) => {
                let (from, to) = (from.segments(), to.segments());
                if self.flow(from) {
                    return Err("FlowList");
                }
                let item = child(from, Segment::Index(*index));
                if to.starts_with(&item) {
                    return Err("IntoItself");
                }
                if self.flow(to) {
                    return Err("FlowList");
                }
                if from != to && wanted.tree.list_mut(from).len() < 2 {
                    return Err("LastItem");
                }
                let moved = wanted.tree.list_mut(from).remove(*index);
                let now_at = after_removal(to, from, *index);
                let target = wanted.tree.list_mut(&now_at);
                if *to_index > target.len() {
                    return Err("IndexOutOfRange");
                }
                target.insert(*to_index, moved);
                let len = target.len();
                if from != to || index != to_index {
                    wanted.blank = self.apart(to, now_at, len, false);
                }
                wanted.moved = Some(self.item_block(&item));
            }
            Op::RenameTask(list, index, new) => {
                self.wanted_rename(&mut wanted.tree, list.segments(), *index, new)?;
            }
        }
        Ok(wanted)
    }

    fn wanted_rename(
        &self,
        tree: &mut Tree,
        list: &[Segment],
        index: usize,
        new: &str,
    ) -> Result<(), &'static str> {
        let Tree::List(tasks) = self.tree.at(list) else {
            return Err("NotList");
        };
        let old = only_key(&tasks[index]).ok_or("NotTask")?;
        if ["continue", "exit", "end"].contains(&new) {
            return Err("ReservedName");
        }
        if old == new {
            return Ok(());
        }
        if tasks.iter().any(|task| only_key(task) == Some(new)) {
            return Err("DuplicateTask");
        }
        for task in tree.list_mut(list) {
            let Tree::Map(entries) = task else { continue };
            for (_, body) in entries {
                set_then(body, old, new);
                let Tree::Map(fields) = body else { continue };
                for (key, cases) in fields {
                    let Tree::List(cases) = cases else { continue };
                    if key == "switch" {
                        for case in cases {
                            let Tree::Map(case) = case else { continue };
                            for (_, body) in case {
                                set_then(body, old, new);
                            }
                        }
                    }
                }
            }
        }
        let item = child(list, Segment::Index(index));
        rename_entry(tree, &item, old, new);
        Ok(())
    }
}

fn run(text: &str, op: &Op) -> Result<Edited, EditError> {
    match op {
        Op::Edit(edit) => apply(text, edit),
        Op::RenameTask(list, index, new) => rename_task(text, list, *index, new),
    }
}

/// The checks of one successful edit; `Err` says which failed.
// One check after the other, each short.
#[allow(clippy::too_many_lines)]
fn check(
    fixture: &Fixture,
    form: &str,
    original: &str,
    op: &Op,
    edited: &Edited,
    wanted: &Wanted,
) -> Result<(), String> {
    // (a) The text is the original with the changes, and nothing else.
    let mut rebuilt = String::new();
    let mut copied = 0;
    for change in &edited.changes {
        let kept = original.get(copied..change.range.start);
        rebuilt.push_str(kept.ok_or("changes overlap, are unsorted or split a character")?);
        rebuilt.push_str(&change.text);
        copied = change.range.end;
    }
    rebuilt.push_str(original.get(copied..).ok_or("a change is past the end")?);
    let text = &edited.text;
    if rebuilt != *text {
        return Err("the changes do not give the text".into());
    }
    if original.starts_with(BOM) != text.starts_with(BOM) || text.matches(BOM).count() > 1 {
        return Err("the byte order mark".into());
    }
    let windows = fixture.in_form(&fixture.may_touch(op), form, original);
    if !only_touched(original, text, &windows) {
        return Err(format!("changed outside {windows:?}: {:?}", edited.changes));
    }
    // (b) The data, the order of the keys included.
    let tree = read(text);
    if tree != wanted.tree {
        return Err(format!("other data:\n{tree:?}\nwanted\n{:?}", wanted.tree));
    }
    // A text ends without a line break only if it did, or its last value is text that needs one.
    let needs_break = last_scalar(&tree)
        .and_then(Value::as_str)
        .is_some_and(|value| value.ends_with('\n'));
    let unended = form == "no final line break";
    if text.ends_with('\n') == unended && !(unended && needs_break) {
        return Err(format!("the final line break: {text:?}"));
    }
    // (c) Each comment once, or gone with what was removed.
    for tag in &fixture.tags {
        let count = text.matches(tag.as_str()).count();
        let expected = usize::from(!wanted.removed.contains(tag));
        if count != expected {
            return Err(format!(
                "comment {tag} occurs {count} times, not {expected}"
            ));
        }
    }
    // (c') Each comment still with what it was with.
    if !fixture.tags.is_empty() {
        let found = anchors(text.strip_prefix(BOM).unwrap_or(text));
        for (tag, anchor) in &fixture.anchors {
            if wanted.removed.contains(tag) {
                continue;
            }
            let expected = fixture.follow(op, anchor);
            if found.get(tag) != Some(&expected) {
                return Err(format!(
                    "comment {tag} is {:?}, not {expected:?}\n{text}",
                    found.get(tag)
                ));
            }
        }
    }
    if let Some((from, to)) = wanted.moved {
        let block: Vec<&str> = fixture.text.lines().take(to).skip(from).collect();
        let block: Vec<&str> = block.iter().map(|line| line.trim_start()).collect();
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.trim_start_matches(BOM))
            .collect();
        let lines: Vec<&str> = lines.iter().map(|line| line.trim_start()).collect();
        if !lines.windows(block.len()).any(|window| window == block) {
            return Err(format!("the moved lines are apart: {block:#?}"));
        }
    }
    check_blank_lines(form, text, &wanted.blank)?;
    // (d) The line breaks of the file.
    let breaks = text.matches('\n').count();
    let windows = text.matches("\r\n").count();
    let expected = if form == "CRLF" { breaks } else { 0 };
    if windows != expected || text.matches('\r').count() != windows {
        return Err("mixed line breaks".into());
    }
    Ok(())
}

/// The blank lines of one successful edit.
fn check_blank_lines(form: &str, text: &str, blank: &Blank) -> Result<(), String> {
    let text = text.strip_prefix(BOM).unwrap_or(text);
    let found = match blank {
        Blank::Unchecked => return Ok(()),
        Blank::Lines(wanted) => {
            let lines: Vec<&str> = text.lines().collect();
            let mut wanted: Vec<&str> = wanted.iter().map(String::as_str).collect();
            // Without a final line break, the text cannot end in a blank line: what is wanted
            // loses it, and the result must not have one.
            if form == "no final line break" {
                while wanted.last().is_some_and(|line| is_blank(line)) {
                    wanted.pop();
                }
            }
            return (lines == wanted)
                .then_some(())
                .ok_or_else(|| format!("other lines:\n{}", lines.join("\n")));
        }
        Blank::Apart { list, len } => {
            let gaps = gaps(text, &info_of(text), list, *len);
            gaps.iter().all(|gap| *gap)
        }
        Blank::NotAdded { list, len, most } => {
            let gaps = gaps(text, &info_of(text), list, *len);
            gaps.iter().filter(|gap| **gap).count() <= *most
        }
    };
    let lines: Vec<&str> = text.lines().collect();
    let doubled = lines
        .windows(2)
        .any(|pair| is_blank(pair[0]) && is_blank(pair[1]));
    (found && !doubled)
        .then_some(())
        .ok_or_else(|| format!("blank lines between items:\n{text}"))
}

fn variant(error: &EditError) -> String {
    let debug = format!("{error:?}");
    debug.split([' ', '{', '(']).next().unwrap().to_owned()
}

/// The forms other than `LF` run one operation in this many, each form another one.
const SAMPLE: usize = 17;

/// Apply every operation of `operations` to every fixture with `\n` line breaks, and a fixed
/// sample of them in the other forms: in the form `FORMS[f]`, the operations of a fixture whose
/// number is `f` modulo `SAMPLE`.
/// At least `least` of them must be applied, so that a sweep cannot pass without checking anything.
fn sweep(name: &str, least: usize, operations: impl Fn(&Fixture) -> Vec<Op>) {
    let (mut applied, mut refused) = (0, BTreeMap::<String, usize>::new());
    let mut failures = Vec::new();
    for fixture in fixtures() {
        let texts = FORMS.map(|f| (f, form(&fixture.text, f)));
        for (number, op) in operations(&fixture).into_iter().enumerate() {
            let wanted = fixture.wanted(&op);
            let sampled = texts
                .iter()
                .enumerate()
                .filter(|(f, _)| *f == 0 || number % SAMPLE == *f);
            for (_, (form, text)) in sampled {
                let failure = match (run(text, &op), &wanted) {
                    (Ok(edited), Ok(wanted)) => {
                        applied += 1;
                        check(&fixture, form, text, &op, &edited, wanted).err()
                    }
                    (Err(error), Err(expected)) if variant(&error) == *expected => {
                        *refused.entry(variant(&error)).or_default() += 1;
                        None
                    }
                    (result, wanted) => Some(format!(
                        "got {:?}, wanted {:?}",
                        result.map(|edited| edited.changes),
                        wanted.as_ref().map(|_| "success")
                    )),
                };
                if let Some(failure) = failure {
                    failures.push(format!("{} ({form}) {op:?}: {failure}", fixture.name));
                }
            }
        }
    }
    let total: usize = refused.values().sum();
    println!("{name}: {applied} applied, {total} refused {refused:?}");
    let shown = failures.iter().take(12).cloned().collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{} failures, among them:\n{}",
        failures.len(),
        shown.join("\n\n")
    );
    assert!(applied >= least, "{name}: only {applied} edits applied");
}

// ---- the sweeps ----

impl Fixture {
    fn places(&self, wanted: impl Fn(&Tree) -> bool) -> impl Iterator<Item = &Vec<Segment>> {
        self.paths
            .iter()
            .filter(move |path| wanted(self.tree.at(path)))
    }

    fn lists(&self) -> Vec<(&Vec<Segment>, usize)> {
        self.places(|tree| matches!(tree, Tree::List(_)))
            .map(|path| match self.tree.at(path) {
                Tree::List(items) => (path, items.len()),
                _ => unreachable!(),
            })
            .collect()
    }

    fn mappings(&self) -> Vec<(&Vec<Segment>, Vec<&str>)> {
        self.places(|tree| matches!(tree, Tree::Map(_)))
            .map(|path| match self.tree.at(path) {
                Tree::Map(entries) => (path, entries.iter().map(|(k, _)| k.as_str()).collect()),
                _ => unreachable!(),
            })
            .collect()
    }
}

#[test]
fn every_fixture_is_a_workflow() {
    for (name, text) in FIXTURES {
        parse_workflow_located(text).unwrap_or_else(|err| panic!("{name}: {err}"));
    }
    let tags = &fixtures()[0].tags;
    assert_eq!(tags.len(), 30);
}

#[test]
fn every_scalar_is_replaced() {
    let values = [
        json!("plain words"),
        json!("a: b #x, [y]"),
        json!("two\nlines"),
        json!(" leading space"),
        json!("  indented\nthen not\n"),
        json!("trailing breaks\n\n\n"),
        json!("blåbär ✓ \u{7}"),
        json!(7),
        json!(true),
        json!("no"),
        json!(null),
        json!({ "not": "a scalar" }),
    ];
    // Each scalar gets multi-line text and the next two of the values, in turn.
    sweep("replace", 500, |fixture| {
        let mut ops = Vec::new();
        let mut turn = 0;
        for at in &fixture.paths {
            let scalar = matches!(fixture.tree.at(at), Tree::Scalar(_));
            let chosen = if scalar {
                turn += 2;
                vec![2, (turn - 2) % values.len(), (turn - 1) % values.len()]
            } else {
                vec![0]
            };
            ops.extend(
                chosen
                    .into_iter()
                    .map(|number| &values[number])
                    .map(|value| {
                        Op::Edit(Edit::ReplaceScalar {
                            at: path(at),
                            value: value.clone(),
                        })
                    }),
            );
        }
        ops
    });
}

#[test]
fn every_key_is_renamed_inserted_and_removed() {
    let values = [
        json!({ "nested": { "a": 1, "list": ["x", "two\nlines", ["y"]] } }),
        json!("block\n  text\n"),
        json!([]),
    ];
    // At each place one of the values and one of the new names, in turn; a key follows every
    // other key.
    sweep("keys", 1000, |fixture| {
        let mut ops = Vec::new();
        let mut turn = 0;
        for (number, (map, names)) in fixture.mappings().into_iter().enumerate() {
            let insert = |key: &str, value: &Value, after: Option<&str>| {
                Op::Edit(Edit::InsertKey {
                    mapping: path(map),
                    key: key.to_owned(),
                    value: value.clone(),
                    after: after.map(str::to_owned),
                })
            };
            ops.push(insert("added", &values[number % values.len()], None));
            ops.push(insert("needs: quotes", &json!(1), None));
            ops.push(insert(names[0], &json!(1), None));
            for (number, after) in names.iter().enumerate().step_by(2) {
                ops.push(insert("added", &values[number % values.len()], Some(after)));
            }
            for name in &names {
                let at = path(&child(map, Segment::Key((*name).to_owned())));
                ops.push(Op::Edit(Edit::RemoveKey { at: at.clone() }));
                let sibling = names.iter().find(|other| *other != name);
                let new = ["renamed", "two words", "with: colon", "no", name];
                let new = new.into_iter().chain(sibling.copied()).collect::<Vec<_>>();
                turn += 1;
                ops.push(Op::Edit(Edit::RenameKey {
                    at,
                    to: new[turn % new.len()].to_owned(),
                }));
            }
        }
        ops
    });
}

#[test]
fn every_item_is_inserted_and_removed() {
    let items = [
        json!({ "added": { "set": { "x": "a\nb" } } }),
        json!("text\nwith lines\n\n"),
        json!(["nested", "list"]),
    ];
    sweep("items", 250, |fixture| {
        let mut ops = Vec::new();
        for (list, len) in fixture.lists() {
            for index in 0..=len {
                ops.extend(items.iter().map(|item| {
                    Op::Edit(Edit::InsertItem {
                        list: path(list),
                        index,
                        item: item.clone(),
                    })
                }));
            }
            ops.extend((0..len).map(|index| {
                Op::Edit(Edit::RemoveItem {
                    list: path(list),
                    index,
                })
            }));
        }
        ops
    });
}

/// Every move within a list, and to the start and the end of every other list.
fn moves(fixture: &Fixture) -> Vec<Op> {
    let lists = fixture.lists();
    let mut ops = Vec::new();
    for (from, len) in &lists {
        for index in 0..*len {
            for (to, to_len) in &lists {
                let targets: Vec<usize> = if from == to {
                    (0..*len).collect()
                } else {
                    vec![0, *to_len]
                };
                ops.extend(targets.into_iter().map(|to_index| {
                    Op::Edit(Edit::MoveItem {
                        from: path(from),
                        index,
                        to: path(to),
                        to_index,
                    })
                }));
            }
        }
    }
    ops
}

#[test]
fn every_item_is_moved() {
    sweep("moves", 750, moves);
}

#[test]
fn every_task_is_renamed() {
    sweep("tasks", 150, |fixture| {
        let mut ops = Vec::new();
        for (list, len) in fixture.lists() {
            let Tree::List(items) = fixture.tree.at(list) else {
                unreachable!()
            };
            for index in 0..len {
                let other = items.iter().filter_map(only_key).nth((index + 1) % len);
                let own = only_key(&items[index]);
                let new = ["renamed-task", "with: colon", "continue", "end"];
                ops.extend(
                    new.into_iter()
                        .chain(other)
                        .chain(own)
                        .map(|new| Op::RenameTask(path(list), index, new.to_owned())),
                );
            }
        }
        ops
    });
}

// ---- there and back ----

/// The edit and the one that undoes it.
fn there_and_back(fixture: &Fixture) -> Vec<(Op, Op)> {
    let mut pairs = Vec::new();
    for at in fixture.places(|tree| matches!(tree, Tree::Scalar(_))) {
        let Tree::Scalar(old) = fixture.tree.at(at) else {
            unreachable!()
        };
        // Text of more than one line stays block text, and other text stays on its line.
        let multi_line = old.as_str().is_some_and(|text| text.contains('\n'));
        let new = if multi_line {
            "other\ntext\n"
        } else {
            "other words"
        };
        let replace = |value: Value| {
            Op::Edit(Edit::ReplaceScalar {
                at: path(at),
                value,
            })
        };
        pairs.push((replace(new.into()), replace(old.clone())));
    }
    for op in moves(fixture) {
        let Op::Edit(Edit::MoveItem {
            from,
            index,
            to,
            to_index,
        }) = &op
        else {
            unreachable!()
        };
        if from == to && index == to_index {
            continue;
        }
        let target = after_removal(to.segments(), from.segments(), *index);
        let source = if from == to {
            from.segments().to_vec()
        } else {
            after_insertion(from.segments(), &target, *to_index)
        };
        let back = Op::Edit(Edit::MoveItem {
            from: path(&target),
            index: *to_index,
            to: path(&source),
            to_index: *index,
        });
        pairs.push((op.clone(), back));
    }
    for (list, len) in fixture.lists() {
        for index in 0..=len {
            for item in [json!({ "added": { "set": "x\ny\n" } }), json!("added")] {
                let insert = Edit::InsertItem {
                    list: path(list),
                    index,
                    item,
                };
                let remove = Edit::RemoveItem {
                    list: path(list),
                    index,
                };
                pairs.push((Op::Edit(insert), Op::Edit(remove)));
            }
        }
        for index in 0..len {
            let item = fixture.tree.at(&child(list, Segment::Index(index)));
            if let Some(old) = only_key(item) {
                pairs.push((
                    Op::RenameTask(path(list), index, "renamed-task".to_owned()),
                    Op::RenameTask(path(list), index, old.to_owned()),
                ));
            }
        }
    }
    for (map, names) in fixture.mappings() {
        for name in &names {
            let at = path(&child(map, Segment::Key((*name).to_owned())));
            let renamed = path(&child(map, Segment::Key("renamed".to_owned())));
            pairs.push((
                Op::Edit(Edit::RenameKey {
                    at,
                    to: "renamed".to_owned(),
                }),
                Op::Edit(Edit::RenameKey {
                    at: renamed,
                    to: (*name).to_owned(),
                }),
            ));
            for value in [json!(1), json!({ "a": ["b\nc"] }), json!("x\n\n")] {
                let insert = Edit::InsertKey {
                    mapping: path(map),
                    key: "added".to_owned(),
                    value,
                    after: Some((*name).to_owned()),
                };
                let remove = Edit::RemoveKey {
                    at: path(&child(map, Segment::Key("added".to_owned()))),
                };
                pairs.push((Op::Edit(insert), Op::Edit(remove)));
            }
        }
    }
    pairs
}

/// The kinds of pair, with how many of each must run at least and which refusals may happen.
const KINDS: [(&str, usize, &[&str]); 6] = [
    ("replace", 60, &[]),
    ("move", 200, &["FlowList", "IntoItself", "LastItem"]),
    ("item", 50, &["FlowList"]),
    ("task", 15, &[]),
    ("rename key", 100, &[]),
    ("insert key", 200, &["FlowCollection"]),
];

fn kind(there: &Op) -> usize {
    match there {
        Op::Edit(Edit::ReplaceScalar { .. }) => 0,
        Op::Edit(Edit::MoveItem { .. }) => 1,
        Op::Edit(Edit::InsertItem { .. }) => 2,
        Op::RenameTask(..) => 3,
        Op::Edit(Edit::RenameKey { .. }) => 4,
        Op::Edit(Edit::InsertKey { .. }) => 5,
        Op::Edit(other) => panic!("no pair starts with {other:?}"),
    }
}

/// What the way back may give when it does not give the text again. A move takes one of the two
/// separators of an item with it, and leaves the one above a last item. Likewise an item inserted
/// last into a list whose items are set apart gets a separator that removing it leaves behind: in
/// both, blank lines next to items differ, and nothing else. A new `|+` value keeps every line
/// break up to the next text, so the blank lines after it have to go, and removing it again does
/// not bring them back. Folded text is written anew, with line breaks of its own.
fn inexact(fixture: &Fixture, form_name: &str, there: &Op, text: &str, result: &str) -> bool {
    let separators = || {
        without_item_separators(text) == without_item_separators(result)
            && text.ends_with('\n') == result.ends_with('\n')
    };
    let allowed = match there {
        Op::Edit(Edit::MoveItem { .. }) => separators(),
        Op::Edit(Edit::InsertItem { list, index, .. }) => {
            let list = list.segments();
            let Tree::List(items) = fixture.tree.at(list) else {
                unreachable!()
            };
            let gaps = gaps(&fixture.text, &fixture.info, list, items.len());
            *index == items.len() && !gaps.is_empty() && gaps.iter().all(|gap| *gap) && separators()
        }
        Op::Edit(Edit::InsertKey { value, after, .. }) if keeps(value) => {
            let Op::Edit(Edit::InsertKey { mapping, .. }) = there else {
                unreachable!()
            };
            let name = after.clone().unwrap();
            let at = child(mapping.segments(), Segment::Key(name));
            let gone = fixture.insertion(fixture.key_block(&at).1, true);
            let mut expected = fixture.text.clone();
            expected.replace_range(gone, "");
            result == form(&expected, form_name)
        }
        Op::Edit(Edit::ReplaceScalar { at, .. }) => {
            let at = at.segments();
            let window = fixture.scalar_window(at, &json!("a\nb"));
            fixture.text[window.clone()].starts_with('>')
                && only_touched(text, result, &fixture.in_form(&[window], form_name, text))
        }
        _ => false,
    };
    let breaks = result.matches('\n').count();
    let expected = if form_name == "CRLF" { breaks } else { 0 };
    allowed && read(text) == read(result) && result.matches("\r\n").count() == expected
}

#[test]
fn there_and_back_gives_the_text_again() {
    let mut exact = [0; KINDS.len()];
    let mut differ = [0; KINDS.len()];
    let mut refused = [(); KINDS.len()].map(|()| BTreeSet::new());
    let mut failures = Vec::new();
    for fixture in fixtures() {
        for (number, (there, back)) in there_and_back(&fixture).into_iter().enumerate() {
            let kind = kind(&there);
            // A fixed sample, as this test is otherwise the slow one: every third pair with
            // `\n` line breaks, and one in `SAMPLE` with `\r\n`. Replacing is cheap: all of them.
            let forms = [kind == 0 || number % 3 == 0, number % SAMPLE == 1];
            if forms == [false, false] {
                continue;
            }
            let wanted = fixture.wanted(&there).err();
            for (f, _) in FORMS.iter().zip(forms).filter(|(_, chosen)| *chosen) {
                let text = form(&fixture.text, f);
                let first = match (run(&text, &there), wanted) {
                    (Ok(first), None) => first,
                    (Err(error), Some(expected)) if variant(&error) == expected => {
                        refused[kind].insert(expected);
                        continue;
                    }
                    (result, wanted) => {
                        let result = result.map(|edited| edited.changes);
                        failures.push(format!(
                            "{} ({f}) {there:?}: got {result:?}, wanted {wanted:?}",
                            fixture.name
                        ));
                        continue;
                    }
                };
                match run(&first.text, &back) {
                    Ok(second) if second.text == text => exact[kind] += 1,
                    Ok(second) if inexact(&fixture, f, &there, &text, &second.text) => {
                        differ[kind] += 1;
                    }
                    Ok(second) => failures.push(format!(
                        "{} ({f}) {there:?}\n{:?}\n{:?}",
                        fixture.name, first.changes, second.changes
                    )),
                    Err(error) => {
                        failures.push(format!("{} ({f}) {there:?}: {error}", fixture.name));
                    }
                }
            }
        }
    }
    for (number, (name, ..)) in KINDS.iter().enumerate() {
        println!(
            "there and back, {name}: {} exact, {} differ, refused {:?}",
            exact[number], differ[number], refused[number]
        );
    }
    let shown = failures.iter().take(12).cloned().collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{} failures, among them:\n{}",
        failures.len(),
        shown.join("\n\n")
    );
    for (number, (name, least, refusals)) in KINDS.iter().enumerate() {
        let ran = exact[number] + differ[number];
        assert!(ran >= *least, "only {ran} pairs of {name} ran");
        let expected: BTreeSet<&str> = refusals.iter().copied().collect();
        assert_eq!(refused[number], expected, "refusals of {name}");
    }
}
