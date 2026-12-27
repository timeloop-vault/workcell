# 0027. Conditional control flow: `if`, `switch`, `set` and forward `then`

- Status: Accepted
- Date: 2026-12-21
- Amended: 2026-12-21 (ADR-0028, Accepted: `for`, `try` and `wait` run; data flow on `do`, `for` and
  `try`; `then: exit` in a `for` body ends the pass)
- Amended: 2026-12-27 (ADR-0040, Accepted: an HTTP step's write whose outcome is unknown is not
  run again when a started step is resumed)

## Context

What exists today:

- The engine plans the agent steps up front and runs them in order, honouring `then: exit` and
  `then: end`. See [ADR-0014](0014-workflow-engine-skeleton.md).
- A task `if`, a `switch` task and a `then` that names a task are parsed, but a run that contains
  one is refused at start with `NotExecutableYet`. The `set` task is outside the subset.
- [ADR-0025](0025-run-input-step-results-and-expressions.md) added jq expressions and data flow
  (`input.from`, `output.as`, `export.as`) for agent steps. It stored the task `if` without
  evaluating it, left `set` outside the subset, and named control flow (N3) as a non-goal.
- Only agent steps appear in the event log and in the run status.

Why now: roadmap item N3. The reference workflow in
[`reference-workflow.md`](../reference-workflow.md) needs `if` to gate steps, `switch` to branch
on a result, and `set` to build values for the run context. Loops (`for`) come in a later slice.
This ADR covers the conditional part only.

The spec read for this ADR is Serverless Workflow DSL v1.0.3 (`dsl.md`, `dsl-reference.md`). It is
silent or ambiguous on these points:

- The type that an `if` or a `when` expression returns. It does not say whether a non-boolean
  result is allowed, or what it means.
- The order in which switch cases are tried, and what happens when no case matches.
- What a `switch` task outputs.
- What a `set` task outputs.
- Whether the `output.as`, `export.as` and `then` of a skipped task still apply. For `if` it says
  only: "The task is considered skipped if not run, and the *raw* task input becomes the task's
  output."
- Whether `then: <task name>` may jump backward. On scope it says only: "Flow directives may only
  redirect to tasks declared within their own scope."
- A phase for a skipped task. The spec has no `skipped` status phase.

The project owner decided the first four points of the Decision on 2026-12-21. The rest fill the
gaps above and are stated here so that the code and the docs have one source.

## Decision

### 1. Conditions are boolean only

A task `if` and a switch case `when` must evaluate to `true` or `false`. Any other result (null,
string, number, array, object) is an error. The engine fails the run at that task. An expression
that fails to evaluate is an error in the same way. For an `if` the task is recorded as a failed
step (see section 10), so the step list of the failed run shows which task stopped it.

### 2. `then: <task name>` jumps forward only

A `then` that names a task must name a task that comes later in the same list. This holds for a
task's `then` and for a switch case's `then`. The engine refuses a target at or before the jumping
task when the run starts, with a named error. So every task runs at most once per run, and the
step path stays a unique step identity. Repetition will come only from `for` with a cap.

### 3. Every executed leaf task is a step, and a task that did not run is listed

An agent step, a `set` task and a `switch` task are steps in the event log and the run status. A
task that did not run is listed as `skipped`, with a reason. On resume the engine replays recorded
outcomes from the log. It does not decide them again (see point 12 for the `do` case).

### 4. Data flow on `do` and `switch` stays refused

`input`, `output` and `export` on a `do` container stay refused at run start. The same holds for a
`switch`. They are allowed on agent steps and on `set`. `if` and `then` work on every executable
task, including `do`. The reference workflow does not need data flow on a container: its `set` is a
leaf task with its own `export.as: '${ $context + . }'`.

### 5. Skip reasons

There are four:

| Reason | Meaning |
| --- | --- |
| `condition` | the task's own `if` was false |
| `jumped` | passed over by a `then: <task name>` |
| `exited` | cut off by `then: exit` |
| `ended` | cut off by `then: end` |

A task skipped by `if` passes its raw input through unchanged as its output, as the spec says. Its
`input.from`, `output.as`, `export.as` and `then` are not applied. So a skipped task never
triggers a jump, an exit or an end. Flow continues with the next task in the list.

A skipped container (`do`) is one skipped record, under its own task path
`{list_path}/{index}/{name}`. Its children are not listed.

### 6. Where conditions are evaluated

`if` and `when` are evaluated against the task's raw input (`.`). The variables are `$context`,
`$task` and `$workflow`. There is no `$input` and no `$output`, as in the spec's expression table.
`$task` is the task that carries the `if`, or the switch for a `when`. The expressions are jq, with
the rules of ADR-0025: whole-string `${ }`, deterministic, checked at parse time.

### 7. `switch`

- The engine tries the cases in declaration order. The first case whose `when` is true wins.
- A case without `when` is the default. It is taken only if no `when` case is true, wherever it
  is declared. A switch may have at most one default.
- Every case must have a `then`. The parser refuses a case without one. Use `then: continue` to
  go on with the next task.
- If no case matches and there is no default, the switch task's own `then` applies. Its default is
  `continue`, that is, the next task. A matched case's `then` replaces the task's own `then`.
- The `then` in the recorded result is the effective directive: the matched case's, else the
  task's own, else `continue`.
- The switch passes its raw input through unchanged as the data that flows on. `$context` is not
  changed.
- The recorded result of the step is the decision:
  `{ "case": <case name or null>, "then": <"continue" | "exit" | "end" | task name> }`.

### 8. `set`

The value of `set` is an object, or a single `${ }` expression string (the spec says "map /
string"). Strings inside the object that are whole-string `${ }` expressions are evaluated, by the
same rule as other values in ADR-0025. They are evaluated against the task's transformed input,
with the variables of a task definition: `$context`, `$input`, `$task` and `$workflow`.

The evaluated value is the task's raw output. It reaches `$context` only through `export.as`, for
example `export.as: '${ $context + . }'`. The 1 MiB step result limit of ADR-0025 applies.

### 9. Flow directives

- `then` on a `do` applies after its list finishes, normally or through an inner `exit`.
- `exit` ends the current list only. At top level that ends the run normally.
- `end` ends the run normally from any depth.
- After either, workflow `output.as` applies to the data flowing at that point, and the run is
  `completed`.

### 10. Event log

There is one new kind, `EventKind::StepSkipped`, stored as `step_skipped`. The payload is
`{ "reason": "condition" | "jumped" | "exited" | "ended" }` and the event carries the step path. A
skip is not an attempt: attempt counters are not bumped. There is no schema change, because the
kind is text. The event log schema version stays 1.

`set` and `switch` write `step_started` and then `step_completed`, like agent steps, and attempt
numbers work the same way.

| Construct | Recorded |
| --- | --- |
| agent step | `step_started`, `step_completed` with the turn record (as before) |
| `set` | `step_started` `{ "set": <value as written> }`, `step_completed` `{ "output": <evaluated value> }` |
| `switch` | `step_started` `{ "switch": <cases, in the engine's JSON form of its model> }`, `step_completed` `{ "output": <decision> }` |
| task with a false `if` | `step_skipped` `{ "reason": "condition" }` |
| task passed over by `then` | `step_skipped` `{ "reason": "jumped" }` |
| task cut off by `exit` | `step_skipped` `{ "reason": "exited" }` |
| task cut off by `end` | `step_skipped` `{ "reason": "ended" }` |
| `if` error or non-boolean `if` | `step_started` `{ "if": <expression as written> }`, then `step_failed`, then `run_failed` with the step path |
| switch case `when` error | `step_started`, then `step_failed`, then `run_failed` with the step path |
| `do` container | nothing of its own when it runs; one `step_skipped` when it is skipped; `if` error as above |

An `if` error counts an attempt for the task, even though the task did not start to run, so that
the step list of a failed run shows which task stopped it. This holds for every task that can
carry an `if`: agent step, `set`, `switch` and `do`. A `do` with a broken `if` appears in the step
list as a failed step under its own path. A rerun evaluates the `if` again, so the same broken
`if` fails again with the next attempt number. A `when` error happens inside a switch that has
already started, so that attempt ends with `step_failed`. A rerun retries the switch with the next
attempt number. The message of `run_failed` is prefixed with the path.

### 11. The run walk replaces the static plan

The engine walks the task tree at run time, one task at a time, depth first. For a task at index
`i` of a list:

1. The path is `{list_path}/{i}/{name}`, as before. A nested list adds `{path}/do`. Set `$task`.
2. If the log has `step_skipped` with reason `condition` for this path, replay the skip: no
   evaluation, no event. Go to the next task.
3. If the log has a completed result for this path, replay it (step 5, without executing or
   writing). The `if` is not evaluated again. A `do` container has no result of its own, so its
   `if` falls through to step 4.
4. Otherwise evaluate `if`, when present. An error or a non-boolean result counts an attempt,
   appends `step_started` with `{ "if": <expression> }`, then `step_failed`, and fails the run at
   this path (`run_failed`). This applies to a `do` too. A false result appends `step_skipped`
   with reason `condition` and moves to the next task.
5. Execute by kind:
   - agent step: as before.
   - `set`: `step_started`, `input.from`, evaluate, size check, `step_completed`, then `output.as`
     and `export.as` exactly as for an agent step.
   - `switch`: `step_started`, evaluate the cases, `step_completed` with the decision. On replay
     the engine reads the decision from the recorded result and looks the case name up in the
     workflow. Flowing data and `$context` are unchanged.
   - `do`: descend into its list.
6. Apply the directive: the matched switch case's `then`, else the task's own `then`, else
   continue.
   - continue: the next task.
   - `<task name>`: record every task between this one and the target, in the same list, as
     skipped with reason `jumped`. Continue at the target.
   - `exit`: record the rest of the current list as skipped with reason `exited`. Leave the list.
     The owning `do`'s own `then` applies next.
   - `end`: record the rest of the current list and of every enclosing list as skipped with
     reason `ended`. Finish the run normally.

The engine writes a passed-over record only for a path that has no `step_skipped` record yet. A
rerun after a crash between a step's completion and these writes fills in the missing records and
writes no duplicates. The records are written before `run_completed`. A failed run does not list
the tasks it never reached, as today.

### 12. Replay

Replay stays sound for the reason in ADR-0025 point 3: expressions are pure. They have no clock,
environment or I/O, so the same inputs give the same answer. Recorded outcomes are read from the
log: a completed result, a skip, or a switch decision.

- A false `if` is recorded (`step_skipped`, reason `condition`) and replayed without evaluation.
- A true `if` leaves no record of its own. For an agent, `set` or `switch` task, the recorded
  step result stands in for it: the `if` is not evaluated again once the step has completed.
- For a `do` container, or for a step that started but did not complete, the `if` is evaluated
  again on rerun. That is safe because expressions are pure and `$context` and the flowing data
  are rebuilt from the log.
- A broken `if` is evaluated again on rerun and fails again, with the next attempt number.

Transformed values and `$context` are still not stored. The engine rebuilds them by replaying
`input.from`, `output.as` and `export.as` over the stored raw outputs, now including the outputs
of `set` and `switch` steps.

`UnknownSwitchCase` is an engine error of the same class as a corrupt log. The workflow stored at
run start is compared on every rerun, so a recorded case that the workflow lacks means the log was
altered. The run call returns the error and the engine does not write `run_failed` for it. In
`workcell serve` the run registry catches any engine error from a run it started or resumed and
appends `run_failed` itself, so the run then reads as failed.

### 13. Status and REST

The step status gains the state `skipped` and a `skip_reason` field. The REST step body (`StepBody`)
has the same two: `state` takes the new value `skipped`, and `skip_reason` is one of `condition`,
`jumped`, `exited` or `ended` (the `SkipReason` schema). `skip_reason` is null for steps that are
not skipped. `attempts` is 0 for a skipped step. A task with a broken `if` is listed as `failed`
with its attempts, including a `do` container. Run phases are unchanged. The spec has no
`skipped` phase, so this is an engine addition.

### 14. Run start validation

- Allowed: `if` on agent, `set`, `switch` and `do` tasks; `then: continue`, `exit`, `end` or a
  forward task name; `switch`; `set`; data-flow keys on agent steps and `set`.
- Refused with a named error: a backward or self jump, in a task `then` or a switch case `then`.
  The error is `BackwardJump`, raised at run start. A replay raises `UnknownSwitchCase` when the
  log records a switch case that the workflow does not have (a corrupt log or a changed workflow).
- Refused as not executable yet: `fork`, `for`, `listen`, `wait`, `try`; data-flow keys on `do`
  and on `switch`.
- Expressions in `if`, `when` and `set` get the checks of ADR-0025 where they happen today: syntax
  and undeclared variables, at parse time or run start.

### 15. What this changes in earlier ADRs

ADR-0014 and ADR-0025 are accepted and are not edited. This ADR changes these statements:

- ADR-0014 item 1: a run that contains `switch`, an `if`, or a `then` that names a task no longer
  fails with `NotExecutableYet`. Only `fork`, `for`, `listen`, `wait` and `try` still do. The step
  list is no longer planned up front, and the `LocalEngine` description ("plans the agent steps in
  order") is replaced by the run walk in point 11.
- ADR-0014 item 2: `set` is no longer outside the subset. A `switch` is executable. A `then` that
  names a task is accepted when it is forward.
- ADR-0014 item 3 and ADR-0025 point 12: the task `if` is evaluated. The statement that only
  agent steps appear in the log and the status no longer holds.
- ADR-0025 point 12, last two items: `set` joins the subset. "N3 gives containers their data flow"
  no longer holds: data flow on containers stays refused, and is decided with `for`.
- ADR-0025 non-goals: `if` and `switch` are no longer non-goals. `for` and the rest are.

### Example

```yaml
do:
  - classify:
      call: agent-session:1.0.0@default
      with:
        agent: triager
        prompt: '${ "Classify: \($workflow.input.ask)" }'
        cwd: /work/repo
        result: json
  - route:
      switch:
        - small:
            when: '${ .json.size == "small" }'
            then: quick_fix
        - other:
            then: continue
  - full_plan:
      if: '${ .json.size != "small" }'
      call: agent-session:1.0.0@default
      with:
        agent: planner
        prompt: '${ "Plan: \(.json.title)" }'
        cwd: /work/repo
  - quick_fix:
      set:
        mode: quick
        title: '${ $workflow.input.ask }'
      export:
        as: '${ $context + . }'
```

Here `route` takes `small` and jumps to `quick_fix`. The engine records `full_plan` as skipped with
reason `jumped`. When `route` takes `other`, `full_plan` runs, and `quick_fix` runs after it.

An [explainer](../explainers/conditional-control-flow.html) shows this flow. Non-normative: the
text is authoritative.

## Alternatives considered

**What a condition may return**

- jq truthiness: anything except `false` and `null` counts as true. It is the jq habit, but a
  misspelt field is `null`, so the task is silently skipped. A hard error at the task is easier to
  find than a branch that quietly never runs.
- Chosen: boolean only. It is stricter than the spec, which is silent.

**Jump targets**

- Allow backward jumps. They give uncapped loops, which the reference workflow wants to avoid: no
  task jumps to a named task, so that loop caps bite. A task that runs twice also needs a per-pass
  step identity, which the loops slice will design with `for`.
- Chosen: forward only. It is stricter than the spec, which neither permits nor forbids it.

**What the log records**

- Record only agent steps. Re-evaluate `set` and `switch` on rerun. It is the smallest change, but
  the log would hold no audit trail of the branch taken, and a rerun could not show why a task
  was skipped.
- Chosen: every executed leaf task is a step, and recorded outcomes are replayed.

**Which skipped tasks are listed**

- List only the tasks skipped by their `if`. Simpler, but the status of a finished run would not
  account for every task: a task passed over by a jump or cut off by `exit` would not appear.
- Chosen: also list passed-over tasks, with a reason.

**A broken `if`**

- Fail the run with only `run_failed` and no step record, because the task never started. It
  lost because the step list of a failed run would not show the task that stopped it.
- Chosen: record the task as a failed step (`step_started`, `step_failed`), then fail the run.

**Data flow on `do`**

- Give `do` its `input`, `output` and `export` now. The spec does not define a container's raw
  output, so we would be guessing it. The reference workflow does not need it. It is better
  decided together with `for`, which is also a container.
- Chosen: keep it refused at run start.

## Consequences

Good:

- The reference workflow's gating, branching and context building run.
- A finished run's status accounts for every task: it ran, or it is skipped with a reason.
- A run that failed on a broken `if` lists that task as a failed step.
- The log shows the branch taken, so a run can be audited and resumed without re-deciding.
- Step path is still a unique step identity, so the event log needs no schema change.

Bad:

- Status and REST gain a `skipped` step phase and a skip reason. Clients that match on step phases
  must handle it.
- A run writes more rows: a record for every `set`, `switch` and skipped task.
- The results of `set` and `switch` are stored in the log and appear in prior outputs, so they
  count toward the 1 MiB limit and can be read by anyone who can read the log.
- The engine is stricter than the spec on jumps and on condition types. A workflow written for
  another runtime may be refused.
- A skipped container hides its children: they are not listed.
- The run walk replaces the static plan, so resume logic is more complex.

Follow-ups:

- The loops slice (`for`, with a cap). It must decide step identity per loop pass. Until then the
  path is the identity, because each task runs at most once.
- Data flow on containers, decided together with `for`.
- `try`, `wait`, `listen` and `fork` stay refused at run start.
- Update `docs/architecture.md`, the roadmap and `reference-workflow.md` when the code lands.

## Non-goals

- Loops, and any jump to an earlier task.
- Data flow on `do` and `switch`.
- Truthiness rules for conditions.
- A step per task inside a skipped container.
