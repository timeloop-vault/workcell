use super::*;

fn map(text: &str) -> SourceMap<'_> {
    SourceMap::build(text).unwrap()
}

fn data(text: &str) -> Value {
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    options.duplicate_keys = serde_saphyr::options::DuplicateKeyPolicy::Error;
    serde_saphyr::from_str_with_options(text, options).unwrap()
}

/// `a/0/b`: numbers are list indexes.
fn path(slashes: &str) -> NodePath {
    slashes
        .split('/')
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse()
                .map_or_else(|_| Segment::Key(part.to_owned()), Segment::Index)
        })
        .collect()
}

fn node<'m>(map: &'m SourceMap<'_>, at: &str) -> &'m Node {
    map.node(map.find(&path(at)).unwrap().value)
}

/// The content and the whole node, as text.
fn text_of<'a>(map: &SourceMap<'a>, at: &str) -> (&'a str, &'a str) {
    let node = node(map, at);
    (
        &map.text[node.content.clone()],
        &map.text[node.start..node.content.end],
    )
}

fn position(offset: usize, line: usize, column: usize) -> Position {
    Position {
        offset,
        line,
        column,
    }
}

/// Start and end of a located span as `(offset, line, column)`.
fn located(
    map: &SourceMap<'_>,
    at: &str,
    part: Part,
) -> ((usize, usize, usize), (usize, usize, usize)) {
    let span = map.locate(&path(at), part).unwrap();
    let flat = |p: Position| (p.offset, p.line, p.column);
    (flat(span.start), flat(span.end))
}

/// Check that the index agrees with the data, and return it.
fn checked(text: &str) -> SourceMap<'_> {
    let map = map(text);
    assert!(map.matches(&data(text)), "no match for {text:?}");
    map
}

#[test]
fn positions_on_lf_text() {
    let map = checked("# top\na: 'x' # t\nb:\n  - c: 1\n");
    assert_eq!(located(&map, "a", Part::Key), ((6, 2, 1), (7, 2, 2)));
    assert_eq!(located(&map, "a", Part::Value), ((9, 2, 4), (12, 2, 7)));
    assert_eq!(located(&map, "b", Part::Value), ((22, 4, 3), (28, 4, 9)));
    assert_eq!(
        located(&map, "b/0/c", Part::Value),
        ((27, 4, 8), (28, 4, 9))
    );
    assert_eq!(
        map.locate(&NodePath::new(), Part::Value).unwrap(),
        Span {
            start: position(6, 2, 1),
            end: position(28, 4, 9)
        }
    );
    assert_eq!(map.locate(&NodePath::new(), Part::Key), None);
    assert_eq!(map.locate(&path("b/0"), Part::Key), None);
    assert_eq!(map.locate(&path("b/1"), Part::Value), None);
    assert_eq!(map.locate(&path("nope"), Part::Value), None);
}

#[test]
fn positions_on_crlf_and_cr_text() {
    let map = checked("# top\r\na: 'x' # t\r\nb:\r\n  - c: 1\r\n");
    assert_eq!(located(&map, "a", Part::Value), ((10, 2, 4), (13, 2, 7)));
    assert_eq!(
        located(&map, "b/0/c", Part::Value),
        ((30, 4, 8), (31, 4, 9))
    );

    let map = checked("a: 1\rb: 2\r");
    assert_eq!(located(&map, "b", Part::Value), ((8, 2, 4), (9, 2, 5)));
}

#[test]
fn byte_order_mark_takes_bytes_and_no_column() {
    let map = checked("\u{feff}a: 1\nb: 2\n");
    assert_eq!(located(&map, "a", Part::Key), ((3, 1, 1), (4, 1, 2)));
    assert_eq!(located(&map, "b", Part::Value), ((11, 2, 4), (12, 2, 5)));
    let map = checked("\u{feff}---\na: &x 1\n");
    assert_eq!(text_of(&map, "a"), ("1", "&x 1"));
}

#[test]
fn columns_count_characters() {
    let map = checked("å: \"ö😀\" # ü\nb: [ñ, z]\n");
    assert_eq!(located(&map, "å", Part::Value), ((4, 1, 4), (12, 1, 8)));
    assert_eq!(located(&map, "b/1", Part::Value), ((26, 2, 8), (27, 2, 9)));
}

#[test]
fn flow_scalars_cover_quotes_and_lines() {
    let map = checked("a: plain # c\nb: 'it''s'\nc: \"x\n  y\"\nd: multi\n  line   \ne: 1\n");
    assert_eq!(text_of(&map, "a").0, "plain");
    assert_eq!(text_of(&map, "b").0, "'it''s'");
    assert_eq!(text_of(&map, "c").0, "\"x\n  y\"");
    assert_eq!(text_of(&map, "d").0, "multi\n  line");
    let styles: Vec<Style> = ["a", "b", "c", "d"]
        .into_iter()
        .map(|key| match node(&map, key).kind {
            NodeKind::Scalar { style, .. } => style,
            _ => panic!("not a scalar"),
        })
        .collect();
    assert_eq!(
        styles,
        [
            Style::Plain,
            Style::SingleQuoted,
            Style::DoubleQuoted,
            Style::Plain
        ]
    );
}

#[test]
fn block_scalars_are_trimmed_and_start_at_the_header() {
    let map = checked("a: |\n  l1  \n\n  l2\n\n# c\nb: >-\n  f\n  g\n\nc: 1\n");
    assert_eq!(text_of(&map, "a"), ("l1  \n\n  l2", "|\n  l1  \n\n  l2"));
    assert_eq!(text_of(&map, "b"), ("f\n  g", ">-\n  f\n  g"));
    assert_eq!(located(&map, "a", Part::Value), ((7, 2, 3), (17, 4, 5)));

    let map = checked("a: |\r\n  t\r\n  u\r\nb: 1\r\n");
    assert_eq!(text_of(&map, "a"), ("t\r\n  u", "|\r\n  t\r\n  u"));

    // Kept line breaks belong to the scalar.
    let map = checked("a: |+ # c\n  t\n\n\nb: 1\n");
    assert_eq!(text_of(&map, "a"), ("t\n\n\n", "|+ # c\n  t\n\n\n"));

    // Leading blank lines and an indentation indicator.
    let map = checked("a: |\n\n  x\nb: |2\n    y\n");
    assert_eq!(text_of(&map, "a"), ("x", "|\n\n  x"));
    assert_eq!(text_of(&map, "b"), ("  y", "|2\n    y"));
}

#[test]
fn block_scalars_without_text() {
    let map = checked("a: |\nb: 1\n");
    assert_eq!(text_of(&map, "a"), ("", "|\n"));
    let map = checked("a: |+\n\n\nb: 1\n");
    assert_eq!(text_of(&map, "a"), ("\n\n", "|+\n\n\n"));
    let map = checked("a: >");
    assert_eq!(text_of(&map, "a"), ("", ">"));
}

#[test]
fn flow_collections_start_and_end_on_brackets() {
    let map = checked("a: [1,\n  2 , # c\n  ]\nb: {x, y: }\nc: [k: v, w]\n");
    assert_eq!(text_of(&map, "a").0, "[1,\n  2 , # c\n  ]");
    assert_eq!(text_of(&map, "b").0, "{x, y: }");
    assert_eq!(text_of(&map, "c").0, "[k: v, w]");
    assert_eq!(text_of(&map, "c/0").0, "k: v");
    assert!(matches!(
        node(&map, "a").kind,
        NodeKind::Sequence { flow: true, .. }
    ));
    assert!(matches!(
        node(&map, "b").kind,
        NodeKind::Mapping { flow: true, .. }
    ));
}

#[test]
fn block_collections_end_with_their_last_child() {
    let text = "a:\n  b:\n    - c: 1 # t\n      d: [2]\n\n  # later\ne: 3\n";
    let map = checked(text);
    assert_eq!(text_of(&map, "a").0, "b:\n    - c: 1 # t\n      d: [2]");
    assert_eq!(text_of(&map, "a/b").0, "- c: 1 # t\n      d: [2]");
    assert_eq!(text_of(&map, "a/b/0").0, "c: 1 # t\n      d: [2]");
    assert!(matches!(
        node(&map, "a/b").kind,
        NodeKind::Sequence { flow: false, .. }
    ));
}

#[test]
fn list_at_the_indentation_of_its_key() {
    let map = checked("do:\n- a: 1\n- b: 2\nx: 3\n");
    assert_eq!(text_of(&map, "do").0, "- a: 1\n- b: 2");
    assert_eq!(located(&map, "do/1/b", Part::Key), ((13, 3, 3), (14, 3, 4)));
}

#[test]
fn dashes_are_found_for_every_block_list() {
    let text = "a: &x-1 # - no\n# - no\n- - 1\n  - 2\nb:\n-\n- c:\n  - 3\n...\n";
    let map = checked(text);
    assert_eq!(text_of(&map, "a").0, "- - 1\n  - 2");
    assert_eq!(text_of(&map, "a/0").0, "- 1\n  - 2");
    assert_eq!(text_of(&map, "b").0, "-\n- c:\n  - 3");
    assert_eq!(text_of(&map, "b/1/c").0, "- 3");
}

#[test]
fn absent_values_are_empty_spans() {
    let map = checked("a:\nb:\n  c:\n  # c\nd:\n  -\n  - 1\ne:");
    assert_eq!(located(&map, "a", Part::Value), ((2, 1, 3), (2, 1, 3)));
    assert_eq!(located(&map, "b/c", Part::Value), ((10, 3, 5), (10, 3, 5)));
    assert_eq!(text_of(&map, "b").0, "c:");
    assert_eq!(text_of(&map, "d/0"), ("", ""));
    assert_eq!(located(&map, "e", Part::Value).0, (32, 8, 3));
}

#[test]
fn document_markers_and_a_missing_final_newline() {
    let map = checked("---\na: 1\n...\n");
    assert_eq!(located(&map, "a", Part::Value), ((7, 2, 4), (8, 2, 5)));
    let map = checked("%TAG !e! tag:example.com,2000:\n--- !e!t\nk: 1\n");
    assert_eq!(text_of(&map, ""), ("k: 1", "!e!t\nk: 1"));
    let map = checked("a:\n- b: |\n    t");
    assert_eq!(text_of(&map, "a/0/b"), ("t", "|\n    t"));
    assert_eq!(
        located(&map, "a/0/b", Part::Value),
        ((14, 3, 5), (15, 3, 6))
    );
}

#[test]
fn anchors_tags_and_block_headers_move_the_start() {
    let map = checked(concat!(
        "a: &x\n  - 1\n",
        "b: !!seq\n- &s\n  k: v\n",
        "c: &m # c & !\n  # |\n  k: v\n",
        "d: &e\n",
        "e: !!str\n",
        "f: &z |\n  t\n",
        "g: !t # c\n  |+\n  u\n",
        "h: &y !t 'q'\n",
    ));
    assert_eq!(text_of(&map, "a"), ("- 1", "&x\n  - 1"));
    assert_eq!(text_of(&map, "b"), ("- &s\n  k: v", "!!seq\n- &s\n  k: v"));
    assert_eq!(text_of(&map, "b/0"), ("k: v", "&s\n  k: v"));
    assert_eq!(text_of(&map, "c"), ("k: v", "&m # c & !\n  # |\n  k: v"));
    assert_eq!(text_of(&map, "d"), ("", "&e"));
    assert_eq!(text_of(&map, "e"), ("", "!!str"));
    assert_eq!(text_of(&map, "f"), ("t", "&z |\n  t"));
    assert_eq!(text_of(&map, "g"), ("u\n", "!t # c\n  |+\n  u\n"));
    assert_eq!(text_of(&map, "h"), ("'q'", "&y !t 'q'"));
    assert!(node(&map, "h").tagged && node(&map, "h").anchor.is_some());
    assert!(!node(&map, "c/k").tagged && node(&map, "c/k").anchor.is_none());
}

#[test]
fn properties_of_a_first_key_stay_with_the_key() {
    let map = checked("- &a k: 1\n- &m\n  &n j: 2\n- !!map\n  !!str i: 3\n");
    let key = |at: &str| {
        let node = map.node(map.find(&path(at)).unwrap().key.unwrap());
        &map.text[node.start..node.content.end]
    };
    assert_eq!(key("0/k"), "&a k");
    assert_eq!(key("1/j"), "&n j");
    assert_eq!(key("2/i"), "!!str i");
    assert_eq!(text_of(&map, "0"), ("&a k: 1", "&a k: 1"));
    assert_eq!(text_of(&map, "1"), ("&n j: 2", "&m\n  &n j: 2"));
    assert_eq!(text_of(&map, "2"), ("!!str i: 3", "!!map\n  !!str i: 3"));
}

#[test]
fn aliases_and_merges_lead_to_the_definition() {
    let text = "x: &x {a: 1, b: 1}\ny: &y {b: 2, c: 2}\ne:\n  <<: [*x, *y]\n  a: 3\nf: *x\n\
                g:\n  <<:\n    <<: *y\n    d: 4\nh: [*y]\n";
    let map = checked(text);
    assert_eq!(located(&map, "e/a", Part::Value).0.1, 5);
    assert_eq!(located(&map, "e/b", Part::Value).0, (16, 1, 17));
    assert_eq!(located(&map, "e/c", Part::Key).0, (32, 2, 14));
    assert_eq!(located(&map, "f", Part::Value).0, (6, 1, 7));
    assert_eq!(located(&map, "f/b", Part::Value).0, (16, 1, 17));
    assert_eq!(located(&map, "g/c", Part::Value).0.1, 2);
    assert_eq!(located(&map, "h/0/c", Part::Value).0.1, 2);

    for indirect in ["e/b", "f", "f/a", "g/d", "h/0"] {
        let found = map.find(&path(indirect)).unwrap();
        let alias = matches!(map.node(found.value).kind, NodeKind::Alias { .. });
        assert!(found.indirect || alias, "{indirect}");
    }
    assert!(!map.find(&path("e/a")).unwrap().indirect);
    assert_eq!(text_of(&map, "f"), ("*x", "*x"));
}

#[test]
fn only_a_plain_or_merge_tagged_key_merges() {
    let map = checked("x: &x {a: 1}\ne:\n  !!merge <<: *x\nf:\n  '<<': *x\n");
    assert!(map.find(&path("e/a")).is_some());
    assert!(map.find(&path("f/a")).is_none());
    assert!(map.find(&path("f/<</a")).is_some());
}

#[test]
fn an_alias_as_a_key_and_keys_as_written() {
    checked("a: &k n\n*k : 2\n");
    checked("1: a\nTrue: b\n0x1F: d\n1.50: e\n'': f\n");
}

#[test]
fn matches_scalars_of_every_kind() {
    checked("[1, 0x1F, 1.5, -3, true, False, null, ~, Null, yes, ..., '1', \"true\", a\n  b]");
}

#[test]
fn matches_refuses_changed_data() {
    let text = "a: 1\nb: [x, 'true', ~]\nc: {d: false}\ne:\n";
    let map = checked(text);
    for changed in [
        "a: 2\nb: [x, 'true', ~]\nc: {d: false}\ne:\n",
        "a: '1'\nb: [x, 'true', ~]\nc: {d: false}\ne:\n",
        "a: 1\nb: [y, 'true', ~]\nc: {d: false}\ne:\n",
        "a: 1\nb: [x, true, ~]\nc: {d: false}\ne:\n",
        "a: 1\nb: [x, 'true']\nc: {d: false}\ne:\n",
        "a: 1\nb: [x, 'true', ~, ~]\nc: {d: false}\ne:\n",
        "a: 1\nb: [x, 'true', ~]\nc: {z: false}\ne:\n",
        "a: 1\nb: [x, 'true', ~]\nc: {d: false, z: 1}\ne:\n",
        "a: 1\nb: [x, 'true', ~]\nc: {d: false}\ne: f\n",
        "a: 1\nb: {x: 1}\nc: {d: false}\ne:\n",
        "a: 1\n",
        "[1]\n",
    ] {
        assert!(!map.matches(&data(changed)), "matched {changed:?}");
    }
}

#[test]
fn matches_every_fixture() {
    for text in [
        include_str!("../../tests/fixtures/dataflow.yaml"),
        include_str!("../../tests/fixtures/full.yaml"),
        include_str!("../../tests/fixtures/minimal.yaml"),
        include_str!("../../tests/fixtures/nested.yaml"),
    ] {
        checked(text);
        checked(&text.replace('\n', "\r\n"));
    }
}

#[test]
fn names_with_a_slash_are_found_by_segments() {
    let map = checked("do:\n  - a/b: {x: 1}\n  - a: {b: {x: 2}}\n");
    let at: NodePath = vec![
        Segment::Key("do".to_owned()),
        Segment::Index(0),
        Segment::Key("a/b".to_owned()),
        Segment::Key("x".to_owned()),
    ]
    .into();
    assert_eq!(at.to_string(), "/do/0/a/b/x");
    assert_eq!(map.locate(&at, Part::Value).unwrap().start.line, 2);
    assert_eq!(NodePath::new().to_string(), "");
}

#[test]
fn deep_nesting_is_walked_without_recursion() {
    // Deeper than serde-saphyr accepts would be wasted: this is within its default limit.
    let text = format!("{}1{}", "[".repeat(60), "]".repeat(60));
    checked(&text);
}

#[test]
fn text_without_one_readable_document_has_no_index() {
    assert!(SourceMap::build("").is_none());
    assert!(SourceMap::build("a: [1\n").is_none());
}

#[test]
fn a_left_out_item_is_right_after_its_dash() {
    let map = checked("a:\n-\n# c\n\n- 1\n- &x # c\n-\n- !!null\n- -\n  -\nb:\n  -");
    let at = |at: &str| located(&map, at, Part::Value).0;
    assert_eq!(at("a/0"), (4, 2, 2));
    assert_eq!(at("a/2"), (18, 6, 5));
    assert_eq!(at("a/3"), (24, 7, 2));
    assert_eq!(text_of(&map, "a/2"), ("", "&x"));
    assert_eq!(text_of(&map, "a/4"), ("", "!!null"));
    assert_eq!(at("a/5/0").1, 9);
    assert_eq!(at("a/5/1").1, 10);
    assert_eq!(at("b/0").1, 12);
}

#[test]
fn a_list_in_a_list_starts_on_its_own_dash() {
    let map = checked("- a\n- - b\n  - c\n-\n  # d\n  - -\n  - - e\n");
    assert_eq!(text_of(&map, "1").0, "- b\n  - c");
    assert_eq!(text_of(&map, "2").0, "- -\n  - - e");
    assert_eq!(text_of(&map, "2/1").0, "- e");
}

#[test]
fn a_plain_scalar_of_several_lines_is_a_string() {
    checked("- ~\n\n -\n");
}
