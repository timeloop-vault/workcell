use serde_json::json;

use super::*;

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

fn replace(at: &str, value: Value) -> Edit {
    Edit::ReplaceScalar {
        at: path(at),
        value,
    }
}

fn rename(at: &str, to: &str) -> Edit {
    Edit::RenameKey {
        at: path(at),
        to: to.to_owned(),
    }
}

fn insert(mapping: &str, key: &str, value: Value, after: Option<&str>) -> Edit {
    Edit::InsertKey {
        mapping: path(mapping),
        key: key.to_owned(),
        value,
        after: after.map(str::to_owned),
    }
}

fn remove(at: &str) -> Edit {
    Edit::RemoveKey { at: path(at) }
}

/// The edit of `before`, which is written with `\n`, gives `after` with that and with `\r\n`.
fn gives(before: &str, edit: &Edit, after: &str) {
    for eol in ["\n", "\r\n"] {
        let before = before.replace('\n', eol);
        let edited = apply(&before, edit).unwrap_or_else(|err| panic!("{before:?}: {err}"));
        assert_eq!(edited.text, after.replace('\n', eol), "from {before:?}");
    }
}

fn refused(text: &str, edit: &Edit) -> EditError {
    apply(text, edit).unwrap_err()
}

// ---- framework ----

#[test]
fn changes_are_in_the_original_text() {
    let text = "a: 1 # one\nb: 2\n";
    let edited = apply(text, &replace("b", json!(3))).unwrap();
    assert_eq!(
        edited.changes,
        [Change {
            range: 14..15,
            text: "3".to_owned()
        }]
    );
    assert_eq!(edited.text, "a: 1 # one\nb: 3\n");
}

#[test]
fn a_byte_order_mark_stays() {
    gives("\u{feff}a: 1\n", &replace("a", json!(2)), "\u{feff}a: 2\n");
}

#[test]
fn apply_all_is_in_order_and_all_or_nothing() {
    let text = "a: 1\nb: 2\n";
    let edits = [rename("a", "c"), replace("c", json!(3))];
    assert_eq!(apply_all(text, &edits).unwrap(), "c: 3\nb: 2\n");
    let edits = [rename("a", "c"), remove("a")];
    assert_eq!(
        apply_all(text, &edits),
        Err(EditError::NotFound { at: path("a") })
    );
}

#[test]
fn text_that_is_not_yaml_is_refused() {
    assert!(matches!(
        refused("a: [\n", &replace("a", json!(1))),
        EditError::Yaml { .. }
    ));
}

#[test]
fn text_without_nodes_is_refused() {
    assert_eq!(refused("", &replace("", json!(1))), EditError::Unreadable);
}

#[test]
fn a_result_with_other_data_is_refused() {
    // Without `b`, the blank line would join the kept lines of `a`.
    let text = "a: |+\n  x\nb: 1\n\nc: 2\n";
    assert_eq!(refused(text, &remove("b")), EditError::Mismatch);
}

#[test]
fn places_are_named() {
    let err = refused("a: 1\n", &remove("b/c"));
    assert_eq!(err.to_string(), "/b/c: there is nothing here");
    let err = refused("- 1\n", &rename("", "x"));
    assert_eq!(
        err.to_string(),
        "the top of the document: this is not an entry of a mapping"
    );
}

#[test]
fn aliases_and_merges_are_refused() {
    let text = "a: &x {k: 1}\nb: *x\nc:\n  <<: *x\n  d: 2\n";
    for at in ["b", "b/k", "c/k"] {
        assert_eq!(
            refused(text, &replace(at, json!(2))),
            EditError::ThroughAlias { at: path(at) }
        );
    }
    assert_eq!(
        refused(text, &replace("c/d", json!(3))),
        EditError::MergeKey { at: path("c") }
    );
    assert_eq!(
        refused(text, &replace("a/k", json!(3))),
        EditError::Anchor { at: path("a") }
    );
}

#[test]
fn anchors_and_tags_on_the_way_are_refused() {
    assert_eq!(
        refused("&k a: 1\n", &rename("a", "b")),
        EditError::Anchor { at: path("a") }
    );
    assert_eq!(
        refused("a: !!str 1\n", &replace("a", json!("2"))),
        EditError::Tag { at: path("a") }
    );
    assert_eq!(
        refused("a: !t\n  b: 1\n", &replace("a/b", json!(2))),
        EditError::Tag { at: path("a") }
    );
}

#[test]
fn explicit_keys_are_refused() {
    let at = path("a");
    for edit in [replace("a", json!(2)), rename("a", "c")] {
        assert_eq!(
            refused("? a\n: 1\nb: 2\n", &edit),
            EditError::ExplicitKey { at: at.clone() }
        );
    }
    for edit in [remove("b"), insert("", "c", json!(1), None)] {
        assert_eq!(
            refused("? a\n: 1\nb: 2\n", &edit),
            EditError::ExplicitKey { at: at.clone() }
        );
    }
}

// ---- ReplaceScalar ----

#[test]
fn a_scalar_keeps_its_style() {
    let text = "a: one # c\nb: 'two'\nc: \"three\"\n";
    gives(
        text,
        &replace("a", json!("x y")),
        "a: x y # c\nb: 'two'\nc: \"three\"\n",
    );
    gives(
        text,
        &replace("b", json!("it's")),
        "a: one # c\nb: 'it''s'\nc: \"three\"\n",
    );
    gives(
        text,
        &replace("c", json!("\"q\"")),
        "a: one # c\nb: 'two'\nc: \"\\\"q\\\"\"\n",
    );
}

#[test]
fn a_string_that_reads_as_something_else_is_quoted() {
    for text in [
        "true", "No", "on", "12", "1.5", "null", "~", "a: b", "a #b", "[x]", " x", "",
    ] {
        let after = format!("k: \"{text}\"\n");
        gives("k: v\n", &replace("k", json!(text)), &after);
    }
    gives("k: v\n", &replace("k", json!("${ .x }")), "k: ${ .x }\n");
    gives(
        "k: v\n",
        &replace("k", json!("a\u{7}")),
        "k: \"a\\u0007\"\n",
    );
}

#[test]
fn other_types_are_written_plain() {
    gives("k: 'v'\n", &replace("k", json!(true)), "k: true\n");
    gives("k: v\n", &replace("k", json!(null)), "k: null\n");
    gives("k: v\n", &replace("k", json!(1e300)), "k: 1.0e+300\n");
}

#[test]
fn the_same_value_changes_nothing() {
    let text = "a: >\n  one\n  two\n";
    let edited = apply(text, &replace("a", json!("one two\n"))).unwrap();
    assert_eq!(edited.text, text);
    assert_eq!(edited.changes, []);
}

#[test]
fn a_left_out_value_is_added() {
    gives(
        "a: # c\nb: 1\n",
        &replace("a", json!("x")),
        "a: x # c\nb: 1\n",
    );
    gives("-\n- b\n", &replace("0", json!("x")), "- x\n- b\n");
    gives("- a\n-\n", &replace("1", json!("x")), "- a\n- x\n");
    gives("{a, b: 1}\n", &replace("a", json!(2)), "{a: 2, b: 1}\n");
    gives(
        "a:\nb: 1\n",
        &replace("a", json!("x\ny")),
        "a: |-\n  x\n  y\nb: 1\n",
    );
}

#[test]
fn values_in_flow_collections_stay_on_their_line() {
    let text = "a: {b: x, c: [y, z]}\n";
    gives(
        text,
        &replace("a/b", json!("p, q")),
        "a: {b: \"p, q\", c: [y, z]}\n",
    );
    gives(
        text,
        &replace("a/c/1", json!("l1\nl2")),
        "a: {b: x, c: [y, \"l1\\nl2\"]}\n",
    );
}

#[test]
fn multi_line_text_becomes_literal() {
    gives(
        "k:\n  a: one # why\n  b: 2\n",
        &replace("k/a", json!("x\ny\n")),
        "k:\n  a: | # why\n    x\n    y\n  b: 2\n",
    );
    gives(
        "- one\n- two\n",
        &replace("0", json!(" x\ny")),
        "- |2-\n   x\n  y\n- two\n",
    );
}

#[test]
fn literal_text_stays_literal() {
    let text = "a: | # why\n    old\n    text\nb: 1\n";
    gives(
        text,
        &replace("a", json!("new")),
        "a: |- # why\n    new\nb: 1\n",
    );
    gives(
        text,
        &replace("a", json!("n\n\nm\n\n")),
        "a: |+ # why\n    n\n\n    m\n\nb: 1\n",
    );
    gives(text, &replace("a", json!(7)), "a: 7 # why\nb: 1\n");
    gives(text, &replace("a", json!("")), "a: \"\" # why\nb: 1\n");
}

#[test]
fn folded_text_stays_folded_when_it_can() {
    let text = "a: >\n  old\nb: 1\n";
    gives(
        text,
        &replace("a", json!("one\ntwo\n")),
        "a: >\n  one\n\n  two\nb: 1\n",
    );
    gives(
        text,
        &replace("a", json!("one\n  two\n")),
        "a: >\n  one\n    two\nb: 1\n",
    );
}

#[test]
fn a_text_without_a_final_break_stays_without_one() {
    gives(
        "k: 0\na: 1",
        &replace("a", json!("x\ny")),
        "k: 0\na: |-\n  x\n  y",
    );
    // A text without any line break gets `\n`.
    assert_eq!(
        apply_all("a: 1", &[replace("a", json!("x\ny"))]).unwrap(),
        "a: |-\n  x\n  y"
    );
    gives("a: |-\n  x\n  y", &replace("a", json!("z")), "a: |-\n  z");
    gives("a: |-\n  x", &replace("a", json!(1)), "a: 1");
}

#[test]
fn only_a_scalar_is_replaced_by_a_scalar() {
    assert_eq!(
        refused("a: [1]\n", &replace("a", json!(1))),
        EditError::NotScalar { at: path("a") }
    );
    for value in [json!([1]), json!({})] {
        assert_eq!(
            refused("a: 1\n", &replace("a", value)),
            EditError::CollectionValue { at: path("a") }
        );
    }
}

// ---- RenameKey ----

#[test]
fn a_key_is_renamed_in_its_style() {
    let text = "- a: 1 # c\n  'b': {c: 2}\n";
    gives(text, &rename("0/a", "z"), "- z: 1 # c\n  'b': {c: 2}\n");
    gives(text, &rename("0/b", "y"), "- a: 1 # c\n  'y': {c: 2}\n");
    gives(
        text,
        &rename("0/b/c", "no"),
        "- a: 1 # c\n  'b': {\"no\": 2}\n",
    );
    gives(
        text,
        &rename("0/a", "<<"),
        "- \"<<\": 1 # c\n  'b': {c: 2}\n",
    );
    gives(text, &rename("0/a", "a"), text);
}

#[test]
fn a_key_is_not_renamed_to_an_existing_one() {
    assert_eq!(
        refused("m:\n  a: 1\n  b: 2\n", &rename("m/a", "b")),
        EditError::DuplicateKey {
            at: path("m"),
            key: "b".to_owned()
        }
    );
    assert_eq!(
        refused("- a\n", &rename("0", "b")),
        EditError::NotKey { at: path("0") }
    );
}

// ---- InsertKey ----

#[test]
fn a_key_is_inserted_last_or_after_another() {
    let text = "m:\n  a: 1\n    # about a\n  b:\n    c: 2\n# end\n";
    gives(
        text,
        &insert("m", "if", json!("${ .x }"), None),
        "m:\n  a: 1\n    # about a\n  b:\n    c: 2\n  if: ${ .x }\n# end\n",
    );
    gives(
        text,
        &insert("m", "then", json!("end"), Some("a")),
        "m:\n  a: 1\n    # about a\n  then: end\n  b:\n    c: 2\n# end\n",
    );
}

#[test]
fn an_inserted_value_is_block_yaml_in_the_files_layout() {
    let text = "- m:\n    l:\n    - 1\n";
    let value = json!({
        "a": [{"b": "x\ny\n", "c": []}, [true, "yes"]],
        "d": {},
    });
    gives(
        text,
        &insert("0/m", "o", value, None),
        "- m:\n    l:\n    - 1\n    o:\n      a:\n      - b: |\n          x\n          y\n\
         \x20       c: []\n      -\n        - true\n        - \"yes\"\n      d: {}\n",
    );
}

#[test]
fn a_key_is_inserted_without_a_final_break_and_before_blank_lines() {
    gives(
        "k: 0\na: 1",
        &insert("", "b", json!(2), None),
        "k: 0\na: 1\nb: 2",
    );
    gives(
        "a: 1\n\nc: 3\n",
        &insert("", "b", json!("x\n\n"), Some("a")),
        "a: 1\nb: |+\n  x\n\nc: 3\n",
    );
    gives(
        "- a:\n",
        &insert("0", "b", json!(2), None),
        "- a:\n  b: 2\n",
    );
}

#[test]
fn inserting_is_refused() {
    assert_eq!(
        refused("a: 1\n", &insert("", "a", json!(2), None)),
        EditError::DuplicateKey {
            at: path(""),
            key: "a".to_owned()
        }
    );
    assert_eq!(
        refused("a: 1\n", &insert("", "b", json!(2), Some("z"))),
        EditError::NotFound { at: path("z") }
    );
    assert_eq!(
        refused("a: {}\n", &insert("a", "b", json!(2), None)),
        EditError::FlowCollection { at: path("a") }
    );
    assert_eq!(
        refused("a:\n", &insert("a", "b", json!(2), None)),
        EditError::NotMapping { at: path("a") }
    );
    assert_eq!(
        refused("a: &x\n  b: 1\n", &insert("a", "c", json!(2), None)),
        EditError::Anchor { at: path("a") }
    );
}

// ---- RemoveKey ----

#[test]
fn a_key_goes_with_its_comments() {
    let text = "a: 1\n\n# stays\n\n# about b\nb: # same line\n  c: |\n    x\n# about d\nd: 2\n";
    gives(text, &remove("b"), "a: 1\n\n# stays\n\n# about d\nd: 2\n");
    gives(
        text,
        &remove("d"),
        "a: 1\n\n# stays\n\n# about b\nb: # same line\n  c: |\n    x\n",
    );
}

#[test]
fn a_key_goes_with_the_deeper_comments_below_it() {
    gives(
        "a:\n  x: 1\n  # about a\n# about b\nb: 2\n",
        &remove("a"),
        "# about b\nb: 2\n",
    );
}

#[test]
fn removing_the_first_key_of_an_item_moves_the_next_one_up() {
    gives(
        "# item\n- a: 1 # c\n  b: 2\n",
        &remove("0/a"),
        "# item\n- b: 2\n",
    );
    gives(
        "- a: 1\n  # about b\n  b: 2\n",
        &remove("0/a"),
        "- # about b\n  b: 2\n",
    );
}

#[test]
fn a_left_out_value_and_a_missing_final_break_are_removed_right() {
    gives("a:\nb: 1\n", &remove("a"), "b: 1\n");
    gives("m:\n  a:\n    - 1\n    -\nb: 1\n", &remove("m"), "b: 1\n");
    gives("a: 1\nb: 2", &remove("b"), "a: 1");
}

#[test]
fn removing_is_refused() {
    assert_eq!(
        refused("m:\n  a: 1\n", &remove("m/a")),
        EditError::LastEntry { at: path("m/a") }
    );
    assert_eq!(
        refused("{a: 1, b: 2}\n", &remove("a")),
        EditError::FlowCollection { at: path("") }
    );
    assert_eq!(
        refused("a: [&x 1]\nb: 2\n", &remove("a")),
        EditError::Anchor { at: path("a") }
    );
    assert_eq!(
        refused("x: &x 1\na: [*x]\n", &remove("a")),
        EditError::HoldsAlias { at: path("a") }
    );
    assert_eq!(
        refused("a: {b: !t 1}\nc: 2\n", &remove("a")),
        EditError::Tag { at: path("a") }
    );
    assert_eq!(
        refused("a: {<<: {b: 1}}\nc: 2\n", &remove("a")),
        EditError::MergeKey { at: path("a") }
    );
}

// ---- InsertItem ----

fn insert_item(list: &str, index: usize, item: Value) -> Edit {
    Edit::InsertItem {
        list: path(list),
        index,
        item,
    }
}

fn remove_item(list: &str, index: usize) -> Edit {
    Edit::RemoveItem {
        list: path(list),
        index,
    }
}

fn move_item(from: &str, index: usize, to: &str, to_index: usize) -> Edit {
    Edit::MoveItem {
        from: path(from),
        index,
        to: path(to),
        to_index,
    }
}

#[test]
fn an_item_is_inserted_before_the_comments_of_the_next() {
    let text = "l:\n  # one\n  - a # same\n    # deeper\n\n  # apart\n\n  # two\n  - b\n# end\n";
    gives(
        text,
        &insert_item("l", 0, json!("z")),
        "l:\n  - z\n\n  # one\n  - a # same\n    # deeper\n\n  # apart\n\n  # two\n  - b\n# end\n",
    );
    gives(
        text,
        &insert_item("l", 1, json!({"k": 1, "m": "x\ny"})),
        "l:\n  # one\n  - a # same\n    # deeper\n\n  # apart\n\n  - k: 1\n    m: |-\n      x\n\
         \x20     y\n\n  # two\n  - b\n# end\n",
    );
    gives(
        text,
        &insert_item("l", 2, json!([1, 2])),
        "l:\n  # one\n  - a # same\n    # deeper\n\n  # apart\n\n  # two\n  - b\n\n  -\n    - 1\n\
         \x20   - 2\n# end\n",
    );
}

#[test]
fn an_item_is_inserted_at_the_keys_indentation_and_without_a_final_break() {
    gives(
        "do:\n- a\nx: 1\n",
        &insert_item("do", 1, json!(null)),
        "do:\n- a\n- null\nx: 1\n",
    );
    gives(
        "k: 0\nl:\n- a",
        &insert_item("l", 1, json!("b")),
        "k: 0\nl:\n- a\n- b",
    );
    gives("- a\n- b", &insert_item("", 0, json!("c")), "- c\n- a\n- b");
    gives("-\n- b\n", &insert_item("", 1, json!("c")), "-\n- c\n- b\n");
    gives(
        "- |+\n  x\n\n- b\n",
        &insert_item("", 1, json!("y\n\n")),
        "- |+\n  x\n\n- |+\n  y\n\n- b\n",
    );
}

#[test]
fn inserting_an_item_is_refused() {
    let cases = [
        ("a: [1]\n", "a", 0, EditError::FlowList { at: path("a") }),
        ("a: 1\n", "a", 0, EditError::NotList { at: path("a") }),
        ("a:\n", "a", 0, EditError::NotList { at: path("a") }),
        ("- - a\n", "0", 0, EditError::ParentDash { at: path("0") }),
        ("a: &x\n- 1\n", "a", 0, EditError::Anchor { at: path("a") }),
        ("a: !t\n- 1\n", "a", 0, EditError::Tag { at: path("a") }),
        ("a: 1\n", "b", 0, EditError::NotFound { at: path("b") }),
        (
            "- 1\n",
            "",
            2,
            EditError::IndexOutOfRange {
                at: path(""),
                index: 2,
            },
        ),
    ];
    for (text, list, index, error) in cases {
        assert_eq!(refused(text, &insert_item(list, index, json!(1))), error);
    }
}

// ---- RemoveItem ----

#[test]
fn an_item_goes_with_its_comments() {
    let text = "l:\n  # stays\n\n  # about a\n  - a: |\n      # text\n    # deeper\n  # about b\n\
                \x20 - b # same\n# end\n";
    gives(
        text,
        &remove_item("l", 0),
        "l:\n  # stays\n\n  # about b\n  - b # same\n# end\n",
    );
    gives(
        text,
        &remove_item("l", 1),
        "l:\n  # stays\n\n  # about a\n  - a: |\n      # text\n    # deeper\n# end\n",
    );
}

#[test]
fn removing_an_item_keeps_a_missing_final_break_right() {
    gives("- a\n- b", &remove_item("", 1), "- a");
    gives("- a\n-\n- c\n", &remove_item("", 1), "- a\n- c\n");
    gives("-\n- b\n", &remove_item("", 0), "- b\n");
    // The break after block text is part of its value.
    gives("- |\n  x\n- b", &remove_item("", 1), "- |\n  x");
    gives("- |-\n  x\n- b", &remove_item("", 1), "- |-\n  x");
    gives("- a\n- |+\n  x\n\n", &remove_item("", 1), "- a\n");
}

#[test]
fn removing_an_item_is_refused() {
    let cases = [
        ("- a\n", 0, EditError::LastItem { at: path("") }),
        ("- a\n", 1, EditError::NotFound { at: path("1") }),
        ("[a, b]\n", 0, EditError::FlowList { at: path("") }),
        ("- &x a\n- b\n", 0, EditError::Anchor { at: path("0") }),
        ("- k: !t a\n- b\n", 0, EditError::Tag { at: path("0") }),
        ("- &x a\n- *x\n", 1, EditError::HoldsAlias { at: path("1") }),
        (
            "- <<: {a: 1}\n- b\n",
            0,
            EditError::MergeKey { at: path("0") },
        ),
    ];
    for (text, index, error) in cases {
        assert_eq!(refused(text, &remove_item("", index)), error);
    }
    // Without the item, the blank line would join the kept lines above.
    let text = "- |+\n  x\n- b\n\n- c\n";
    assert_eq!(refused(text, &remove_item("", 1)), EditError::Mismatch);
}

// ---- MoveItem ----

#[test]
fn an_item_moves_within_its_list() {
    let text = "# a\n- a\n# b\n- b # same\n  # under b\n- c\n# end\n";
    gives(
        text,
        &move_item("", 1, "", 0),
        "# b\n- b # same\n  # under b\n# a\n- a\n- c\n# end\n",
    );
    gives(
        text,
        &move_item("", 0, "", 2),
        "# b\n- b # same\n  # under b\n- c\n# a\n- a\n# end\n",
    );
    gives(text, &move_item("", 1, "", 1), text);
    gives("- a\n", &move_item("", 0, "", 0), "- a\n");
    gives("- a\n- b", &move_item("", 1, "", 0), "- b\n- a");
    gives("- a\n- b", &move_item("", 0, "", 1), "- b\n- a");
}

#[test]
fn a_move_is_a_removal_and_an_insertion() {
    let edited = apply("- a\n- b\n- c\n", &move_item("", 2, "", 0)).unwrap();
    assert_eq!(
        edited.changes,
        [
            Change {
                range: 0..0,
                text: "- c\n".to_owned()
            },
            Change {
                range: 8..12,
                text: String::new()
            }
        ]
    );
}

const LOOP: &str = "do:\n\
    - loop:\n\
    \x20   do:\n\
    \x20     - x: 1\n\
    \x20     - y: 2\n\
    - z:\n\
    \x20   run: |2\n\
    \x20       first\n\
    \n\
    \x20     last\n\
    # less\n\
    \x20   then: end # t\n";

#[test]
fn an_item_moves_into_a_body_with_its_block_text() {
    gives(
        LOOP,
        &move_item("do", 1, "do/0/loop/do", 1),
        "do:\n- loop:\n    do:\n      - x: 1\n      - z:\n          run: |2\n              first\n\n\
         \x20           last\n      # less\n          then: end # t\n      - y: 2\n",
    );
    gives(
        LOOP,
        &move_item("do", 1, "do/0/loop/do", 2),
        "do:\n- loop:\n    do:\n      - x: 1\n      - y: 2\n      - z:\n          run: |2\n\
         \x20             first\n\n            last\n      # less\n          then: end # t\n",
    );
    // `do/1/...` is named as before the move; it is `do/0/...` after it.
    gives(
        "do:\n  - a\n  - t:\n      do:\n        - b\n",
        &move_item("do", 0, "do/1/t/do", 0),
        "do:\n  - t:\n      do:\n        - a\n        - b\n",
    );
}

#[test]
fn an_item_moves_out_of_a_body() {
    let text = "do:\n- loop:\n    do:\n      # about x\n      - x:\n          a: |\n            t\n\
                # low\n          b: 1\n      - y: 2\n- z\n";
    gives(
        text,
        &move_item("do/0/loop/do", 0, "do", 1),
        "do:\n- loop:\n    do:\n      - y: 2\n# about x\n- x:\n    a: |\n      t\n# low\n    b: 1\n- z\n",
    );
    gives(
        "- loop:\n    do:\n      - x\n      - y\n",
        &move_item("0/loop/do", 1, "", 1),
        "- loop:\n    do:\n      - x\n- y\n",
    );
    gives(
        "- loop:\n    do:\n      - x\n      - y",
        &move_item("0/loop/do", 1, "", 1),
        "- loop:\n    do:\n      - x\n- y",
    );
    gives(
        "- loop:\n    do:\n      - x\n      - y",
        &move_item("0/loop/do", 1, "", 0),
        "- y\n- loop:\n    do:\n      - x",
    );
}

#[test]
fn a_list_in_a_list_is_edited_on_its_own_dashes() {
    let text = "- a\n-\n  - b\n  - c\n";
    gives(
        text,
        &insert_item("1", 2, json!("d")),
        "- a\n-\n  - b\n  - c\n  - d\n",
    );
    gives(text, &remove_item("1", 0), "- a\n-\n  - c\n");
    gives(text, &move_item("", 0, "1", 1), "-\n  - b\n  - a\n  - c\n");
}

#[test]
fn the_last_item_of_a_file_without_a_final_break_moves() {
    gives(
        "- a:\n    do:\n      - x\n- b: 1",
        &move_item("", 1, "0/a/do", 1),
        "- a:\n    do:\n      - x\n      - b: 1",
    );
    gives(
        "- a:\n    do:\n      - x\n- b: 1",
        &move_item("", 1, "0/a/do", 0),
        "- a:\n    do:\n      - b: 1\n      - x",
    );
    gives("- |-\n  t\n- b", &move_item("", 1, "", 0), "- b\n- |-\n  t");
}

#[test]
fn kept_line_breaks_move_with_the_item() {
    let text = "- a:\n    do:\n      - x\n- b: |+\n    t\n\n- c\n";
    gives(
        text,
        &move_item("", 1, "0/a/do", 1),
        "- a:\n    do:\n      - x\n      - b: |+\n          t\n\n- c\n",
    );
    gives(
        "- |+\n  t\n\n- c\n\n- d\n",
        &move_item("", 0, "", 1),
        "- c\n\n- |+\n  t\n\n- d\n",
    );
}

#[test]
fn moving_is_refused() {
    let text = "- a:\n    do:\n      - x\n- b\n";
    for (to, to_index) in [("0/a/do", 0), ("0", 0)] {
        assert_eq!(
            refused(text, &move_item("", 0, to, to_index)),
            EditError::IntoItself { at: path("0") }
        );
    }
    assert_eq!(
        refused(text, &move_item("0/a/do", 0, "", 0)),
        EditError::LastItem { at: path("0/a/do") }
    );
    assert_eq!(
        refused(text, &move_item("", 0, "", 2)),
        EditError::IndexOutOfRange {
            at: path(""),
            index: 2
        }
    );
    assert_eq!(
        refused(text, &move_item("", 2, "", 0)),
        EditError::NotFound { at: path("2") }
    );
    assert_eq!(
        refused(text, &move_item("", 1, "0/a", 0)),
        EditError::NotList { at: path("0/a") }
    );
    assert_eq!(
        refused("- a\n- [b]\n", &move_item("", 0, "1", 0)),
        EditError::FlowList { at: path("1") }
    );
    assert_eq!(
        refused("- a\n- - b\n", &move_item("", 0, "1", 0)),
        EditError::ParentDash { at: path("1") }
    );
    assert_eq!(
        refused("- &x a\n- b\n", &move_item("", 0, "", 1)),
        EditError::Anchor { at: path("0") }
    );
}

#[test]
fn a_move_that_would_change_a_value_is_refused() {
    // The blank line below `b` is part of `a` once `b` is gone.
    let text = "- |+\n  a\n- b\n\n- c\n";
    assert_eq!(refused(text, &move_item("", 1, "", 2)), EditError::Mismatch);
}

// ---- rename_task ----

#[test]
fn a_task_is_renamed_with_the_thens_that_name_it() {
    let text = "do:\n\
        - a: # c\n\
        \x20   then: 'b' # go\n\
        - b:\n\
        \x20   then: b\n\
        - s:\n\
        \x20   switch:\n\
        \x20     - one: {when: x, then: b}\n\
        \x20     - two:\n\
        \x20         then: \"b\"\n\
        \x20     - three: {then: end}\n\
        - n:\n\
        \x20   do:\n\
        \x20     - b:\n\
        \x20         then: b\n";
    let after = "do:\n\
        - a: # c\n\
        \x20   then: 'new' # go\n\
        - new:\n\
        \x20   then: new\n\
        - s:\n\
        \x20   switch:\n\
        \x20     - one: {when: x, then: new}\n\
        \x20     - two:\n\
        \x20         then: \"new\"\n\
        \x20     - three: {then: end}\n\
        - n:\n\
        \x20   do:\n\
        \x20     - b:\n\
        \x20         then: b\n";
    for eol in ["\n", "\r\n"] {
        let edited = rename_task(&text.replace('\n', eol), &path("do"), 1, "new").unwrap();
        assert_eq!(edited.text, after.replace('\n', eol));
        assert_eq!(edited.changes.len(), 5);
    }
}

#[test]
fn a_directive_is_not_a_reference() {
    let text = "- end: {then: end}\n- b: {then: end}\n";
    let edited = rename_task(text, &path(""), 0, "z").unwrap();
    assert_eq!(edited.text, "- z: {then: end}\n- b: {then: end}\n");
    let edited = rename_task(text, &path(""), 1, "b").unwrap();
    assert_eq!(edited.changes, []);
}

#[test]
fn renaming_a_task_is_refused() {
    let text = "- a: {then: b}\n- b: {}\n- c\n";
    for name in ["continue", "exit", "end"] {
        assert_eq!(
            rename_task(text, &path(""), 0, name),
            Err(EditError::ReservedName {
                name: name.to_owned()
            })
        );
    }
    assert_eq!(
        rename_task(text, &path(""), 0, "b"),
        Err(EditError::DuplicateTask {
            at: path(""),
            name: "b".to_owned()
        })
    );
    assert_eq!(
        rename_task(text, &path(""), 2, "d"),
        Err(EditError::NotTask { at: path("2") })
    );
    assert_eq!(
        rename_task(text, &path(""), 3, "d"),
        Err(EditError::NotFound { at: path("3") })
    );
    assert_eq!(
        rename_task(text, &path("0"), 0, "d"),
        Err(EditError::NotList { at: path("0") })
    );
    assert_eq!(
        rename_task("- a: {then: &x b}\n- b: {}\n", &path(""), 1, "d"),
        Err(EditError::Anchor {
            at: path("0/a/then")
        })
    );
    assert_eq!(
        rename_task(
            "x: &x {then: b}\nl:\n- a: *x\n- b: {}\n",
            &path("l"),
            1,
            "d"
        ),
        Err(EditError::ThroughAlias {
            at: path("l/0/a/then")
        })
    );
}

// ---- line endings, ends of text, comments under new block text ----

#[test]
fn lines_added_beside_another_line_ending_do_not_cut_a_character() {
    let text = "m:\n  k: é\n      # d1\r\n      # d2";
    let edited = apply(text, &insert("m", "new", json!("é"), None)).unwrap();
    assert_eq!(
        edited.text,
        "m:\n  k: é\n      # d1\r\n      # d2\r\n  new: é"
    );
}

#[test]
fn items_are_added_and_moved_beside_another_line_ending() {
    let text = "- é\n    # d1\r\n    # d2";
    let edited = apply(text, &insert_item("", 1, json!("é"))).unwrap();
    assert_eq!(edited.text, "- é\n    # d1\r\n    # d2\r\n- é");
    let text = "- é\n- ü\n    # d1\r\n    # d2";
    let edited = apply(text, &move_item("", 0, "", 1)).unwrap();
    assert_eq!(edited.text, "- ü\n    # d1\r\n    # d2\r\n- é");
}

#[test]
fn a_first_key_takes_the_deeper_comments_below_it() {
    gives(
        "- a:\n    x: 1\n    # about x\n  b: 2\n",
        &remove("0/a"),
        "- b: 2\n",
    );
}

#[test]
fn block_text_beside_a_missing_final_break_stays_as_it_reads() {
    gives("- b: |\n    x\n- c", &remove_item("", 1), "- b: |\n    x");
    gives(
        "- a\n- b: |\n    x",
        &move_item("", 1, "", 0),
        "- b: |\n    x\n- a",
    );
    gives(
        "- a\n- b: |\n    x",
        &insert_item("", 2, json!("c")),
        "- a\n- b: |\n    x\n- c",
    );
}

#[test]
fn a_deeper_comment_does_not_become_block_text() {
    let two = json!("two\nlines");
    gives(
        "a: v\n    # note\nb: 1\n",
        &replace("a", two.clone()),
        "a: |-\n     two\n     lines\n    # note\nb: 1\n",
    );
    gives(
        "a: v\n\n  # note\nb: 1\n",
        &replace("a", two),
        "a: |-\n   two\n   lines\n\n  # note\nb: 1\n",
    );
}

// ---- blank lines between items ----

#[test]
fn a_removal_takes_one_of_two_separators() {
    let text = "l:\n  - a\n\n  # about b\n  - b\n\n  - c\n\nx: 1\n";
    gives(text, &remove_item("l", 1), "l:\n  - a\n\n  - c\n\nx: 1\n");
    // The last one of its list, with and without something after it.
    gives(
        text,
        &remove_item("l", 2),
        "l:\n  - a\n\n  # about b\n  - b\n\nx: 1\n",
    );
    gives("- a\n\n- b\n", &remove_item("", 1), "- a\n\n");
    // The first one leaves no separator at the head.
    gives("l:\n- a\n\n- b\n", &remove_item("l", 0), "l:\n- b\n");
    gives("# c\n- a\n\n\n- b\n", &remove_item("", 0), "- b\n");
    gives("a: 1\n\nb: 2\n", &remove("a"), "b: 2\n");
    gives("# head\n\na: 1\n\nb: 2\n", &remove("a"), "# head\n\nb: 2\n");
    gives(
        "m:\n  a: 1\n\n  b: 2\n\nc: 3\n",
        &remove("m/a"),
        "m:\n  b: 2\n\nc: 3\n",
    );
    gives(
        "l:\n- a\n\n- b\n\n- c\n",
        &move_item("l", 0, "l", 2),
        "l:\n- b\n\n- c\n\n- a\n",
    );
    gives("- a\n- b\n\n- c\n", &remove_item("", 1), "- a\n\n- c\n");
    gives("a: 1\n\nb: 2\n\n\nc: 3\n", &remove("b"), "a: 1\n\nc: 3\n");
    // The blank line is part of the `|+` value above and stays.
    gives(
        "- |+\n  x\n\n- b\n\n- c\n",
        &remove_item("", 1),
        "- |+\n  x\n\n- c\n",
    );
}

#[test]
fn a_new_item_is_set_apart_as_the_others_are() {
    let text = "- a\n\n- b\n";
    for (index, after) in [
        (0, "- c\n\n- a\n\n- b\n"),
        (1, "- a\n\n- c\n\n- b\n"),
        (2, "- a\n\n- b\n\n- c\n"),
    ] {
        gives(text, &insert_item("", index, json!("c")), after);
    }
    gives(
        "- a\n\n- b",
        &insert_item("", 2, json!("c")),
        "- a\n\n- b\n\n- c",
    );
    // Not every item is set apart, or there is only one.
    gives(
        "- a\n\n- b\n- c\n",
        &insert_item("", 3, json!("d")),
        "- a\n\n- b\n- c\n- d\n",
    );
    gives(
        "l:\n- a\n\nx: 1\n",
        &insert_item("l", 1, json!("c")),
        "l:\n- a\n- c\n\nx: 1\n",
    );
    // A blank line would become part of the `|+` text.
    gives(
        "- a\n\n- |+\n    x\n",
        &insert_item("", 2, json!("c")),
        "- a\n\n- |+\n    x\n- c\n",
    );
}

#[test]
fn a_moved_item_leaves_one_separator_and_is_set_apart() {
    let text = "- a\n\n- b\n\n- c\n\n- d\n";
    gives(text, &move_item("", 1, "", 2), "- a\n\n- c\n\n- b\n\n- d\n");
    gives(text, &move_item("", 2, "", 1), "- a\n\n- c\n\n- b\n\n- d\n");
    gives(text, &move_item("", 1, "", 3), "- a\n\n- c\n\n- d\n\n- b\n");
    let body = "- l:\n    do:\n      - x\n\n      - y\n\n- b\n\n- c\n";
    gives(
        body,
        &move_item("", 1, "0/l/do", 1),
        "- l:\n    do:\n      - x\n\n      - b\n\n      - y\n\n- c\n",
    );
    // To the line it stands on, one level out.
    gives(
        body,
        &move_item("0/l/do", 1, "", 1),
        "- l:\n    do:\n      - x\n\n- y\n\n- b\n\n- c\n",
    );
    gives(
        "- l:\n    do:\n      - x\n\n      - y\n\n",
        &move_item("0/l/do", 1, "", 1),
        "- l:\n    do:\n      - x\n\n- y\n\n",
    );
}

// ---- regressions ----

#[test]
fn a_comment_after_empty_kept_text_stays() {
    for header in ["|+", ">+"] {
        let text = format!("a:\n  b: {header}\n  # c\n  d: 1\n");
        gives(
            &text,
            &replace("a/b", json!(null)),
            "a:\n  b: null\n  # c\n  d: 1\n",
        );
        gives(&text, &remove("a/b"), "a:\n  # c\n  d: 1\n");
    }
    let list = "  - |+\n  # c\n  - b\n";
    gives(list, &remove_item("", 0), "  # c\n  - b\n");
    gives(list, &move_item("", 0, "", 1), "  # c\n  - b\n  - |+\n");
    gives(
        "a:\n  b: |+\n\n # c\n",
        &replace("a/b", json!(null)),
        "a:\n  b: null\n # c\n",
    );
}

#[test]
fn empty_kept_text_before_an_indented_line_is_edited() {
    let text = "a:\n  b: |+\n  c: 1\n";
    gives(
        text,
        &replace("a/b", json!("x")),
        "a:\n  b: |-\n    x\n  c: 1\n",
    );
    gives(text, &remove("a/b"), "a:\n  c: 1\n");
}

#[test]
fn a_key_is_inserted_beside_an_anchored_or_tagged_first_key() {
    for property in ["&k", "!!str"] {
        let text = format!("{property} a: 1\nb: 2\n");
        gives(
            &text,
            &insert("", "c", json!(3), None),
            &format!("{property} a: 1\nb: 2\nc: 3\n"),
        );
        gives(
            &text,
            &insert("", "c", json!(3), Some("a")),
            &format!("{property} a: 1\nc: 3\nb: 2\n"),
        );
    }
    gives(
        "- &k a: 1\n",
        &insert("0", "c", json!(3), None),
        "- &k a: 1\n  c: 3\n",
    );
}

#[test]
fn a_removal_does_not_add_a_final_break() {
    gives("a: 1\n\nb: 2", &remove("b"), "a: 1");
    gives("a: 1 \n  \n\nb: 2", &remove("b"), "a: 1 ");
    gives("- a\n\n- b", &remove_item("", 1), "- a");
    gives("- a\n\n- b", &move_item("", 1, "", 0), "- b\n\n- a");
    gives(
        "- x:\n  - a\n\n- b",
        &move_item("", 1, "0/x", 1),
        "- x:\n  - a\n  - b",
    );
}
