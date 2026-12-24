# 0024. A Workcell runs one task

- Status: Accepted
- Date: 2026-12-21
- Amended: 2026-12-21 (ADR-0028, Accepted: answers the open question on the loop cap; the run fails
  for now)
- Amended: 2026-12-23 (ADR-0034, Accepted: fills in the command step of sections 3 and 4)
- Amended: 2026-12-23 (ADR-0037, Accepted: section 4, the `.git` protection covers agent steps only)

Partly built, as of 2026-12-24: command steps, the per-step network profiles, the forge git route
and the `.git` protection of agent steps (ADR-0034 and ADR-0037). Not built: the HTTP step, the API
route, A2A, the event stream, the `Waiting` outcome and a one-run-per-cell limit. The text below is
as accepted, when none of it was built.

## Context

Today one `workcell serve` accepts many runs at the same time
([ADR-0019](0019-control-plane-rest-api.md)). The engine executes only sequential agent steps
([ADR-0014](0014-workflow-engine-skeleton.md)). No document says who clones a repository, how git
or forge credentials reach a push, or how a human answers a run that needs input. The REST API has
no approval call and no event stream. The planned `Waiting` outcome is not built.

The target use is this. A launcher starts one cell per task on a remote host. A launcher is
whatever starts a cell and talks to it from outside, for example an IDE or a scheduler. The task
goes from an idea to a reviewed pull request. The step list is in
[the reference workflow](../reference-workflow.md).

Forces:

- Gates must be enforced, not requested. A test run that an agent is asked to do is a request. A
  test run that the engine does is a gate.
- [ADR-0003](0003-no-secrets-in-the-sandbox.md) sets three zones. Zone 1 is the sandbox and holds
  no secret value. Zone 2 is agentgateway and holds and injects values. Zone 3 is the control plane
  and engine, which may hold secrets, with references only as the goal.
- The workspace holds files an agent wrote. It is untrusted. Git and the test suite run code from
  it (hooks, build scripts, test code).
- Workcell must stay generic. No launcher-specific code may live in this repo.

Facts about the engine today, verified in code:

- It executes `do` lists and `call: agent-session` steps, strictly in order. The `session` field
  is parsed and refused. `fork`, `for`, `switch`, `listen`, `wait`, `try`, any `if` and
  `then: <task name>` are parsed and refused at run start. The parser rejects `run`, `set`, `emit`,
  `raise`, and any `call` other than agent-session.
- There is no data between steps and no loop cap. Run outcomes are `Completed` and `Failed`.
- Resume is by re-run with the same run id. One serve process accepts many runs with different ids.
- A sandbox reaches exactly one allow-listed loopback port, the model listener
  ([ADR-0018](0018-model-proxy-over-one-loopback-port.md)). Every other loopback port gave 403
  when measured. srt lets the harness write only to its cwd, `home` and `tmp`
  ([ADR-0017](0017-harness-environment-contract.md)).
- There are three uids: gateway, serve and harness
  ([ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md)). "Harness uid per run" is an
  undecided roadmap item. serve starts and supervises agentgateway
  ([ADR-0023](0023-serve-starts-and-supervises-agentgateway.md)); the egress listener is generated
  but off by default.
- [ADR-0001](0001-one-container.md) already says more work in parallel means more containers.

Facts from outside, researched on 2026-12-21.

A2A (a2a-protocol.org, a Linux Foundation project, Apache-2.0, latest release 1.0.1). Verified:

- Task states in 1.0 are SUBMITTED, WORKING, INPUT_REQUIRED, AUTH_REQUIRED, COMPLETED, FAILED,
  CANCELED and REJECTED (prefix `TASK_STATE_`). INPUT_REQUIRED and AUTH_REQUIRED are interrupted
  states, not terminal. Version 0.3 spells them in lowercase (`input-required`); the 1.0 prose
  still does.
- A client continues an interrupted task by sending a new message with the same `taskId` and
  `contextId` through the ordinary send-message call. There is no separate resume method. The
  server generates task ids. A message to a terminal task is an error.
- A client that is not connected learns of a state change by a stream (`SendStreamingMessage`,
  `SubscribeToTask`; capability `streaming`), by push notifications to a webhook (capability
  `pushNotifications`), or by polling `GetTask`. `CancelTask` is best effort.
- Method names differ between 0.3 (`message/send`, `tasks/get`) and 1.0 (`SendMessage`,
  `GetTask`). An absent version header means 0.3.
- A2A defines nothing for watching or steering an agent's live internal session. It treats
  execution as opaque.

A2A, not verified: the spec text for the task state after the reply (presumed WORKING). The spec
has no way to mark a message as an approval request versus a free question.

Git and GitHub:

- Verified in GitHub docs: the REST API accepts `Authorization: Bearer <token>`. Fine-grained
  token permissions include Contents write (push), Pull requests write (open a pull request,
  comment), Issues write (create an issue), Commit statuses read and Actions read. Checks read is
  from memory.
- Git over HTTPS to GitHub documents Basic auth (`x-access-token:<token>` for app tokens). Bearer
  on git endpoints is not confirmed. We plan on Basic.
- Git smart HTTP needs `GET .../info/refs?service=...`, `POST .../git-upload-pack` and
  `.../git-receive-pack`, the `Git-Protocol` header passed through, chunked request bodies passed
  through without a body limit, and the upstream Host and TLS name set to the forge.
- From the agentgateway docs and schema: `policies.backendAuth.key` injects a value into a header
  with a configurable name and prefix. Several `binds[]` on different ports can have their own
  routes. `urlRewrite.authority` and `backendTLS` exist.
- Not verified: that a "Basic " prefix works for git, that large request bodies stream without
  buffering, and the default buffer limits. We found no public example of an auth-injecting
  reverse proxy in front of a forge for git. The route needs a spike.
- Known code-execution vectors when git runs over an untrusted `.git` include hooks,
  `core.hooksPath`, `core.fsmonitor`, `core.sshCommand`, `core.pager`, `credential.helper`,
  `filter.*` and `diff.*` external drivers, `alias.*` starting with `!`, `url.*.insteadOf` and
  `http.proxy`. This is from git docs and advisories, not re-read for this ADR.

## Decision

We will treat a Workcell as a cell that runs one task. None of it is built yet.

### 1. One cell, one task

A cell is one Workcell container. It runs one top-level run of one workflow, then it is done. More
work in parallel means more cells.

```mermaid
stateDiagram-v2
    [*] --> ContainerStarted
    ContainerStarted --> RunStarted: launcher starts run
    RunStarted --> Working
    Working --> WaitingForInput: needs a human
    WaitingForInput --> Working: answer arrives
    Working --> Terminal: completed or failed
    Terminal --> ContainerRemoved: launcher reads result
    ContainerRemoved --> [*]
```

1. The launcher starts the container with the cell's config and secret references.
2. The launcher starts the run with input parameters. Today that is `POST /v1/runs`. The target is
   an A2A send-message (decision 6).
3. The run works through its steps and may pause for input.
4. The run reaches a terminal state.
5. The launcher reads the result and removes the container.

The workspace (the clone) lives and dies with the container. The cell never merges a pull request;
a human does.

### 2. The launcher is generic

The launcher starts and removes containers, passes input, shows state and relays human answers. It
is not the workflow engine. Workcell offers REST, A2A and an event stream. It holds no
launcher-specific code.

### 3. Deterministic steps are engine steps

Commit, test, push, open pull request, post comment and watch CI are deterministic steps, not agent
steps. A gate the engine runs is enforced. A gate an agent is asked to run is a request.

We will add two generic kinds from the Serverless Workflow DSL, not forge-specific kinds:

- A **command step** (`run: shell`) runs a command, such as git or the test suite, in its own srt
  sandbox with no harness and no secrets. Today `run` is outside the subset.
- An **HTTP step** (`call: http`) is an HTTP call made by the engine itself. Today it is rejected.
  Calls to the forge go through an agentgateway route that injects the token.

The engine stays generic. The forge knowledge sits in the workflow file.

Relation to [ADR-0008](0008-workflow-format-serverless-workflow-subset.md) (Accepted). Its
Decision lists a subset (`do`, `fork`, `for`, `switch`, `listen`, `wait`, `try` / `catch`) in
which `run` appears only as one open form of an agent step, and its non-goals leave "HTTP, gRPC,
OpenAPI and AsyncAPI call types" out. So `run` for shell commands and HTTP calls are outside the
subset. This ADR extends the subset with `run: shell` and `call: http`. ADR-0008 is not
rewritten; the extension is decided here.

### 4. Workspace steps run sandboxed, with no secrets

Git and the test suite would run agent-controlled code. So command steps run under srt as the
harness uid, never in the engine's process or uid. Git runs with the hardening settings below. Agent
steps cannot write `.git/config` or `.git/hooks`.

The settings include `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`,
`-c core.hooksPath=/dev/null`, `-c core.fsmonitor=false`, `GIT_TERMINAL_PROMPT=0` and
`GIT_ALLOW_PROTOCOL`. They answer only some of the vectors listed in the Context. The first two
shut out system and user config only. They do not touch the repository's own `.git/config`, where
`core.sshCommand`, `credential.helper`, `url.*.insteadOf`, `http.proxy`, `filter.*`, `alias.*` and
others can sit. Each `-c` override neutralises only the key it names. The rest depends on
`.git/config` and `.git/hooks` being unwritable. That list of vectors is not exhaustive.

This protection must hold for every step that runs agent-controlled code. That includes the
`test` command step, which runs agent-written code as the same uid with write access to the
working directory, and not only the agent steps. The exact mechanism is part of the roadmap item
"Workspace provisioning and git hardening" (N10).

### 5. Forge credentials stay in zone 2

The forge token lives only in agentgateway. The engine holds a reference. We will add two forge
routes, each on its own loopback listener, separate from the model listener:

- A **git route**: smart HTTP to the forge, Basic injection, limited to the cell's one repository
  path.
- An **API route**: the forge REST API, Bearer injection, limited to that repository's paths.

Three network profiles are set per step kind through the srt allow-list:

| Profile | Used by | Reaches |
|---|---|---|
| agent | every agent step | model listener; controlled egress when built |
| workspace | commit, test | no forge route; controlled egress for dependencies when built |
| forge-git | clone, push | the git route only |

The API route is on no sandbox's allow-list. Only the engine process calls it.

The per-profile allow-list refines [ADR-0018](0018-model-proxy-over-one-loopback-port.md). An
agent step still reaches exactly one loopback port, the model listener. A forge-git command step
reaches exactly one other loopback port, the git route, and not the model listener. This ADR is
the record that AGENTS.md requires for that change to the sandbox boundary. ADR-0018 is not
superseded.

This closes the confused deputy for sandboxed steps. An agent step cannot reach a token-injecting
forge route, so it cannot make the gateway act for it.

Residual risks:

- A push step runs git over a `.git` that an agent could influence. The bound is the token's scope
  (one repository, no admin) and branch protection on the forge.
- The forge routes are unauthenticated loopback listeners. Any process in the container that
  runs outside srt can reach them. The design relies on every agent step and every command step
  running under srt.

The result "every other loopback port is refused" was measured for the model-listener setup in
ADR-0018 only. The per-profile allow-lists are not measured yet. That belongs to the roadmap item
"Forge routes and per-step network profiles" (N5).

The git route is unproven. A spike must show a clone and a push of a large pack through
agentgateway with injected Basic auth. If it fails, the fallback is that the engine holds the token
(zone 3 allows it) and hands it to git through a credential helper outside the sandbox. That is
weaker. A follow-up ADR would record it.

Commit signing is out of scope. It would be one more secret, treated the same way.

The forge's MCP server through the MCP proxy stays available as an agent-facing tool. No
deterministic step depends on an agent.

### 6. A2A is the human-in-the-loop channel

We will add an A2A server to the control plane, pinned to A2A 1.0. Pinning matters because 0.3 and
1.0 differ in method names and an absent version header means 0.3.

- One run is one A2A task.
- The engine's planned `Waiting` outcome maps to INPUT_REQUIRED (`input-required` in 0.3 spelling).
  A step that needs a human puts the run in `Waiting`.
- The launcher learns of it in one of three ways: a stream, a push notification, or polling
  `GetTask`.
- The human's answer arrives as a message with the same task id. The run resumes.
- Permission requests that resolve to `ask` ([ADR-0013](0013-harness-permission-policy.md)) use the
  same channel.
- A convention in the message payload, such as a structured data part, tells an approval request
  from a free question.
- REST stays. An event stream is added for launchers that do not speak A2A.
- Anything beyond loopback needs authentication first. That is an existing roadmap item.

### 7. Review happens on the pull request

The clone is inside the container, so there is no host worktree to review. The trade-off: the human
sees the work only after it is pushed. Nothing is reviewed locally before it leaves the cell.

Mitigations: the pull request opens as a draft, the branch is a cell branch (`cell/<run id>`), and
the forge's branch protection guards the base branch.

### 8. "Harness uid per run" is moot inside a cell

One cell runs one task, so there is no second run to isolate from. The agents of one task share the
workspace on purpose. This ADR closes that roadmap item for the one-task cell. It would return only
if a container hosted several tasks.

## Alternatives considered

- **Many tasks per container.** Today's serve allows it. Rejected: the tasks would share a
  workspace and a uid, and disposal would not be clean.
- **Agent steps do git and pull requests through the forge MCP server.** Attractive because it
  needs no new step kinds. Rejected: the gate becomes a request, and the agent gets forge rights.
- **The engine holds the token and runs git itself.** Rejected: it runs agent-controlled code with
  engine rights. Kept as the fallback for the credential part only.
- **Forge-specific built-in step kinds such as `git-push`.** Rejected: forge code in a generic
  engine. It may return later as a convenience.
- **A custom human-input API instead of A2A.** Rejected: A2A states fit the need, and launchers can
  reuse a standard.
- **Review in a host worktree mounted into the container.** Attractive because the human sees the
  work before it is pushed. Rejected: it breaks the self-contained cell and ties it to one host.

## Consequences

Easier:

- Gates are enforced by the engine, not requested of an agent.
- No forge token sits in any sandbox or in the engine (unless the fallback is used).
- Disposal is clean: remove the container and the workspace is gone.
- Humans get a standard channel, and launchers can reuse A2A clients.
- The "harness uid per run" item closes.

Harder or costly:

- Engine work, all listed in [the roadmap](../roadmap.md), each title with its tag: "Command step
  (`run: shell`) in a secret-free sandbox" (N1); "HTTP step (`call: http`) through a gateway
  route" (N2); "Control flow: execute `switch`, `for`, `if`, `then: <task>`, `wait`, `try`, with
  loop caps" (N3); "Run input and structured step results" (N4); "Forge routes and per-step
  network profiles" (N5); "Spike: git smart HTTP through agentgateway with injected auth" (N6);
  "A2A server on the control plane" (N7); "Event stream on the control plane" (N8); "One run per
  cell" (N9); "Workspace provisioning and git hardening" (N10); "Durable waits" (N11).
- The subset of ADR-0008 grows by `run: shell` and `call: http`.
- The git route is unproven. If the git-route spike (N6) fails, we fall back to a weaker design.
- Review happens only after push. A bad change leaves the cell before a human sees it.
- A cell that watches CI holds a container for as long as it watches.
- The gateway config gets one more listener pair (git and API).
- The launcher must manage container lifecycles. Workcell does not.
- A2A needs authentication before any use beyond loopback.
- A push step still runs git over a `.git` an agent could influence. The token scope and branch
  protection are the only bound.
- The forge routes are unauthenticated loopback listeners, and the "every other loopback port is
  refused" result is not measured for the per-profile allow-lists. The design relies on every
  agent and command step running under srt.

## Non-goals

- Workcell does not start containers. The launcher does.
- No launcher-specific code in this repo.
- The cell never merges a pull request. A human does.
- Commit signing.
- Several tasks in one container.

## Open questions

- **Agents that coordinate several cells.** Some uses need an agent that works above single
  tasks. It splits a larger goal into tasks, decides which can run in parallel and which must wait
  for another, and follows their results. One cell runs one task, so this ADR does not cover this
  agent. Questions: where does it run? How does it ask for a new cell? How does it learn a cell's
  result? What may it decide alone, and what needs a human? Options: (a) it runs outside
  Workcell, in the launcher, and uses the same interfaces as any launcher; (b) it runs in a cell
  of its own and gets a narrow tool, for example a `launch_cell` tool, through the MCP proxy that
  asks the launcher to start a cell; (c) it runs in a cell of its own and only returns a plan,
  which the launcher or a human carries out. The concern with (b): a sandboxed agent would hold a
  tool whose effect is to start containers. That widens the sandbox boundary, so it needs its own
  ADR, with limits such as how many cells, which repositories and which workflows. (c) keeps the
  boundary as it is, at the cost of a second step outside the cell. Not decided.
- **Live session attach.** A2A covers answering an input request. It does not cover watching or
  steering the live harness session. That would need an ACP session relay or an A2A extension.
- The A2A payload convention for approvals, and the task state after a reply (verify in the spec).
- How an agent step signals "needs input" versus "done" (a structured step result).
- What a cell does when a loop hits its cap. The reference workflow pauses for a human.
- Whether the engine enforces one run per cell, or it stays a deployment rule.
