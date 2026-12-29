# 0042. Rerun a failed run through the REST API

- Status: Proposed
- Date: 2026-12-29

## Context

The engine can continue a failed run: a second `Engine::run` with the same run id replays the log
and goes on. Only a completed run returns early (`crates/workcell-engine/src/engine.rs`,
`LocalEngine::run`). `workcell serve` offers no way to ask for it (GitHub issue 116):

- `POST /v1/runs` answers 409 `run_exists` for an id that is active or has any event in the log
  (`crates/workcell/src/api.rs`, `start_run`; `crates/workcell-engine/src/registry.rs`,
  `RunRegistry::start`; `events/log.rs`, `EventLog::run_exists`).
- At start-up `serve` runs again only the interrupted runs (`registry.rs`,
  `RunRegistry::resume_interrupted`; `status.rs`, `RunStatus::from_state`).

[ADR-0019](0019-control-plane-rest-api.md) left open "a retry endpoint for failed runs, and how it
differs from resume". It now has a cost. The CI start of [ADR-0041](0041-ci-over-http.md), section
4, sends `$workflow.id`, the Workcell run id, as its request id. A rerun keeps the run id, so it
keeps the request id. It can find the CI run again only when the last lookup call itself failed. If
the lookups completed and found none or several, the rerun repeats the same error and the run stays
failed. A new Workcell run has a new id, finds nothing and starts a new CI run.

What the code does today, which the decision rests on. Paths without a crate are under
`crates/workcell-engine/src/`.

- `run_started` is written once. It holds the full workflow, the input and the trust classes of
  the named endpoints. A later run with another workflow or input is refused (`engine.rs`,
  `LocalEngine::run`).
- The log has no event that marks a new attempt of a run. In the fold, `run_failed` sets the
  failure and a later `step_started` or `step_skipped` clears it (`events/replay.rs`, `fold`). So
  a run cut during a rerun folds to interrupted.
- Two starts of one id are kept apart by the in-memory set of active ids, in one process
  (`registry.rs`, `Inner::reserve`). The database has no constraint for it.
- **An unknown event kind is an error.** `EventKind::parse` (`events/log.rs`) refuses it, so
  `EventLog::events` fails for that run. A log without a new kind reads as before.
- **Failed runs keep their files, and nothing restores them.** The engine cleans up only after a
  completed run (`engine.rs`, `LocalEngine::clean_up`, which calls the trait method
  `StepExecutor::run_finished` of `executor.rs`), so the session directories
  `<sessions_root>/<run_id>/<agent>/` stay. The workspace is one configured directory for all
  runs. It is created when missing and otherwise left as it is (`launch/workspace.rs`,
  `provision_workspace`).
- **Retries and attempts continue.** A failure a `try` caught is raised again from the log with
  the same action (`engine/walk.rs`, `visit`; `engine/failure.rs`, `catch`). Step attempt numbers
  go on from the log (`engine/walk.rs`, `next_attempt`).
- **A finished agent turn is not run again.** If the log of an agent step holds a turn that ended
  with `end_turn`, the executor judges that record again and sends no prompt (`acp/turn.rs`,
  `resume_plan`; [ADR-0015](0015-acp-step-executor.md)).
- **Today the status does not mark an unknown outcome.** `step_failed` records it, but `RunBody`
  and `StepBody` (`crates/workcell/src/api.rs`) show only the error text. Only the text of the
  failure after an engine stop says that the outcome is unknown (`engine/http_step.rs`).
- A failure the log refused to take is held in memory and shown as `failed`, although the log may
  read as interrupted or hold no event (`registry.rs`, `Inner::record_failure`, `overlay`).
- **A start refused because the run exists drops that failure.** `Inner::reserve` removes it. So
  `POST /v1/runs` with the id of such a run, when the log holds events, answers 409 and the run
  then reads interrupted (`registry.rs`, `RunRegistry::start`). A live `serve` can show that
  today.
- The trust class is recorded per HTTP `step_started` as well as in `run_started`, and status
  lists every class recorded (`events/endpoints.rs`, `record_run`, `record_step`).
- Access is one bearer token on every route, with no roles and no caller identity
  (`crates/workcell/src/api/auth.rs`; [ADR-0032](0032-rest-api-bearer-token-authentication.md)).
  There is no cancel route.

## Decision

The project owner settled the main points on 2026-12-29: the API gets a rerun, its request shape,
no release of a held write, and refusal when the workflow changed. Later the same day the owner
also settled the code `run_not_rerunnable`, no schema version bump, the outcome in the step status,
and a status that reads `running` until the run's id is freed.

### 1. The request and its answers

We will add `POST /v1/runs/{run_id}/rerun`, for failed runs only.

The request has **no body**. A non-empty body is refused with 400 `invalid_request`, so a field
added later cannot reach an older server and be silently ignored. It takes no workflow and no
input: the run keeps what its log stores.

| Status | Code | When |
| --- | --- | --- |
| 202 | | Accepted. `Location: /v1/runs/{run_id}` and the run status, as a start answers. |
| 400 | `invalid_request` | The body is not empty. |
| 401 | `unauthorized` | As on every route. |
| 404 | `run_not_found` | The API knows no run with that id. |
| 409 | `run_not_failed` | The run is running, completed or interrupted, or another request for it is being checked. The message says which. |
| 409 | `workflow_changed` | The workflow `serve` loaded under the stored name is missing or differs from the stored copy. |
| 409 | `run_not_rerunnable` | The run failed, but its log stores no workflow for it (no `run_started`). The message says so. |
| 422 | `workflow_not_runnable` | The engine's preflight against the present config fails. |
| 500 | `internal_error` | The log cannot be read, or the rerun cannot be written to it. |

Every refusal writes nothing to the log and leaves the run as it was. `POST /v1/runs` does not
change: an existing id is still 409 `run_exists`.

### 2. Which runs

Only `failed`. The state checked is the one the API shows, the in-memory failure included.

- **Running** is refused.
- **Completed** is refused. A completed run is final.
- **Interrupted** is refused. Start-up resume owns it. With the change to the in-memory failure
  below, a live `serve` should not show it, since it resumes before it listens and records every
  later failure in the log or in memory. The rule stays as a guard, for example against a second
  process on the same database.

**The status reads `running` for as long as a run's own task holds the id in the active set**,
from its start until the id is freed after the run's last write and its clean-up. Today the
engine appends `run_failed` inside `Engine::run`, and the registry frees the id afterwards
(`registry.rs`, `spawn`). `overlay` changes only an interrupted reading, so the status can say
`failed` while the id is still held. With this rule `running` also replaces a `failed` or
`completed` reading, with no output, error or end time. A client that waits for `failed` and then
asks for a rerun is therefore never refused because the old attempt still runs.

The short hold of a request that only checks an id, such as a start or rerun that is then
refused, does **not** change the status. A completed or failed run never reads `running` because
of it. So the registry tells the two kinds of hold apart.

**The in-memory failure is removed only once a start or a rerun is really admitted.** `reserve`
removes it today, also for a start that is then refused because the run exists. So this changes
`RunRegistry::start` as well. A run shown failed only because of the in-memory failure can be
rerun if its log stores a workflow. A failed run with no `run_started` (the log refused it) gets
409 `run_not_rerunnable`: there is nothing to run.

### 3. Order, and two requests at once

The registry first checks that the API knows the run: it has events in the log, an active id or
an in-memory failure. An unknown id gets 404 and is never marked active. So it does not read as
running, and a `POST /v1/runs` with it does not get `run_exists`.

It then reserves the id in the active set and **reads the state again** under the reservation, from
the log and the in-memory failure; its own hold does not count. It checks that state, the workflow
and the preflight, appends `run_rerun` and starts the run. The reservation is freed on every
refusal. So of two requests at once, only one is checked. The other gets 409 `run_not_failed`,
even if the first is then refused. Its message says that another request for the run is being
checked, since the status does not read `running` for such a hold (section 2). When the first
passes the checks, it gets 202.

A client that drops the request must not leave a written `run_rerun` with no run. The registry
does the append and the start in a task of its own.

This assumes one `serve` process per database file, as ADR-0019 section 5 does. Nothing enforces
it. A lock for it is still an open question of ADR-0019.

### 4. What a rerun runs and sends

The replay rules of [ADR-0025](0025-run-input-step-results-and-expressions.md),
[ADR-0028](0028-loops-error-handling-and-waits.md) and [ADR-0040](0040-http-step.md) section 6
apply unchanged. A rerun adds no rule.

| What the log holds for a step | What a rerun does |
| --- | --- |
| Completed, or skipped | Replays it. Nothing runs or is sent. |
| A failure a `try` caught | Raises it again and takes the same action. The step does not run. |
| Failed or unfinished agent step with no `end_turn` turn | Runs it again, in the stored harness session when there is one. |
| Failed or unfinished agent step with an `end_turn` turn | Judges the stored turn again. No prompt is sent. |
| Failed or unfinished command step | Runs it again. |
| Failed `set` or `switch`, unfinished `wait` | Evaluates again; a wait starts in full. |
| HTTP `get`, failed or unfinished | Sends it. |
| HTTP write that was not sent, or was answered with an error status | Sends it again. |
| HTTP write with an unknown outcome or in flight | Does not send it. The step fails as recorded. |
| The same, with `onResume: rerun` in the workflow | Sends it again. |
| No record | Runs it, as any first time. |

**The rerun itself never sends a write whose outcome is unknown, unless the step sets
`onResume: rerun`.** A held step fails again, and the run fails there unless a `try` takes the
failure. A `try` with retries left, or a `catch.do`, can then send the call again as the workflow
wrote it (ADR-0040 section 6, "Calls that may happen twice"). There is **no release** of a held
write through the API. `onResume: rerun` stays the only opt-in.

Some failures repeat on every rerun with nothing sent: a held write with no `try` to take it, an
`output.as` or `export.as` that fails after its step completed, a failed workflow-level
expression, a loop cap reached, and a finished agent turn that fails the step (a reply that is
not the JSON asked for, a result over 1 MiB).

The request is the operator's yes to exactly these rules. Before asking, the operator must know:

- Agent and command steps run again, so their side effects can repeat.
- A write answered with an error status is sent again. A 5xx can mean that it was carried out.
- A write may have been carried out when its failed step shows `outcome: unknown` (section 6),
  or when the failed run still shows the step as `running`. Check the other system.
- The workspace and the config are those of today (section 5).

### 5. What may have changed

| Thing | Rule |
| --- | --- |
| Workflow | Changed or missing: refused. The comparison is the one start-up resume makes. |
| Input | The stored one. |
| Config | The rerun runs under the present config and is preflighted against it. Configs are not compared. Agents, permissions, sandbox and endpoint upstreams may differ. |
| Trust class | `run_rerun` records the present class of the workflow's named endpoints. Each HTTP `step_started` records the class at its call. Status lists the first and the later ones. |
| Workspace | **Neither restored nor checked.** A rerun finds what the failed attempt left, plus what later runs or the operator changed. Completed steps replay, so their files are not made again. A step can then fail, or work on content from another run. |
| Session directories | Kept from the failed attempt. The engine does not check them. |

### 6. Log and status

We will add the event kind `run_rerun`. It is a run event, with no step path. The registry appends
it after all checks pass and before the engine is called. Its payload has the rerun's number (1
for the first) and `endpoints`, the trust classes in the shape `run_started` uses, left out when
empty.

- In the fold it clears the failure and the end time. A rerun cut by a stop of `serve` therefore
  folds to interrupted, even before its first step event, and resumes at the next start.
- The fold also counts it for `reruns` and adds its `endpoints` classes to the run's recorded
  classes (`events/endpoints.rs`, `record_run`). Section 5 relies on this.
- The status gains `reruns`, the count. It is 0 for a log without the event.
- `started_at` stays the first start. `ended_at` is empty until the rerun ends.
- **The status of a failed step carries its outcome**, so an operator can see it before a rerun.
  The step gets the field `outcome` with the string `unknown`, as `step_failed` stores it
  (`events/payload.rs`, `StepFailed`). It is left out when the log has no value, so older logs
  read as before. Like the hold, any value that is not null counts as `unknown`
  (`events/replay.rs`, `track_held`).
- Older logs read as before.
- **An older binary cannot read a database that holds a `run_rerun`.** The start-up scan reads
  every run, so `serve` of an older build stops with "cannot resume interrupted runs". We do not
  raise the schema version. Going back to an older build after a rerun is not supported.

### 7. Access, limits and start-up

- **Access:** the same bearer token. There is no new right: whoever may start a run can already
  cause every send that a rerun can cause. No caller identity is recorded, because the API has
  none (ADR-0032).
- **Limits:** none on the number of reruns. Each is an explicit request, and `reruns` and the step
  attempt numbers show how many there were. A rerun gives a `try` **no new retry budget**: used
  retries replay, and the step that ended the run runs once more, except a held write, which
  does not run (`engine/http_step.rs`, `held_step`). Step attempt numbers go on.
- **Start-up is unchanged.** Failed runs stay failed and are never rerun on their own.

### 8. Relation to ADR-0019

This answers ADR-0019's open question. It does not rewrite ADR-0019.

- ADR-0019 rejected a **resume endpoint** in place of auto-resume. A rerun replaces nothing:
  auto-resume still owns interrupted runs, and a rerun takes only failed ones.
- It rejected an **idempotent start**, because a repeated start would hide a clash of two callers
  that picked one id. A rerun is its own route with no body. It names a run that exists and can
  create none.
- It put a **retry endpoint** aside as a separate decision. This is that decision.

### Figure: the states of a run

```mermaid
stateDiagram-v2
    [*] --> running: 1. start
    running --> completed: 2. all steps done
    running --> failed: 3. a step or the workflow fails
    running --> interrupted: 4. serve stops or crashes
    interrupted --> running: 5. start-up resume
    interrupted --> failed: 6. could not resume
    failed --> running: 7. NEW, rerun
    note right of failed
        Rerun refused with 409:
        running, completed, interrupted, being checked (run_not_failed),
        workflow changed or missing (workflow_changed),
        no stored workflow (run_not_rerunnable).
        Preflight fails: 422.
    end note
```

*Renders sections 1 and 2 of this ADR; the text is authoritative.*

1. `POST /v1/runs` starts a run.
2. The run completes, and stays completed.
3. A step or a workflow expression fails.
4. `serve` stops or crashes with the run active.
5. The next start runs it again.
6. The next start finds no matching workflow and records the run as failed.
7. `POST /v1/runs/{run_id}/rerun`, the only new transition.

## Alternatives considered

- **Do nothing, and document that it cannot.** No new route and no new event, and a new run is
  always clean of earlier records. But completed work is done again, and in the CI example a
  second CI run starts even when the first one exists.
- **A `rerun` flag on `POST /v1/runs`.** The start body names a workflow and an input, which a
  rerun must not take. One route would have two meanings.
- **Idempotent start** (a repeat of the id reruns a failed run). A clash of two callers, or a
  client's own retry, would run steps again with no one asking for it.
- **Release of a held write, by step path in the request.** A release after checking the other
  system would get past the held step. It needs rules for a wrong path, for loops and for
  recording who released it. It is a possible follow-up.
- **Run the stored copy of the workflow.** `serve` would run a workflow the operator may have
  removed or fixed. Callers can run only what the operator put in the directory (ADR-0019).
- **Run the changed workflow.** Recorded results are keyed by step path, and would be replayed
  into steps they do not belong to.
- **Rerun failed runs at start-up.** Side effects would repeat with no one asking, and a run that
  always fails would run at every start.
- **A new run that copies the old log.** It has a new run id, so a new request id and branch name
  unless both are kept apart from the run id. It also gives the log two copies of one history.
- **Raise the schema version for the new event.** An older build would fail when it opens the
  database, with a clearer message. It needs a migration and would also shut out databases that
  never had a rerun.

## Consequences

Good:

- A failed run can be continued. Completed steps and completed writes are not repeated.
- The CI example can find its CI run again when its last lookup call itself failed, with no
  second start. Lookups that completed with none or several repeat their error.
- The log says how often a run was rerun, and under which trust classes.
- The status shows which failed write has an unknown outcome.

Bad, and risks:

- Agent and command side effects can repeat, on a workspace that may have changed.
- The config is not compared. A write that is sent again goes where the endpoint points today.
- Some failures repeat on every rerun. For a held write or a finished agent turn the way out is
  a new run, or a change that the workflow itself makes with `try`.
- A workflow file fix cannot be applied to a failed run.
- The stored workflow is compared with the encoded form of the loaded one. A new Workcell build
  that encodes it otherwise would refuse reruns of older runs. This is read from the code, not
  tried.
- An older build cannot open a database after a rerun (section 6).
- One gap stays. Nothing restores or checks the workspace.

Follow-ups, not part of this ADR:

- A release of a held write, if operators need it.
- A workspace check or snapshot.
- When this ADR is accepted, ADR-0019 gets a dated `Amended:` line that names it
  ([ADR index](README.md)).
- `docs/ci-over-http.md` ("Failure, time and restart" says a failed run cannot be run again) and
  `docs/architecture.md` change in the build slices.

## Slice plan

Each slice stays within the "Change size" limits of [AGENTS.md](../../AGENTS.md) (800 code, 1,200
test and 500 doc lines, 12 code files, 2 crates). The line counts are rough.

| # | Slice | Crates | Added lines | Verified by |
| --- | --- | --- | --- | --- |
| 1 | The `run_rerun` kind and payload, the fold, status `reruns` and step `outcome`, `running` while a run's task holds the id (and not for a request's check), the in-memory failure kept by a refused `start`, and `RunRegistry::rerun` with the checks of sections 1 to 3, in a new module. A method on `Engine` that gives the trust classes, which the registry cannot read today | workcell-engine | code 360, tests 750, about 10 code files | `just check`, `just stress` |
| 2 | The route, the error codes, `reruns` in `RunBody`, `outcome` in `StepBody`, and the OpenAPI document with its test | workcell | code 170, tests 500, about 3 code files | `just check`, `just stress` |
| 3 | `architecture.md` with its figures, `ci-over-http.md`, the roadmap | none | docs 100 | link check by hand, `just leaks` |

- Slice 1 tests include the issue's done-when: on a rerun a completed write and a write with an
  unknown outcome are not sent again, and a write that failed with a known outcome is. They also
  cover every refusal (nothing written), the in-memory failure, an agent turn that had ended, the
  retry count, and a rerun cut off and resumed by `resume_interrupted`. They cover a refused
  `start` that keeps the in-memory failure, and `outcome` in the status.
- For the status of a held id, a slice 1 test uses a stub engine that appends `run_failed` and
  then waits on a signal. The status reads `running`. The test releases the stub, waits for the
  run's end, not for a time, and reads `failed`. Another test holds a refused request's check
  open the same way and reads the run's state unchanged.
- Slice 2 tests include two requests at once, held open by a stub that waits on a signal and not
  on time, a rerun cut by a stop that resumes at start-up, and the empty-body rule.
- `crates/workcell/src/api/tests.rs` is over the file size limit, so slice 2 adds a new test file.
- No live check is planned, now or as a follow-up. A rerun adds no sandbox, gateway or credential
  behaviour, and the stub tests can see every send.
