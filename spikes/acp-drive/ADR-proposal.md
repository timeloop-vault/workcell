# NNNN. Drive harnesses over ACP; an agent step is a custom call task

The number is assigned when the follow-up room moves this file into docs/adr. Links are written
for its final location in docs/adr/.

- Status: Accepted
- Date: 2026-12-18

<!-- Status: Proposed, Accepted, Superseded by ADR-NNNN, or Rejected. -->

## Context

Spike B (`spikes/acp-drive/`) tested whether the Rust engine can drive opencode and Claude Code
over stdio ACP. [ADR-0006](0006-implementation-language-rust.md) chose Rust.
[ADR-0007](0007-own-minimal-workflow-engine.md) says the engine owns the event log and that
steps must tolerate re-running.
[ADR-0008](0008-workflow-format-serverless-workflow-subset.md) chose a Serverless Workflow
subset and left the agent-step form open for this spike.

This ADR fills ADR-0008's open "agent step form". It does not rewrite ADR-0008. It also refines
ADR-0007's primitive "resume on restart by re-running incomplete steps" for agent steps: the
session is reattached, then the unfinished prompt is re-sent. This adds no new engine
primitive.

Findings, in short:

- The `agent-client-protocol` crate (5.9.0, stable v1 API, `process` feature) drives both
  harnesses. opencode is native (`opencode acp`). Claude Code needs the
  `@agentclientprotocol/claude-agent-acp` adapter, which needs Node 22+.
- Both support `session/resume` and `session/load` from a fresh process. The history is in the
  harness's own store.
- With the user's existing configs, neither harness asked for permission, even under a deny
  policy. Requests came only after forcing "ask" in harness config. User-level Claude settings
  also leaked into the session.
- Permission semantics differ: a deny ends opencode's turn with `cancelled`, while Claude
  continues and ends with `end_turn`.
- In the workflow spec, `run` has four closed variants and is one-shot. `use.extensions` cannot
  add a task type. A `call` task accepts any name except the built-ins, and its `with` is open.

## Decision

We will drive harnesses as ACP clients and model an agent step as a custom `call` task.

1. The engine is an ACP client that uses `agent-client-protocol` (stable v1, `process` feature).
   It does not hand-roll JSON-RPC.
2. Harnesses are spawned as child processes over stdio. Claude Code runs via
   `@agentclientprotocol/claude-agent-acp`, installed into the image at build time with a
   pinned npm version, and pointed at the image's own `claude` through
   `CLAUDE_CODE_EXECUTABLE`. Nothing is fetched at run time. The client advertises no fs or
   terminal capabilities, so the harness uses its own tools.
3. The engine answers any permission request it receives by option kind, never by id or
   position. Whether harnesses are configured to ask (and so whether the engine enforces a
   per-step policy) is deferred to a later ADR; see Open questions. Until then, the srt sandbox
   is the only enforced boundary.
4. Resume: the event log stores, per agent step, the harness kind and version, the launch spec
   (command, args, env var names only), the cwd, the sessionId, the capabilities seen, each
   prompt with its turn state, the permission requests and decisions, and the final stopReason
   and output summary. On restart the engine uses `session/resume`, then `session/load`, then a
   new session, and re-sends the unfinished prompt.
5. The harness's session store lives on persistent storage, under a Workcell-set HOME or config
   dir.
6. An agent step is `call: agent-session:<version>@default`, with `agent`, `prompt`, `cwd`,
   an optional `session` in `with`. A `permissions` field is reserved; its meaning is set by
   the deferred permission ADR (see Open questions).
7. The engine has a `Harness` abstraction that covers the differences found: launch, auth,
   model selection, permission options and deny effect, parallel requests, extra
   notifications and cold start. It picks permission options by kind and ignores unknown
   update kinds.

## Alternatives considered

- A hand-rolled JSON-RPC client. More code to maintain, and the crate already tracks the
  schema.
- The harnesses' non-ACP modes (`claude -p` stream-json, `opencode run`). They are one-shot,
  and each has its own protocol, so there is no shared permission or resume story.
- `run.shell` or `run.container` for the step. `run` has four closed variants, is one-shot
  over stdout, and has no session or permission round-trip.
- `use.extensions`. It only wraps existing tasks with before and after hooks. It cannot add a
  task type.
- A bare `call: agent` name. It validates, but the spec prose does not state that it resolves
  through `use.functions`. The catalog form `agent-session:<version>@default` is explicit and
  runtime-owned.
- Storing the full update stream in the engine and replaying it ourselves. The harness already
  keeps the history and supports resume, so this would duplicate state. Keeping the stream for
  audit stays optional.

## Consequences

Good:

- One protocol and one client for both harnesses, with a stable crate.
- Resume across engine restarts works with no history replay by the engine.
- The step form is valid workflow syntax and keeps the ADR-0008 YAML as the source of truth.
- Cancel is fast and clean (about 15 ms after `session/cancel`), and child processes exit.

Bad:

- Node is in the image for the Claude adapter.
- We depend on the adapter's release cadence, and on its pinned version.
- Permission semantics differ between harnesses (a deny ends opencode's turn).
- Non-standard notifications appear (`auth/status_update`, `quota/status_update`).
- The harness session store is a second persistent state that the engine does not own.
- A prompt that was in flight is lost on crash and must be re-sent.
- With harness config left as is, harnesses do not ask, so the `permissions` field in `with`
  has no effect until the permission ADR below is decided.
- The spike ran on Windows only, with forced-ask configs.

## Open questions

- Permission policy, deferred to its own ADR. The spike found that neither harness asks the
  client for permission under ordinary configs; requests arrive only when harness config forces
  "ask" (opencode: `permission` in config; Claude: `permissions.ask` in project settings). The
  candidate is that Workcell's generator (ADR-0004) writes each harness's permission config to
  "ask" for gated tools and isolates it from user or global config, with the engine answering
  per step policy. The alternative is auto-allow in the harness with the srt sandbox as the
  only control.
- Whether a Rust-native Claude adapter, or a native `claude` ACP mode, appears and removes the
  Node dependency.
- The exact persistent path layout inside the container. This belongs with spike A.
- How Claude's permission modes (default, acceptEdits, plan, bypassPermissions) map to step
  policy.
