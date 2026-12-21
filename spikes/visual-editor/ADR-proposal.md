# NNNN. Visual workflow editor: a visual canvas over the workflow YAML

- Status: Proposed
- Date: 2026-12-21

<!-- Status: Proposed, Accepted, Superseded by ADR-NNNN, or Rejected. -->

This is the proposal from the [visual-editor spike](README.md). It has no number yet. The number
is assigned when it moves into the ADR log.

## Context

The owner wants a visual editor in the spirit of Node-RED or Blueprints. It should use
Workcell's workflow vocabulary and YAML, create workflows, load and save YAML, and run the
engine's checks. [ADR-0008](../../docs/adr/0008-workflow-format-serverless-workflow-subset.md)
already says a visual editor may come later as a view over the same YAML, and that the YAML stays
the source of truth. The spike asked whether such an editor fits the accepted ADRs. The evidence:

- The language is structured. Tasks live in lists and containers, `then` jumps are forward-only
  and stay in the same list, and data flow is jq over `$input`, `$context` and step results, not
  wires between ports. See [README section 3](README.md#3-mapping-constructs-to-boxes-ports-and-wires),
  [ADR-0027](../../docs/adr/0027-conditional-control-flow.md) and
  [ADR-0028](../../docs/adr/0028-loops-error-handling-and-waits.md).
- The upstream editor is read-only for the diagram, validates only against the full upstream
  schema with no way to inject a subset, and (inferred from its code, not run) loses comments on
  write-back. See [README section 1](README.md#1-prior-art).
- The engine crate does not build for `wasm32-unknown-unknown`. Its `model`, `error`, `expr` and
  `parse` modules do, unchanged, and the one static check in the runtime file moves with a small
  error-type change. The copied core passed 92 host tests. See
  [check-core/RESULTS.md](check-core/RESULTS.md) and
  [README section 6](README.md#6-checks-in-the-editor).
- Only YAML syntax errors carry a line and column. Every other diagnostic carries a task path
  only, because the parser reads YAML into a `serde_json::Value`. See
  [check-core/RESULTS.md](check-core/RESULTS.md), section "Location info".
- Parse-and-rewrite destroys comments and formatting. Across 35 runs, plain serde-saphyr to
  `Value` and back was lossy in all 35. Span splicing was identical or minimal-diff in all 35.
  See [roundtrip/RESULTS.md](roundtrip/RESULTS.md).

## Decision

We will build a visual canvas editor over the workflow YAML. The rules:

1. The workflow YAML text stays the single source of truth, and the engine runs it directly. The
   editor is a fully visual canvas: boxes, container boxes for loops and try/catch, wires, pan,
   zoom and free placement of boxes. Its wiring is constrained by the workflow format. Wires
   between neighbours are derived from list order. Explicit wires exist only for `then` and
   switch cases, and they are control flow only. The format cannot store an unconnected box, a
   jump to an earlier task in the list or a data wire, and jumps stay inside their list, so the
   editor refuses those. Order comes from the wires and the list, not from where a box sits.
   Changing the order is an explicit move action. Dragging a neighbour wire to another box is one
   gesture for it. The editor rewrites the list in the YAML and the wires are derived again. No
   wire is stored.
2. We make no change to the workflow format
   ([ADR-0008](../../docs/adr/0008-workflow-format-serverless-workflow-subset.md)).
   Layout is never stored in the YAML. Hand-placed box positions live in a sidecar file next to
   the workflow, together with collapsed state, pan and zoom. Opening a YAML file with no sidecar
   gives an automatic drawing derived from order and nesting. The user can then rearrange, and
   the positions are saved to the sidecar. A box with no stored position is placed
   automatically. Position is cosmetic and never changes the workflow. Sidecar entries are keyed
   by a name-based task address, not by engine step paths, which contain list indexes. Stale
   entries are ignored on load and pruned on save. A rename, a move into another container or a
   wrap changes the key of that task and of everything inside it. The editor rewrites those
   entries when it makes the change. The same change made by hand in the YAML loses the placement
   of the affected boxes, which fall back to automatic. A missing or broken sidecar is never an
   error. The engine never reads the sidecar. The
   reason: the parser rejects `metadata` and unknown keys, and coordinates in the YAML would
   widen the subset and put every drag into a reviewed diff.
3. Parse, model, expression checking and static validation move to a new library crate without
   runtime dependencies (working name `workcell-workflow`). `workcell-engine` depends on it and
   re-exports its public items, so downstream crates need no import changes. The editor links it
   directly. Diagnostics gain a source span and a name-stable task address. The reason: one set
   of checks serves the engine and the editor. The engine's step paths contain list indexes and
   pass numbers, so they cannot be layout keys, and they must stay identical because the event
   log stores them.
4. The editor saves by splicing edits into the original text at the changed span. Before it
   writes, it re-parses the result and compares it with the intended data. A mismatch refuses the
   save. There is no typed parse-and-rewrite. The reason: splicing kept comments, quoting, key
   order and blank lines in every measured case, and the re-parse check caught corruptions that
   looked fine as text.
5. The editor is its own binary crate, in Rust, per the language rule in
   [AGENTS.md](../../AGENTS.md), so the `workcell` container binary does not pull in GUI
   dependencies. GPUI is the toolkit, decided here by the owner on 2026-12-21: Apache-2.0, and
   native on Windows, macOS and Linux. The canvas is written in this project, because no Rust
   toolkit ships nested container nodes. egui stays the fallback if the GPUI canvas prototype
   hits a wall. A browser build is not a goal.
6. Work is staged by what each stage delivers:
   0. the crate split;
   1. source spans in diagnostics, and the text layer that splices edits;
   2. a GPUI canvas prototype: one `for` container holding an agent box with a multi-line prompt
      field, with pan, zoom and free placement. It proves the canvas, not the toolkit choice;
   3. a read-only viewer that draws a workflow and shows live checks. Sidecar reading and
      writing first appears here: the viewer loads stored positions and saves positions and view
      state;
   4. property edits through the text layer: prompt, agent, durations and expressions;
   5. structural edits (insert, move, remove, wrap in a container, `then` and switch wires, and
      a new workflow from scratch), including saving positions to the sidecar for new boxes and
      keeping entries in step when tasks are renamed or removed. Moving, wrapping or renaming a
      container changes the keys of the tasks inside it, so the editor rewrites those entries
      too. The same changes made by hand in the YAML lose the placement of the affected boxes,
      which fall back to automatic;
   6. later and optional: a run-status overlay.

## Alternatives considered

- Embed or fork the upstream editor. It is TypeScript, which breaks the language rule while a
  Rust route exists. It validates against the full upstream schema with no subset injection.
  Its write-back (js-yaml `load` and `dump`) loses comments, as inferred from the code. Its
  diagram is read-only. Embedding it read-only is the cheapest way to merely view a workflow, but
  it is not an editor.
- Tauri 2 plus React Flow. It is the only option with nested nodes built in. It needs a
  TypeScript canvas and two toolchains, while a Rust route exists.
- egui with egui-snarl. egui-snarl has no nodes inside nodes (its issue #35 was closed without a
  change). egui itself stays as the fallback toolkit, with an own container canvas, if the GPUI
  canvas prototype hits a wall. It is more mature, but has weaker text input.
- A free-form node graph with back-wires for loops. It cannot be saved: every task sits in a
  list reached by fall-through, `then` jumps cannot go to an earlier task or cross containers, and loops
  are containers, not back-edges. Free placement of boxes is kept. Free wiring is not.
- Layout in the YAML through `metadata`. It is legal upstream, but Workcell's parser rejects it,
  so the subset would widen. It also puts coordinates in reviewed files.
- Automatic placement only. Nothing is stored and hand edits cannot break the picture, but the
  owner rejected it as not free enough.
- An editor project file that wraps the YAML and holds extra visual-only content, such as
  unconnected draft boxes. Rejected because the engine could not run it directly, and two
  representations would have to be kept in step.
- A typed serde round trip, or an off-the-shelf lossless crate on its own. Measured over 35
  runs: serde-saphyr to `Value` and back was lossy in all 35 and lost all 15 comments of the
  stress file. yaml-edit was fine in 30 and lossy in 5. nondestructive was fine in 27 and lossy
  in 8. yamlpatch was fine in 17, lossy in 3, corrupt in 5 and unsupported in 10. Span splicing
  was fine in all 35. yaml-edit stays a fallback behind a wrapper that owns comment attachment.
  See [roundtrip/RESULTS.md](roundtrip/RESULTS.md).
- Call the control plane's REST API for checks instead of linking the crate. This was reasoned
  about, not measured. It needs a running server, so there would be no offline editing, and the
  editor could not give live feedback while a file is open without one.

## Consequences

Good:

- Hand-edited and editor-edited YAML stay interchangeable and reviewable. An edit changes only
  its own lines.
- The engine and the editor share one set of checks.
- No accepted ADR is superseded. ADR-0008 holds as written.

Costs:

- A crate split in `crates/`. The `model`, `parse` and `expr` unit tests move with their modules,
  and so do their fixtures (or the fixture paths change).
- A hand-built canvas, because no Rust toolkit ships nested container nodes.
- A rename made by hand in the YAML loses that box's placement, which falls back to automatic.
- The picture and the order can look different. A later task can be drawn above an earlier one.
  The wires and the list tell the truth, not the position.
- GPUI is pre-1.0 with breaking releases. We pin the version and upgrades cost work.
- New GUI dependencies outside those named in
  [ADR-0006](../../docs/adr/0006-implementation-language-rust.md).
- The project owns the splice code and a small emitter for new tasks, and must say which YAML
  features it supports.

Limits:

- No data wires. Data flow is jq expressions.
- Loops are containers, not back-wires.
- Boxes are placed freely, but wiring is less free than in Node-RED or Blueprints. It is closer
  to Step Functions Workflow Studio in what it lets you connect.

Open risks:

- The splice layer is unproven on CRLF files, anchors, aliases, tags, several documents and
  non-ASCII text. The spike's splice code handles block lists only.
- No GUI code was built in the spike, GPUI included. The toolkit facts rest on documentation,
  and the stage 2 prototype is the first test of the canvas.
- Whether `fork` and `listen` ("not executable yet") show as warnings or errors, and whether
  `expr::evaluate` belongs in the shared crate, are open.

Follow-ups:

- A later ADR for the crate split. The toolkit is decided here, so it needs no separate ADR.
- [docs/architecture.md](../../docs/architecture.md) and [docs/roadmap.md](../../docs/roadmap.md)
  are updated by the room that implements the first stage.
