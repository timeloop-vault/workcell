# 0036. Workflow positions, task addresses and text edits

- Status: Proposed
- Date: 2026-12-23

## Context

[ADR-0029](0029-visual-workflow-editor.md) accepts a visual editor over the workflow YAML. Its
stage 1 needs two things. Diagnostics need a source span and a name-stable task address. The
editor needs a text layer that splices edits into the original text, re-parses the result and
refuses it when it does not hold the intended data.
[ADR-0030](0030-workcell-workflow-crate.md) put the parser and the checks in `workcell-workflow`,
which must build for wasm32.

Before this decision only a YAML syntax error had a line and column. Every other diagnostic had a
task path, because the parser reads YAML into a `serde_json::Value`. That path holds list
numbers, so it changes when a task above is added or removed. A `serde_json::Value` also forgets
the key order of the file. ADR-0029 names CRLF files, anchors, aliases, tags, several documents
and non-ASCII text as unproven for splicing.

The project owner made the decisions below on 2026-12-23. The picture is in
[workflow positions and edits](../explainers/workflow-positions-and-edits.html).

## Decision

### One position index

We will build one position index from the events of the parser that serde-saphyr re-exports
(`serde_saphyr::granit_parser`). Diagnostics and edits both use it.

- serde-saphyr alone decides what is accepted and what the data is. The index is built only from
  text that serde-saphyr has accepted, so its depth and alias limits already hold.
- The index is compared with serde-saphyr's data: keys, list lengths and scalar values, with
  aliases and `<<` merges followed. Tagged scalars are not compared.
- A mismatch means no position and no edit. A diagnostic then has no span. An edit is refused.
- Diagnostics build the index only when something was refused. A YAML syntax error takes its
  position from serde-saphyr's own report.
- A position follows an alias or a merge to where the text is defined. For an error inside an
  aliased block, the line is that of the definition, and the task address names the task that uses
  it.
- What `parse_workflow` accepts does not change, and neither do the error variants and their
  texts. A `Diagnostic` adds the span and the task address around them.

### Task address

A task address is the YAML path of the task without list numbers, such as
`/do/each-file/do/check` or `/do/retrying/catch/do/give-up`.

- In a task name, `~` is written `~0` and `/` is written `~1`, as in a JSON Pointer.
- Names in one list are unique in an accepted workflow. Tasks with a duplicate name share an
  address, and the diagnostic's span tells them apart.
- A diagnostic's address is the innermost task it is in. Outside any task it has none.
- Step paths do not change. The event log stores them.

### Edit library

The edit library is a module of `workcell-workflow`.

- It works on YAML data, not only on valid workflows, so an editor can pass through invalid
  states.
- It replaces a single value, renames a key, inserts and removes a key, and inserts, removes and
  moves a list item, also between lists.
- A separate operation renames a task. It also updates each `then` in the same list that names
  it, those of switch cases included. A plain key rename does not.
- It plans changes to the original text, splices them in, reads the result again and compares it
  with the intended data, key order included. It returns the new text and the changes, or an
  error and nothing. It does not write files.
- Text outside the changes is unchanged, because the result is built only from the original and
  the changes.
- Comment lines directly above an item or key, at its indentation, belong to it, and so does a
  comment on its line. Comments indented deeper below a removed key or item go with it.
- A removed item or key that has blank lines both above (above its comments) and below takes the
  ones below with it. So does the first of its list or mapping, even with none above, so that no
  separator is left at the head. A move does the same where the item leaves. Blank lines above
  the last one of a list stay, except in a file without a final newline, which does not gain one.
- An inserted or moved item gets one blank line towards each neighbour when every two items of
  the destination list have one between them. A list of one item, or with an unset pair, gets
  none. A new key gets none.
- Blank lines that are part of `|+` text stay, and the re-read still decides.

### Unsupported YAML

Unsupported YAML is refused only where an edit touches it, with a reason. The rest of the file
stays editable. An edit is refused when:

- the target is reached through an alias or a `<<` merge;
- the target, or something on the way to it, has an anchor, a tag or a merge key;
- something removed or moved has an anchor, a tag, an alias or a merge key anywhere inside it;
- it would add or remove a key of a `{ }` mapping, or add, remove or move an item of a `[ ]`
  list;
- it changes an entry written with `?`, or adds or removes a key in a mapping that has one;
- it is an item operation in a list written `- - a`.

Single values inside `[ ]` or `{ }` can be replaced.

An edit that cannot be met is refused too, for example:

- removing the last key of a mapping, or removing the last item of a list or moving it away;
- an index past the end of a list, or moving an item into itself;
- a key that already exists;
- renaming a task to a name already used in its list, or to `continue`, `exit` or `end`.

A file with several YAML documents is refused whole.

## Alternatives considered

- The line of the reuse (the `*name`) for an error inside an aliased block. It shows which use
  is wrong, which matters when the block is right in one place and wrong in another. The owner
  chose the definition: it is where the text to change is written, and the task address already
  names the task that uses it.
- serde-saphyr's `Spanned` positions for everything. They give the start of keys and values only:
  no end of a list or mapping, no quote style and no position of a tag or anchor. That is too
  little for editing.
- `Spanned` positions for errors and parser events for editing. It works for errors, but keeps
  two mechanisms that say where things are, and they can disagree.
- The `saphyr-parser` crate. It is a new dependency and a second parser that can disagree with
  the one serde-saphyr reads with.
- Numbers in the address for duplicate names. An accepted workflow has no duplicates, and a
  number ties the address to list order again.
- A short form of the address, without the list keys such as `do` and `catch/do`. Names are
  unique only within one list, so two lists of one task could give the same short form.
- A crate of its own for edits. The edits need the same parser options and the same index as the
  diagnostics, and the editor links `workcell-workflow` already.
- Refuse the whole file when it holds anything unsupported. It is simpler, but one anchor
  anywhere would block every edit.
- Edit `[ ]` lists as well. It needs a second set of layout rules. It is left out for now.
- Leave out key insert and remove, or moves between lists. Most task fields are optional, so
  setting a first `then` or `if` needs a new key. A move into a loop body is a move between
  lists.

## Consequences

Good:

- A parse or static check error can carry a line, a column and a task address. The address stays
  the same when tasks are added or removed above. `check_workflow` returns them.
  `workcell serve` uses the parse half when it loads workflows, so its error names the line and
  column.
- An edit that would change the data in an unintended way is not returned.
- No new dependency. The crate still builds for wasm32.

Costs:

- The project owns the index, the splice rules and a small YAML emitter.
- Each edit reads the whole text twice, before and after.
- A rename or a move into another container changes task addresses. The editor has to rewrite
  its stored entries, as ADR-0029 says.

Limits:

- Items of `[ ]` lists cannot be inserted, removed or moved, and keys of `{ }` mappings cannot be
  added or removed.
- Item operations are refused in a `- - a` list.
- The last item of a list and the last key of a mapping cannot be removed.
- Some rare layouts end in a refused edit. The re-read catches them, and nothing is returned.
  These are examples, not a complete list: moving block text that is followed by a line of only
  spaces, longer than the block's indentation; removing or moving away an item or key that stands
  right below `|+` text and has a blank line after it, which would then join that text; adding a
  key, or adding or moving an item, with multi-line text where a deeper indented comment follows
  after a blank line; and replacing block text that holds only spaces.
- Static checks that the engine makes at run time still have no position, because the engine
  holds no text.

Risks:

- The index depends on details of the parser events, such as where a block collection ends.
  serde-saphyr is pinned to an exact version, but it asks for `granit-parser` with a version
  range, so the parser's version is held by the lock file. An upgrade of either must re-run the
  position and edit tests.
