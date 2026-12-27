# 0014. Workflow engine skeleton: sequential steps, strict parser, SQLite event log

- Status: Accepted
- Date: 2026-12-19
- Amended: 2026-12-21 (ADR-0027, Accepted: `if`, `switch`, `set` and forward `then` run; the run
  walk replaces the planned step list)
- Amended: 2026-12-27 (ADR-0040, Accepted: an HTTP step's write whose outcome is unknown is not
  run again on resume or rerun)

## Context

[ADR-0007](0007-own-minimal-workflow-engine.md) decided to build our own minimal engine with six
primitives and a SQLite event log. [ADR-0008](0008-workflow-format-serverless-workflow-subset.md)
chose a YAML subset of Serverless Workflow as the format, and said the exact keywords and fields
were to be confirmed when the engine is implemented, and that the docs must list the accepted
subset. [ADR-0010](0010-drive-harnesses-over-acp.md) made an agent step the custom call
`agent-session:<version>@default` and the engine an ACP client.

The first code for `crates/workcell-engine` now exists. It needs a decision on how much to build,
which crates to use, and what the engine and the event log look like. These choices were made with
the project owner on 2026-12-19. This ADR records them. It adds no engine primitive beyond the six
of ADR-0007. It confirms the keyword mapping that ADR-0008 left open and does not rewrite it.

Related: [ADR-0005](0005-concurrency-is-the-workflows-concern.md) (concurrency),
[ADR-0006](0006-implementation-language-rust.md) (Rust),
[ADR-0013](0013-harness-permission-policy.md) (the `permissions` map on an agent step).

## Decision

### 1. Scope of the first slice

The engine executes only sequential `do` (including nested `do`) and the agent call
`call: agent-session:<version>@default`. An agent step is routed to a pluggable `StepExecutor`.

`fork`, `for`, `switch`, `listen`, `wait` and `try`/`catch` are parsed and validated into typed
models, but not executed. Running a workflow that contains one of them, or an `if`, or a `then`
that names a task, fails up front with the typed error `NotExecutableYet`. It carries the path of
the task and the construct. The check covers the whole tree and happens before anything is written
to the event log. The flow directives `then: continue`, `then: exit` and `then: end` are
executable.

Step identity is a path plus an attempt number, such as `/do/1/build` attempt 2. Nesting and loops
fit this later without a change to the log.

### 2. The accepted workflow subset

The parser reads the YAML into a generic value and walks it by hand. Every key is checked. A key
that is not accepted is an error with a path into the document, such as `/do/1/build/with/prompt`.
Nothing is ignored.

- **Top level.** Accepted: `document`, `do`. Outside the subset: `use`, `schedule`, `input`,
  `output`, `timeout`.
- **`document`.** `dsl` (any 1.x version), `namespace`, `name` and `version` are required. `title`
  and `summary` are optional. Outside the subset: `metadata`, `tags`, `labels`, `annotations`.
- **Task list.** Not empty. Each item is a mapping with exactly one key, the task name. Names are
  unique within one list.
- **Common task fields.** `then` is `continue`, `exit`, `end`, or the name of a task in the same
  list. `if` is a string. Both are stored; see item 3 for what runs.
- **Task kinds.** A task has exactly one kind key (`for` also takes a sibling `do`):

  | Kind | Accepted fields | Outside the subset |
  | --- | --- | --- |
  | `call` | `call: agent-session:<major>.<minor>.<patch>@default`; `with`: `agent`, `prompt`, `cwd` (required), `session`, `permissions` (optional) | any other call |
  | `do` | a task list | |
  | `fork` | `branches` (a task list) | `compete` |
  | `for` | `each`, `in`, `at` (optional), and the sibling `do` | `while` |
  | `switch` | a list of named cases with `when` (optional) and `then` | |
  | `listen` | `to.one.with.type` | `read`, `foreach`, `any`, `all`, `until` |
  | `wait` | an ISO 8601 duration string (`P[nY][nM][nW][nD][T[nH][nM][n[.n]S]]`, checked by grammar), or `days`, `hours`, `minutes`, `seconds`, `milliseconds` | |
  | `try` | a task list, with `catch`: `retry` (`limit.attempt.count`, `delay`) and/or `do` | in `catch`: `errors`, `as`, `when`, `exceptWhen`; in `retry`: `backoff`, `jitter`, `when`, `exceptWhen`; in `limit.attempt`: `duration` |

  `permissions` is the map of ADR-0013: ACP tool-call kind to `allow`, `ask` or `deny`.
- **Outside the subset, on any task.** The fields `input`, `output`, `export`, `timeout` and
  `metadata`. The task kinds `emit`, `raise`, `run` and `set`. Any `call` other than
  `agent-session`. These give an `OutsideSubset` error. Any other unknown key gives
  `UnknownField`.

### 3. Expressions and data flow are deferred

Runtime expressions (`if`, `when`, `for.in` and similar) are stored as opaque strings and are not
evaluated. `input`, `output` and `export` are rejected for now. How data moves between steps, and
the expression language, are left to a later ADR. Until then the executor receives the run input
and the outputs of completed steps (by step path) in its request, and the run result is the output
of the last agent step.

### 4. YAML crate: `serde-saphyr`

We use `serde-saphyr`, pinned to an exact version (`=3.1.0`), with default features off and only
`deserialize` on. Two options are set:

- Strict booleans on. By default it follows YAML 1.1 and would turn an unquoted `no` or `on` into
  a boolean. With strict booleans only `true` and `false` are booleans.
- Duplicate mapping keys are an error, never "last one wins".

Reasons: pure Rust, forbids `unsafe`, actively maintained, and its errors carry line and column.
The cost is a fast release cadence, which is why the version is pinned exactly.

### 5. SQLite crate: `rusqlite` with `bundled`

SQLite is compiled into the single static binary and the dependency tree is small. The API is
synchronous. The engine bridges it to async with `tokio::task::spawn_blocking`. The event log
holds one connection behind a mutex, and clones of the handle share it.

### 6. Async runtime: `tokio`

`tokio` is already used by the ACP crate of ADR-0010 and by the spikes. The engine enables only
the `rt` feature, which `spawn_blocking` needs. Tests also enable `macros`.

### 7. The `Engine` trait is run-to-outcome

```rust
trait Engine {
    fn run(&self, run_id: &str, workflow: &Workflow, input: Value)
        -> impl Future<Output = Result<RunOutcome, EngineError>> + Send;
}
```

`run` drives the run until it reaches an outcome: `Completed { output }` or
`Failed { step_path, message }`. A `Waiting` outcome for approval comes later. A failed step is an
outcome, not an `EngineError`. `EngineError` is for things like the event log failing or a
construct that is not executable yet.

Calling `run` again with the same run id resumes the run. Steps that completed are not run again.
This is the resume-by-rerun of ADR-0007. A failed run is retried from its failed step, with the
next attempt number. A run that already completed returns its stored output.

The caller chooses the run id and decides whether to spawn the call onto a task.

The traits (`Engine`, `StepExecutor`) use `impl Future + Send` return types, so they are not
dyn-compatible. `LocalEngine<X>` is generic over the executor. `LocalEngine` is the in-process
implementation; it plans the agent steps in order (honouring `then: exit` and `then: end`) and runs
them one by one through the executor.

### 8. The event log is one append-only table

There is one `events` table and no state table. State is derived by folding a run's events.

| Column | Meaning |
| --- | --- |
| `seq` | integer primary key, autoincrement; the order of the log |
| `run_id` | the run |
| `step_path` | the step, such as `/do/0/build`; null for run events |
| `attempt` | 1-based attempt number; null for run events |
| `kind` | the event kind, as snake_case text |
| `payload` | JSON text |
| `at` | UTC time, RFC 3339 with milliseconds, set by SQLite |

There are six event kinds: `run_started`, `step_started`, `step_completed`, `step_failed`,
`run_completed`, `run_failed`. The log refuses a step event without a path and an attempt, and a
run event that has either. An index on `(run_id, seq)` serves the read of one run.

`run_started` stores the workflow and the input. A rerun with a changed workflow or a changed input
is refused (`WorkflowChanged`, `InputChanged`), because versioning of in-flight workflows is a
non-goal of ADR-0007. The schema version lives in `PRAGMA user_version`. A fresh database is
created at version 1. Any other version is refused. A database with no version that already
holds tables is not an event log and is refused (`NotAnEventLog`), so a foreign SQLite file never
gets an `events` table added.

## Alternatives considered

Scope of the first slice:

- Also execute `switch`, `wait` and `try` now. More value sooner, but the slice grows and needs
  the expression language and timers to be designed first.
- Execute everything now. Largest change, hardest to review, and it forces the open data-flow
  questions of item 3.

YAML crate:

- `serde_norway`. Stale since December 2024, and it parses with a C-translated libyaml fork that
  is full of `unsafe` code.
- `serde_yml`. The repository is archived and it has RustSec advisories for unsoundness.
- `serde_yaml`. Archived.
- The `saphyr` tree with a hand-written mapping. More code to own, and the crate is pre-1.0.

SQLite crate:

- `sqlx`. Async-native, but a much larger dependency tree and more machinery than one append-only
  table needs.
- `tokio-rusqlite`. One more dependency to save a few lines of `spawn_blocking`.

Engine trait:

- A handle-based interface with start, status and cancel, where the engine owns background tasks.
  It is closer to what the REST API will expose, but it brings task lifecycle and shutdown in from
  day one. The control plane can build it on top of run-to-outcome later.

Event log:

- Events plus a materialized state table. Two representations of one truth to keep consistent, and
  a migration story for the table, for no gain at this size.

## Consequences

Good:

- A small slice that can be reviewed in one pass, with the full subset already validated and typed.
- A malformed or out-of-subset workflow is rejected with a path, before any run starts.
- The log is the single source of truth. Resume, audit and a later status view all come from the
  same events.
- Step identity as path plus attempt means nesting, loops and retries do not change the schema.
- One static binary: SQLite is bundled, the YAML parser is pure Rust, and no `unsafe` is added.

Bad:

- A step can run twice. A crash between `step_started` and `step_completed` means the rerun runs
  the step again. Executors must tolerate this.
- No guard against two concurrent `run` calls for one run id. The caller must not make them.
- No `busy_timeout` is set. Two processes that open one fresh database file at the same time can
  race on schema creation. One engine process per database file is assumed for now.
- Status and cancel are not in the trait yet. Nothing can stop a run from outside.
- Nothing in a workflow can use data from an earlier step yet (item 3).
- SQLite journal and synchronous settings are left at their defaults. Durability and write speed
  are not tuned.
- Bundled SQLite needs a C compiler at build time.
- `serde-saphyr` releases fast, so the exact pin means a deliberate step for each upgrade.
- A changed workflow cannot be resumed under the same run id.

New dependencies, each with its reason (the rule in AGENTS.md):

- `serde-saphyr`: read workflow YAML (item 4).
- `rusqlite` (`bundled`): the event log (item 5).
- `tokio` (`rt`): `spawn_blocking` for the log and the async trait methods (item 6).
- `serde`: derive `Serialize` and `Deserialize` for the typed model, which is stored in
  `run_started`.
- `serde_json`: the generic value the parser walks, and the JSON payloads of events.
- `thiserror`: typed errors in a library, as AGENTS.md requires.

## Non-goals

- Executing `fork`, `for`, `switch`, `listen`, `wait` and `try`/`catch` in this slice.
- Runtime expressions and data flow between steps.
- Starting a harness. The real `StepExecutor`, the ACP driver of ADR-0010, is a later change.
  This slice has only a fake executor in tests.

## Open questions

- The expression language, and how `input`, `output` and `export` map onto it.
- The shape of the `Waiting` outcome and of the approval API.
- Status and cancel: whether they belong on `Engine` or on a layer above it.
- A guard against concurrent runs of one run id.
- Whether SQLite should use WAL and which synchronous level.
