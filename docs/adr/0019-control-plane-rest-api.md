# 0019. Control plane REST API: start, status and list of runs

- Status: Accepted
- Date: 2026-12-19
- Amended: 2026-12-23 (ADR-0032, Accepted: a bearer token on every request; changes "Binding and
  authentication" and the open question on authentication)
- Amended: 2026-12-29 (ADR-0042, Accepted: a rerun of a failed run, `POST /v1/runs/{run_id}/rerun`;
  answers the open question on a retry endpoint, and a refused start keeps an in-memory failure)
- Amended: 2026-12-29 (ADR-0043, Accepted: start-up skips a run it cannot read and names it on
  stderr; adds to "Resume at start-up")

## Context

The engine runs a workflow to an outcome, and the event log records what happened. Nothing yet
lets a caller start a run, or ask how it is going, from outside the process. This ADR adds the
first control plane surface: a small REST API in the `workcell` binary.

What earlier ADRs settled:

- [ADR-0002](0002-control-plane-and-engine-may-merge.md): the `workcell` binary hosts the control
  plane and links the engine.
- [ADR-0006](0006-implementation-language-rust.md): Rust, with axum for the HTTP side and utoipa
  for the OpenAPI document. The crate names there were expectations to confirm.
- [ADR-0007](0007-own-minimal-workflow-engine.md): the engine runs in-process, writes a SQLite
  event log, and resumes by running the same run again. Completed steps are skipped.
- [ADR-0014](0014-workflow-engine-skeleton.md): the engine skeleton. It left open a
  guard against two concurrent runs of one run id, status and cancel, the SQLite journal and
  synchronous settings, and a busy timeout.
- [ADR-0015](0015-acp-step-executor.md): when no approver is installed, an `ask` permission
  request is denied. Approval holds would live in memory. There is no cancel.
- [ADR-0016](0016-workcell-config-and-generator.md): `workcell generate` writes `engine.json`,
  and the engine crate has a loader for it. The loader was built but not wired into a running
  engine.
- [ADR-0017](0017-harness-environment-contract.md): each run gets a session directory named
  after the run id and the agent. The run id is therefore a path component.
- [ADR-0018](0018-model-proxy-over-one-loopback-port.md): the model proxy is in the same
  container and is reached over one loopback port. Starting it is deployment work.

No earlier document covers who may call the control plane or which address it listens on.

The project owner decided the points below on 2026-12-19. The code exists and is uncommitted at
the time of writing. Where this ADR describes behaviour, it describes that code.

## Decision

`workcell serve` runs the control plane. It loads the generated engine config and a directory of
workflows, resumes interrupted runs and serves a REST API with three run endpoints and an OpenAPI
document.

### 1. The command

```
workcell serve --config <engine.json> --workflows <dir> --db <file>
               [--listen <addr:port>] [--allow-non-loopback]
```

- `generate` stays a separate step. `serve` reads the `engine.json` that `generate` wrote,
  through the ADR-0016 loader. That wires the loader into a running engine: config, then agent
  table and harness environment, then the ACP executor, then the engine and the run registry.
- `serve` does not read `workcell.yaml`. Listen address, database path and workflows directory
  are flags, not config schema.
- Exit code 0 is a clean stop, 1 a failure, 2 wrong usage. The line `listening on http://<addr>`
  goes to stdout. Everything else goes to stderr.

### 2. Binding and authentication

- The default address is `127.0.0.1:8080`.
- The API has no authentication.
- A non-loopback address is refused at start-up unless `--allow-non-loopback` is given. An
  IPv4-mapped IPv6 loopback address counts as loopback.

Anyone who can reach the port can start runs, and a run spends model tokens and runs a harness.
The loopback default and the refusal are the only protection. Authentication, and TLS, are open
items (see Open questions).

### 3. Workflows are chosen by name

- At start-up the server reads every `*.yaml` and `*.yml` file directly inside the workflows
  directory and parses each with the strict workflow parser. The file name does not matter. The
  workflow is keyed by its `document.name`.
- A file that does not parse, or a name used by two files, stops the start-up with an error that
  names the file.
- A request names a workflow by that name. Callers cannot submit workflow YAML. The set of
  things a caller can make the engine run is exactly what the operator put in the directory.
- The directory is read once. A change needs a restart.

### 4. Endpoints

| Method and path | Purpose |
| --- | --- |
| `POST /v1/runs` | Start a run. Body: `workflow` (required), `input` (optional JSON, `null` when absent), `run_id` (optional). Unknown fields are refused. |
| `GET /v1/runs/{run_id}` | The status of one run. |
| `GET /v1/runs` | The status of every known run, oldest first, with steps. No paging. A run whose log cannot be read is listed as failed with a generic message. |
| `GET /openapi.json` | The OpenAPI document, generated by utoipa from the same types and handlers. |

A start answers `202 Accepted` with a `Location: /v1/runs/{run_id}` header and the run status in
the body. The run continues in the background.

Before it admits a run, `POST /v1/runs` checks the workflow with the engine's own validation. A
workflow that exists but that the engine cannot run is refused with `422`. That covers a
construct that is not executable yet (`fork`, `for`, `wait`) and an agent the executor rejects.
Nothing is recorded, so the run id stays free.

Every error has one shape: `{"error": {"code": "...", "message": "..."}}`. The code is a stable
snake_case string. The message never carries file paths or configuration. An internal error says
only `internal error`. The detail goes to stderr.

| Status | Code | When |
| --- | --- | --- |
| 202 | | The run was accepted. |
| 400 | `invalid_request` | The body is not valid JSON of the expected shape, has an unknown field, or the run id is not allowed. |
| 404 | `workflow_not_found` | No loaded workflow has that name. |
| 404 | `run_not_found` | No run has that id (status). |
| 404 | `not_found` | No such endpoint. |
| 405 | `method_not_allowed` | The path exists but not for this method. |
| 409 | `run_exists` | The run id is active, or already has events in the log. |
| 422 | `workflow_not_runnable` | The workflow exists, but the engine cannot run it. Nothing is recorded. |
| 500 | `internal_error` | The event log or the server failed. `GET /v1/runs/{run_id}` for a run whose log cannot be read also gives this. |

An example, with fake values:

```
POST /v1/runs
{"workflow": "example-build", "input": {"target": "demo"}, "run_id": "demo-1"}

202 Accepted
Location: /v1/runs/demo-1
{"run_id": "demo-1", "workflow": "example-build", "state": "running", "steps": [],
 "output": null, "error": null, "started_at": null, "ended_at": null}
```

### 5. Run ids and the concurrency guard

- Without a `run_id` the server makes a random UUID (version 4).
- A caller-chosen id is 1 to 128 characters from letters, digits, `.`, `_` and `-`. It starts
  with a letter or digit and does not end with a dot. The rule is the one the engine applies to
  a run id in a session directory path ([ADR-0017](0017-harness-environment-contract.md)). The
  API checks it up front, so a bad id is a 400 and not a failed run.
- A run registry in the engine crate starts every run. It admits a start only if the id is
  neither active in this process nor already in the event log. Otherwise the start is a 409. The
  id is marked active before the log is read, so two starts of one id at the same moment cannot
  both pass.
- Different run ids run at the same time. One run id never runs twice at the same time.
- The guard lives in the memory of one `workcell serve` process. Exactly one `serve` process may
  use a database file. Two on the same `--db` could run or resume the same run twice. Nothing
  enforces this.

This closes the concurrent-run item that ADR-0014 left open, for callers that go through the
registry in one process. A caller that uses the engine directly is still unguarded.

### 6. Status

- Status is derived from the event log by the same fold the engine uses to resume. There is no
  second source of truth and no state table.
- A run is in one of four states:
  - `running`: active in this process.
  - `completed`: the log has a completed end.
  - `failed`: the log has a failed end.
  - `interrupted`: started, with no end in the log, and not active in this process.
- The body also has the steps seen so far (path, name, state, attempts, last error), the output
  of a completed run, the failure of a failed run, and the start and end times.
- A run whose failure the log refused to take is held in memory and shown as failed until the
  process stops.

### 7. Resume at start-up

- Before the server listens, it looks for interrupted runs: started, with no completed or failed
  end. It runs each again, by workflow name, with the input stored in the log. This is ADR-0007's
  resume by re-running. Completed steps are skipped.
- Failed runs are left failed. The engine has no marker that separates a failed run from an
  unfinished one, and a retry is a decision for a caller (see Open questions).
- If the workflow is missing from the directory, or differs from the one stored with the run,
  the run is recorded as failed with a message that starts "could not resume". Without that
  record it would be tried again at every start.
- Each resumed run, and each run that could not be resumed, is named on stderr.

### 8. SQLite durability

When the event log is opened, it sets `journal_mode=WAL`, `synchronous=FULL` and a
`busy_timeout` of 5 seconds.

- `synchronous=FULL` means a committed event survives power loss. One fsync per event is small
  next to an agent step.
- Inside the server the event log is one SQLite connection behind a lock. A status read waits
  for an event write in progress, with or without WAL. That brief wait is accepted at this
  scale.
- WAL and the busy timeout help a second process that opens the file to read, such as a
  debugging tool. It does not block the server, and it waits up to the busy timeout (5 seconds)
  instead of failing at once.
- WAL adds `-wal` and `-shm` files next to the database file. The three files belong together.
  Back up or move them as a set.

### 9. `ask` permission requests

No approver is installed, so an `ask` decision is denied and logged, as ADR-0015 defines. The
approval API is not part of this slice. The seam stays open.

### 10. Shutdown

Ctrl-C stops the server. On Unix, SIGTERM does the same, which is the normal stop signal in a
container. Windows has Ctrl-C only. The SIGTERM path was neither compiled nor run on a Unix
target in this slice, which was built on Windows. The listener closes. Runs in flight are dropped, which kills each
harness child process (waiting at most 5 seconds for tasks to end). Their runs show as
`interrupted` and resume at the next start. A hard kill of the server has the same effect on
the log. A harness child that outlives its parent is not part of this ADR.

### 11. Where the types live

The request and response types, and their utoipa schemas, live in the binary crate. The engine
crate returns plain status types and does not depend on utoipa. The router is generic over the
engine, so a test drives it with a stub executor and no socket.

### 12. New dependencies

Each is named in the workspace `Cargo.toml`.

- `axum` 0.8 with the features `http1`, `json` and `tokio`. The HTTP server named in ADR-0006.
  Other features (HTTP/2, WebSocket, multipart, form) are not needed.
- `utoipa` 6. Generates the OpenAPI document from the Rust types, so the document cannot drift
  from the handlers.
- `anyhow` 1. Error context in the binary crate only, as AGENTS.md allows.
- `uuid` 1 with `v4`. Random run ids.
- `tokio` features for the binary: `rt-multi-thread`, `net`, `signal`, `time`. The runtime, the
  listener, Ctrl-C and the shutdown timeout. The tests also use `macros`.
- `tower` 0.5 with `util`, as a dev-dependency. `ServiceExt::oneshot` calls the router in tests.

## Alternatives considered

- **Inline workflow YAML in the request, or both inline and by name.** It is flexible, but a
  caller could then make the engine run any workflow it can write, and that includes the agents
  and permissions it names. By name keeps that choice with the operator. Inline can be added
  later.
- **One run at a time for the whole Workcell.** It is simple and needs no per-id guard. It also
  decides concurrency for every workflow, which ADR-0005 leaves to the workflow. The guard is
  per run id and costs little.
- **Idempotent start: a repeat with the same id returns the existing run.** It suits retrying
  clients. It also hides a clash between two callers that picked the same id, and it needs a
  rule for a repeat whose body differs. A 409 is plain and a caller can then read the status.
- **Cancel, or cancel and approvals, in this slice.** Cancel needs `session/cancel` to the
  harness, a state for it and a rule for steps in flight. Approvals need a `Waiting` state and
  holds in memory. Each is a design of its own. They are kept for later.
- **A required bearer token read from a named environment variable.** It would be real
  authentication with little code. It was not chosen for this slice, because the server is
  loopback-only by default. The cost is that the non-loopback override has no protection.
- **Loopback only, with no override.** The safest rule. It would block a deployment that
  fronts the API with a pod Service or a port forward from outside the container. The explicit
  flag keeps that possible and makes the choice visible.
- **An explicit resume endpoint instead of auto-resume, or auto-resume plus a retry endpoint.**
  An endpoint puts resume under the caller's control, but a stopped server then leaves runs
  stuck until someone notices. A retry endpoint for failed runs is a separate decision, and the
  engine does not mark a run as retryable. Auto-resume only, for now.
- **WAL with `synchronous=NORMAL`.** It is faster, and a power loss can drop the last commits.
  The event log is the record of what happened, and an agent step costs far more than one
  fsync. FULL was kept.
- **SQLite defaults plus a busy timeout.** It is the smallest change. It gives up WAL and
  `synchronous=FULL`, and a second reading process would block the writer.
- **A separate read connection for status.** With WAL, reads would then not wait behind event
  writes. It is more code, and the wait is short at this scale. Turned down for now.
- **Enforce one `serve` per database file with a lock at start-up.** It would turn the
  single-process assumption into a check. Turned down for now. It stays an open question.
- **Refuse at server start-up when any workflow in the directory cannot run.** One unfinished
  workflow would then block every other one. The check at `POST /v1/runs` blocks only the
  workflow that cannot run.
- **Keep `202` for a workflow the engine cannot run and document it.** The caller would see
  `failed` on the first status read, and the run id would be used up. A 422 at the start is
  clearer.
- **`serve` reads `workcell.yaml` directly.** It would merge generate and serve into one step
  and make `serve` depend on the whole config schema. Reading `engine.json` keeps the split
  that ADR-0016 made.
- **Listen address, database path and workflows directory in the config schema.** The config
  describes what runs. These describe how one server process is deployed. Flags are enough.
- **`serve` starts and supervises agentgateway, or checks the proxy at start-up.** An earlier
  note says the control plane should start agentgateway before any harness and check that the
  proxy name resolves to `127.0.0.1`. It is a larger slice with its own questions (process
  supervision, ordering, restarts). ADR-0018 calls it deployment work. It is left out here.

## Consequences

Good:

- A caller can start a run, watch it and list runs over plain HTTP, and read the contract from
  `/openapi.json`.
- Status cannot disagree with the engine, because both fold the same events.
- A stopped server loses no run. Interrupted runs resume at the next start.
- One run id never runs twice at once, for every caller that uses the registry.
- The set of runnable workflows is exactly the operator's directory.
- The engine crate stays free of HTTP and OpenAPI types.

Bad:

- No authentication. Reachable means allowed. Over loopback that means every process in the
  container outside the harness sandbox (the sandbox allows only the model proxy port, per
  ADR-0018). A non-loopback bind widens it to the network.
- A run that fails after it was admitted uses up its run id: the failure is written to the log,
  so a second start with that id is a 409. A workflow the engine cannot run is refused with a
  422 before admission and records nothing, so its id stays free.
- The run-id rule allows names that Windows reserves, such as `NUL`, and ids that differ only
  by case. Such ids pass the check. They can collide, or fail when the session directory is
  created, on Windows or on a case-insensitive file system
  ([ADR-0017](0017-harness-environment-contract.md) notes the same). The target is a Linux
  container, so this is recorded and not fixed. It was read from the code, not tried.
- Exactly one `serve` process may use a database file. This is an assumption and not a check.
- `GET /v1/runs` and the start-up resume scan read every event of every run, with no paging.
  The cost grows with the log.
- A run whose log cannot be read is listed as failed with a generic message, and
  `GET /v1/runs/{run_id}` for it returns 500.
- `--listen` takes `addr:port` only. A host name such as `localhost:8080` is a usage error.
- The SIGTERM shutdown path was neither compiled nor run on a Unix target in this slice. The
  first Linux build must check it.
- A resumed run runs again from the start of its unfinished step. A step with side effects
  outside the sandbox can repeat them.
- Without an approver, any step that needs an `ask` decision is denied. A run that needs
  approval cannot succeed.
- The workflows directory is read once, so a changed workflow file needs a restart. Changing
  one also fails the resume of any interrupted run of that workflow.
- The run list has no paging and returns every run with every step. It grows with the log.
- The event log gets side files (`-wal`, `-shm`) and a fsync per event. A status read can wait
  briefly behind an event write.
- Runs in flight are dropped on shutdown and not asked to stop. Cancel does not exist.

## Non-goals

- Cancel, and `session/cancel` to a harness.
- The approval API and a `Waiting` state.
- Authentication and TLS.
- Starting and supervising agentgateway, or checking that the proxy name resolves to loopback.
- A retry endpoint for failed runs.
- Paging of the run list.
- A2A and MCP on the control plane.

## Open questions

- Authentication: a bearer token, a unix socket, or leaving it to the deployment. Whatever is
  chosen must come before any non-loopback use.
- Cancel: where a stop signal enters the engine, and what state a cancelled run has.
- Approvals: how a held `ask` request is shown, answered and timed out.
- A retry endpoint for failed runs, and how it differs from resume.
- Paging, filtering and a lighter list body.
- A lock next to the database file that keeps a second `serve` process out.
- Which component starts agentgateway before any harness, and who checks the proxy name.
- The ACP `initialize` time limit, and clean-up of the session directories of failed runs
  ([ADR-0017](0017-harness-environment-contract.md)).
