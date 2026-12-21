# Spike: can the workflow parse and static check run without the engine runtime?

Made against commit 8451e78 (ADR-0028 accepted). Throwaway. Host is Windows; Rust stable.
"Measured" means I ran it. "Inferred" means I read the code and did not run it.

## Answer

Yes. `model`, `error`, `expr` and `parse` are pure and compile for `wasm32-unknown-unknown`
unchanged. The engine crate as a whole does not, because of its runtime dependencies. The only
static check that lives in the runtime file is `validate` in `engine.rs`, and it moves with a
small error-type change.

## Experiment 1: the engine crate as is (measured)

```
rustup target add wasm32-unknown-unknown
cargo build -p workcell-engine --target wasm32-unknown-unknown \
  --target-dir spikes/visual-editor/check-core/target --keep-going
```

It fails. First blocking errors, and the dependency each comes from:

- `errno-0.3.15`: "The target OS is "unknown" or "none", so it's unsupported by the errno crate."
  Path: workcell-engine -> async-process -> async-io -> rustix -> errno.
- `polling-3.12.0`: "polling does not support this target OS". Path: async-process -> async-io.
- `uuid-1.29.3`: "to use `uuid` on `wasm32-unknown-unknown`, specify a source of randomness using
  one of the `js`, `rng-getrandom`, or `rng-rand` features". Path: agent-client-protocol.
- `sqlite-wasm-rs-0.7.1` build script: `failed to find tool "clang"`. Path: rusqlite ->
  libsqlite3-sys -> sqlite-wasm-rs. Needs a wasm-capable C compiler (and the sqlite event log
  is not wanted in a browser anyway).

I did not edit the engine. `tokio` (features `rt`, `time`) did not fail in these runs.

## Module dependency graph (inferred from `use` lines, checked by experiment 2)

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

Non-normative. `model`, `error`, `expr` and `parse` import only std, serde, serde_json,
thiserror, serde-saphyr and jaq. None of them import `engine`, `executor`, `event_log`,
`registry`, `policy` or `config`. `engine.rs` imports `event_log`, `executor`, `expr` and
`model` and uses `tokio::task::spawn_blocking`. `validate` and `check_target` in `engine.rs`
use only `model` types and string helpers.

## Experiment 2: the extraction (measured)

Crate `spikes/visual-editor/check-core` (`workcell-check-core-spike`, lib, `cdylib` + `rlib`). It
is outside the root workspace (own `[workspace]` table, own `Cargo.lock`, own `.gitignore` for
`target/`), like `spikes/permission-policy`. Dependencies use the same versions as the root
`Cargo.toml`.

Copied verbatim from `crates/workcell-engine/src/`: `model.rs`, `error.rs`, `expr.rs`, `parse.rs`
(confirmed with `diff`), plus the unit tests `expr/tests.rs` and `parse/tests.rs`. The only edit in
the copied tests is the `include_str!` fixture path (and rustfmt line wrapping), so they read the
engine fixtures by relative path.

New code:

- `validate.rs`: bodies copied from `engine.rs` `validate` (line 2051) and `check_target`
  (line 2119), and the path helpers `task_path` (1449), `nested_list_path` (1541),
  `for_pass_path` (1527), `try_attempt_path` (1473), `catch_list_path` (1504).
- `lib.rs`: `Diagnostic { message, path, line, column }`, `check(yaml) -> Vec<Diagnostic>`, and
  a wasm-only `check_json`.

### Cuts

- `engine.rs:41-95` `EngineError` has event-log, join, executor and corrupt-log variants. I
  replaced it in `validate` with `ValidateError`, which holds only the four variants the function
  returns (`NotExecutableYet` 52, `BackwardJump` 64, `BadWaitDuration` 72, `BadRetryDelay` 84),
  with the same messages. This is the one real change.
- `engine.rs:202` `preflight` also calls `self.executor.validate(workflow)` (lines 204-206)
  (`acp/executor.rs:192`, `validate_step` at 96). That check needs the harness config (agent
  definitions, permission narrowing) and `policy::check_narrowing`. Left out.
- Nothing was cut from `model`, `error`, `expr` or `parse`. `expr::evaluate` and
  `resolve_value` (run-time evaluation) stay in `expr.rs`; they are pure jaq code.

### Host test (measured)

```
cd spikes/visual-editor/check-core && cargo test
```

Result: 92 passed, 0 failed (90 copied unit tests plus the 2 spike tests). The spike tests run
`check` over the four fixtures and over broken inline workflows. `minimal`, `dataflow` and
`nested` return no diagnostics. `full` returns exactly one: `/do/1/gate: `listen` is not
executable yet`. That is correct: `full.yaml` uses `listen`, which parses but the engine cannot
run. A visual editor would show it as a warning, not a syntax error. The broken cases give a bad
expression (path `/do/0/a/with/prompt`) and a YAML error with line and column.

### wasm build (measured)

```
cargo build --target wasm32-unknown-unknown --release
```

It succeeds with no feature flag changes. Findings:

- With only the plain `cdylib`, nothing is exported, so the linker strips everything: the file is
  303 bytes. That number means nothing.
- With `wasm-bindgen` (wasm32-only dependency) exporting `check_json`, the default release
  profile gives 2,724,364 bytes (2.6 MiB).
- With `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `strip = true`, `panic = "abort"`:
  1,303,983 bytes (1.24 MiB). No `wasm-opt` or gzip was tried. Most of the size is jaq,
  serde-saphyr and serde_json (inferred, not profiled).
- I did not run the .wasm in a browser or in Node. Only that it builds is measured.

## Location info today (measured by reading `error.rs` and the tests)

- YAML syntax errors: line and column (1-based), from serde-saphyr.
- Every other `WorkflowError` and `ValidateError`: only a slash path such as
  `/do/1/build/with/prompt` (list index, then task name). No line or column.
- Expression errors carry the jq source text and message, but no offset inside it.
- Consequence: the parser reads YAML into a `serde_json::Value` and walks it, so spans are
  lost. An editor that wants to underline a line needs either a path-to-span map built from
  the YAML AST, or an editor model that works on the structure and not on text. This is a new
  feature, not part of the extraction.

## What this implies for `crates/` (inferred)

1. New crate `workcell-workflow`: `model.rs`, `error.rs`, `expr.rs`, `parse.rs` and a new
   `validate.rs`. Deps: serde, serde_json, serde-saphyr, thiserror, jaq-*. No tokio, no async.
2. Move from `engine.rs` into it: `validate`, `check_target`, `task_path`, `nested_list_path`,
   `for_pass_path`, `try_attempt_path`, `catch_list_path`. The engine runtime keeps using the
   path helpers (it needs them to name steps in the event log), so they become `pub` in
   `workcell-workflow` and the engine imports them. The paths must stay identical, because
   they are stored in the log.
3. API change: `validate` returns a new `ValidateError` (the four variants) and
   `EngineError` wraps it with `#[from]`. Error text stays the same. Optionally the editor entry
   point `check` and `Diagnostic` live here too.
4. `workcell-engine` depends on `workcell-workflow` and re-exports `model`, `parse_workflow`,
   `WorkflowError`, so downstream crates (`workcell`, `workcell-config`) need no import changes.
   Move the `model`/`parse`/`expr` unit tests with their modules. They read fixtures from the
   engine's `tests/fixtures`, so the fixtures move or the paths change.
5. Stays in `workcell-engine`: `engine` (runtime), `event_log` (rusqlite), `executor`, `acp`
   (async-process, rustix, ACP), `registry`, `status`, `policy`, `config`. The executor's
   `validate` (harness-dependent) stays a runtime check. Engine-only checks (`NotExecutableYet`)
   are a policy of "what this engine runs", so a `check` for the editor should take a flag, or
   report them as warnings.

Open items I did not settle: whether `expr::evaluate` should stay in the shared crate (it makes
the wasm bigger only if called; a live "try this expression" feature would want it); how to get
spans; whether `wasm-bindgen` is acceptable as the exporting mechanism under the repo's
no-unsafe rule (it generates unsafe code in the macro output, not in this crate).
