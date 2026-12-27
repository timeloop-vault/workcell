# 0028. Loops, error handling and waits: `for`, `try`/`catch`/`retry`, `wait`, container data flow

- Status: Accepted
- Date: 2026-12-21
- Amended: 2026-12-27 (ADR-0040, Accepted: `$error.status`; the type `interrupted`, Workcell's
  own; an HTTP step's write whose outcome is unknown is not run again)

## Context

What exists today:

- [ADR-0027](0027-conditional-control-flow.md) made `if`, `switch`, `set` and forward `then`
  run. It refused `for`, `try`, `wait`, `listen` and `fork` at run start. It left open the step
  identity of a task that runs more than once, and the data flow on containers. Its follow-ups
  name both, and `try` and `wait`.
- A step path is `{list_path}/{index}/{name}`, and a nested list adds `{path}/do`. Replay is keyed
  on the path alone. This works while each task runs at most once. A loop or a retry runs the same
  task again.
- [ADR-0025](0025-run-input-step-results-and-expressions.md) left data flow on containers (N3) for
  later (its point 12 and its follow-ups).
- [ADR-0024](0024-a-workcell-runs-one-task.md) lists "What a cell does when a loop hits its cap"
  as an open question.
- [ADR-0008](0008-workflow-format-serverless-workflow-subset.md) names `for`, `try`/`catch` with
  `retry`, and `wait` as part of the subset.
- The reference workflow in [`reference-workflow.md`](../reference-workflow.md) writes a loop cap
  as `in: [range(cap)]` plus a `while` condition. The list length is the cap.

Why now: roadmap item N3, second part. This ADR covers loops, error handling, waits and
container data flow.

The spec read is Serverless Workflow DSL v1.0.3. It does not say what a loop does when its list
runs out while `while` is still true. In the spec this is a normal end. The project owner decided
the points below on 2026-12-21.

## Decision

### 1. Step identity: the pass or attempt number is in the path

A `for` task at path `P` runs its body for each pass `k` (0-based) as the list
`{P}/for/{k}/do`. A `try` task at path `P` runs its body for each attempt `k` (0 is the first
try) as the list `{P}/try/{k}/do`. The `catch.do` list of a `try` is `{P}/catch/do`.

```
/do/1/work-loop/for/2/do/0/build        task build, in pass 2 of the loop work-loop
/do/0/guarded/try/1/do/0/build          task build, in attempt 1 (the first retry) of guarded
/do/0/guarded/catch/do/0/report         task report, in the catch list of guarded
```

Every pass and every attempt is its own set of steps. Replay stays keyed on the path alone. The
event log needs no schema change: the schema version stays 1.

A container (`do`, `for`, `try`) writes no step record of its own when it runs, as `do` does
today. It gets a record only when it is skipped (the rule of ADR-0027) or when it fails itself.
A `for` fails itself on a broken `in`, a broken `while`, or a loop cap reached.

### 2. `for`

```yaml
- work-loop:
    for:
      each: round
      in: '${ [range($workflow.input.max_work_rounds)] }'
      at: n
    while: '${ .verdict == "needs-work" }'
    do:
      - build: ...
      - review: ...
```

The keys are `for.each`, `for.in`, `for.at` (optional, default name `index`), `while` (a sibling
key of `for` on the task, as in the spec) and `do`.

The engine runs a `for` like this:

1. The task `if` and `input.from` apply as for any task. The transformed input is the loop's
   input.
2. `for.in` is evaluated once, at loop entry. It must give an array. Otherwise the `for` step
   fails, like a broken `if`.
3. For each item, the engine binds the loop variables and evaluates `while`, if present. This
   happens before every pass, the first one included. If `while` is false, the loop ends
   normally. Otherwise the body runs as pass `k`.
4. Each pass receives the output of the previous pass as its input. Pass 0 receives the loop
   input. `$context` is not reset between passes.
5. `while` and `for.in` are pure expressions. Nothing is recorded for them. A rerun evaluates
   them again over the replayed data.

Loop variables: `$<each>` and `$<at>` (default `$index`) are visible in `while` and in every
expression of the tasks inside the body, at any depth. An inner loop shadows an outer one with the
same name. The parser refuses an `each` or `at` name that equals a built-in (`context`, `input`,
`output`, `task`, `workflow`, `error`), and an `each` equal to `at`. The error names the path and
the name. A name must be a plain identifier: a letter or underscore, then letters, digits or
underscores. Expression checks at parse time know the loop variables in scope.

#### The cap rule

The list in `for.in` is the cap. When the list runs out, the engine evaluates `while` once more,
with the loop variables still bound to the last pass's item and index. If it is false, the loop
ends normally. If it is true, the loop cap is reached. An empty list never hits the cap. A loop
without `while` ends normally when the list runs out.

When the cap is reached, the engine records `step_started` and then `step_failed` on the `for`
path, with the error kind `loop_cap_reached`. The message starts with `loop cap reached:` and
names the path and the number of passes. The run fails at that path. A `try` never catches it.

This differs from the spec, where a list running out is always a normal end. We chose it so that
the caps of the reference workflow stop a run that does not converge.

Failing the run is the behaviour until the Waiting run state and the approval API exist. Then a
loop cap becomes a pause for a human, who can continue or stop the run. This settles, for now,
the open question in ADR-0024.

#### Flow directives in a pass

`then: <task name>` jumps forward in the same list, as in ADR-0027. The check at run start covers
loop bodies too. `then: exit` ends the current pass only: the rest of the pass is skipped with
reason `exited`, then `while` is checked and the next pass runs. `then: end` ends the whole run.
Later passes never start, so they have no records. The `then` of the `for` task applies after the
loop ends.

### 3. `try`, `catch` and `retry`

```yaml
- guarded:
    try:
      - build: ...
      - test: ...
    catch:
      retry:
        limit:
          attempt:
            count: 2
        delay:
          seconds: 5
      do:
        - report: ...
```

The parser keeps the same surface: `catch.retry` (`limit.attempt.count` and `delay`) and
`catch.do`. The parser refuses these keys as outside the subset: the catch filters `errors`, `as`,
`when` and `exceptWhen`, the retry keys `backoff`, `jitter`, `when` and `exceptWhen`, and
`limit.attempt.duration`. It also refuses a retry `count` of 0.

- `catch` catches any failed step inside the try body, at any depth. The nearest enclosing `try`
  wins. This covers an executor failure, a permission denial, a cancelled step, a broken
  expression and a result that is too large. A loop cap reached is the exception: it is never
  caught.
- `limit.attempt.count` is the number of retries after the first try. The body runs at most
  `count + 1` times.
- When attempt `k` fails and retries are left, the engine waits for `delay`, if set, with an
  in-process timer. Then it runs the whole body again as attempt `k + 1`, with the same input as
  attempt 0. `$context` exports made by the failed attempt are not rolled back.
- When no retries are left, or there is no `retry`, and `catch.do` exists, the engine runs it. Its
  input is the (transformed) input of the `try`. `$error` is visible in every expression inside
  it, at any depth. If there is no `catch.do`, the failure is not caught, and the run fails at the
  failed step as it does today. A `try` with no retries left and no `catch.do` does not catch: the
  failure passes to the next enclosing `try`, and only when none can take it does the run fail.
- A failure inside `catch.do` is not caught by the same `try`. An outer `try` may catch it.

The `$error` object has the shape of the spec's error:

```json
{ "type": "https://serverlessworkflow.io/spec/1.0.0/errors/runtime",
  "title": "...", "detail": "<message>", "instance": "<failed step path>" }
```

`type` uses the standard type URIs, under `https://serverlessworkflow.io/spec/1.0.0/errors/`:

| Failure | `type` ends in | `title` |
|---|---|---|
| expression failure (step failure kind `expression`) | `expression` | Expression Error |
| permission denied | `authorization` | Authorization Error |
| anything else | `runtime` | Runtime Error |

There is no `status` field.

An expression failure is recorded in `step_failed` with kind `expression`. This covers a broken
`if`, `input.from`, `for.in`, `while`, `set` and `output.as`. Before this change it was recorded as
`failed`.

The engine records each caught failure as a new event kind, `error_caught`. It is written on the
`try` path, with the attempt number `k`. Its payload is:

```json
{ "step_path": "<failed path>", "error": { "...": "the $error object" },
  "action": "retry" }
```

`action` is `retry` or `catch`. The `events.kind` column is text, so there is no schema change.

Replay: the fold collects the caught failures. When the walk reaches a step whose failure was
caught, it does not run the step. It raises the recorded error again and takes the recorded
action. A step that failed with no `error_caught` after it (a crash in between, or an uncaught
failure) runs again on a rerun, with the next attempt number, as today. A retry delay is waited
again on a rerun, unless the next attempt already has events.

Status: the failed steps of a caught attempt stay listed as failed, and the run can still
complete.

### 4. `wait`

`wait` is a leaf step. The engine converts the model duration (both the ISO 8601 form and the
parts form) to a standard duration. A value that cannot be represented is a typed error. The step
records `step_started` with `{ "wait": <duration as written> }`, sleeps with an in-process timer,
and then records `step_completed` with its transformed input passed through as the output. Data
flow keys are allowed, as on `set`.

On replay a completed wait is not waited again. A restart of `workcell serve` loses a running
`wait` and a retry delay. They start again in full on resume, except a retry delay when the next
attempt already has events (section 3). A `wait` has no such exception. Durable waits are roadmap
N11.

### 5. Data flow on `do`, `for` and `try`

`input`, `output` and `export` are now allowed on `do`, `for` and `try`, with the meaning of the
spec:

- `input.from` shapes the raw input of the container. The result is what the first inner task
  receives. For a `for` it is the loop input. For a `try` it is the input of every attempt and of
  `catch.do`.
- The raw output of a container is the output of the last inner task that ran. For a `for` it is
  the output of the last pass. For a `try` it is the output of the successful attempt, or of
  `catch.do`. A container where nothing ran passes its input through.
- `output.as` shapes that output, with `$input` as the transformed input of the container.
  `export.as` updates `$context`. Then the `then` of the container applies. These are the same
  functions as for leaf tasks.
- Nothing is stored. Replay evaluates them again, by the rule of ADR-0025.
- `then: end` ends the run at once. The `output.as` and `export.as` of the enclosing containers
  are not applied, and the run output is the output of the last task that ran. A workflow that
  wants them applied leaves the container with `then: exit`.

`switch` keeps refusing data flow keys at run start. `listen` and `fork` stay refused.

An [explainer](../explainers/loops-retries-and-waits.html) shows these flows. Non-normative: the
text is authoritative.

### 6. What this changes in earlier ADRs

ADR-0024, ADR-0025 and ADR-0027 are accepted and are not edited. This ADR changes these
statements:

- ADR-0027 point 2 and its "Repetition will come only from `for` with a cap": repetition now
  comes from `for` and from `try` attempts. The step path stays a unique identity because the
  pass or attempt is part of it.
- ADR-0027 point 4 and ADR-0025 point 12 ("N3 gives containers their data flow"): data flow is
  allowed on `do`, `for` and `try`. It stays refused on `switch`.
- ADR-0027 point 14: `for`, `try` and `wait` are no longer refused as not executable yet. `fork`
  and `listen` still are.
- ADR-0027 point 9: `then: exit` inside a `for` body ends the pass. Elsewhere it ends the
  current list, as before.
- ADR-0024, open question on the loop cap: failing the run is the answer for now, until the
  Waiting state and the approval API exist.

## Alternatives considered

**Step identity per pass**

- A separate iteration field next to the path. It needs a schema change, every lookup needs the
  path plus the iteration, and nested loops need a list of iterations.
- Chosen: the pass number in the path. Replay keeps one key and nesting comes for free.

**Where loop values are visible**

- Put the item and index under `$task`. It differs from the format, where the loop names its own
  variable.
- Chosen: `$<each>` and `$<at>` (default `$index`).

**What a loop cap is**

- The plain spec rule: a list that runs out is always a normal end, with or without an
  engine-wide ceiling on passes. The caps of the reference workflow would never stop a run, and
  the follow-up human pause does not exist yet.
- Make the loop cap catchable by `try`. It softens the cap. It must be revisited with the pause.
- Chosen: the list ran out while `while` is still true fails the run, and nothing catches it.

**What `then: exit` does in a loop**

- Make it a loop break. It gives one word two meanings: leave the list, and leave the loop.
- Chosen: it ends the pass only, so it means the same as in any other list.

**What a retry runs**

- Retry only the failed task and use the attempt counter for it. It differs from the format,
  where the `try` body is retried as a whole. It also mixes retries with reruns after a crash,
  which also count attempts.
- Chosen: rerun the whole body as a numbered attempt.

**What `catch` can filter**

- Support `catch.when`, `exceptWhen`, `errors` and `as` now. There is no need yet: the reference
  workflow catches everything.
- Chosen: catch all, with the `$error` object. The keys stay refused.

**Loop output**

- Make the output of a loop a list of the outputs of its passes. It differs from the format, and
  the list grows against the 1 MiB result limit.
- Chosen: the output of the last pass.

**Where data flow is allowed**

- Only on `do`. It would leave `for` and `try` with no way to shape their input and output.
- Chosen: `do`, `for` and `try`.

**Apply container `output.as`/`export.as` on `end`**

- Not chosen: `end` would stop being an immediate stop, and a container expression could fail
  while the run is ending.
- Chosen: `end` skips them. `then: exit` is the way to leave a container with them applied.

**Roll `$context` back to the try entry on retry**

- Not chosen: loops carry `$context` between passes the same way, replay needs nothing extra,
  and `catch.do` can see what the failed attempt exported.
- Chosen: keep the exports of a failed attempt.

## Consequences

Good:

- The reference workflow's loops, retries and waits run.
- Every pass and every attempt is visible in the log and in the status, by its own path.
- Replay is exact: a caught failure is replayed from its record, not run again.
- No schema change. The event log version stays 1.
- A loop that does not converge stops the run with a named error.

Bad:

- The status list grows with every pass and every attempt.
- Tasks that succeeded in a failed attempt run again in the next attempt.
- `$context` exports made by a failed attempt are not rolled back.
- A workflow cannot yet catch only some errors.
- The cap rule differs from the spec. A workflow written for another runtime may behave
  differently here.
- A restart of `workcell serve` loses a running `wait` and a retry delay, until durable waits.
- A visible change to the event log: an expression failure is now recorded in `step_failed` with
  kind `expression`, where it was recorded as `failed` before.

Still refused. The engine refuses at run start: `listen`, `fork` and data flow keys on `switch`.
The parser refuses as outside the subset: catch filters (`errors`, `as`, `when`, `exceptWhen`),
retry `backoff`, `jitter`, `when` and `exceptWhen`, `limit.attempt.duration`, and a retry `count`
of 0.

Follow-ups:

- The Waiting run state and the approval API. They turn the loop cap into a pause for a human.
- Durable waits (roadmap N11).
- The status lists the failed step of a caught attempt as `failed` while the run completes.
  Nothing marks it as caught. Marking caught failures in the status is deferred.
- Update `docs/architecture.md`, the roadmap and `reference-workflow.md` when the code lands.

## Non-goals

- `listen` and `fork`.
- Catch filters and retry backoff or jitter.
- Rolling back `$context` after a failed attempt.
- A loop cap that a workflow can catch.
