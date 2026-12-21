# 0030. The `workcell-workflow` crate: one workflow core for the engine and the editor

- Status: Accepted
- Date: 2026-12-21

## Context

[ADR-0029](0029-visual-workflow-editor.md) accepts a visual editor that runs the same checks as
the engine, and puts parsing, the model, expression checking and static validation in a new
library crate without runtime dependencies. This is its stage 0. It left open whether expression
evaluation belongs in that crate, and how "not executable yet" shows.

The engine crate does not build for `wasm32-unknown-unknown`. The spike copied its `model`,
`error`, `expr` and `parse` modules and the static check into a crate that does. See
[check-core/RESULTS.md](../../spikes/visual-editor/check-core/RESULTS.md). The event log stores
step paths, so they must not change.

## Decision

We will add the library crate `crates/workcell-workflow` and make `workcell-engine` depend on it.

- The crate holds the typed model, the strict YAML parser, all of the expression code (compile
  checks and evaluation), `WorkflowError`, `validate` with its own `ValidateError`
  (`NotExecutableYet`, `BackwardJump`, `BadWaitDuration`, `BadRetryDelay`), and the `path` module
  that builds step paths.
- It has no async, storage or process dependencies: only serde, serde_json, serde-saphyr,
  thiserror and jaq. It must build for `wasm32-unknown-unknown`. `just wasm` and CI check that.
- The engine re-exports the moved modules and types, so `workcell` and `workcell-config` need no
  import changes.
- `EngineError` keeps its four variants and messages. `From<ValidateError>` maps them one to one,
  and a test keeps the texts equal.
- "Not executable yet" (`fork`, `listen`, data-flow keys on a `switch`) moves with the other
  static checks, although it is about what the engine can do. The editor and the engine then give
  the same answers. It has its own variant, so the editor may later show it as a warning. That
  choice stays open for the editor stages.
- Checks that need the harness config stay in the engine: `StepExecutor::validate` (agent
  definitions, permission narrowing), which `preflight` calls after the static checks.
- The four workflow fixtures move from `crates/workcell-engine/tests/fixtures` to
  `crates/workcell-workflow/tests/fixtures`.
  [ADR-0025](0025-run-input-step-results-and-expressions.md) names the old location. It is
  accepted, so it is not rewritten.
- Step path strings, behaviour and the YAML format do not change. Source spans and name-stable
  task addresses are not part of this. They are stage 1.

## Alternatives considered

- Move only the expression checks and keep evaluation in the engine. The compile step would
  become public, jaq types would leak into the crate's API, and both crates would depend on jaq.
  Moved whole, checking and running share one jaq setup, so they cannot drift.
- One wrapping `EngineError::Validate(ValidateError)` variant. It has no duplication, but it
  changes the engine's public API and its callers' matches.
- Keep "not executable yet" in the engine. It splits the walk over the task tree and can change
  which error comes first.
- Leave the fixtures in the engine. The tests of the lower crate would read files from the crate
  above it.

## Consequences

Good:

- The engine and the editor share one set of checks and one expression setup.
- The editor can link the core without the engine's runtime dependencies.

Costs:

- The shared crate changes when the engine learns a construct.
- The four static errors and their messages exist in two enums. A test has to keep them equal.
- The wasm build needs the target installed once, and it is not part of `just check`.

Follow-ups:

- Stage 1 of ADR-0029: source spans and task addresses in diagnostics, and the text layer.
- Decide in the editor stages whether "not executable yet" is a warning or an error.
