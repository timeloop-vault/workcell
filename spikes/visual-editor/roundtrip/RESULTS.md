# Round-trip spike: can a workflow YAML file be edited without losing its formatting?

Throwaway spike. Base commit: `8451e78` (branch `skein/visual-editor-plan`). Nothing outside
`spikes/visual-editor/roundtrip/` was changed.

The question: a visual editor loads a workflow YAML file, the user edits it, the editor saves it.
Can the save keep comments, key order, quoting, flow style and blank lines? Five approaches were
run on the four engine fixtures plus one hand-written stress file.

## What was run

Inputs (all read in place, none copied):

- `crates/workcell-engine/tests/fixtures/{minimal,dataflow,nested,full}.yaml`. None of them has a
  comment (`grep -c '#'` gives 0 for all four).
- `samples/commented.yaml` (new, fake values only). It has a header comment, comments above
  tasks, end-of-line comments, blank lines between tasks, a `|` block scalar, a `>` folded scalar,
  single- and double-quoted strings, a `${ ... }` expression, flow mappings and sequences, and
  `do`, `call`, `set`, `if`, `switch`, `then`, `for`, `try`/`catch`/`retry`, `wait`.

Commands (from the repo root):

```
cd spikes/visual-editor/roundtrip
cargo run                       # probe + the matrix, five candidates
cargo run --features engine     # same, and parse every saved file with the real engine too
cargo run -- --diff <candidate-substring> <case> <file>   # unified diff of one cell
cargo run -- --probe            # only the serde-saphyr Commented/Spanned probe
cargo fmt --check
```

The `engine` feature adds a path dependency on `crates/workcell-engine` (spike depends on crates,
never the reverse). It is optional because it pulls the whole engine build and grows the spike's
`Cargo.lock`. Results with and without it are identical, so every saved file is also accepted by
`workcell_engine::parse_workflow`.

Toolchain: cargo/rustc 1.100.1 on Windows 11. Versions that resolved (from `Cargo.lock`):

| Crate | Version | Note |
| --- | --- | --- |
| serde-saphyr | 3.1.0 (pinned `=3.1.0`) | default features (`comments` on), uses granit-parser 3.1.1 |
| yaml-edit | 0.3.6 | rowan 0.16.1 lossless tree |
| nondestructive | 0.2.2 | `yaml` module |
| saphyr-parser | 0.4.1 | event stream with markers |
| yamlpatch / yamlpath | 1.33.1 | tree-sitter 0.27.3, tree-sitter-yaml 0.7.2 (C) |
| yaml_serde | 0.10.7 | needed to build `yamlpatch` values; pulls libyaml-rs 0.3.0 |
| serde_json 1.0.157 (`preserve_order`), similar 3.3.0 | | test harness only |

All five candidates built on this Windows host. `yamlpatch` compiled its C grammar without
trouble (the `cc` crate found the MSVC compiler). No candidate failed to build.

## How a result is decided (measured)

For every candidate, file and case the harness saves the document and then:

1. Re-parses the saved text with serde-saphyr and compares it with the expected edited data
   (computed on plain data, not text). A mismatch is `corrupt`. A parse error is `corrupt`.
2. Parses the original with `saphyr-parser` to know which lines an edit may touch, then takes a
   line diff (patience). Changes outside those lines, dropped, duplicated or re-attached
   comments, changed quote or block style of the edited scalar, changed key order and a wrong
   indent for an inserted task make a result `lossy`.
3. `identical` (identity only), `minimal-diff` (only the expected lines changed, comments stayed
   attached to the right task), `unsupported` (no API for the edit), `error` (the library
   failed; none seen).

Cases: `a` identity, `b` edit one scalar, `b2` edit the block-scalar prompt (commented only),
`b3` edit a single-quoted scalar (commented only), `c` rename a task key, `d` insert a task
mid-list, `e` remove a task, `f` swap two adjacent tasks, `g` edit inside a `for`/`try`/nested
`do` body (files that have one). For `commented.yaml` the removed task has a comment above and a
trailing comment; the swapped tasks each have their own comment above.

Targets avoid tasks that other tasks name in `then` (the engine rejects dangling targets).

## Matrix

Cells are in file order: dataflow, full, minimal, nested, commented. I = identical,
M = minimal-diff, L = lossy, C = corrupt, U = unsupported, `-` = no such target in that file.

| Case | serde-saphyr (Value) | yaml-edit | nondestructive | saphyr-parser splice | yamlpatch |
| --- | --- | --- | --- | --- | --- |
| a identity | L L L L L | I I I I I | I I I I I | I I I I I | I I I I I |
| b scalar | L L L L L | M M L M M | M M L M M | M M M M M | M M L C M |
| b2 block scalar | - - - - L | - - - - M | - - - - L | - - - - M | - - - - M |
| b3 quoted scalar | - - - - L | - - - - L | - - - - L | - - - - M | - - - - L |
| c rename | L L L L L | M M M M M | M M L L L | M M M M M | U U U U U |
| d insert mid-list | L L L L L | M M M M L | M M M M M | M M M M M | M M M M C |
| e remove | L L L L L | M M M M L | M M M M L | M M M M M | M M M M L |
| f swap | L L L L L | M M M M L | M M M M L | M M M M M | U U U U U |
| g nested body | - L - L L | - M - M M | - M - M M | - M - M M | - C - C C |
| totals (35 runs) | 0 ok, 35 L | 30 ok, 5 L | 27 ok, 8 L | 35 ok | 17 ok, 3 L, 5 C, 10 U |

"ok" is identical or minimal-diff. The harness prints the reason for every non-ok cell; the most
telling ones are below.

Notes on the table:

- yamlpatch `d` is `M` on the four comment-free fixtures only because it appended: it has no
  mid-list insert, so the harness judged its append against the append it really did.
- nondestructive `c` and `f` have no API. The harness emulated them (remove, then rebuild the
  entry from plain data). The `M` cells there are emulations on files without comments.
- `L` for `b`/`b3` on yaml-edit, nondestructive and yamlpatch means the edited scalar lost its
  quote style (`"..."` or `'...'` became plain). Small, but it is a change nobody asked for.

## Telling excerpts

serde-saphyr control, identity on `commented.yaml`. All 15 comments are gone, the `>` folded
scalar became `|` with the lines joined, quotes changed (`"1.0.0"` for `1.0.0`), flow mappings
were expanded and list indentation changed (the list sits at column 0):

```
-# Example workflow used by the round-trip spike.
-# It has comments in every position an editor must keep.
 document:
-  dsl: 1.0.0
-  namespace: example   # fake namespace
-  name: 'commented-sample'
-  version: 0.1.0
-  title: "Commented sample"
-  summary: >
-    A folded scalar that
-    spans two lines.
+  dsl: "1.0.0"
+  namespace: example
+  name: commented-sample
+  version: "0.1.0"
+  title: Commented sample
+  summary: |
+    A folded scalar that spans two lines.
```

yaml-edit, swap of `remember` and `each-file` (each has its own comment above). The text is a
valid document, but both comments stay where they were, so each now sits above the wrong task,
and the moved task is re-indented by two columns:

```
   # Compute a value.
+  - each-file:
+        for:
+          each: file
...
   - remember:
...
   # Loop over files.
-  - each-file:
-      for:
```

yamlpatch, `Replace` of one scalar inside a flow mapping. The whole mapping was replaced (data
loss, caught by the re-parse check). The same happened for the `for`/`try` body in `full.yaml`:

```
-      with: { agent: a, prompt: p, cwd: /work }
+      with: { agent: changed }
```

yamlpatch `Append` when the file ends with a comment glues the comment to the new value
(`count: 2# End of file comment.`), which turns the number into a string. The same sample works
in the other four fixtures, which have no trailing comment.

nondestructive, emulated swap on `commented.yaml`: the rebuilt entry loses its comments and the
end-of-line comment `# inner trailing` ends up on the wrong task (see `--diff nondestructive f
commented.yaml`).

The same swap with span splicing moves each task together with the comment lines above it:

```
-  # Compute a value.
-  - remember:
-  ...
   # Loop over files.
   - each-file:
   ...
+  # Compute a value.
+  - remember:
```

## serde-saphyr `comments` feature, `Commented<T>` and `Spanned<T>` (measured, `--probe`)

- `Commented<T>` is a typed wrapper: it needs a Rust struct with a field per key. It cannot hold
  comments for an arbitrary `Value` tree, so it does not help a generic editor.
- It merges the comment above a key and the end-of-line comment into one string
  (`"lead comment\ntrailing on name"`) and writes it back as one end-of-line comment
  (`name: foo # lead comment trailing on name`). A key with no comment gives `""`. Per its docs
  it writes no comments inside flow collections (not measured).
- `Spanned<T>` is also typed. It gives the span of the value only, not the key and not the
  comment. Spans are not line/column only: `Span` has a character `offset` and `len`, and, when
  the input is a `&str`, also a `byte_offset` and `byte_len`. `Location::line()` and
  `column()` are 1-based. In the probe `name: foo` at line 2 gave line 2, column 7, byte offset 21,
  byte length 3.
- `serde_saphyr::granit_parser` is re-exported, so the repo's own parser stack already exposes a
  marker/event API. Whether it gives the same spans as `saphyr-parser` was not measured.

## API gaps hit

- serde-saphyr (Value): no gap to edit, but the format is rebuilt, so everything not in the data
  model is gone (comments, quoting, flow style, folded vs literal, blank lines, indentation).
- yaml-edit: no move or reorder for sequence items (the harness used `remove` then `insert`,
  which also re-indents the moved node). `Mapping::set` writes the new scalar plain and drops the
  old quote style. Comment lines above a task belong to the previous item's trailing trivia:
  inserting puts the new task between the comment and its task, removing leaves the comment
  behind, and moving does not carry it.
- nondestructive: no rename-key, no move, no way to copy a subtree. `set_string` replaces the
  scalar style (block scalar became a double-quoted string). Removing a task leaves the comment
  above it behind. The crate's README says the project is incomplete.
- saphyr-parser splice (my code, about 150 lines plus a 50-line emitter and the span tree):
  there is no library to lean on. It handles block lists only, does not write into empty lists,
  and needs its own emitter for new entries (mid-list insert puts the new task after the blank
  line, so there is no blank line after it). Not handled: anchors, aliases, tags, several
  documents, CRLF files (all four fixtures and the sample are LF), non-ASCII text.
- yamlpatch: no rename, no reorder, no insert at an index (only `Append`), `Replace` inside a flow
  mapping rewrites the whole mapping, `Remove` also drops the comment above the next task, and
  `Append` mishandles a trailing comment. It also needs `yaml_serde` values.

## Unsafe code and C

Counted with a crude grep for `unsafe` in each crate's `src/` (measured, not audited):

- yamlpatch: needs a C compiler (tree-sitter 0.27.3 and the tree-sitter-yaml 0.7.2 C grammar,
  built by the `cc` crate). Its own source has no `unsafe`. It also pulls `yaml_serde` ->
  `libyaml-rs`, which has hundreds of `unsafe` lines.
- yaml-edit: one `unsafe` (a `transmute` of a `u16` to `SyntaxKind`) in its own code, plus
  `rowan` (about 55 `unsafe` lines), which it depends on.
- nondestructive, saphyr-parser: no `unsafe` found.
- serde-saphyr: no `unsafe` code found; it forbids it in its source.

Wasm (inferred, not built): `saphyr-parser`, `yaml-edit` and `nondestructive` are plain Rust and
should build for wasm. `yamlpatch` cannot, because of the C grammar. That is why it is a fidelity
benchmark only here.

## Conclusion

Measured: only span splicing kept every case minimal and comment-correct on all five files, and
yaml-edit was the only library that was close. Inferred: the results on real user files will
follow the same pattern, but the real fixtures have no comments, so the stress file carries the
comment evidence (one file, so treat the comment findings as indicative).

Ranking for the editor:

1. Span splicing. Parse with an event parser that gives spans, edit plain data in the UI, and
   write each change as a text splice at the span of the thing that changed. Every edit then
   changes only its own lines by construction, and a re-parse check guards against a bad splice.
   Cost: the project owns the splice code and a small emitter for new tasks, and must say which
   YAML features it supports. Because `serde_saphyr::granit_parser` is re-exported, the splice
   layer may be built on the parser the repo already ships instead of adding `saphyr-parser`
   (inferred; check before choosing).
2. Fallback: yaml-edit. Identity is byte-exact and scalar edits, renames and nested edits are
   minimal. Wrap it so the editor owns comment attachment: move a task's leading comment lines
   with it on insert, remove and reorder, and fix indentation after a move. Do not use its
   quote-dropping `set` for scalars that were quoted.
3. nondestructive: byte-exact identity and a clean insert, but no rename or move, so the editor
   would emulate them and lose comments inside the moved entry. Not recommended.
4. yamlpatch: benchmark only. It corrupted data in flow mappings and at end of file, and has no
   rename, reorder or index insert.
5. serde-saphyr to `Value` and back: a control. It loses everything and is only good for the
   "does the edited data still parse and equal what we meant" check.

Whichever route is chosen, keep the re-parse check (parse the saved text and compare with the
intended data, plus the engine parser) on every save. It caught the yamlpatch corruptions that
looked fine as text.

## Not done

- Anchors, aliases, tags, several documents, CRLF, tabs, non-ASCII, very large files.
- No timing measurements.
- Only one edit per run. Several edits in a row were not tried.
