# Spike: a visual workflow editor for Workcell

This spike is a research note. It asks whether a visual workflow editor fits Workcell's ADRs and
what building one would take. It builds no editor. It reads prior art, compares technology
options against the language rule in [AGENTS.md](../../AGENTS.md), maps the accepted workflow
subset onto boxes and wires, decides where layout lives, and (in `check-core/`) tests
whether the parse and static checks can run outside the engine runtime.

- Base commit: `8451e78` (ADR-0028 accepted).
- Date: 2026-12-21. Every external fact below was checked that day unless marked "unverified".
- Starting point: [ADR-0008](../../docs/adr/0008-workflow-format-serverless-workflow-subset.md)
  says "A visual editor may come later as a view over the same YAML. The YAML stays the source
  of truth."

Answer in short: a visual editor fits the accepted ADRs if it is a visual canvas editor whose
source of truth is the workflow YAML, and whose wiring is constrained by the workflow format.
Section 7 gives the verdict and a staged plan. Nothing here is built.

Decisions by the owner (2026-12-21):

- Canvas: a fully visual canvas with free placement of boxes. The wiring is constrained by the
  workflow format, and the YAML holds no layout.
- Toolkit: GPUI, committed now. egui is the fallback if the GPUI canvas prototype hits a wall.
- Layout: hand-placed positions and view state live in a sidecar file beside the workflow. A
  workflow with no sidecar is drawn automatically.
- Browser build: not a goal.

Files in this spike:

- `README.md`: this note.
- [ADR-0029](../../docs/adr/0029-visual-workflow-editor.md): the accepted ADR that records
  what the spike found. It is now ADR-0029 in the log.
- [constructs-to-boxes.html](constructs-to-boxes.html): an illustration of how constructs become
  boxes, containers and wires. Open it in a browser.
- [check-core/](check-core/RESULTS.md): the experiment on running parse and static checks outside
  the engine runtime.
- [roundtrip/](roundtrip/RESULTS.md): the experiment on editing a YAML file without losing
  comments and formatting.

## 1. Prior art

### Serverless Workflow tooling

- The spec project was renamed "Open Workflow". The
  [serverlessworkflow GitHub organisation](https://github.com/serverlessworkflow) says
  "Serverless Workflow has been renamed to Open Workflow and moved to a new GitHub organization"
  and that it "remains under the CNCF". serverlessworkflow.io redirects to
  <https://open-workflow-specification.org/>. The latest spec release is v1.1.0 (2026-11-12),
  <https://github.com/open-workflow-specification/specification>. Its examples use dsl `1.0.3`.
- Upstream editor: <https://github.com/open-workflow-specification/editor>, Apache-2.0. The npm
  packages `@openworkflowspec/*` are at v2.0.0 (2026-12-18): diagram-editor, text-editor,
  dual-editor, language-service and core. It is TypeScript with React 19, `@xyflow/react` and
  elkjs auto-layout. A hosted demo is at `open-workflow-specification.github.io/editor/latest/`.
- Its design record,
  <https://github.com/open-workflow-specification/editor/blob/main/adr/adr-shared-workflow-editor-post-mvp.md>
  (status Proposed), says "The text (YAML/JSON) is the source of truth." and that it is "not
  planning free-form drag-and-drop canvas editing". Structural edits go through an explicit
  add-node button. The milestones are side-by-side text and diagram, then edit a node, then
  build and wire. Today "The diagram is always read only for now" (dual-editor README). The
  component props are `content`, `isReadOnly`, `locale`, `colorMode`, `onContentChange` and
  `parseErrorDisplay`.
- How it draws, from
  [`graph-builder.ts`](https://github.com/open-workflow-specification/sdk-typescript/blob/main/src/lib/graph-builder.ts)
  (`buildGraph`, `buildFlatGraph`):
  - `do`, `for` and `try`/`catch` become container subgraphs with their own entry and exit
    nodes. `try` and `catch` sit in one try-catch container.
  - `switch` is one node with one labelled edge per case, routed to the case's `then`, plus the
    normal next-task edge when there is no default.
  - `if` is a label on the incoming edge plus an unlabelled skip edge to the next task.
  - `then: <task>` is a direct edge. `then: exit` goes to the enclosing container's exit node.
    `then: end` goes to the root end node.
  - Node IDs are JSON-pointer-like paths such as `/do/getPet`.
- It stores no layout. Every node starts at x 0, y 0 and elkjs lays out each time. elkjs is
  "EPL-2.0 OR GPL-3.0-or-later" (npm) and `@xyflow/react` is MIT.
- Write-back loses comments. It parses with js-yaml `load` and serialises with js-yaml `dump`
  options. This is inferred from the code path; no round trip was run.
- Validation is the full upstream JSON schema through Ajv. There is no prop to inject a
  validator, a schema or a task palette. A strict subset needs a patch or a fork.
- A custom call such as `call: agent-session:1.0.0@default` should draw as a generic call node.
  That is read from `buildCallTaskNode`; it was not rendered, so it is unverified.
- sdk-rust, <https://github.com/open-workflow-specification/sdk-rust>: DSL 1.0 alpha models,
  builders and YAML/JSON IO, no graph code. Latest release v1.0.0-alpha6.3 (2025-01-27), last
  commit 2025-12-12. Not a base.
- VS Code extension,
  <https://github.com/open-workflow-specification/vscode-extension>: a view-only preview on the
  older diagram service, release v2.0.0 of 2024-03-26.
- Apache KIE / SonataFlow editor: DSL 0.8 only ("SonataFlow implements version 0.8",
  <https://kie.incubator.apache.org/docs/10.2.x/sonataflow/serverlessworkflow/main/core/cncf-serverless-workflow-specification-support.html>).
  It is a code editor with a diagram visualiser that follows the text, Java/GWT plus
  TypeScript, Apache-2.0. A lesson only.
- Synapse, <https://github.com/serverlessworkflow/synapse>: a C# runtime with a Blazor
  dashboard. Whether it has a diagram view is unverified. Lemline,
  <https://github.com/lemline/lemline>: a runtime only, BSL 1.1, so no code reuse.

Verdict on the upstream editor:

- Reuse as is: no. Validation cannot be restricted, write-back destroys comments, the diagram is
  read-only, and the host is JavaScript.
- Embedding it read-only is possible, but only in a JS host.
- The graph model is worth copying into Rust: containers with entry and exit, `if` skip edges,
  case-labelled switch edges, pointer IDs.
- Upstream also plans no free-form wiring on its canvas. Our editor differs in one way: boxes
  can be placed freely, with positions kept apart from the YAML (section 4).

### Node-graph editors

| Tool | Control flow | Nested constructs | Layout storage | Source |
|------|--------------|-------------------|----------------|--------|
| Node-RED | Wires from numbered output ports | Subflows are reusable definitions; group nodes and loops as back-wires are unverified | In the semantic file: each node holds `id`, `type`, `x`, `y`, `z` (flow or subflow id) and `wires` | <https://nodered.org/docs/api/admin/types> |
| n8n | Connections map keyed by node name | Mostly a flat graph | In the semantic file: `position: [number, number]` inside each node, one JSON | <https://raw.githubusercontent.com/n8n-io/n8n/master/packages/workflow/src/interfaces.ts> |
| ComfyUI | The separate API format is a flat map of node id to `class_type` and `inputs` | Groups as bounding boxes | UI JSON holds `nodes[].pos`, `size`, `flags.collapsed`; the API format drops positions | <https://docs.comfy.org/specs/workflow_json>, <https://docs.comfy.org/development/api-development/workflow-api-format> |
| Unreal Blueprints | White exec pins for control flow, coloured data pins for values | Not checked | Inside the binary asset. Unverified: from general knowledge, the Epic docs were not readable | none |
| BPMN 2.0 | Not checked | Not checked | Same XML, separate `bpmndi:BPMNDiagram` section; `BPMNShape bpmnElement="..."` points at the semantic element by id and holds `dc:Bounds` | <https://raw.githubusercontent.com/bpmn-io/bpmn-js-examples/main/modeler/resources/newDiagram.bpmn> |
| AWS Step Functions Workflow Studio | Rebuilt from the ASL definition ("the visualization is automatically updated") | Not checked | None mentioned. That is an absence in the docs, not a stated fact | <https://docs.aws.amazon.com/step-functions/latest/dg/workflow-studio.html> |
| Airflow graph view, GitHub Actions graph | Derived from the definition | Not checked | Nothing stored | <https://airflow.apache.org/docs/apache-airflow/stable/ui.html>, <https://docs.github.com/en/actions/monitoring-and-troubleshooting-workflows/monitoring-workflows/using-the-visualization-graph> |
| Structurizr | Not a flow tool | Not applicable | The DSL holds no positions. `workspace.json` adds "diagram layout information from the diagram editor" and "is not designed to be edited by hand". The DSL docs warn "you will likely lose manual layout information" when elements change. The exact merge rule for renamed elements is unverified | <https://docs.structurizr.com/workspaces/file-types>, <https://docs.structurizr.com/dsl/language> |

Node-RED group nodes and loops-as-back-wires are unverified. n8n and ComfyUI facts are from the
sources in the table. Not researched: Argo Workflows UI and Azure Logic Apps designer.

Lessons:

- Canvas-first tools put positions in the semantic file and are not meant for hand editing.
- Text-first tools derive the picture.
- The two tools with a text source and stored layout (BPMN and Structurizr) keep layout apart
  from semantics and key it by element id.

## 2. Technology options against the language rule

[AGENTS.md](../../AGENTS.md), section Languages:

> - Rust for everything: the product, tests, tools, stub and fake servers, and spike code.
> - Any other language only when a library the work needs exists only in that language. State
>   the reason in the README or the commit message.

The owner's stated preference was full Rust on GPUI. On 2026-12-21 the owner decided to commit
to GPUI now.

| Option | Version, date | Licence | Platforms | Node graph and nesting | Rule fit | Main risk | Source |
|--------|---------------|---------|-----------|------------------------|----------|-----------|--------|
| GPUI | `gpui` 0.3.0 (2026-12-09), 8 crates.io versions | Apache-2.0 | macOS, Windows, Linux, FreeBSD, browser via WebAssembly; iOS experimental | None built in | Rust | Pre-1.0 API with breaking releases | <https://github.com/zed-industries/gpui>, <https://crates.io/crates/gpui>, <https://gpui.rs/docs/> |
| gpui-kit (formerly gpui-component) | 1.1.0 (2026-12-21; 1.0.0 was 2026-12-14) | Apache-2.0 | As GPUI; pins `gpui = "=0.3.0"` | UI kit, no graph. README claims a code editor with Tree-sitter highlighting and wasm32 support; not built here | Rust | Weeks old | <https://github.com/longbridge/gpui-kit> |
| gpui-node-graph | git only, last push 2026-12-16 | Apache-2.0 (LICENSE file) | Depends on `gpui =0.3.0` | Pan, zoom, wires, dynamic ports, text controls; groups are visual membership only, no container node with a nested body | Rust | 2 stars, unproven; reference or fork base | <https://github.com/ignition-is-go/gpui-node-graph> |
| egui/eframe | 0.38.1 (2026-12-15) | MIT OR Apache-2.0 | Native and web | See egui-snarl below | Rust | Weaker text input | <https://crates.io/crates/egui> |
| egui-snarl | 0.13.0 (2026-11-26) | MIT OR Apache-2.0 | egui | Nodes, pins, wires, pan, zoom. Nodes inside nodes are not supported: issue #35 was closed without a change; the suggested workaround is opening the sub-graph in a separate view | Rust | No nesting | <https://github.com/zakarumych/egui-snarl>, <https://github.com/zakarumych/egui-snarl/issues/35> |
| Tauri 2 plus React Flow (xyflow) | xyflow repo | MIT | Not checked | Nested nodes built in through `parentId` and `extent: 'parent'`; no paid feature needed | Breaks the rule: a TypeScript canvas, two toolchains | Two toolchains | <https://github.com/xyflow/xyflow>, <https://reactflow.dev/learn/layouting/sub-flows>, <https://reactflow.dev/pro> |

Details on GPUI. Its README says: "GPUI is pre-1.0 and evolves actively alongside Zed and
Delta, so releases can include breaking API changes." It "runs natively on macOS, Windows,
Linux, and FreeBSD, and in the browser via WebAssembly. iOS support is experimental." Renderers
are Metal, DirectX 11 and wgpu. For the web
([docs](https://gpui.rs/docs/platforms/web/)) it needs WebGPU or WebGL2. The default
multithreaded build needs nightly Rust and cross-origin isolation headers. A single-threaded
mode works on stable. The `gpui` crate is published by Zed staff from the standalone repo.

Other Rust or Rust-adjacent libraries:

- egui_node_graph2 0.7.0 (2024-11-03) is slow-moving
  (<https://crates.io/crates/egui_node_graph2>). egui_graphs is a visualiser without ports
  (<https://crates.io/crates/egui_graphs>).
- iced 0.14.0 (2025-12-07, <https://crates.io/crates/iced>) has only a small node editor off
  crates.io, <https://github.com/mkmarek/iced-node-editor>.
- Makepad (<https://crates.io/crates/makepad-widgets>), Dioxus
  (<https://crates.io/crates/dioxus>), Leptos (<https://crates.io/crates/leptos>) and Yew
  (<https://crates.io/crates/yew>): no node-graph library was found. Slint 1.19.1 is GPL-3.0 or
  commercial terms (<https://crates.io/crates/slint>).
- Rete.js (MIT, <https://github.com/retejs/rete>) and litegraph.js (MIT,
  <https://github.com/Comfy-Org/litegraph.js>) are the same trade as React Flow. elkjs is
  EPL-2.0 OR GPL-3.0-or-later (<https://github.com/kieler/elkjs>).
- Rust auto-layout: rust-sugiyama 0.4.0 (2025-09-21, MIT,
  <https://crates.io/crates/rust-sugiyama>) does layered layout for flat graphs. layout-rs 0.1.3
  (2025-04-24, <https://crates.io/crates/layout-rs>) is stale.

Analysis. These are this spike's judgments.

- No Rust option ships nested container nodes. React Flow is the only one that does. But
  section 3 shows that Workcell's language does not need a free-form node graph. Its wiring is
  constrained: nested sequences, derived wires and forward jumps. That is much less than a
  general node-graph library. So the missing library matters less than it first looks, and the
  "library exists only in another language" exception is hard to claim.
- Chosen by the owner: full Rust on GPUI, with gpui-kit for inputs and an own canvas with
  nested containers, reading gpui-node-graph for pan, zoom and wire drawing. It meets the
  language rule. The costs, stated plainly: a pre-1.0 API with breaking releases (pin `=0.3.0`
  and expect upgrade work), a hand-built canvas, an ecosystem that is weeks old at these
  versions, and nothing here was built or run in this spike.
- Fallback: egui/eframe with an own container canvas, if the GPUI canvas prototype hits a wall.
  egui-snarl does not fit because of nesting. egui is more mature, but has weaker text input.
- Not recommended: Tauri plus React Flow, or embedding the upstream editor. They have the best
  nested-node support, but they break the language rule while a Rust route exists. Embedding the
  upstream viewer read-only is the cheapest way to merely see a workflow, if the owner ever
  wants that trade.
- Prove the canvas with one small GPUI prototype: one `for` container holding an agent box with a
  multi-line prompt field, with pan, zoom and free placement. It tests the canvas, not the
  toolkit choice. That is stage 2 in section 7.
- The editor should be its own binary crate, so the `workcell` container binary does not pull in
  GUI dependencies. `unsafe_code = "forbid"` covers our code, not dependencies. Clippy pedantic
  applies to the editor crate like any other.

## 3. Mapping constructs to boxes, ports and wires

The accepted subset on `8451e78`, from the code. `crates/workcell-engine/src/parse.rs` accepts
document, `do`, `call` of `agent-session` with `with` (agent, prompt, cwd, session, permissions,
result), `set`, `if`, `switch`, `then`, `for` (each, in, at, while), `try`/`catch`/`retry`,
`wait`, `listen`, `fork`, and `input`/`output`/`export`. The engine refuses `fork` and `listen`
at run start (`EngineError::NotExecutableYet`, `crates/workcell-engine/src/engine.rs`). A `then`
target must be in the same list and later than the jumping task
([ADR-0027](../../docs/adr/0027-conditional-control-flow.md) section 2, enforced by
`check_target` in `engine.rs`). Everything else is rejected, including `metadata`
(`EXCLUDED_TASK_KEYS` in `parse.rs:29`, and the document-level list at `parse.rs:216`).

Fit column: clean, workable or fights. A picture of the same mapping is in
[constructs-to-boxes.html](constructs-to-boxes.html); open it in a browser. The table is
authoritative.

| Construct | Drawn as | Ports and wires | Fit |
|-----------|----------|-----------------|-----|
| Document header | Properties panel of the canvas; Start and End nodes | None | Clean |
| Top-level and nested `do` | A sequence, drawn top to bottom by default. A nested `do` is a collapsible container | The wire between neighbours is derived from list order, not stored | Clean |
| `call: agent-session` | The main leaf box: agent, cwd and result as fields, prompt as a multi-line text field, permissions as a small table | Next-task wire only | Clean |
| `set`, `wait` | Small leaf boxes with their fields | Next-task wire only | Clean |
| `if` | A guard badge on the box | A derived skip wire around it, as upstream draws it | Clean |
| `switch` | One box with one output port per case and a default port | Each wire goes to the case's `then` target. Without a default, a fall-through wire to the next task | Clean |
| `then: <task>` | An explicit wire from the box's exit to the named task | Forward-only makes the graph acyclic, so a wire only points to a later task. The editor refuses a wire to an earlier task or across a container border, mirroring the engine's check. `then: exit` goes to the container's exit port, `then: end` to the workflow End, `continue` is the default derived wire | Workable |
| `for` (each, in, at, while) | A container with the loop fields in its header and the body as a nested sequence | No back-edge. The loop is the container. The cap (when the `in` list runs out while `while` still holds, the run fails; [ADR-0028](../../docs/adr/0028-loops-error-handling-and-waits.md) section 2, "The cap rule") is a header note, not a shape | Clean as a container; fights a pure box-and-wire model where a loop is a back-wire |
| `try`/`catch`/`retry` | One container with a try compartment and a catch compartment; retry count and delay as a header badge | Wires inside each compartment | Workable |
| `input`/`output`/`export` | Fields in the properties panel and badges on the box. The engine refuses `input`, `output` and `export` on a `switch` at run start (`validate` in `engine.rs:2082-2087`; ADR-0028 section 5), so a switch box does not offer them | Not wires. Workcell data flow is jq over `$input`, `$context` and step results ([ADR-0025](../../docs/adr/0025-run-input-step-results-and-expressions.md), ADR-0028 section 5), not port-to-port values, so there are no Blueprint-style data pins. A derived overlay showing which earlier steps an expression reads is possible later | Fights |
| `${ }` expressions | Text fields checked live through the check core (`expr::check`, `check_condition`) | None | Clean |
| `fork`, `listen` | Drawn (container, leaf) with a "not executable yet" marker, matching the engine's refusal | As their kind | Workable |

What fights the model:

1. Free-form wiring. Every task lives in a list and is reached by fall-through, so an
   unconnected box or an arbitrary wire cannot be saved. The editor offers insert, move and wrap
   in a container, and refuses wires the format cannot hold. Upstream's design record draws
   the same line.
2. Order is carried by the wires between neighbours and by the list, not by where a box sits.
   Position is free and cosmetic. A later task can be drawn above an earlier one, and the wires
   still tell the truth. That is a cost: the picture and the order can look different.
3. Data flow is not wires.
4. Jumps cannot cross containers, and cannot jump to an earlier task in the list.
5. Loops and retries are containers, not back-edges.

The honest name for this is a visual canvas editor whose wiring is constrained by the workflow
format. It is closer to Step Functions Workflow Studio or Scratch-like blocks than to Node-RED
or Blueprints in what it lets you connect, and closer to them in letting you place boxes freely.

## 4. Where layout lives

Facts:

- The upstream schema forbids unknown keys on tasks and on the document
  (`unevaluatedProperties: false`). It allows a free-form `metadata` map on the document and on
  every task (`taskBase.metadata`, `additionalProperties: true`):
  <https://raw.githubusercontent.com/serverlessworkflow/specification/main/schema/workflow.yaml>.
- Workcell's parser rejects `metadata` and every unknown key (`crates/workcell-engine/src/parse.rs`:
  `EXCLUDED_TASK_KEYS` at line 29, checked by `check_keys` at lines 212 and 456), as
  [ADR-0008](../../docs/adr/0008-workflow-format-serverless-workflow-subset.md) says: "A workflow
  that uses a construct outside the subset is rejected with a clear error, not ignored."

| Option | For ADR-0008 | For hand-edited YAML and review | Precedent |
|--------|--------------|---------------------------------|-----------|
| (a) YAML keys | Only legal as `metadata`. The subset must widen so the parser accepts it and the engine ignores it | Coordinates sit in reviewed files and every drag is a diff | Node-RED, n8n, BPMN DI |
| (b) Sidecar file | YAML and ADR-0008 untouched. Needs a keying rule and a stale-entry rule | The workflow diff stays clean; the sidecar is machine-written | Structurizr |
| (c) Derived auto-layout | Nothing stored | Hand edits can never break the picture | Upstream editor, Step Functions, Airflow |

Decision by the owner (2026-12-21): option (b), free placement in a sidecar, with automatic
layout as the starting point.

- The workflow stays a plain YAML file that the engine runs directly. ADR-0008 is unchanged and
  the YAML holds no layout.
- Hand-placed box positions live in a sidecar file next to the workflow, together with collapsed
  containers, pan and zoom. For example `plan.workflow.yaml` plus `plan.workflow.layout.json`.
- Opening a YAML file with no sidecar gives an automatic drawing derived from order and nesting.
  It is nearly free here, because list order fixes the sequence and containers fix nesting. A
  recursive per-container layout in Rust is enough. No ELK-class engine is needed, since only
  `then` and switch wires need routing. The user can then rearrange boxes, and the positions are
  saved to the sidecar. A box with no stored position is placed automatically.
- Position is cosmetic. It never changes the workflow. Order is shown by the wires between
  neighbouring tasks. Changing the order is an explicit action, the move action. Dragging a
  neighbour wire to another box is one gesture for it. The editor rewrites the list in the YAML
  and the wires are derived again. No wire is stored. So the picture can show a later
  task drawn above an earlier one. The wires still tell the truth. This is a stated cost.
- Key the sidecar by a name-based task address. Task names are unique per list.
- The engine's own step paths do not fit as they are. `task_path` in
  `crates/workcell-engine/src/engine.rs:1449` builds `{list_path}/{index}/{name}`, so the key
  contains the list index, and the index changes when tasks are reordered. Loop and retry paths
  add pass and attempt numbers (`for_pass_path`, `try_attempt_path`, ADR-0028 section 1), which
  are run-time and must not appear in a layout key. The sidecar needs the same path with the
  index dropped (for example `/do/build/for/do/review`, using names and the fixed `for`, `try`,
  `catch` and `do` segments).
- Stale entries are ignored on load and pruned on save. A rename made in the editor carries its
  entry along. A rename made by hand in the YAML loses that box's placement, which falls back to
  automatic. Moving a task into another container, wrapping it in a container, or renaming a
  container changes the key of that task and of everything inside it. The editor rewrites those
  sidecar entries when it makes the change. The same changes made by hand in the YAML lose the
  placement of the affected boxes, which fall back to automatic. A missing or broken sidecar is
  never an error. The engine never reads it.
- Do not put layout in the YAML. It would widen ADR-0008 for no engine benefit.

Considered and not chosen:

- Derived layout only. It is nearly free, and hand edits can never break the picture. The owner
  rejected it as not free enough.
- View state only in the sidecar (collapsed containers, pan and zoom, no positions). It is a
  subset of the decision above and was superseded by it.
- An editor project file that wraps the YAML and holds extra visual-only content, such as
  unconnected draft boxes. The engine could not run it directly, and two representations would
  have to be kept in step.

## 5. Round trip: text to model and back

Question: can a workflow YAML be loaded, edited and saved without losing comments, key order and
formatting? Answer: yes, by splicing text at the changed span. No off-the-shelf crate does it
alone. The detail is in [roundtrip/RESULTS.md](roundtrip/RESULTS.md). Base commit `8451e78`.

What was run. Five candidates, five files and seven cases, so 35 runs per candidate. The files
are the four engine fixtures plus one hand-written commented sample, because the fixtures
contain no comments. The cases are identity, scalar edit, rename, insert, remove, reorder and an
edit inside a container. Every saved file was re-parsed and compared with the expected data.

| Candidate | Version | Ok | Lossy | Corrupt | Unsupported |
|-----------|---------|----|-------|---------|-------------|
| serde-saphyr typed round trip (control) | 3.1.0 | 0 | 35 | 0 | 0 |
| yaml-edit | 0.3.6 | 30 | 5 | 0 | 0 |
| nondestructive | 0.2.2 | 27 | 8 | 0 | 0 |
| saphyr-parser plus span splice (the spike's own code) | 0.4.1 | 35 | 0 | 0 | 0 |
| yamlpatch | 1.33.1 | 17 | 3 | 5 | 10 |

"Ok" is byte-identical (identity case) or a minimal diff with comments still on their tasks.

What the losses were:

- serde-saphyr, typed round trip: lossy in all 35 runs. All 15 comments were dropped, quotes
  changed, flow style was expanded, a `>` scalar became `|`, and list indentation changed.
- yaml-edit: identity is byte-exact. Insert, remove and swap detach comments from their tasks.
  A moved task is re-indented. `set` drops the quote style of the scalar.
- nondestructive: no rename or move API. `set_string` turned a block scalar into a
  double-quoted string.
- yamlpatch: replacing one scalar in a flow mapping replaced the whole mapping. An append at the
  end of a file that ends with a comment glued the comment to the value. It has no rename,
  reorder or index insert. It needs a C grammar (tree-sitter), so it cannot target wasm.

The most telling case. The typed round trip on the commented sample drops the header comments
and rewrites the file:

```
-# Example workflow used by the round-trip spike.
-# It has comments in every position an editor must keep.
 document:
-  dsl: 1.0.0
-  version: 0.1.0
-  summary: >
-    A folded scalar that
-    spans two lines.
+  dsl: "1.0.0"
+  version: "0.1.0"
+  summary: |
+    A folded scalar that spans two lines.
```

Swapping two tasks that each have a comment above them. Span splicing moves each task with its
comment lines. yaml-edit leaves both comments where they were, so each now sits above the wrong
task (full diffs in RESULTS.md).

Limits, stated plainly:

- The splice candidate is the spike's own code, about 150 lines plus a 50-line emitter. Its pass
  is partly by construction. It handles block lists only and does not write into empty lists.
- What makes splicing safe is the re-parse check, not the splice. Every edited save was parsed
  again and compared with the expected data. That check caught the yamlpatch corruptions that
  looked fine as text.
- Not tested: CRLF files, anchors and aliases, tags, several documents, tabs and non-ASCII text.
  Only one edit per run was tried.
- The comment evidence rests on one sample file.

Dependency facts from RESULTS.md. These come from a crude grep for `unsafe`, not an audit.
yaml-edit has one `unsafe` in its own code and depends on `rowan`, which has about 55 lines.
yamlpatch needs a C compiler and pulls `libyaml-rs`, which has hundreds of `unsafe` lines.
nondestructive and saphyr-parser showed none. serde-saphyr forbids unsafe in its source.
serde-saphyr already exposes spans (`Spanned<T>`) and re-exports its parser
(`serde_saphyr::granit_parser`), so the splice layer may not need a new parser dependency. That
was not measured.

Conclusion for the editor:

1. The editor edits a plain data model.
2. It writes each change as a text splice at the span of the thing that changed.
3. It re-parses on every save and refuses the save if the result does not parse to the expected
   data.
4. yaml-edit is the fallback. Wrap it so the editor handles comment attachment and indentation.

## 6. Checks in the editor

The detail is in [check-core/RESULTS.md](check-core/RESULTS.md). Measured there, against the
same base commit:

- The engine crate as it is does not build for `wasm32-unknown-unknown`. The blocking
  dependencies are `errno` and `polling` (through `async-process`, `async-io` and `rustix`),
  which do not support the target OS; `uuid` (through `agent-client-protocol`), which needs a
  randomness source feature; and `sqlite-wasm-rs` (through `rusqlite`), whose build script needs
  a wasm-capable `clang`.
- `model`, `error`, `expr` and `parse` are pure and compile for wasm unchanged. The extraction
  copies those four verbatim from `crates/workcell-engine/src/` and lifts `validate`,
  `check_target` and the path helpers out of `engine.rs`, with a small `ValidateError` in place
  of `EngineError` (four variants, same messages). That is the one real change.
- Host tests: 92 passed, 0 failed (90 copied unit tests plus 2 spike tests). The `full` fixture
  returns one diagnostic, `/do/1/gate: \`listen\` is not executable yet`, which an editor would
  show as a warning.
- wasm build: succeeds without feature changes. With `wasm-bindgen` exporting `check_json`, the
  default release profile gives 2,724,364 bytes (2.6 MiB). With `opt-level = "z"`, `lto`,
  `codegen-units = 1`, `strip` and `panic = "abort"`, 1,303,983 bytes (1.24 MiB). No `wasm-opt`
  or gzip was tried, and the .wasm was not run in a browser or Node.
- Only YAML syntax errors carry line and column. Every other diagnostic carries a task path only
  (such as `/do/1/build/with/prompt`). The parser reads YAML into a `serde_json::Value`, so
  spans are lost.
- The executor's checks (the agent exists, permissions do not widen) need the harness config and
  were left out.
- Proposed split: a new `workcell-workflow` crate holding `model`, `error`, `expr`, `parse` and
  `validate` (serde, serde_json, serde-saphyr, thiserror, jaq; no tokio, no async).
  `workcell-engine` depends on it and re-exports its public items. The path helpers become
  `pub` there, and their output must stay identical, because the event log stores the paths.

A native GPUI editor links that crate directly and needs no wasm at all. A browser build is not
a goal, by the owner's decision, so the wasm export route and its unsafe-code point need no
action.

Module dependencies, from RESULTS.md (non-normative; the text is authoritative):

```mermaid
flowchart LR
  parse --> model
  parse --> expr
  parse --> error
  error --> expr
  model
  expr --> jaq["jaq-*"]
  parse --> saphyr["serde-saphyr"]
  validate["engine.rs validate()"] --> model
  engine["engine.rs runtime"] --> validate
  engine --> event_log --> rusqlite
  engine --> executor
  engine --> tokio
  acp --> executor
  acp --> acp_crate["agent-client-protocol, async-process, rustix"]
  registry --> engine
  policy
  config
```

Open design points this raises. Each is decided in the stage that builds it (stage 0 or 1):

- Non-syntax diagnostics have a path but no line or column. The editor needs either a
  path-to-span map built from the YAML AST, or a model that works on structure, not text.
- Whether `expr::evaluate` belongs in the shared crate is open. A live "try this expression"
  feature would need it.
- Whether "not executable yet" (`fork`, `listen`) is a warning or an error in the editor is open.
  The engine refuses at run start; the check core reports it as a diagnostic either way.

## Proposed architecture

```mermaid
flowchart LR
  yaml["workflow YAML file (exists)"]
  side["sidecar: positions and view state (proposed)"]
  subgraph editor["editor binary crate (proposed)"]
    text["text layer: span splice"]
    model["editor model"]
    layout["layout: stored or automatic"]
    canvas["visual canvas"]
  end
  wf["workcell-workflow: model, parse, expr, validate (proposed)"]
  eng["workcell-engine: runtime, event log, ACP (exists)"]
  bin["workcell binary: serve, generate (exists)"]
  yaml -->|"1 load"| text
  text -->|"2 parse"| wf
  wf -->|"3 model and diagnostics"| model
  model -->|"4 lay out"| layout
  layout -->|"5 draw"| canvas
  canvas -->|"6 edit"| model
  model -->|"7 changed span"| text
  text -->|"8 save, re-parse check"| yaml
  canvas <-->|"9 positions and view state"| side
  eng -->|"depends on"| wf
  bin -->|"depends on"| eng
  eng -->|"reads at run time"| yaml
```

Caption: the editor edits the YAML text through a model, and the engine never sees the sidecar.

1. The text layer loads the workflow YAML file.
2. It hands the text to the shared crate's parser.
3. The shared crate returns the model and diagnostics to the editor model.
4. The editor lays out the model: stored positions from the sidecar, and automatic placement for
   any box without one.
5. The canvas draws the layout, with diagnostics on boxes.
6. A user edit on the canvas changes the editor model.
7. The editor model passes the changed span to the text layer, which splices the text.
8. The text layer re-parses the result. It saves only if it parses to the expected data.
9. The canvas reads and writes positions and view state (collapsed containers, pan, zoom) in
   the sidecar.

Boxes marked "exists" are in the repo today: the YAML file format, `workcell-engine` and the
`workcell` binary. Boxes marked "proposed" are not built. The engine reads the YAML at run time
and never reads the sidecar.

This renders sections 3 to 6 of this README. It is a proposal and non-normative: the text is
authoritative, and nothing in it is built.

## 7. Conclusion and staged plan

Question: does a visual editor fit the current ADRs? Answer: yes. A visual editor fits the
current ADRs with no ADR superseded, provided its source of truth is the workflow YAML and its
wiring is constrained by the workflow format. Box placement is free and lives in a sidecar.
Node-RED or Blueprints style wiring does not fit, for the reasons in section 3. The accepted ADR
is [ADR-0029](../../docs/adr/0029-visual-workflow-editor.md).

| ADR | Fit | What the editor asks of it |
|-----|-----|----------------------------|
| [0008](../../docs/adr/0008-workflow-format-serverless-workflow-subset.md) workflow format | Fits | The editor reads and writes the same YAML. The strict subset rejects `metadata` and unknown keys, so layout stays out of the file and goes in a sidecar. The proposal accepts that constraint and changes nothing. |
| [0007](../../docs/adr/0007-own-minimal-workflow-engine.md) own engine, [0014](../../docs/adr/0014-workflow-engine-skeleton.md) engine skeleton | Fits, with a refactor | Parse and validation must move to a crate without runtime dependencies (section 6). Validation is spread over three places today: `parse.rs`, the engine's `validate` and the executor's `validate`. |
| [0006](../../docs/adr/0006-implementation-language-rust.md) Rust | Fits with a Rust GUI toolkit | The GUI crates are new dependencies. ADR-0006 names `agent-client-protocol`, `rmcp`, `a2a-lf`, `axum`, `utoipa` and `kube`, so each GUI crate needs a stated reason. |
| [0027](../../docs/adr/0027-conditional-control-flow.md) conditional control flow | Helps | Forward-only `then` within one list makes the drawing acyclic. |
| [0028](../../docs/adr/0028-loops-error-handling-and-waits.md) loops, errors, waits | Fits as containers | Step paths contain list indexes and pass numbers. They map diagnostics to boxes at load time, but they cannot key a sidecar. |
| [0025](../../docs/adr/0025-run-input-step-results-and-expressions.md) run input, step results, expressions | The main mismatch with the Blueprints picture | Data flow is jq over context, not wires. |
| [0024](../../docs/adr/0024-a-workcell-runs-one-task.md) a Workcell runs one task, [0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md) no secrets in the sandbox | Untouched | The editor is an authoring tool outside the cell. It handles workflow files, which carry references to secrets and never values (ADR-0003, zone 3). |

Stresses, from the measurements:

- Diagnostics have no line and column, except for YAML syntax errors.
- Validation lives in three places.
- `fork` and `listen` parse but are refused at run start.
- GPUI is pre-1.0.

Recommended changes. These are this spike's judgment, and ADR-0029 carries them.

1. A `workcell-workflow` crate holding model, parse, expr and static validation. The engine
   depends on it and re-exports it.
2. Diagnostics that carry a source span and a name-stable task address.
3. No change to the workflow format. Box positions and view state go in a sidecar, and a
   workflow with no sidecar is drawn automatically.
4. The editor as its own binary crate, in Rust, on GPUI. This is the owner's decision. A canvas
   prototype (stage 2) proves the canvas. egui is the fallback if it hits a wall.

Staged plan. Each stage says what it delivers and what it depends on. Sizes are described only by
what a stage touches and what is uncertain.

0. Crate split with no behaviour change. Delivers the `workcell-workflow` crate. It touches
   `workcell-engine` and the workspace manifests. The engine tests stay green. The path helpers
   must keep their output, because the event log stores the paths. Depends on nothing.
1. Diagnostics with spans, and the lossless text layer as a library. Delivers diagnostics with a
   source span and a task address, and span splicing with tests over the fixtures and the cases
   the spike did not cover (CRLF, anchors, non-ASCII). Depends on stage 0. Uncertain: whether
   the parser already in the repo gives usable spans.
2. GPUI canvas prototype. Delivers one `for` container holding an agent box with a multi-line
   prompt field, with pan, zoom and free placement. Its purpose is to prove the canvas, not to
   choose a toolkit. Depends on nothing in the earlier stages. Uncertain: GPUI's text input and
   the pre-1.0 API.
3. Read-only viewer. Delivers opening a workflow, automatic layout, live diagnostics on boxes and
   reload when the file changes on disk. This is where sidecar reading and writing first appears:
   the viewer loads stored positions and saves positions and view state when boxes are moved,
   collapsed, panned or zoomed. Moving a box never changes the YAML. Useful on its own next to a
   text editor. Depends on stages 1 and 2.
4. Property edits through the text layer: prompt, agent, durations and expressions. Depends on
   stage 3.
5. Structural edits: insert, move, remove, wrap in a container, `then` wires, switch cases, and a
   new workflow from scratch, including saving positions to the sidecar for new boxes and keeping
   entries in step when tasks are renamed or removed. Moving, wrapping or renaming a container
   changes the keys of the tasks inside it, so the editor rewrites those entries too. Depends on
   stage 4. This is the stage with
   the most open design: the editor must refuse wires the engine would refuse.
6. Later and optional: run status drawn on the diagram from the control plane's REST API.

## What this spike did not do

- It wrote no editor code.
- It built and ran no GUI toolkit, GPUI included. The toolkit facts in section 2 come from
  documentation and crate metadata.
- It did not run the upstream editor. Its behaviour in section 1 is read from code and docs.
- The items marked unverified in sections 1 and 2 stay unverified.
