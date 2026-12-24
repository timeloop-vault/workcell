# 0025. Run input, step results and runtime expressions

- Status: Accepted
- Date: 2026-12-21
- Amended: 2026-12-21 (ADR-0027, Accepted: the task `if` is evaluated and `set` joins the subset)
- Amended: 2026-12-21 (ADR-0028, Accepted: data flow on `do`, `for` and `try`)

## Context

What exists today:

- `POST /v1/runs` takes an untyped `input` (any JSON, default null). The executor receives it,
  but no step can read it.
- An agent step outputs the turn record `{ stop_reason, text, denied }`. `text` is all the agent's
  message text. The record is stored in the `step_completed` event in the SQLite event log.
- Runtime expressions are stored as opaque strings and never evaluated. `input`, `output` and
  `export` are rejected. [ADR-0014](0014-workflow-engine-skeleton.md) deferred data flow and the
  expression language "to a later ADR". [ADR-0008](0008-workflow-format-serverless-workflow-subset.md)
  lists the complete expression language as outside the subset.

Why now:

- [ADR-0024](0024-a-workcell-runs-one-task.md) makes one run one task, and its reference workflow
  ([`reference-workflow.md`](../reference-workflow.md)) needs parameters at run start and results
  that a later step can read. That is roadmap item N4.
- Control flow (N3: `if`, `for`, `switch`) needs expressions for its conditions. Without an
  agreed language, each of those would invent its own.

The spec text read for this ADR is Serverless Workflow DSL v1.0.3 ("Data Flow" and "Runtime
Expressions" in `dsl.md`, and `dsl-reference.md`). It says every runtime must support jq. Two
points in it are unclear:

- An expression embedded in a longer string appears in two of its examples. No rule defines it.
  The schema defines an expression as the whole string (`^\s*\$\{.+\}\s*$`).
- The `$secrets` variable: the spec's availability table and its prose disagree about where it
  may be used.

The reference sketch in `reference-workflow.md` uses flat names (`.ask`, `.plan.issue`,
`.run_id`) and embedded `${ }`. Neither follows from the spec. It is illustrative only.

The project owner decided the points below on 2026-12-21.

## Decision

### 1. Expression language: jq, evaluated by jaq

Expressions are jq, run by [jaq](https://github.com/01mf02/jaq), a pure-Rust jq. It is MIT
licensed, its own crates forbid `unsafe`, its core is audited and it is actively released. It
compiles an expression up front, so a bad one is refused when the workflow is parsed.

jaq is a new dependency. It is not in the preferred list of
[ADR-0006](0006-implementation-language-rust.md), which has no expression crate. The reason: the
spec requires jq, and a pure-Rust implementation keeps the build free of a C toolchain. Crates:
`jaq-core` 3.1, `jaq-std` 3.0 (default features off) and `jaq-json` 2.0 (`serde`). Thirteen
crates enter `Cargo.lock`: bstr, foldhash, hifijson, jaq-core, jaq-json, jaq-std, num-bigint,
num-integer, once_cell, regex-automata, ryu, self_cell and typed-arena. All are pure Rust.

### 2. Strict mode: whole-string expressions only

A string is an expression only when the whole string is `${ ... }`, with optional leading and
trailing whitespace. A string that has `${` anywhere else is refused at parse time. This avoids
sending `${ .ask }` to an agent as literal text. Text with values uses jq interpolation:
`${ "Refine: \(.ask)" }`.

### 3. No outside world, deterministic

Not loaded: `env`, `now`, `input`, `inputs`, `halt`, `halt_error`, `debug`, `stderr`, the
local-time and date functions, the regex functions (`test`, `match`, `sub` and the rest), the
extra math functions, and `@html`, `@uri` and `@base64`. `import`, `include` and `module` are
refused. `$ENV` does not exist. `error(...)` works. `contains`, `startswith`, `endswith` and
`ltrimstr` work.

Determinism matters because resume replays expressions (point 8).

### 4. Variables follow the spec's availability table

Provided: `$workflow` (`id` is the run id, `input` is the raw run input), `$task` (`name`,
`reference`), `$context`, `$input` and `$output`. Never provided: `$secrets`, `$runtime` and
`$authorization`. Secrets are passed by reference and resolved by the proxies, never by value
([ADR-0003](0003-no-secrets-in-the-sandbox.md)), so no expression may read one. Using an
undeclared variable fails at parse time.

| Place | `.` is | Variables |
| --- | --- | --- |
| workflow `input.from` | raw run input | `$workflow` |
| task `input.from` | raw task input | `$context`, `$task`, `$workflow` |
| task definition (`with.prompt`, `with.cwd`) | transformed task input | `$context`, `$input`, `$task`, `$workflow` |
| task `output.as` | raw task output | `$context`, `$input`, `$task`, `$workflow` |
| task `export.as` | transformed task output | `$context`, `$input`, `$output`, `$task`, `$workflow` |
| workflow `output.as` | last task's transformed output | `$context`, `$workflow` |

### 5. Data model: the spec's, exactly

1. The raw run input goes through workflow `input.from` (default: identity). The result is the
   first task's raw input and the initial `$context`.
2. For each task, `input.from` (default: identity) gives the transformed input. That is `.` and
   `$input` in the task definition.
3. The task runs. `output.as` (default: identity) gives the transformed output. It is the next
   task's raw input.
4. `export.as` (default: keep the context) replaces `$context`.
5. The run output is workflow `output.as` (default: identity) over the last executed task's
   transformed output.

`from` and `as` are a `${ }` string, or an object or array whose nested strings may be
expressions. A bare string that is not an expression is refused.

There is no implicit "results by step name". A step that a later step must read exports itself.

### 6. Run input is untyped

`POST /v1/runs` keeps taking `input` (any JSON, default null). `input.schema`, `output.schema`
and `export.schema` are refused as outside the subset. Required fields and defaults are written
in expressions:

- `$workflow.input.ask // error("ask is required")`
- `$workflow.input.max_rounds // 5`

Known cost: a bad input is not refused at `POST`. It fails the first step that reads it.

### 7. Agent step result

An agent step's raw output is still the turn record `{ stop_reason, text, denied }`.

A new optional step field, `with.result: json`, asks for more. The engine takes the last fenced
`json` code block in `text`, or the whole text when there is none. It parses that and adds it as
`json` in the output. If it does not parse, the step fails. The JSON is not checked against a
schema.

### 8. Where results live, and limits

The raw output is stored in the `step_completed` event, as before. A step result whose JSON is
larger than 1 MiB (1,048,576 bytes) fails the step. Nothing is truncated, and nothing is spilled
to a file.

Transformed values and `$context` are not stored. On resume the engine replays `input.from`,
`output.as` and `export.as` over the stored raw outputs. That is sound because expressions are
deterministic (point 3). The event log schema version stays 1.

### 9. Expression failures

A bad expression is refused when the workflow is parsed: syntax, unknown function, unknown
variable, embedded `${`. An expression that fails while running (a jq error, `error(...)`, or no
value) fails the step, and so the run. Only the first value an expression yields is used.
Yielding none is an error.

An expression that fails before the step runs (`input.from`, `with.prompt`, `with.cwd`) fails the
step. An expression that fails after the step ran (`output.as`, `export.as`) fails the run but
keeps the step completed, with its result in the event log. A re-run replays the same error and
does not call the agent again. The alternative, marking the step failed so that a re-run executes
it again, would pay for a second agent turn that fails the same way, because expressions are
deterministic and a run cannot resume with a changed workflow.

Error messages carry the expression source and a scrubbed jaq message, not the data, because the
data may be agent output. `error(.field)`, written by the workflow author, does echo that field.

### 10. Resource bounds: trust the author, bound the data

jaq takes no countermeasures against resource exhaustion, and its README says so. An expression
can loop forever (`repeat(1)`) or overflow the stack (`def f: 1+f; f`), which aborts the process.

Expressions come from the workflow file, which the operator installs, so the author is trusted.
The data comes partly from agents and is untrusted, but data alone costs in proportion to its
size, and the size is bounded by the 1 MiB result limit. This is an accepted risk, recorded here.

### 11. Backward compatibility

A workflow that uses none of the new keys parses, serialises and runs as before. Runs already in
an event log still resume, because the engine compares the stored workflow JSON. A workflow
without the new keys has the same run output as before: the last agent step's raw output. One
visible change:

- A string value that contains `${` is now an expression, or an error.

### 12. Scope limits of this slice

- Expressions are evaluated in `with.prompt`, `with.cwd`, `input.from`, `output.as` and
  `export.as`.
- `agent`, `session` and `permissions` must be literals.
- The task `if` is stored but not evaluated. That is control flow (roadmap N3).
- Data-flow keys on a container task (`do`, and the kinds that cannot execute yet) are refused at
  run start for now. N3 gives containers their data flow.
- `set` stays outside the subset.

### Example

The tested form is `crates/workcell-engine/tests/fixtures/dataflow.yaml`.

```yaml
do:
  - plan:
      call: agent-session:1.0.0@default
      with:
        agent: planner
        prompt: '${ "Plan this: \($workflow.input.ask)" }'
        cwd: /work/repo
        result: json
      export:
        as: '${ $context + { plan: .json } }'
  - implement:
      call: agent-session:1.0.0@default
      with:
        agent: coder
        prompt: '${ "Implement: \($context.plan.title). Planner said: \(.text)" }'
        cwd: /work/repo
output:
  as: '${ { title: $context.plan.title, summary: .text } }'
```

## Alternatives considered

**Expression language**

- An own path-only subset. No dependency and bounded cost, but it is not jq. Control flow
  conditions (N3) would then force a home-made language.
- CEL. Friendly to sandboxes, but it is not the spec's language. (agentgateway uses CEL for its
  own config; that is a separate matter.)
- libjq bindings. They need a C toolchain and are stale.
- JSONPath, JMESPath or string templates. Not jq, so not conformant.

**Interpolation inside strings**

- Define embedding, so `"Refine: ${ .ask }"` works. The spec gives examples but no rule, so we
  would be guessing a grammar. A string that is almost an expression would also pass silently as
  literal text.
- Chosen: whole string only, embedded `${` refused. jq interpolation covers the need.

**Data model**

- Auto-export each step's output by step name. Shorter workflows, but it is not the spec model,
  and it holds every output in the context for the whole run.
- One flat document, as in the reference sketch (`.ask`, `.plan.issue`). The same objection, and
  `.` would mean different things in different places.
- Chosen: the spec's model exactly. Workflows are a little more verbose but conformant.

**Run input schema**

- Validate with a JSON Schema crate now. It would refuse a bad input at `POST`. It adds a
  dependency and does not fill in `default` values, so defaults still need expressions.
- A small validator of our own. It would be a partial JSON Schema nobody can predict.
- Chosen: untyped now, `input.schema` later (roadmap).

**Agent step result**

- Text only. Simple, but a workflow cannot read structure. jq's `fromjson` on `.text` fails
  easily, because agent text is often prose around a JSON block.
- JSON always. A step that returns prose would fail.
- A result file that the agent writes. It needs a path the sandbox can write and the engine can
  trust, and it is a second channel to secure.
- Chosen: text always, JSON on request (`with.result: json`).

**Step result size**

- Truncate. It silently corrupts JSON and hides the loss.
- Spill to a file. It adds a store beside the event log, and resume must find it again.
- Chosen: fail the step over 1 MiB. The limit is a constant for now.

**Evaluation guard**

- Refuse `def`, `repeat` and `recurse`. It removes the loops, but also useful jq, and it does
  not stop a deep recursion built another way.
- Run each evaluation on a guarded thread with a time limit. A timed-out thread cannot be
  stopped, and a stack overflow still aborts the process.
- Chosen: trust the author, bound the data.

## Consequences

Good:

- Steps can read the run input and each other's results, with a language the spec requires.
- Bad expressions are caught when the workflow is parsed, not in the middle of a run.
- Expressions are deterministic, so resume can replay them. The event log stays at version 1.
- The same `output` and `export` path serves the command step (N1) and the HTTP step (N2).
- Our own crates still forbid `unsafe`.

Bad:

- Thirteen new crates, all pure Rust, to audit and update.
- Workflows are more verbose than the reference sketch, because a step must `export` what a
  later step reads.
- No regex in expressions.
- A bad run input is found only when a step reads it.
- A hanging expression hangs its run. There is no cancel API yet (an existing roadmap item).
- The 1 MiB limit is fixed.

Follow-ups (in the roadmap):

- `input.schema` validation with JSON Schema.
- Data flow for container tasks and `set`, with control flow (N3).
- A configurable step-result size limit.
- Results for the command step (N1) and the HTTP step (N2).

## Non-goals

- Evaluating the task `if`, `switch`, `for` and the other control flow (N3).
- Typing or validating the run input or step results.
- Secrets in expressions.
