# 0015. ACP step executor: event sink, agent table, approver seam, resume order

- Status: Accepted
- Date: 2026-12-19
- Amended: 2026-12-19 (ADR-0016, Accepted, changes two details: the agent table can now come from
  a generated engine config, and the opencode ask-everything value comes from that config instead
  of an engine constant)

## Context

[ADR-0014](0014-workflow-engine-skeleton.md) gave the engine a `StepExecutor` seam. An executor
received a `StepRequest` with no handle to the event log and no knowledge of earlier attempts. The
engine was the only writer of the log, and it logged six event kinds.

The first real executor now exists. It implements [ADR-0010](0010-drive-harnesses-over-acp.md)
(the engine as an ACP client driving a harness) and
[ADR-0013](0013-harness-permission-policy.md) (the engine decides each permission request). That
raised four problems:

- ADR-0010 resumes from the stored session id, and ADR-0013 wants every request and decision
  logged. Both need the executor to write to the log and to read what an earlier attempt wrote.
- ADR-0013 puts the permission ceiling on the agent definition in the generic config. The config
  crate and the generator ([ADR-0004](0004-generic-config-and-generator.md)) do not exist yet, and
  the workflow parser knows nothing about agents.
- ADR-0013 says `ask` holds the request and escalates to a human. There is no approval API and no
  wait-for-approval primitive in the engine yet.
- ADR-0010 asks for a `Harness` abstraction. The two harnesses differ in launch command,
  environment and the effect of a deny.

These choices were made with the project owner on 2026-12-19. This ADR records them. It
implements ADR-0010 and ADR-0013 and does not restate or change them. It extends the executor seam
of ADR-0014 and does not rewrite it.

Related: [ADR-0003](0003-no-secrets-in-the-sandbox.md) (secrets),
[ADR-0007](0007-own-minimal-workflow-engine.md) (engine primitives),
[ADR-0012](0012-sandbox-runtime-in-the-pod.md) (sandbox).

## Decision

### 1. The engine passes each step a step-scoped event sink and its earlier events

The engine stays the only writer of the log. It builds a `StepEvents` handle for each step attempt
over a sink that appends under that step path and attempt number. It puts the handle, and every
event already logged for that step path before the run call began, in the `StepRequest`
(`events`, `prior_events`). An executor may emit only the five ACP kinds below. Emitting any other
kind is refused. A log failure while emitting ends the step.

The log now has eleven event kinds: the six of ADR-0014 and these five, all step events (they carry
a step path and an attempt):

| Kind | Payload fields |
| --- | --- |
| `session_started` | `harness`, `command`, `args`, `env_passthrough` (every pass-through name the harness declares, set or not), `env_fixed` (names), `env_base` (only the base names that were found and passed), `cwd`, `session_id`, `capabilities` (`load_session`, `resume`, `close`), `attach` (`new`, `resumed` or `loaded`), `attach_failed` (the reattach methods tried and failed before the final one: `[]`, `["resume"]` or `["resume","load"]`; names only, no error text; a method whose capability is absent is not listed) |
| `prompt_sent` | `session_id`, `prompt` |
| `permission_decided` | `tool_call_id`, `kind` (null when the request had none), `title`, `action`, `set_by` (`step`, `agent` or `default`), `answer` (`allow_once`, `reject_once` or `cancelled`); for `ask` also `approver` (a name, or null), `waited_ms`, `timed_out` |
| `tool_call_unasked` | `tool_call_id`, `kind`, `title` |
| `turn_ended` | `stop_reason`, `text`, `denied` (a list of `kind` and `title`) |

A tool call is logged as `tool_call_unasked` once, and only when it reaches `in_progress`,
`completed` or `failed` with no permission request for its id. A permission request is marked as
asked synchronously when it arrives. An update for the same tool call that arrives while the answer
is pending is therefore not logged as unasked.

Audit guarantee: no allow without a logged decision. If the `permission_decided` event cannot be
written, the executor does not answer allow. It selects reject-once, or the cancelled outcome if no
reject-once option is offered, and the step fails with an error that names the log failure. This
holds also when the prompt itself errors.

Tool call titles stay in `permission_decided`, `tool_call_unasked` and `turn_ended`, and in the
step output, as ADR-0013 item 9 says. A title can embed command text or a path. The owner accepted
this, because no secrets exist in the sandbox ([ADR-0003](0003-no-secrets-in-the-sandbox.md)).

What is not logged:

- Message text chunks. The final text is in `turn_ended` and in the step output, which is the same
  record.
- Raw tool input.
- Environment values. `session_started` carries variable names only: pass-through, fixed and base.
- The child's stderr. The engine keeps a bounded tail of it for an abnormal exit (item 4). The
  tail never goes into an event or an error message.

### 2. An agent table and a `validate` hook

`AcpExecutor` is built with an agent table: agent name to a harness and a permission ceiling. These
are plain engine types (`AgentTable`, `AgentDefinition`). The config crate will fill them later.
Until then the host program builds the table in code.

`StepExecutor` gains a `validate(&workflow)` method with an empty default. `LocalEngine::run` calls
it after the engine's own validation and before anything is written to the log. `AcpExecutor`
refuses a workflow with a typed step error that names the step path, when:

- a step names an agent that is not in the table;
- a step's `permissions` widens the agent's ceiling (ADR-0013: a step may only narrow; a kind the
  ceiling does not list counts as `deny`);
- a step sets `session` (see item 6).

The check walks nested `do` lists. `execute` repeats it for its own step.

### 3. `ask` goes through an `Approver` seam under a timeout

The policy is a pure function: the lower of the agent ceiling and the step entry, by tool kind. A
kind the ceiling does not list, and a request with no kind, is denied.

For `ask`, the executor calls an `Approver` trait object, if one was given, and holds the ACP
request open while it waits. The default timeout is 300 seconds (`DEFAULT_ASK_TIMEOUT`); the host
can set another. The answer is a deny when the timeout ends, and at once when no approver is
configured. The default is no approver, so `ask` is a deny until a host supplies one. The request
is answered off the connection loop, so session updates keep flowing while a request is held.

The hold lives in the engine process only. If the process ends, the hold ends with it.

The answer picks the option by its kind, never by id or position, and never an "always" option
(ADR-0013). Approval wants allow-once. A deny, or an approval with no allow-once option, uses
reject-once. With no reject-once option the request is answered as cancelled.

### 4. A `Harness` trait with two implementations

`Harness` has a name, a launch spec and a turn classifier. `ClaudeCode` (the `claude-agent-acp`
adapter) and `Opencode` (`opencode acp`) implement it. The launch spec holds the command, its
arguments, the names of environment variables to copy from the engine's own environment, and fixed
environment pairs whose values must not be secret. Claude Code passes `CLAUDE_CODE_EXECUTABLE`
through by name. opencode sets `OPENCODE_CONFIG_CONTENT` to the ask-everything value of ADR-0013 as
a fixed pair. Item 5 says what the child actually receives.

The engine spawns the child itself. It does not use the ACP crate's `process` launcher
(`AcpAgent`), because that launcher cannot clear the environment and takes no pre-built command.
It connects with the crate's byte-stream transport (`ByteStreams`) over the child's stdin and
stdout. This differs from the wording of ADR-0010 item 1 ("`process` feature"). The substance is
kept: the same crate, no hand-rolled JSON-RPC, a child over stdio.

The engine therefore owns the child's lifetime (`acp/process.rs`):

- The guard kills the child when dropped, so a dropped `execute` future takes the child down.
- On a normal finish the executor closes the connection, which closes stdin. The child then gets a
  grace period (`EXIT_GRACE`, one second) to exit by itself. Anything left is killed. A child that
  exits by itself without success is reported as `HarnessExited` only when the protocol call also
  failed. A clean turn followed by an abnormal exit still succeeds. One the engine had to kill is
  never reported this way.
- On Unix the child leads its own process group, and the kill goes to the whole group, through
  `rustix`, a safe wrapper. The group is signalled only while the leader has not been reaped,
  because its id could then belong to an unrelated process. A child that exited by itself within
  the grace period leaves any helpers alone. On Windows only the child itself is killed.
- The executor must run on a tokio runtime with the time driver enabled. It spawns a task for
  stderr and uses `tokio::time::timeout`, which panics without the time driver.
- stderr is drained into a bounded tail (the last 64 KiB). The tail is kept for the error of an
  abnormal exit. It is never written to the event log or to an error message.

A harness writes no config files. Writing them, such as the Claude Code project settings of
ADR-0013, is the generator's job. Until the generator exists, nothing writes that file.

The classifier maps how a turn ended to a step result. The default follows ACP and suits both
harnesses. The trait lets a harness override it if its deny effect needs different handling.

### 5. The harness child environment is an allow-list

Decided by the project owner. The engine spawns the child with a cleared environment. The child
receives only:

- the variables the harness lists by name (`pass_through`), when they are set in the engine's
  environment;
- the harness's fixed non-secret pairs;
- a small per-platform base that a process needs in order to start (`BASE_ENV`), copied by name
  when set. On every platform: `PATH`. On Unix: `HOME`, `TMPDIR`, `LANG`. On Windows:
  `SystemRoot`, `SystemDrive`, `windir`, `ComSpec`, `PATHEXT`, `TEMP`, `TMP`, `USERPROFILE`,
  `APPDATA`, `LOCALAPPDATA`, `ProgramFiles`, `ProgramData`.

On a clash a later group wins: base, then pass-through, then fixed. The base list never grows by
itself. A new name needs a code change.

Why: nothing inside the sandbox may hold a secret value ([ADR-0003](0003-no-secrets-in-the-sandbox.md)
zone 1). The engine (zone 3) is allowed to hold secrets. If the child inherited the engine's
environment, a secret there would reach the harness and break that rule.

Enforcement and test: `child_env` builds the set from a lookup function and has unit tests. The
end-to-end test `the_harness_starts_with_a_cleared_environment` runs the real executor against the
fake agent, which journals the variable names it sees. The test checks that a variable of the
engine's environment that is on no list does not arrive, that the passed and fixed names do, and
that every name seen is passed, fixed, base, or added by the operating system.
`session_started` logs names only: `env_passthrough`, `env_fixed` and `env_base`. It never logs a
value.

### 6. One session per step; `session` stays reserved

Each step runs its own session. The optional `session` field of ADR-0010 stays in the model and is
refused by item 2. Its meaning, for example continuing a session across steps, is left open.

### 7. Re-run: finish from the log, or reattach, or start new

The executor reads the step's earlier events:

1. If the latest `turn_ended` has stop reason `end_turn`, the step finishes from that record. No
   harness is launched and nothing is sent.
2. Otherwise, if some `session_started` carries a session id, the latest one is the stored session.
   The executor launches the harness and tries `session/resume`, then `session/load`, each only if
   the harness advertised it and only if the previous one did not succeed. Then it starts a new
   session. It sends the prompt again.
3. With no stored session it starts a new session.

Updates that arrive while `session/load` replays history are not counted. A `turn_ended` with any
other stop reason (cancelled, refusal, max tokens) does not finish the step. When the agent
advertises `session/close`, the executor closes the session after the turn. A failed close changes
nothing.

### 8. Step errors carry a kind

`StepError` has a kind: `failed`, `permission_denied` or `cancelled`. The engine stores it in
`step_failed` as `{kind, message}`. A turn that ends `end_turn` completes the step. A turn that
ends `cancelled` after the policy denied at least one request is `permission_denied` (ADR-0013); one
that ends `cancelled` with no denial is `cancelled`. Any other stop reason is `failed`. The step
output lists the denied requests. The error message for a deny-ended turn names only the count
and the tool kinds, never titles.

### 9. New dependencies, each with its reason (the rule in AGENTS.md)

- `agent-client-protocol` 5.9 (workspace dependency, default features): the ACP client and its
  byte-stream transport (`ByteStreams`). The engine crate enables `stdio`: the fake agent below is
  a binary target, and a binary sees normal dependencies only, so the feature cannot sit in
  dev-dependencies. The library does not use it. The `process` feature is not enabled.
- `async-process` 2: the engine spawns the child with it. Its pipes implement the futures IO
  traits that `ByteStreams` needs. The crate is already in the lock file through the protocol
  crate, so this adds no new crate. The alternative, tokio's `process` feature plus `tokio-util`,
  would add crates.
- `futures-lite` 2: reads the child's stderr from those pipes.
- `rustix` 1 (Unix only, features `std` and `process`): kills the child's process group through a
  safe wrapper over `kill(2)`, because `unsafe` is forbidden.
- `tokio`, features added: `time` in the library, for the approval timeout and the exit grace
  period; also `time` in dev-dependencies, which already had `macros`. `rt` was already on.

### 10. The fake ACP agent is a binary target of the engine package

`fake-acp-agent` is a `[[bin]]` in `crates/workcell-engine`, built from `tests/fake_agent/`. It is
scriptable from a JSON scenario. Only the integration tests use it. The tests run the real
`AcpExecutor` against it over real stdio. The owner decided it stays a normal binary target of the
engine package, and accepts the extra build target as a cost.

## Alternatives considered

Event access:

- The executor holds its own `EventLog` clone. Simpler, but a second writer, and every executor
  could write any kind, including the engine's own.
- Log the full update stream. Large, mostly noise for resume and audit, and message and tool text
  could carry secrets into the log.

Policy reaching the executor:

- Check narrowing per step when the step starts. A bad workflow would fail midway, after earlier
  steps ran and were logged.
- An agent-resolver trait. More abstraction than a table until the config crate shows what it
  needs.

Ask:

- `ask` always denies. Simplest, but the ADR-0013 human check could not be tried.
- A durable `Waiting` outcome now. The right end state, but it needs the approval API and a
  resumable hold, which do not exist yet.

Harness:

- A plain enum instead of a trait. Fewer types, but a new harness, or a test double, means editing
  a closed set.
- A harness that writes its own config files. It mixes the generator's job (ADR-0004, ADR-0013)
  into the executor and needs per-step files.

Child environment:

- Keep the crate's launcher and document that the engine's environment must hold no secrets.
  Rejected: only a document would guard ADR-0003's hard rule, and nothing would stop a mistake.
- A name-based deny-list guard that strips variables that look secret. Rejected: the engine cannot
  know which variables are secrets, so a deny-list fails open.

Sessions:

- Shared named sessions, or external session ids, for `session`. Both need rules for ownership,
  lifetime and resume that nothing has asked for yet.

## Consequences

Good:

- The engine stays the only writer, and an executor cannot write run or step events.
- Resume has what it needs: the session id, the launch spec and the finished turn are in the log.
- A workflow with an unknown agent, a widened ceiling or a `session` field is refused before
  anything is logged.
- Every permission decision is in the log with who set it, and no tool input or secret value is.
- No config crate is needed to try the executor.
- The child cannot outlive its step on any path, because the guard kills it when dropped.
- The launch enforces the sandbox rule for environment variables: the child cannot receive a
  value that nobody listed by name.
- Behaviour is tested end to end against a fake agent, including resume, load, timeouts and
  both deny effects.

Bad:

- The engine now carries process-management code that the crate used to provide: spawn, pipes,
  grace period, kill and the stderr tail.
- On Windows only the child itself is killed. A grandchild process that the harness started can
  outlive it. A tree kill needs a job object, which needs `unsafe` code or another dependency.
- The executor needs a tokio runtime with the time driver enabled, and panics without it.
- The Unix group-kill path compiles but has not been run, because development was on Windows.
- The base list is a guess. Real harnesses may need it extended.
- A harness that needs a credential in its environment must name the variable in its pass-through
  list, and that passes the value. Real harness auth must therefore go through the proxies, as
  [ADR-0003](0003-no-secrets-in-the-sandbox.md) and [ADR-0011](0011-claude-subscription-auth.md)
  say, and not through the environment.
- Tool call titles can embed command text or a path, and they are in the log and the step output.
  Accepted by the owner, because no secrets exist in the sandbox.
- The ACP crate reads an unknown tool kind string as `other`, so a kind ACP adds later follows the
  `other` rule and is not denied. `switch_mode` maps to no policy kind and is denied. A kind the
  executor does not map is also denied. The model's kind list is closed at the nine kinds of
  ADR-0013, so a new kind cannot get its own rule without a code change.
- The executor never sends `session/cancel`. The engine has no cancel API yet. Dropping the step
  kills the child, and ADR-0013's cancel of a held request is not built.
- Approval holds are not durable. A restart loses a held request, and the re-run asks again.
- Verified only against the fake agent. Not tested against a real Claude Code or opencode, and not
  under srt. No live run against a real harness was done, by the owner's choice for this slice.
- Until the generator exists, nothing writes the Claude Code ask-everything settings, so the real
  Claude Code harness may not ask at all.
- A `[[bin]]` test target is built by every normal workspace build, not only by tests. Accepted
  by the owner.
- The `stdio` feature, and its `blocking` dependency, are compiled into the library for the sake
  of the test binary.
- A step can still run twice after a crash (ADR-0014). Item 7 makes the second run cheap when a
  turn had finished. It does not undo what an unfinished turn did to the files.

## Non-goals

- The config crate, the generator and the approval API.
- Cancelling a step.

## Open questions

- From ADR-0013: the approval API shape and its timeouts, holds of minutes to hours, whether
  native denies avoid opencode's turn ending, and how the MCP proxy learns per-agent and per-step
  rules.
- Cancel: where it lives on `Engine`, and sending `session/cancel` when a step is cancelled while
  a request is held.
- What `session` means: shared across steps, named, or an external id.
- The full environment contract for a sandboxed harness needs its own ADR in the srt slice: who
  owns the base list, the harness home and config directories, how secret references are passed,
  and what srt adds or overrides.
