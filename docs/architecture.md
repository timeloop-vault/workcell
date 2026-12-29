# Architecture

Workcell is a general-purpose, self-contained unit that takes a task and works through it by
following a designable workflow and agent definitions. It runs inside one container (a kind or
Kubernetes pod) with security built in. A factory work cell is one fenced station where a
controller sequences several workers. Workcell is the same idea for coding agents. Chat is
possible but secondary.

This is the design, and it is partly implemented. Each part says what is built and what is a
target. The decisions behind it are recorded as ADRs in
[`adr/`](adr/README.md). When this document and an ADR disagree, the ADR wins.

## Components

**External clients.** Anything outside the pod that asks Workcell to do work: a person, a script,
another agent, or a later outer orchestrator. They only talk to the control plane.

**Control plane.** The front door. The target is A2A, MCP and REST for external clients, passing
work to the workflow engine. It may be the same process as the engine
([ADR-0002](adr/0002-control-plane-and-engine-may-merge.md)). Crate:
[`crates/workcell`](../crates/workcell). Only REST is built, as `workcell serve`
([ADR-0019](adr/0019-control-plane-rest-api.md)). It is an axum server in the same process as the
engine. It loads the engine config and the workflows (by `document.name`, from a directory), then
serves `POST /v1/runs` (start, answers 202), `POST /v1/runs/{run_id}/rerun` (run a failed run again,
answers 202; [ADR-0042](adr/0042-rerun-a-failed-run-through-the-rest-api.md), Accepted),
`GET /v1/runs/{run_id}` (status), `GET /v1/runs` (list) and `GET /openapi.json`. Every request needs a
bearer token, which `serve` reads from a file at start-up
([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted; Figure 13). It listens on
`127.0.0.1:8080` by default, speaks plain HTTP, and refuses a non-loopback address unless
`--allow-non-loopback` is given. It also refuses to start when the workflows directory, the engine
config file, the gateway config file or a program it starts lies inside the workspace or the session
directories, or contains one of them: an agent can write there
([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). The programs are
the gateway command, the srt command, each agent's command and the `workcell` binary (skipped if its
path cannot be determined). A bare name is looked up in `PATH` (the agent's fixed one, else
`serve`'s) and skipped if not found. Not covered: script paths passed in an agent's arguments,
`setpriv`, a `PATH` directory inside the workspace that does not yet hold the program, the database
path, the token file and the secret files, a single workflow file that is a symbolic link, a
dangling link whose target lies inside a guarded directory, and bind mounts of the same directory
under another path. A2A and MCP, cancel and the approval API are not built. Figure 8 shows one run.

Accepted, not built: [ADR-0024](adr/0024-a-workcell-runs-one-task.md) (Accepted) decides that
one Workcell, a "cell", runs one task, started and removed by a generic launcher (for example an IDE
or a scheduler) that talks to it over REST, A2A and an event stream. Figure 11 shows it and
[reference-workflow.md](reference-workflow.md) walks one workflow through it, and
[reference-workflow-monitor.md](reference-workflow-monitor.md) walks a scheduled monitor that a
timer starts. [reference-workflow-roster.md](reference-workflow-roster.md) runs a coding-agent
roster, with a first stage that uses only what is built.

**Workflow engine.** A small in-process engine. It keeps step states in an SQLite event log, runs
steps in order, runs loops and retries, and resumes after a restart by re-running incomplete
steps. A write of an HTTP step with an unknown outcome is the exception (Figure 15). Parallel
branches (`fork`) and waiting for a human's approval are targets: the engine
refuses `fork`, and no approver exists. It starts harnesses and talks
to them over ACP on stdio ([ADR-0010](adr/0010-drive-harnesses-over-acp.md),
[ADR-0007](adr/0007-own-minimal-workflow-engine.md),
[ADR-0005](adr/0005-concurrency-is-the-workflows-concern.md)). Workflows are YAML, a subset of
Serverless Workflow ([ADR-0008](adr/0008-workflow-format-serverless-workflow-subset.md)). An agent
step is the custom call `agent-session:<version>@default`; a session lives inside one task, and a
later step can continue it. A command step is `run: shell`: one shell script in its own sandbox,
with no harness, no secrets and by default no network, in the configured workspace (Figure 14;
[ADR-0034](adr/0034-command-step.md), Accepted). An HTTP step is `call: http`: the engine itself
makes one request per attempt to the forge API route or a named endpoint's route (Figure 15;
[ADR-0040](adr/0040-http-step.md), Accepted).
Every sandboxed step has one of three sandbox
profiles (see "Sandbox profiles" below). The engine is the single decision point for
harness permission requests
and answers each one from the step's policy ([ADR-0013](adr/0013-harness-permission-policy.md),
Accepted). Crate: [`crates/workcell-engine`](../crates/workcell-engine). The typed model, the
strict parser, the expressions, the static checks and the step paths live in
[`crates/workcell-workflow`](../crates/workcell-workflow), which has no async, storage or process
dependencies. The engine depends on it and re-exports it
([ADR-0030](adr/0030-workcell-workflow-crate.md), Accepted). A first slice exists
([ADR-0014](adr/0014-workflow-engine-skeleton.md)): a strict parser and typed model for
the whole workflow subset, an append-only SQLite event log, and a run-to-outcome `Engine` that
walks the task tree at run time through a pluggable `StepExecutor`. It runs sequential `do`, agent
steps, command steps (through a `CommandRunner`), HTTP steps, the task `if` (boolean only), `switch`
with `when` and `then`, forward `then: <task name>`, `exit` and `end`, and the `set` task
([ADR-0027](adr/0027-conditional-control-flow.md), Accepted). A task that does not run is recorded
as `skipped` with a reason. It also runs `for` with `while`, `try` with `catch` and `retry`, `wait`,
and data flow on `do`, `for` and `try` ([ADR-0028](adr/0028-loops-error-handling-and-waits.md),
Accepted). Each loop pass and each retry attempt has its own step path. A loop whose list runs out
while `while` is still true fails the run with a "loop cap reached" error that no `try` catches;
this becomes a pause for a human once the `Waiting` state and the approval API exist. A `wait` and a
retry delay are in-process timers, and a restart of `serve` starts them again in full until durable
waits exist (roadmap N11). A retry delay is not waited again on a rerun when the next attempt
already has events. The parser refuses the catch filters (`errors`, `as`, `when`, `exceptWhen`),
retry `backoff`, `jitter`, `when` and `exceptWhen`, `limit.attempt.duration` and a retry `count` of
0 as outside the subset. The engine refuses `fork`, `listen` and data-flow keys on a `switch` up
front as not executable yet. It refuses an HTTP step up front when its endpoint is not configured
(`forge` needs `forge_api`), or its operation or a header is not listed for that endpoint.

Data moves between steps as the Serverless Workflow spec defines
([ADR-0025](adr/0025-run-input-step-results-and-expressions.md), Accepted; Figure 12). The engine
evaluates jq runtime expressions with jaq in `with.prompt`, `with.cwd`, the `arguments` and
`environment` of a command step, the `metadata.path`, `with.query` and `with.body` values of an HTTP
step, `input.from`, `output.as` and `export.as`. Each task's output is
the next task's input, and `export.as` updates the shared
`$context`. An agent step's result is `text`, `stop_reason` and `denied`, plus `json` when the step
sets `result: json`. A command step's result is `code`, `stdout`, `stderr`, `stdoutTruncated` and
`stderrTruncated`. An HTTP step's result is the response body, or `status`, `headers` and `body`
with `output: response`. A result is stored in the event log and is limited to 1 MiB. On resume the
engine replays the transforms over the stored results. Expressions see no secrets, no environment
and no clock.

A run registry sits on top of the engine ([ADR-0019](adr/0019-control-plane-rest-api.md)). It guards
each run id: a start is refused (409) when the id is active or already in the log. Different runs
may run together. The status of a run is derived from its events: `running`, `completed`, `failed`
or `interrupted` (started, not finished and not active). It reads `running` for as long as the run's
own task holds the id, also just after its last event. At start-up the server resumes interrupted
runs by running them again, and the engine skips completed steps. A failed run stays failed until a
caller asks for a rerun ([ADR-0042](adr/0042-rerun-a-failed-run-through-the-rest-api.md); Figure 8).
A run with an event that the server cannot read is skipped at start-up, named on stderr and listed
as failed; a database that cannot be read stops the start
([ADR-0043](adr/0043-start-up-skips-a-run-it-cannot-read.md)). The guard lives in the memory of one
`workcell serve` process, so exactly one `serve` process may use a database file. This is not
enforced. The event log opens with the write-ahead log, `synchronous=FULL` and a 5 s busy timeout. A
committed event survives power loss, and a second process that opens the file to read waits up to
the timeout and does not block the server. Inside the server the log is one connection behind a
lock, so a status read can wait briefly behind an event write.

The ACP step executor `AcpExecutor` is built too
([ADR-0015](adr/0015-acp-step-executor.md)). It starts a harness as a child process with
a cleared environment, drives it over ACP on stdio and answers its permission requests from the
policy. How it fits:

- **Seam.** The engine gives each step a step-scoped event sink and the step's earlier events. The
  engine stays the only writer of the log. The executor may emit five ACP event kinds:
  `session_started`, `prompt_sent`, `permission_decided`, `tool_call_unasked` and `turn_ended`.
  Message text chunks and raw tool input are not logged, and environment values never are.
- **Agents and validation.** The executor holds an agent table (name to harness, launch data and
  permission ceiling). The engine can load it from the engine config that the generator writes
  ([ADR-0016](adr/0016-workcell-config-and-generator.md)). `workcell serve` wires the loader: it
  reads `engine.json`, builds the harness environment and the agent table, and gives the executor
  no approver. ADR-0015 built the table in code. Before anything is logged, the engine asks the executor to validate the workflow. It
  refuses an unknown agent, a step that widens the ceiling, and a step that sets `session`.
  Separately, at load, it refuses an engine config in which an opencode agent has no
  `OPENCODE_CONFIG_CONTENT` that parses as a JSON object, because that opencode would not ask.
- **Policy.** The effective action for a tool-call kind is the lower of the ceiling and the step
  entry. An unlisted kind, or a request with no kind, is denied.
- **Approver.** `ask` goes to an `Approver` trait object under a timeout (300 s by default). With
  no approver, or on timeout, it is a deny. No approver ships yet, and holds do not survive an
  engine restart.
- **Resume.** A logged turn that ended `end_turn` finishes the step without a harness. Otherwise
  the executor tries `session/resume`, then `session/load`, then a new session, and sends the
  prompt again.
- **Harnesses.** A `Harness` trait with Claude Code and opencode implementations gives the launch
  command and environment. The engine spawns the child itself, not through the ACP crate's
  launcher, and connects to its pipes with the crate's byte-stream transport. It owns the child's
  lifetime. On Unix it watches for the leader's exit without reaping it. On a normal finish it
  closes stdin, waits a short grace period, then sends SIGTERM to the process group and waits
  again. On every path, including a leader that exited by itself, it then sends SIGKILL to the
  whole group while the leader is still unreaped, and only then reaps the leader. So no helper
  outlives the harness, and the group id cannot belong to anything else. A dropped step sends
  SIGKILL to the group at once. An exit caused by the engine's own signal is not reported as
  abnormal. On Windows only the direct child is killed. The child's stderr is kept as a bounded
  tail and never logged.
- **Session directory and environment.** For each run and agent the engine owns a session
  directory with a home, a scratch directory and, under srt, a settings file. The run directory
  holds an empty marker file, `.workcell-run`. The step working directory must be absolute and
  must exist, or the launch fails before anything is created. Placing a file in the session never
  follows links, because a harness can write inside its home. For Claude Code it writes the
  ask-everything settings into the Claude config directory inside that home. For opencode it
  passes the same text in `OPENCODE_CONFIG_CONTENT`. It builds the child's cleared environment from
  engine-owned variables and checked name rules, and wraps the harness in srt with a per-session
  settings file. It deletes the run's directory when the run completes, and only if the marker is
  there. See [ADR-0017](adr/0017-harness-environment-contract.md) (Accepted).

It has been tested against a fake ACP agent. One live run exists: real Claude Code under real srt,
with a stub model and no credentials, asked the engine before a tool call
(ADR-0017, "Live run"). A later live run, on 2026-12-20, went through `serve` with a real model
round trip: real Claude Code under srt, a real subscription token held by agentgateway, one
pod, agentgateway started by a script (ADR-0017, "Live run through `serve`"; ADR-0020; the
[bed](../scripts/live-e2e/README.md)). A further live run the same day drove opencode 2.6.6
through an OpenAI-compatible server. opencode with provider `anthropic` is untested. The MCP proxy
and the edge egress layer are not built.
A REST call starts a run (Figure 8). The approval API and cancel are still to build, so every
`ask` is a deny. Figure 5 shows one agent step.

**Sandboxed harness.** A sandbox runtime (Anthropic sandbox-runtime, which uses bubblewrap on
Linux) wrapping a coding agent such as opencode or Claude Code through its ACP adapter. The
harness holds no secrets and has no direct path out of the pod
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). Inside a pod, the sandbox runs in strict mode
(the target) or a weak-mode fallback, under a tight AppArmor profile; Node stays in the image for
now ([ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), Accepted). The profiles are measured with
named bubblewrap versions: 0.12.0 needs one more AppArmor mount rule, and the live bed refuses a
version it has not measured
([ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md), Accepted). `workcell
serve` does not check the version. The engine launches it as
`srt --settings <file> -- env TMPDIR=<session tmp> <harness command>`. It writes the settings
file for each session, and the file names only that session's writable paths and the protected
`.git` paths. srt is started outside the repository, in `<session>/start`; a small `sh` wrapper
inside srt changes into the step's working directory and becomes the harness command. Before srt
starts, the git guard checks the repositories the step can reach (see "`.git` in agent steps"
below). The harness gets the engine-built session environment, with its home and scratch
directories inside the session directory
([ADR-0017](adr/0017-harness-environment-contract.md), Accepted).

**Sandbox profiles.** [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md)
(Accepted; [explainer](explainers/step-sandbox-profiles.html)) gives every sandboxed step one of
three profiles. The step kind decides. The one choice in a workflow is
`metadata: { profile: forge-git }` on a `run` step. It is built and covered by tests. It was shown
live in container mode on 2026-12-23, and the permanent live checks passed there on the final code
(ADR-0037, "Live results"). The permanent checks passed in pod mode on 2026-12-24.

| Profile | Step | Network (srt `allowedDomains`) |
|---|---|---|
| agent | every agent step | the configured `allowed_domains` and, for a harness that uses the model proxy, `127.0.0.1:<model port>` |
| workspace | a `run` step, the default | `command_allowed_domains`, empty by default |
| forge-git | a `run` step that asks for it | `git-route.workcell.internal:<git port>` and `127.0.0.1:<git port>`, nothing else |

A command step's sandbox has one srt settings file per run and profile. A forge-git step also gets
`GIT_ALLOW_PROTOCOL=file:http`. The engine refuses at run start a workflow with a forge-git step
when the engine config has no `git_route` or has sandbox kind `none`.

**`.git` in agent steps.** Agent steps only; a command step has no `.git` rule. Before an agent
step under srt, the git guard looks for repositories: in the step's working directory and its
ancestors up to the workspace root, and in every directory down to three levels below the root and
below the working directory. With a working directory outside the workspace, it looks there and
three levels below. Every `.git` directory found is protected, and one without a `config` fails the
step. So does a `.` or `..` component in the working directory (the engine normalises the configured
workspace itself), and a symbolic link, a hard link or another unsafe state at a protected path. It
creates `hooks`, `commondir` and `config.worktree` where they are missing. It returns the
`denyWrite` list: `config`, `hooks`, `commondir`, `config.worktree`, and the `config` and `hooks` of
each submodule present. The search below `.git/modules` has its own limits and costs (ADR-0037,
D4). With `harness_user` set, the guard runs as that uid, through the hidden subcommand
`workcell git-guard`. The rule is defence in depth and does not make `.git` clean. ADR-0037 lists
the holes it accepts, such as command steps, a bare repository an agent builds and a repository
created during a step.

**Start step and uids.** The container runs three uids
([ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md)): a gateway uid for
agentgateway, a control-plane uid for `workcell serve` (the control plane and the engine) and a
harness uid for each harness and each command step, with its srt sandbox. The live-bed numbers
are 1001, 1002 and 1000;
they are deployment settings. Before this, all three shared uid 1000, and only srt (`deny_read` and
namespaces) kept the token file, agentgateway's config and its `SESSION_KEY` from the harness. The
container now starts as uid 0 inside the pod's user namespace (`hostUsers: false`, so root in the
pod is an unprivileged uid on the node), with capabilities drop ALL, add SETUID and SETGID, and
`allowPrivilegeEscalation: false`. A start step uses util-linux `setpriv`. It runs `serve` as the
non-root control-plane uid, with the harness group as a supplementary group, keeping only SETUID
and SETGID. `serve` starts agentgateway through a drop to the gateway uid, with no capabilities
(see "Gateway start and supervision" below). For each harness, `serve` drops to the harness uid
(groups cleared, all capabilities cleared) and only then starts srt. The engine reads the harness
uid and gid from the optional `harness_user` setting.
Without it, everything runs as one uid, as before. The token file and agentgateway's config are
readable by the gateway uid and gid only; srt's `deny_read` stays as a second layer. Figure 9 and
the [explainer](explainers/separate-uids.html) show it.

**Gateway start and supervision.** When `engine.json` has a `gateway` block (generated from
`model_proxy.gateway.launch`: `command`, `config`, `user`), `workcell serve` starts and watches
agentgateway ([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted). Without
the block, `serve` is unchanged. The order is fixed. `serve` installs its signal handlers first,
before anything else. Then it resolves the proxy hostname (10 s limit) and refuses to start unless
every address is IPv4 127.0.0.1 (fail closed). It checks the git route name, if any, in the same
way, also without the block. Then it refuses to start if `127.0.0.1:15021` already
answers, so a leftover gateway is never taken for the new one. Then it launches the gateway behind a
`setpriv` drop to the gateway uid, with a cleared environment that holds only a fresh `SESSION_KEY`
(32 random bytes as 64 hex characters, never on disk or in a log), and waits up to 30 s for
`127.0.0.1:15021/healthz/ready`. Only then does it resume interrupted runs, bind the REST API and
accept runs. The deployment stages the generated config read-only, owned by the gateway uid; `serve`
passes only its path and never reads it. If the gateway exits while `serve` runs, `serve` logs it,
shuts down gracefully and exits 1 (fail fast); a gateway death during a signal-initiated shutdown
leaves the exit at 0. Interrupted runs resume at the next start. A signal during the start (host
check, readiness wait, resume) stops the gateway and exits 0. On SIGTERM the API stops, the
harnesses are stopped, and only then the gateway gets TERM, then KILL after 5 s. The generator also
always emits a header allowlist on the model route, and, only when `model_proxy.gateway.egress` is
set, a CONNECT egress listener pinned to port 443. Figure 10 and the
[explainer](explainers/serve-starts-agentgateway.html) show the lifecycle.

**MCP proxy (target, not built).** The harness is to reach MCP servers only through this proxy. It
will receive secret references, add the real credentials on the way out, and forward the call.
Today nothing generates its config and no sandbox profile has a route to it. The decision is
agentgateway as a separate process in the same container (not a sidecar container), run under a
mandatory hardening baseline
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted). Per-tool MCP
rules would be enforced here, not in the engine
([ADR-0013](adr/0013-harness-permission-policy.md), Accepted).

**Model proxy.** Same idea for model APIs, including streamed (SSE) responses. It is agentgateway
as a separate process ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted)
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). For Claude subscription auth, the model proxy
holds the token and attaches it as a bearer header; the sandbox holds only a placeholder. This is
a normal supported mode ([ADR-0011](adr/0011-claude-subscription-auth.md)). The generated config
covers both forms: an API key sent as `x-api-key` (the default), or, with
`model_proxy.gateway.auth: subscription`, the same named secret sent as `Authorization: Bearer`,
with the OAuth beta header ensured exactly once
([ADR-0020](adr/0020-agentgateway-management-baseline-and-subscription-auth.md)). The
generated file also binds agentgateway's stats and readiness endpoints to loopback on fixed ports
(15020 and 15021) and turns the admin interface off. The upstream can also be any server that
speaks the OpenAI chat completions API: with `model_proxy.gateway.provider: openai-compatible`
the key is sent as `Authorization: Bearer` (the `api-key` auth only), `upstream` is required
(plain `http://` allowed) and `model` names the model the server serves
([ADR-0021](adr/0021-openai-compatible-model-provider.md)). A credential inside
the sandbox would need its own ADR amending ADR-0003. srt's proxy refuses a target that resolves to
loopback or to the container's own addresses. The proposed answer is to bind the model listener to
`127.0.0.1` and allow-list exactly one loopback address and port in srt, so that every other
loopback port, the container's own addresses and every unlisted name stay refused (Figure 7;
[ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted). Only the agent profile
gets this entry. The key is read by
reference, from a mounted file. Measured first with a stub upstream and fake credentials, then live
on 2026-12-20 against the real API: real Claude Code under srt, with a real subscription token held
by agentgateway (ADR-0018 and ADR-0020; Figure 7).

**Forge routes.** The forge credential stays in agentgateway
([ADR-0026](adr/0026-forge-token-only-in-agentgateway.md)). The git route is built: with a
`forge.git` section the generator writes a second listener, bound to `127.0.0.1`, with three
exact-path, exact-method routes for one repository's smart HTTP endpoints. agentgateway injects
`Authorization: Basic` from a file or variable by reference. The secret holds the pre-encoded
value. `push: false` leaves out the push endpoint. Steps reach the route by name,
`http://git-route.workcell.internal:<port>/<repository>.git`, which must resolve to `127.0.0.1` in
the container. `serve` refuses to start when the engine config has a `git_route` and its name does
not resolve to 127.0.0.1 only (10 s limit), whether or not `serve` launches the gateway (ADR-0037,
D3). The generated route ran under srt in container mode against a fake forge (ADR-0037, "Live
results"). Not measured: a real forge. The API route is built too: with a `forge.api` section the
generator writes another loopback listener, `api`, with one route per operation. agentgateway
injects `Authorization: Bearer` from the file and passes on only allowed headers. It was tested
with a real agentgateway v1.8.1 and a plain-HTTP stub forge ([ADR-0040](adr/0040-http-step.md),
"Measured in slice 2"). Requests sent by hand in the live bed on 2026-12-28 went through it to the
bed's stub forge over TLS. The live bed's check 11 covers the route with the HTTP step; it passed
in container mode and in pod mode on 2026-12-28. Its check 12 runs the CI example through a named
endpoint to a stub CI server; it passed in both modes on 2026-12-29. The engine calls the route
for an HTTP step (`call: http`): the run-start check, the request builder and the HTTP client are in
`crates/workcell-engine/src/http/`, and the step is in `engine/http_step.rs`. `serve` passes it
`forge_api` and `endpoints`. It is tested against a stub server in the engine's tests. The step has
run live against the bed's stubs only, never against a real forge or CI system.
Every generated gateway file normalises paths (ADR-0026,
rule 2). agentgateway 1.8.1 takes that setting for the whole file only, so it applies to every
listener (ADR-0037, D3). Named endpoints get listeners of the same kind (see "Generator").

**Controlled egress.** The route out for the harness's own traffic to other hosts. The decision is
two layers ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted). Only the
first is built: the sandbox runtime enforces an allowlist (`allowed_domains`), and its proxy
connects to the listed hosts directly. The second layer, agentgateway at the container edge, is a
target. It would allow CONNECT to listed hosts, refuse the rest and hold no secret. The generator
can write its listener (`model_proxy.gateway.egress`, off by default), but nothing sends traffic
to it: the srt settings the engine writes name no upstream proxy. The pod's own egress is not
restricted either. The model proxy calls its upstream directly, with the secret injected. Known
gaps of the target: the egress is CONNECT-only, and it is open which agentgateway
artifact goes into the image (its release binary is static musl, upstream's
container image is glibc-based) and whether the musl binary behaves the same there.

**Generator.** Turns the generic config into the files a specific harness needs, plus the engine
config ([ADR-0004](adr/0004-generic-config-and-generator.md)). The config is a directory with a
small root `workcell.yaml`: harness-neutral agents (the permission ceiling for now), a `harnesses`
section with each harness's settings side by side, the selected `harness` and named secrets. Four
optional sections cover the harness environment: `sessions_root`, `harness_user` (`uid` and `gid`,
each 1 to 65535, both required; carried to `engine.json`; the engine drops each harness to this
uid and gid, ADR-0022), `sandbox` (`kind` of `srt` or
`none`, `command`, `weaker_nested`, `allowed_domains`, `deny_read`) and `model_proxy` (`url`, and an
optional `gateway` with `provider`, `secret`, `upstream`, `auth` and `model`). Three optional keys
serve command steps: `workspace` (one absolute path), `command_timeout_seconds` (greater than
zero; 600 when unset) and `command_allowed_domains` (the hosts command steps may reach; empty when
unset, which means no network). They are carried to `engine.json` when set (Figure 14). The engine
refuses a `workspace` that equals, contains or lies inside `sessions_root`. Instruction files
and skills will sit beside it later. An optional `forge.git` section (`port`, `upstream`,
`repository`, `secret`, `push`) configures the git route and needs `model_proxy.gateway`
([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). An entry in
`allowed_domains` or `command_allowed_domains` that names this host, or could be read so, is
refused: `localhost` and names under it, loopback and unspecified addresses, numeric spellings that
are not a plain dotted quad (also under a wildcard), and entries with `%`, whitespace, control or
non-ASCII characters (ADR-0037, D2). Under srt a model proxy host of that kind is refused too, and
the git route's port must differ from the model port and the gateway's proxy and readiness ports.

`engine.json` can hold `forge_api` (`port`, `base_path`, `operations`, `headers`; never the secret)
and `http_timeout_seconds` (above zero; 60 when unset). For `forge_api` the loader refuses
`sandbox: none`, port 0, the model, git route, gateway proxy or readiness port, a bad `base_path`
or operation path, an empty list and an operation listed twice. In `workcell.yaml`, `forge.api` has
`port`, `upstream`, `base_path`, `secret` (a `file` source, not the git route's or the model's),
`headers` (at most four) and `operations` (`method`, `path`, `params`). It works with or without
`forge.git`, and needs `model_proxy.gateway` and a sandbox
([ADR-0040](adr/0040-http-step.md), section 4). HTTP steps call the route.

Workcell does not know the forge, so it cannot judge an operation. Do not list merge, delete,
settings, secret or CI start operations. Give the API route a separate, narrower token than git
([ADR-0040](adr/0040-http-step.md), section 3).

A top-level `endpoints:` map names further HTTP APIs, such as a CI system
([ADR-0041](adr/0041-ci-over-http.md), sections 1 and 3). Each entry has the shape of `forge.api`
plus a required `environment`: `none`, or `{ trust: disposable | dedicated }`. A missing one,
`personal` or an unknown value is refused. A name matches `[a-z][a-z0-9-]{0,31}` and is not
`forge`, `http` or `https`. Every `forge.api` rule applies per endpoint, and its port and secret
(name and file) differ from every other one. Each endpoint gets a loopback listener
`endpoint-<name>` with one route per operation, and its secret file joins `deny_read`. No srt
allowlist has the port. `engine.json` gets `endpoints`, a map from name to `port`, `base_path`,
`operations`, `headers` (absent when empty) and `trust` (`disposable`, `dedicated` or `none`),
never the upstream or the secret. Output for a config without endpoints is unchanged.
The engine records `trust` in the event log and shows it in run status (Figure 8). The operator
page for a CI system is [ci-over-http.md](ci-over-http.md).

The engine reads `endpoints`, and a `call: http` step can name one. The loader checks each name,
port (different from the model, gateway proxy and readiness, `git_route` and `forge_api` ports and
those of the other endpoints; the generator also checks the stats and egress ports), `base_path`
and operation list, and refuses `sandbox: none`.
Header names are checked by the generator only. Each call goes to the port and `base_path` of its
own endpoint. The write and resume rules of ADR-0040 are the same for every endpoint.

One harness is selected per config, in the file or with
`--harness`, so switching harness needs no edit to any agent. The generator writes the same
ask-for-everything permission config for the selected harness only and carries the agents'
permission ceilings and launch data to `engine.json`, which the engine loads. That file also
carries `sessions_root` and a `sandbox` block.
With a model proxy configured and Claude Code selected, the generator adds the model base URL and
the placeholder token to the agent's fixed pairs and the proxy host to the sandbox's allowed
domains. For opencode it emits model settings only with gateway provider `openai-compatible`
(a provider `workcell`, base URL, placeholder key and one model `default`; ADR-0021), and none
with provider `anthropic`. Claude Code with `openai-compatible` is refused
([ADR-0013](adr/0013-harness-permission-policy.md), Accepted;
[ADR-0016](adr/0016-workcell-config-and-generator.md), Accepted). It writes a fixed output
tree only, and its harness files are reference copies that nothing reads. The engine writes the
Claude Code settings itself, into the session's Claude config directory
([ADR-0017](adr/0017-harness-environment-contract.md), Accepted). When `model_proxy` has a `gateway`
section, the generator also writes `agentgateway/config.yaml` (the model listener bound to
`127.0.0.1`, the stats and readiness endpoints on loopback with admin off, the key or token as a
file path or variable name, never a value; `model_proxy.gateway.auth` picks `api-key` or
`subscription`), writes `sandbox.model_loopback_port` to `engine.json` for a harness that uses the
model proxy (Claude Code, or opencode with `openai-compatible`; the engine adds
`127.0.0.1:<port>` to the agent profile only), and adds a file-source secret path to `deny_read`
([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted;
[ADR-0020](adr/0020-agentgateway-management-baseline-and-subscription-auth.md), Accepted). The
same file always carries the header allowlist on the model route. With
`model_proxy.gateway.egress` (`port`, `hosts`) it also carries a CONNECT egress listener pinned to
port 443. With `forge.git` it also carries the git listener and its routes, `engine.json` gets
`git_route` (`host`, `port`), and a file-source forge secret joins `deny_read`. With `forge.api` it
carries the `api` listener and its routes, `engine.json` gets `forge_api`, and the token file joins
`deny_read`. Named `endpoints` add their listeners, routes, `engine.json` entries and `deny_read`
paths as above. A `launch` block
(`command`, `config`, `user`) goes to `engine.json` for `serve`
([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted). The MCP proxy config
and the MCP stdio wrapper are not generated yet, so ADR-0009's baseline is still not complete. The
`workcell generate [--harness <name>] <config-dir> <out-dir>` subcommand runs it. Crate:
[`crates/workcell-config`](../crates/workcell-config), which depends on `workcell-engine` for the
shared types.

**Workflow editor (accepted; only a canvas prototype is built).** A desktop authoring tool that
runs outside the container. It is a visual canvas over the workflow YAML, which stays the source
of truth, with no format change. Box positions and view state go in a sidecar file that the engine
never reads. It shares parsing and static checks with the engine through the
[`workcell-workflow`](../crates/workcell-workflow) crate
([ADR-0030](adr/0030-workcell-workflow-crate.md), Accepted). It saves by splicing edits into the
original text. It is its own binary crate, on GPUI. See
[ADR-0029](adr/0029-visual-workflow-editor.md) (Accepted) and the diagram in the spike README,
[Proposed architecture](../spikes/visual-editor/README.md#proposed-architecture). Figure 1 does
not show the editor, because it is not part of the running cell.

The library side that the editor needs is in `workcell-workflow`
([ADR-0036](adr/0036-workflow-positions-and-text-edits.md), Accepted;
[explainer](explainers/workflow-positions-and-edits.html)):

- Positions. A parse or static check error can carry a line, a column and a task address. The
  position index is built only when something was refused. `workcell serve` reports the line and
  column of a parse error when it loads workflows.
- Task addresses. The YAML path of a task without list numbers, such as `/do/each-file/do/check`.
  Step paths are unchanged.
- The `edit` module. It splices changes into the YAML text, reads the result again and returns it
  only when it holds the intended data. It writes no files and refuses what it cannot do safely.

What exists today is the stage 2 canvas prototype in
[`crates/workcell-editor`](../crates/workcell-editor). It draws one hard-coded scene with pan,
zoom, box dragging and a prompt field. It does not read or write workflow YAML, and it does not
use `workcell-workflow` yet. It is outside the workspace build, so `just check` does not build
it. A separate CI job, `editor`, does
([ADR-0031](adr/0031-editor-crate-outside-the-workspace.md), Accepted). See the
[results](editor-canvas-prototype.md) and the
[explainer](explainers/editor-canvas.html).

Everything above except the external clients, upstreams and the workflow editor lives in one
container ([ADR-0001](adr/0001-one-container.md)). The implementation language is Rust
([ADR-0006](adr/0006-implementation-language-rust.md)).

## Figure 1: runtime data flow

```mermaid
flowchart LR
    EXT["External clients, for example a launcher"]
    UP["Upstreams: model APIs, MCP servers"]
    FORGE["Forge: git host"]
    HAPI["HTTP APIs of named endpoints, for example a CI system"]
    subgraph POD["Pod: the single container"]
        APIT["API token file: staged by the deployment"]
        CP["Control plane"]
        ENG["Workflow engine"]
        GUARD["Git guard: checks .git, returns the paths to deny"]
        subgraph SBX["srt sandbox: agent profile, strict (target) or weak mode (ADR-0012)"]
            HARN["Harness: coding agent, placeholder token only"]
        end
        subgraph CMD["srt sandbox: workspace profile, no secrets, no network by default"]
            SH["sh: a script from the workflow"]
        end
        subgraph FCMD["srt sandbox: forge-git profile, no secrets"]
            GITC["sh: a script that runs git"]
        end
        subgraph AGW["agentgateway (ADR-0009), hardening baseline"]
            MCPP["MCP proxy: not built"]
            MODP["Model listener on 127.0.0.1: holds the model credential"]
            GITR["Git route on 127.0.0.1: holds the forge credential"]
            APIR["API route on 127.0.0.1: holds the forge API token"]
            EPR["Endpoint routes on 127.0.0.1: one per endpoint, each with its token"]
            EGR["Edge egress: target, not built"]
        end
    end
    EXT -->|"1. A2A / MCP / REST, REST with a bearer token"| CP
    CP -->|"2. start and track work"| ENG
    ENG -->|"3. agent-session step, ACP over stdio"| HARN
    HARN -.->|"4. target: MCP calls, secret refs only"| MCPP
    HARN -->|"5. model calls via srt's proxy, one loopback port allowed, placeholder token"| MODP
    MCPP -.->|"6. target: secrets injected"| UP
    MODP -->|"7. real credential injected: x-api-key or Authorization: Bearer"| UP
    HARN -->|"8. other traffic, through srt's proxy, listed hosts only"| UP
    HARN -.->|"9. target: HTTPS via CONNECT, through srt's proxy"| EGR
    EGR -.->|"9. target: listed hosts, port 443"| UP
    CP -.->|"10. starts and supervises, fail fast (ADR-0023)"| AGW
    CP -.->|"11. reads once at start-up (ADR-0032)"| APIT
    ENG -->|"12. run: shell step"| SH
    ENG -->|"13. before an agent step"| GUARD
    ENG -->|"14. run: shell step, profile forge-git"| GITC
    GITC -->|"15. git smart HTTP, no credential"| GITR
    GITR -->|"16. Basic auth injected"| FORGE
    APIR -->|"17. Bearer token injected"| FORGE
    ENG -->|"18. call: http step"| APIR
    ENG -->|"18. call: http step"| EPR
    EPR -->|"19. Bearer token injected"| HAPI
```

*Figure 1: a request enters the control plane, the engine drives a sandboxed harness, and the
harness reaches the outside through the secret-injecting model proxy or, for its other traffic,
through srt's allowlisting proxy. The dashed edges 4, 6 and 9 (the MCP proxy and the edge egress)
are targets, not built. A command step runs in its own sandbox. It reaches nothing outside
by default, and only the git route with the forge-git profile. Only the engine calls the API route
and the endpoint routes.*

1. External clients call the control plane over A2A, MCP or REST. Only REST is built so far
   (Figure 8). Every REST request carries a bearer token (Figure 13).
2. The control plane hands the work to the workflow engine, which records step state in SQLite.
3. For an `agent-session` step the engine starts the harness inside the sandbox and drives it over
   ACP on stdio ([ADR-0010](adr/0010-drive-harnesses-over-acp.md)). The sandbox runs in strict mode
   (the target) or a weak-mode fallback under a tight AppArmor profile
   ([ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), Accepted).
4. Target, not built: the harness calls tools through the MCP proxy. It sends only secret
   references, never values.
5. The harness calls models through the model proxy. For Claude subscription auth it sends only a
   placeholder token; the proxy holds the real one
   ([ADR-0011](adr/0011-claude-subscription-auth.md)). The call goes through srt's proxy. srt's
   address guard refuses loopback and the container's own addresses, so exactly one loopback
   address and port, where the model listener binds, is allow-listed. Everything else stays
   refused (Figure 7; [ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted).
6. Target, not built: the MCP proxy replaces the secret references with real secrets and sends the
   call straight to the MCP server upstream.
7. The model proxy drops the placeholder, adds the real credential and sends the call straight to
   the model API upstream. The credential is an `x-api-key` header (API key, measured in
   ADR-0018) or an `Authorization: Bearer` header (subscription token, ADR-0011), read from a
   file or variable by reference. The subscription form was measured with a stub and fake
   credentials, then live with a real subscription token on 2026-12-20 (ADR-0020).
8. The harness's other traffic goes through srt's proxy, which enforces the agent profile's
   allowlist and connects to the listed hosts directly. This is the only egress layer that is built.
9. Target, not built: srt's proxy sends that traffic on to the edge egress, which lets a connection
   through only if the host is on its own allowlist, on port 443, and only as HTTPS CONNECT. It
   holds no secret. agentgateway runs under a hardening baseline
   ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted). The upstreams
   (model APIs, MCP servers) are outside the pod. The egress listener is generated only when
   `model_proxy.gateway.egress` is set, and nothing sends traffic to it yet. It is off by
   default, because agentgateway 1.8.1 cannot bind it to loopback (ADR-0023).
10. The control plane (`workcell serve`) starts agentgateway before it accepts runs, watches it,
    and shuts down if it dies (dashed: lifecycle, not a call path; Figure 10,
    [ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted).
11. `serve` reads the API token from a file that the deployment stages, once at start-up (dashed:
    a read, [ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted).
12. For a `run: shell` step the engine runs the script in its own srt sandbox, with no harness, no
    secrets. In the workspace profile it has no network unless `command_allowed_domains` lists
    hosts (Figure 14).
13. Before an agent step the git guard checks the repositories the step can reach and gives the
    engine the paths the sandbox must not write (see "`.git` in agent steps").
14. A `run` step with `metadata: { profile: forge-git }` runs in the forge-git profile.
15. git in that sandbox speaks smart HTTP to the git route, by name, and sends no credential.
16. The route injects the forge credential and forwards to the one repository on the forge.
17. The API route injects the forge API token and forwards only the operations the operator lists.
18. For a `call: http` step the engine itself calls the API route, or the route of the named
    endpoint, from `serve`'s process, outside srt (Figure 15;
    [ADR-0040](adr/0040-http-step.md) and [ADR-0041](adr/0041-ci-over-http.md), Accepted).
19. An endpoint route injects that endpoint's token and forwards only its listed operations.

The harness's only routes out are the ACP link to the engine, the model proxy, and srt's proxy to
the hosts on its allowlist. The MCP proxy and the edge egress will be added to these. No route
carries a secret value.

Renders: "Components" and "Security model" in this document. Non-normative: the text is
authoritative.

## Figure 2: config generation

```mermaid
flowchart LR
    CFG["Config directory: workcell.yaml (agents, harnesses, selected harness, secrets, sessions_root, sandbox, model_proxy, forge, endpoints)"]
    FLAG["Command flag: --harness name"]
    LATER["Instruction files and skills: later"]
    GENR["Generator: crates/workcell-config"]
    EJ["engine.json: agent table, sessions_root, sandbox"]
    CCS["claude-code/.claude/settings.json: reference copy"]
    OCJ["opencode/opencode.json: reference copy"]
    PXY["agentgateway/config.yaml: only with model_proxy gateway, git routes with forge.git, API routes with forge.api, endpoint routes with endpoints, keys by reference"]
    MPX["MCP proxy config: later, not built. Egress listener: only with gateway egress set"]
    ENG["Workflow engine"]
    SESS["Session home: .claude/settings.json, written by the engine"]
    OC["opencode child process"]
    CFG -->|"1. read"| GENR
    LATER -.->|"referenced by path"| CFG
    FLAG -.->|"2. optional override for one run"| GENR
    GENR -->|"3. write"| EJ
    GENR -.->|"4. write, if claude-code is selected"| CCS
    GENR -.->|"5. write, if opencode is selected"| OCJ
    GENR -.->|"6. write, if model_proxy has a gateway section"| PXY
    GENR -.->|"7. later"| MPX
    EJ -->|"8. loaded by workcell serve"| ENG
    ENG -->|"9. env pair OPENCODE_CONFIG_CONTENT"| OC
    ENG -->|"10. writes the same settings at session start"| SESS
```

*Figure 2: the generator reads the config directory, takes the selected harness from the file or
the `--harness` flag, and writes a fixed output tree with one harness file, not both. `workcell
serve` loads `engine.json` for the engine; the opencode config reaches opencode through
the engine's environment; the engine writes the Claude Code settings into the session home. The
harness files in the tree are reference copies.*

1. The generator reads `workcell.yaml` in the config directory. It holds harness-neutral agents
   (the permission ceiling for now), a `harnesses` section with each harness's settings side by
   side, the selected `harness`, and named secrets. It may also hold `sessions_root`, `sandbox`,
   `model_proxy`, `forge` and `endpoints`. Instruction files and skills are later; this slice does
   not read them.
2. `workcell generate --harness <name>` overrides the selected harness for one run. Without the
   flag the file's `harness` is used. The command prints the harness it used.
3. It writes `engine.json`, always: the agent table, with every agent bound to the selected
   harness, its command, arguments, environment names and the agent's permission ceiling. It also
   carries `sessions_root` and the `sandbox` block, plus `workspace`,
   `command_timeout_seconds` and `command_allowed_domains` when the config sets them. With a model
   proxy and Claude Code selected, it
   adds the model base URL and placeholder token to the agent's pairs and the proxy host to the
   allowed domains. With a `gateway` section it also writes `sandbox.model_loopback_port` for a
   harness that uses the model proxy and, for a file-source secret, adds that path to `deny_read`.
   With `forge.git` it writes `git_route`, with `forge.api` it writes `forge_api`, and it carries
   `http_timeout_seconds` when set, and `endpoints` when the config has them. Secret values never
   appear in it.
4. It writes `claude-code/.claude/settings.json` only if Claude Code is the selected harness. The
   content is the ask-for-everything form of ADR-0013. This file is a reference copy for review
   (step 10); nothing reads it.
5. It writes `opencode/opencode.json` only if opencode is the selected harness, with the same idea.
   This file is a reference copy for review. opencode receives the same text through the
   `OPENCODE_CONFIG_CONTENT` environment pair in `engine.json` (step 9), and nothing reads the
   file.
6. With a `model_proxy.gateway` section it writes `agentgateway/config.yaml`, for both harnesses:
   the model listener bound to `127.0.0.1` on the port of `model_proxy.url`, the provider and the
   key as a reference (a file path, or a variable name for an `env` source), never a value. This is
   the first consumer of the named secrets
   ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted). With `forge.git` the
   same file has the git listener on `127.0.0.1` and its routes
   ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). With
   `forge.api` it has the `api` listener and its routes
   ([ADR-0040](adr/0040-http-step.md), Accepted). With `endpoints` it has one
   `endpoint-<name>` listener and its routes per endpoint
   ([ADR-0041](adr/0041-ci-over-http.md), Accepted).
7. Config for the MCP proxy is a later slice and is not built. The egress listener is written
   only when `model_proxy.gateway.egress` is set (off by default; ADR-0023). The model route
   always carries the header allowlist.
8. The engine can load `engine.json` as its agent table, and `workcell serve` does so
   ([ADR-0019](adr/0019-control-plane-rest-api.md)). At load, it refuses an opencode agent whose
   `OPENCODE_CONFIG_CONTENT` is missing or does not parse as a JSON object.
9. For an opencode agent the engine puts the ask-everything text in the child's environment as
   `OPENCODE_CONFIG_CONTENT`, with the model settings of step 11 when they apply. This is how
   opencode asks today. Only opencode 2.x is supported.
   opencode 1.19.6 rejects the 2.x config form
   ([ADR-0017](adr/0017-harness-environment-contract.md)). opencode 2.6.6 under srt ran with it
   in the live run of 2026-12-20, with provider `openai-compatible`.
10. For a Claude Code agent the engine writes the same settings text into `.claude/settings.json`
    under the session home, which it sets as the Claude config directory, at every session start
    ([ADR-0017](adr/0017-harness-environment-contract.md), Accepted). It never writes into the
    step's working directory. The live run under srt confirmed that Claude Code reads it there and
    asks the engine; with the file removed it did not ask. A repo's own `.claude/settings.json` in
    the working directory did not override it.
11. The generator emits model settings (base URL and placeholder token) for Claude Code with
    provider `anthropic`. For opencode it adds model settings to the config only with provider
    `openai-compatible`: provider `workcell` (opencode's OpenAI-compatible package), `baseURL` =
    the model proxy URL plus `/v1`, a fixed placeholder key, one model `default` whose `modelID`
    is `model_proxy.gateway.model`, and `model: workcell/default`
    ([ADR-0021](adr/0021-openai-compatible-model-provider.md)). A live run on
    2026-12-20 confirmed these settings with opencode 2.6.6. With opencode and provider
    `anthropic` it emits only the ask-everything config, until those settings are tested with
    opencode 2.x. Claude Code with `openai-compatible` is refused.

The output is deterministic: no timestamps, no absolute paths, files sorted by path. The same config
with the other harness selected gives a different, equally deterministic tree.

Renders: "Generator" and "Open questions" in this document
([ADR-0016](adr/0016-workcell-config-and-generator.md), Accepted;
[ADR-0004](adr/0004-generic-config-and-generator.md)). Non-normative: the text is authoritative.

## Figure 3: permission flow

```mermaid
flowchart LR
    subgraph SBX["srt sandbox"]
        HARN["Harness: makes a tool call"]
    end
    ENG["Workflow engine: looks up the effective policy"]
    POL["Policy: agent ceiling, narrowed by the step"]
    CP["Control plane: approval"]
    HUM["Human approver"]
    LOG["Event log"]
    LIM["Sandbox boundary: files, network"]
    HARN -->|"1. permission request over ACP"| ENG
    ENG -->|"2. look up by tool-call kind"| POL
    POL -->|"3. allow, deny or ask"| ENG
    ENG -->|"4. ask: raise approval"| CP
    CP -->|"5. ask a person, timeout means deny"| HUM
    HUM -->|"6. approve or deny"| CP
    CP -->|"7. result"| ENG
    ENG -->|"8. answer, once only"| HARN
    ENG -->|"9. request and decision"| LOG
    HARN -.->|"10. an allowed call still runs inside"| LIM
```

*Figure 3: the engine answers each harness permission request from the step's policy, asks a human
when the policy says ask, and logs the decision; the sandbox still limits what an allowed call can
do.*

1. Every tool call makes the harness send a permission request over ACP to the engine, which runs
   outside the sandbox. The harness config asks for everything, and it is the same for every
   workflow and step ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted). The generator
   writes the form for the selected harness (Figure 2). The opencode form reaches opencode through
   the engine's
   environment. The Claude Code form is written by the engine into the session's Claude config
   directory ([ADR-0017](adr/0017-harness-environment-contract.md)); the live run under srt
   confirmed that Claude Code then asks the engine. opencode 2.6.6 under srt completed a step through the engine in the live run of
   2026-12-20 (provider `openai-compatible`); other opencode setups are untested.
2. The engine looks up the effective policy by ACP tool-call kind (read, search, edit, delete,
   move, execute, fetch, think, other). Unlisted kinds are denied.
3. The policy is the agent definition's ceiling, narrowed by the step. A step may only narrow it,
   and widening is rejected when the workflow is validated. The result is allow, deny or ask.
4. For ask, the engine holds the request open and raises an approval. Built today: an `Approver`
   trait object under a timeout, as in Figure 5. The route through the control plane is the
   target.
5. The target is for the control plane to put the question to a human approver. A timeout, or no
   approver configured, means deny. No approver exists yet, so today every ask is a deny.
6. The approver approves or denies.
7. The result returns to the engine.
8. The engine answers the harness, once only and never "always". A deny has the harness's own
   effect: opencode ends the turn, Claude Code continues. A turn ended by a deny gives the step a
   `permission_denied` outcome that the workflow can catch.
9. Every request and decision goes to the event log, as `permission_decided`. A tool call that ran
   with no request is logged as `tool_call_unasked`.
10. The policy is a least-privilege and audit layer, not the security boundary. An allowed call
    still runs inside the sandbox: files and network are limited by the sandbox. MCP calls will be
    limited by the MCP proxy (not built), which is where per-tool MCP rules would be enforced.

Renders: "Workflow engine", "Generator" and "Security model in brief" in this document
([ADR-0013](adr/0013-harness-permission-policy.md), Accepted). Non-normative: the text is
authoritative.

## Figure 4: inside the workflow engine

```mermaid
flowchart LR
    YAML["Workflow YAML"]
    PAR["Parser (workcell-workflow)"]
    ERR["Typed error: outside the subset"]
    MOD["Typed model (workcell-workflow)"]
    ENG["LocalEngine, behind the Engine trait"]
    NEX["validate (workcell-workflow): not executable yet, backward jumps, bad durations"]
    NXT["Next task in the list"]
    REC{"Recorded in the log?"}
    IF{"if is true or absent?"}
    KIND["Execute by kind: agent step, command step, HTTP step, set, switch, for, try, wait"]
    CMD["CommandRunner: sh in its own sandbox, by profile (Figure 14)"]
    HTTP["HTTP client: one request to the route of its endpoint (Figure 15)"]
    THEN["Apply then: continue, forward jump, exit, end"]
    SKP["Record skipped, with a reason"]
    EXE["StepExecutor trait"]
    ACP["AcpExecutor: drives a harness over ACP (Figure 5)"]
    LOG["Event log: SQLite events table"]
    YAML -->|"1. read"| PAR
    PAR -->|"2a. accepted"| MOD
    PAR -.->|"2b. rejected"| ERR
    MOD -->|"3. run(run_id, workflow, input)"| ENG
    ENG -->|"4. check the whole tree first"| NEX
    NEX -->|"5. walk the tasks"| NXT
    NXT --> REC
    REC -->|"6a. yes: completed result, replay"| THEN
    REC -->|"6b. yes: condition skip, replay"| NXT
    REC -->|"6c. no"| IF
    IF -->|"7a. false"| SKP
    IF -->|"7b. true"| KIND
    KIND -->|"8. agent step"| EXE
    KIND -->|"8. command step"| CMD
    KIND -->|"8. HTTP step"| HTTP
    EXE -->|"9. implemented by"| ACP
    KIND -->|"12. for and try: next pass or attempt"| KIND
    KIND --> THEN
    THEN -->|"10. passed over"| SKP
    THEN -->|"continue or jump"| NXT
    ENG -->|"11. append events, fold to resume"| LOG
```

*Figure 4: workflow YAML is parsed into a typed model, the engine refuses what it cannot run yet,
then walks the tasks one at a time: it replays a recorded task, skips a task whose `if` is false,
runs the rest by kind and applies `then`. Everything, including skips, goes to the event log.*

1. The parser reads the YAML. It rejects a repeated key, and an unquoted `no` or `on` stays a
   string.
2. Every key is checked against the accepted subset
   ([ADR-0014](adr/0014-workflow-engine-skeleton.md)). 2a: a valid document becomes the typed
   model. 2b: anything outside the subset, unknown or malformed gives a typed error with a path
   into the document. Nothing is ignored. This includes the catch filters (`errors`, `as`, `when`,
   `exceptWhen`), retry `backoff`, `jitter`, `when` and `exceptWhen`, `limit.attempt.duration`, a
   retry `count` of 0, and a loop name (`each` or `at`) that is a built-in or repeats.
3. The caller gives `LocalEngine` a run id, the workflow and an input. It decides the run id and
   whether to spawn the call. The input is any JSON and is not validated against a schema.
4. Before it writes anything, the engine checks the whole tree with `validate` from
   `workcell-workflow`. `fork`, `listen`, data-flow keys (`input`, `output`,
   `export`) on a `switch`, a `then` that jumps to the same or an earlier task, a bad wait, retry
   or command time limit duration, a command step with no workspace configured, a command step
   that sets a reserved variable, a `forge-git` step without a git route or without a sandbox and
   an HTTP step that its endpoint does not allow (or with no such endpoint) fail with a typed error.
   `if`, `switch`, `set`, `for`, `try`, `wait`, `run: shell`, `call: http`, data flow on `do`, `for`
   and `try`, `exit`, `end` and a forward `then` are allowed. It then asks the executor to validate
   the workflow, still before anything is written.
5. The engine walks the tasks at run time, one at a time, depth first. There is no plan made up
   front.
6. 6a: if the log already holds a completed result for the task's step path, the engine replays
   it and neither evaluates nor executes again. Its `then` applies. 6b: if the log holds a
   `condition` skip for the path, the engine replays the skip and goes straight to the next task.
   A skipped task never triggers a jump, exit or end. Only a `condition` skip is replayed at a
   visited task. The other skips are written by the walk that passes over tasks (step 10). 6c:
   otherwise the engine goes on to the `if`. A `do` container has no result of its own, so its
   `if` is evaluated again on rerun. That is safe because expressions are pure.
7. The engine evaluates the task's `if` over the task's raw input and `$context`. 7a: false
   records the task as skipped with reason `condition`, applies none of its `then` or data flow,
   and the walk moves on. 7b: true (or no `if`) executes the task. Any result that is not a
   boolean, or an expression that fails, records the task as a failed step (`step_started`, then
   `step_failed`, on every kind of task, a `do` included) and ends the run as `Failed`. A rerun
   evaluates the `if` again.
8. The task runs by kind: an agent step goes to the `StepExecutor` trait (tests also use a fake);
   a command step goes to the `CommandRunner` (Figure 14); an HTTP step sends its request (a
   held write fails instead, before its `if`; Figure 15); a `set` evaluates its value; a
   `switch` picks the first case whose `when` is true, else the
   default case, else none (the task's own `then` applies). Before a task runs, the engine
   evaluates its expressions over the previous task's output and `$context` (Figure 12). A failed
   step, including a failed expression, ends the run as `Failed`; the caller gets an outcome, not
   an error. When the task is done, the engine applies its `then` (the matched switch case's
   `then` first).
9. The real executor is the ACP driver of [ADR-0010](adr/0010-drive-harnesses-over-acp.md), built
   as `AcpExecutor` ([ADR-0015](adr/0015-acp-step-executor.md)). Figure 5 shows it.
10. `then` is `continue` (the next task), a later task name, `exit` or `end`. A jump to a later
    task records the tasks between as skipped with reason `jumped`. `exit` records the rest of the
    current list as skipped with reason `exited`. Inside a `for` body it ends the current pass
    only. `end` does the same for every enclosing list, with reason `ended`, and finishes the run
    normally. A skipped `do` is one record, with no records for its children.
11. The engine appends `run_started`, `step_started`, `step_completed`, `step_failed`,
    `step_skipped`, `error_caught`, `run_completed` and `run_failed` events, and writes the five
    ACP kinds that an executor emits through its step sink. The run registry, not the engine,
    appends `run_rerun` before a rerun (Figure 8). State is derived by folding a run's events,
    with no state table. Calling `run` again with the same run id replays what is recorded
    and skips completed steps. A step can run twice after a crash, so executors must tolerate it.
   A write of an HTTP step is not sent again unprompted (Figure 15). `run_started` and the
    `step_started` of an HTTP call also record endpoint trust classes (see Figure 8).
12. A container (`do`, `for`, `try`) writes no step record of its own when it runs. A `for` runs
    its body once for each item of `for.in`, after it checks `while`. Pass `k` is the list
    `{path}/for/{k}/do`, and each pass gets the output of the one before. The loop variables
    `$<each>` and `$<at>` (default `$index`) are visible inside the body. When the list runs out
    while `while` is still true, the `for` step fails with `loop_cap_reached` and the run ends. A
    `try` runs its body as attempt `k`, the list `{path}/try/{k}/do`. Any failed step inside it is
    caught. While retries are left, the engine waits for `delay` and runs the whole body again as
    attempt `k + 1`. When none are left, it runs `catch.do` at `{path}/catch/do`, where `$error`
    is visible. With no `catch.do` the run fails at the failed step. Each caught failure is
    written as an `error_caught` event on the `try` path, and a rerun replays it instead of
    running the failed step again. A rerun waits the retry delay again, unless the next attempt
    already has events. A `wait` records `step_started`, sleeps, and records
    `step_completed` with its input passed through. A completed wait is not waited again.

Renders: "Workflow engine" in this document
([ADR-0014](adr/0014-workflow-engine-skeleton.md),
[ADR-0015](adr/0015-acp-step-executor.md) and
[ADR-0027](adr/0027-conditional-control-flow.md), Accepted, and
[ADR-0028](adr/0028-loops-error-handling-and-waits.md), Accepted; the crate names are from
[ADR-0030](adr/0030-workcell-workflow-crate.md), Accepted). Non-normative: the text is
authoritative. The [explainer](explainers/conditional-control-flow.html) tells the same story
with a worked example. The
[loops, retries and waits explainer](explainers/loops-retries-and-waits.html) does the same for
step 12.

## Figure 5: one ACP agent step

```mermaid
sequenceDiagram
    autonumber
    participant ENG as LocalEngine
    participant EXE as AcpExecutor
    participant HAR as Harness process
    participant POL as Policy
    participant APP as Approver
    participant LOG as Event log
    ENG->>EXE: validate(workflow), once, before anything is logged
    ENG->>LOG: step_started
    ENG->>EXE: execute(request with prior events and a step sink)
    EXE->>EXE: read the resume plan from the prior events
    alt a logged turn ended with end_turn
        EXE-->>ENG: finish from the log, no harness launched
    else no finished turn
        EXE->>HAR: launch the child, cleared environment (with srt, after the git guard)
        EXE->>HAR: initialize
        EXE->>HAR: session/resume, else session/load, else session/new
        EXE->>LOG: session_started and prompt_sent, through the sink
        EXE->>HAR: session/prompt
        loop while the turn runs
            HAR-->>EXE: session/update, message chunk or tool call
            opt a tool call ran with no permission request
                EXE->>LOG: tool_call_unasked
            end
            HAR->>EXE: session/request_permission
            EXE->>POL: effective action for the tool kind
            POL-->>EXE: allow, deny or ask
            opt the action is ask
                EXE->>APP: approve(request), under a timeout
                APP-->>EXE: approved or denied, no answer means deny
            end
            EXE->>LOG: permission_decided
            EXE-->>HAR: allow_once or reject_once option
        end
        HAR-->>EXE: prompt response with the stop reason
        EXE->>LOG: turn_ended
        EXE->>HAR: session/close if advertised, then close the connection and end the child
        EXE-->>ENG: step output, or a step error with a kind
    end
    ENG->>LOG: step_completed or step_failed
```

*Figure 5: the engine hands a step to the ACP executor, which launches or reattaches to a harness,
streams its updates, answers each permission request from the policy and the optional approver, and
logs the turn; the engine then records the step result.*

1. Once per run, before the engine writes anything, the engine calls `validate` on the executor.
2. The engine logs `step_started` for the attempt.
3. The engine calls `execute`. The request carries the step's earlier events and a sink that
   appends under this step and attempt. The engine is still the only writer.
4. The executor reads the resume plan from those earlier events.
5. If the latest logged turn ended with `end_turn`, the step finishes from that record. No harness
   is launched and nothing is sent. The run goes to message 24.
6. Otherwise the executor creates or reuses the session directory for this run and agent and writes
   the harness settings into it. Under srt it then runs the git guard, which may fail the step, and
   writes the per-session srt settings file with the `.git` deny list. It launches the harness as a
   child process, wrapped in srt. srt starts in the session's `start` directory, and the harness
   starts in the step's working directory (Figure 6). The environment is cleared. The child gets
   only the variables the harness lists by name, its fixed pairs, a small per-platform base (`PATH`
   and the like) and engine-owned variables that point `HOME` and the scratch directory into the
   session directory. Nothing else of the engine's environment reaches it
   ([ADR-0017](adr/0017-harness-environment-contract.md)).
7. It sends `initialize` and reads the advertised capabilities.
8. With a stored session id it tries `session/resume`, then `session/load`. If neither works, or
   there is no stored id, it starts a new session.
9. It logs `session_started` and `prompt_sent`. Neither holds an environment value;
   `session_started` lists the pass-through, fixed and base variable names.
   `session_started` also lists, in `attach_failed`, the reattach methods that failed first, by
   name only.
10. It sends the prompt. On a re-run it sends the same prompt again.
11. The harness streams updates. The executor keeps the message text. Updates replayed by
    `session/load` are not counted.
12. A tool call that reaches `in_progress`, `completed` or `failed` with no permission request for
    its id is logged once as `tool_call_unasked`. A request counts as asked the moment it arrives,
    so an update that comes while the answer is pending is not logged as unasked.
13. A permission request arrives. The executor answers it off the connection loop, so updates keep
    flowing while it waits.
14. The executor asks the policy: the lower of the agent ceiling and the step entry, by tool kind.
15. The policy returns allow, deny or ask. An unlisted kind or no kind is deny.
16. For ask, the executor calls the approver, if there is one. It waits at most the ask timeout.
17. The approver approves or denies. A timeout, or no approver, is a deny.
18. The executor logs `permission_decided` with the action, who set it and the answer.
19. It answers with the allow-once or reject-once option, picked by option kind. Never an "always"
    option. If `permission_decided` cannot be written, the executor never answers allow. It picks
    reject-once, or cancelled if none is offered, and the step fails naming the log failure.
    Messages 11 to 19 repeat while the turn runs.
20. The prompt response gives the stop reason.
21. The executor logs `turn_ended` with the stop reason, the full text and the denied requests.
22. It closes the session if the harness advertised `session/close`, then closes the connection.
    On a normal finish the engine closes stdin and waits a short grace period. On Unix, if the
    leader is still running it sends SIGTERM to the process group and waits again. On every path
    it then sends SIGKILL to the whole group while the leader is still unreaped, and only then
    reaps the leader. On Windows only the direct child is killed. A dropped step kills at once.
    The session directory stays until the run completes.
23. It returns the step output, or a step error whose kind is `failed`, `permission_denied` or
    `cancelled`. A `cancelled` turn after a deny is `permission_denied`. Its message names only
    the count and the tool kinds, never titles.
24. The engine logs `step_completed` with the output (the raw result, at most 1 MiB; Figure 12),
    or `step_failed` with the kind and message.

The diagram shows the permission request after the update for brevity. Messages 11 to 19 can
interleave in any order. The harnesses were observed to ask one request at a time
([ADR-0013](adr/0013-harness-permission-policy.md)), but the executor does not rely on it: each
request is answered in its own task. Not shown: the executor never sends `session/cancel`,
because the engine has no cancel API yet.

Renders: "Workflow engine" and Figure 3 in this document
([ADR-0015](adr/0015-acp-step-executor.md)). Non-normative: the text is authoritative.

## Figure 6: the harness environment

```mermaid
flowchart LR
    subgraph ENGS["Engine, outside the sandbox"]
        ENG["Workflow engine"]
        SESS["Session dir: sessions_root, run_id, agent. Holds home, tmp, start, srt-settings.json"]
        MARK["Run marker: .workcell-run in the run_id directory"]
        GUARD["Git guard: workcell git-guard when there is a harness user"]
    end
    REPO["Repositories of the workspace: .git"]
    subgraph SBX["srt sandbox"]
        subgraph HENV["Harness environment, cleared first"]
            E1["1 base: PATH, LANG"]
            E2["2 pass-through names, never credential names"]
            E3["3 fixed pairs: Claude Code gets placeholder token and model base URL"]
            E4["4 engine-owned: HOME, TMPDIR, CLAUDE_CONFIG_DIR for Claude Code"]
            E4B["4 opencode: OPENCODE_CONFIG_CONTENT, opencode config; model settings with openai-compatible"]
            E5["5 added by srt: proxy and tool variables"]
        end
        HARN["Harness"]
        FS["Writable: step cwd, home, tmp, start. Not writable: protected .git paths. deny_read unreadable"]
    end
    SPX["srt proxy: the agent profile's allow-list, address guard on"]
    MODP["agentgateway model proxy on 127.0.0.1: injects the real credential"]
    EGR["agentgateway edge egress: target, not built"]
    UP["Upstreams"]
    NEVER["Never inside: secret values, credentials files, user or global harness config"]
    ENG -->|"1. create"| SESS
    SESS -->|"2. home, tmp and settings file become paths and the env"| HENV
    HENV --> HARN
    ENG <-->|"3. ACP over stdio, permission requests go to the engine"| HARN
    HARN --- FS
    HARN -->|"4. all network traffic"| SPX
    SPX -->|"5. model calls, one loopback port exempt (Figure 7)"| MODP
    SPX -->|"6. other traffic, listed hosts only"| UP
    SPX -.->|"6. target: other HTTPS"| EGR
    MODP --> UP
    EGR -.-> UP
    ENG -->|"7. run completed: delete run_id directory only if marked"| SESS
    MARK -.- SESS
    NEVER -.- HARN
    ENG -->|"8. before srt starts"| GUARD
    GUARD -->|"9. check, create missing paths"| REPO
```

*Figure 6: the engine builds a session directory and a cleared environment, checks `.git`, runs the
harness under srt with writes limited and the protected `.git` paths denied, and deletes the marked
directory when the run completes. Edge 5 reaches the in-container model proxy through one
allow-listed loopback port (ADR-0018, Accepted). The dashed edges to and from the edge egress are a
target, not built.*

1. The engine creates `<sessions_root>/<run_id>/<agent>/` on the first step of that run and agent,
   and an empty marker file `.workcell-run` in the run directory. The step working directory must
   be absolute and must exist, or the launch fails first. The session holds `home/` (for Claude
   Code, `home/.claude/settings.json`), `tmp/` and, under srt, `start/` and `srt-settings.json`.
   Placing a file never follows links, since the harness can write in `home/`: a link or
   non-directory where a directory is needed is replaced, and a `home`, `tmp` or run directory that
   is a link is refused. Later steps and retries reuse the session, so resume finds its history.
2. The engine builds the child's environment in groups, and a later group wins. Group 1 is a small
   base copied from the engine (`PATH`, `LANG`, plus a few names on Windows). Group 2 is the
   harness's pass-through names. Group 3 is its fixed pairs. Model settings (the placeholder token
   and the model proxy base URL, when one is configured) are emitted as pairs for Claude Code
   only. For opencode the model settings are part of its config text, and only with gateway
   provider `openai-compatible` (ADR-0021). Group 4 is `HOME` and `TMPDIR`, set to
   session paths, plus `CLAUDE_CONFIG_DIR` for Claude Code. opencode has no settings file. Its
   config (ask-everything, plus model settings) travels in the fixed variable
   `OPENCODE_CONFIG_CONTENT`. Config load refuses a credential name as a pass-through name, and
   allows a credential-named fixed pair only with the placeholder value. Names the engine owns
   and proxy names cannot be set by config.
   Group 5 is what srt itself adds inside the sandbox: proxy variables and some tool variables.
   srt also sets `TMPDIR` to a path that is not writable, so the engine re-asserts its own.
3. The engine drives the harness over ACP on stdio. Every tool call arrives as a permission
   request that goes to the engine (Figure 3).
4. The harness has no network interface. All traffic leaves through srt's proxy, which enforces
   the agent profile's allow-list. The harness may write only to the step's working directory and
   the session `home/`, `tmp/` and `start/`, and not to the protected `.git` paths. It may read
   everywhere except the `deny_read` paths.
5. Model calls go to the agentgateway model proxy, which injects the real credential
   ([ADR-0011](adr/0011-claude-subscription-auth.md)). For Claude Code the generated
   `allowed_domains` holds the model proxy's hostname, the engine adds the literal
   `127.0.0.1:<port>` from `model_loopback_port`, and the hostname resolves to `127.0.0.1` in the
   container. See Figure 7
   ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted).
6. The harness's other traffic goes from srt's proxy straight to the listed hosts. Sending it
   through an agentgateway CONNECT egress at the container edge is a target, not built
   ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md)).
7. When the run completes, the engine deletes `<sessions_root>/<run_id>/`, only if the marker is
   there. An absent directory is success. A directory without the marker, or a link, is refused
   and nothing is deleted. A failed run keeps its directory so a rerun can reattach. Removing
   abandoned ones is a later control-plane job.
8. Before it writes the srt settings, the engine runs the git guard. With `harness_user` it is the
   helper `workcell git-guard`, run as the harness uid outside srt.
9. The guard refuses unsafe states at protected `.git` paths, creates the missing ones and returns
   the list to deny (see "`.git` in agent steps"). It takes no lock, so its guarantees hold only
   while one run uses the workspace at a time.

With separate uids (Figure 9, ADR-0022) the session directories stay owned by the control-plane
uid, and the harness gets in through its group: run and agent directories are 0750, `home`, `tmp`
and `start` are 2770, and the srt settings file is 0640 in a directory the harness cannot write. A
forced stop of a harness and the clean-up of files it created go through the same drop to the
harness uid, because `serve` cannot signal or delete across uids. The group and mode changes run on
a handle opened without following symlinks, after a check through the handle that the entry has the
expected type and the engine's uid as owner. A harness can write to its `home`, so it could
otherwise swap an entry there for a symlink between the two changes. A symlink, a wrong type or a
foreign owner is refused with a typed error and is not followed. After the forced kill the engine
waits a bounded time; a harness that is still alive fails the step (`HarnessStuck`) and is left
running.

Never inside the sandbox: secret values, credentials files such as `.credentials.json`, and any
user or global harness config. The credential-name list can miss a name, so the sandbox and the
proxies remain the boundary ([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). The model path was
measured with a stub upstream, then live against a real one on 2026-12-20 (Figure 7).

Whether a harness can read another session's directory depends on the deployment's settings. srt
allows reads unless `deny_read` lists the path
([ADR-0017](adr/0017-harness-environment-contract.md)). The live bed lists the sessions root there,
so a harness inside srt sees only its own session `home/` and `tmp/`. It also sets the sessions
root to the control-plane uid, the harness group and mode 0751, because bubblewrap 0.12.0 needs
read permission on every parent of a bind destination. A deployment needs the same two settings.
Outside srt, the harness uid can then list run ids
([ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md), Accepted).

Renders: Figure 5, the harness environment contract
([ADR-0017](adr/0017-harness-environment-contract.md)) and the `.git` protection of
[ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md) (Accepted). Non-normative: the text is authoritative.

## Figure 7: model call path

```mermaid
flowchart LR
    UP["Upstream model API"]
    subgraph CTR["Container boundary: the single container"]
        SECF["Secret file, mounted, under deny_read"]
        subgraph SBX["Sandbox boundary: srt, no network interface"]
            HARN["Harness: Claude Code or opencode, placeholder token only"]
        end
        SPX["srt proxy: agent allow-list plus address guard, one loopback port exempt"]
        subgraph AGW["agentgateway"]
            MODP["Model listener on 127.0.0.1 only"]
            INJ["Drop placeholder, add real credential: x-api-key or Authorization: Bearer"]
            MGMT["Stats 127.0.0.1:15020 and readiness 127.0.0.1:15021, loopback only, admin off"]
        end
    end
    HARN -->|"1. HTTP to model-proxy hostname, placeholder token"| SPX
    SPX -->|"2. only 127.0.0.1 and the allowed port pass"| MODP
    MODP --> INJ
    SECF -.->|"3. read by reference, never enters the sandbox"| INJ
    INJ -->|"4. real credential added here"| UP
```

*Figure 7: the harness holds only a placeholder. srt's proxy lets exactly one loopback address and
port through to agentgateway's model listener. The real credential is added there, outside the
sandbox, and the call goes on to the model API. agentgateway's stats and readiness endpoints
listen on loopback only and its admin interface is off; they are not on the allow-list.*

1. Claude Code calls the model proxy's hostname, for example
   `http://model-proxy.workcell.internal:4000`, with the placeholder token. The hostname resolves
   to `127.0.0.1` inside the container (pod `hostAliases` or a hosts entry). The harness sends the
   call to srt's proxy because the hostname is not in `NO_PROXY`. An IP literal base URL would
   bypass the proxy and fail.
2. srt's proxy checks the name against its allow-list, resolves it, and runs its address guard,
   which refuses loopback and the container's own addresses. The literal `127.0.0.1:<port>` in the
   agent profile's allow-list exempts exactly that address and port. Every other loopback port,
   `localhost`, the pod IP and every unlisted name stay refused. The listener is bound to
   `127.0.0.1` only, so the key-injecting port is not offered to the pod network.
3. agentgateway reads the key from a mounted file named in its generated config. The file sits
   under `deny_read`, so the sandbox cannot read it. The config holds the path (or a variable
   name), never the value. With separate uids the file is also readable by the gateway uid and gid
   only, so the harness uid cannot open it even without srt (Figure 9, ADR-0022).
4. agentgateway drops the placeholder and adds the real credential, then forwards the call to the
   model API. With `model_proxy.gateway.auth: api-key` (the default) it is an `x-api-key` header.
   With `auth: subscription` it is `Authorization: Bearer <token>`, and a request transformation
   makes sure `anthropic-beta` contains `oauth-2025-04-20` exactly once (absent: set; other
   values: append; already there: unchanged). Either way it is the same named secret, by
   reference. This is the one point where the secret is added.

Management endpoints (the `MGMT` node, not on the call path): the generated file always sets
`adminAddr: "off"`, `readinessAddr: 127.0.0.1:15021` and `statsAddr: 127.0.0.1:15020`. The ports
are fixed, and a `model_proxy.url` on 15020 or 15021 is refused at config load. Readiness answers
at `/healthz/ready`. Without this block, admin listens on loopback and the other two on all
interfaces. ADR-0023 adds the header allowlist, always generated on the model route as
`llm.policies.transformations.conditional`: enumerated entries that `replace` exactly the present
headers and keep only `content-type`, `anthropic-version`, `accept`, `user-agent` and
`anthropic-beta` (the OpenAI-compatible variant keeps `content-type`, `accept` and `user-agent`).
`cookie`, the client's credentials and `x-stainless-*` are dropped; the injected credential still
reaches the upstream. `serve` now owns `SESSION_KEY`. The egress port pin is generated only with
`model_proxy.gateway.egress`. The MCP stdio wrapper is not generated yet.

The sandbox boundary encloses only the harness. The model path needs no change to the AppArmor or
seccomp profiles ([ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md)). Measured with a stub
upstream and a fake key: the engine driving a Claude Code step under srt with the generated config,
an `env` secret source, and `deny_read` on a single file (ADR-0018, in a pod). Measured
separately with a stub and
fake credentials, natively under WSL2 (ADR-0020): the management block, both auth modes, the
beta header handling and six variants of the files `workcell generate` wrote, run as written
(including a token file with a trailing newline; the two variants with no upstream were
start-only checks). The live checks of 2026-12-20 then ran against the real API with a real
subscription token and real Claude Code, once in a pod and once in a plain Docker container
(ADR-0012 and ADR-0017, dated additions; the
[bed](../scripts/live-e2e/README.md)). They covered a real upstream, a real subscription token
through agentgateway, and the sandbox's lack of reach to ports 15020 and 15021. Still untested:
non-default log levels, opencode with provider `anthropic`, a container with its own user namespace (userns-remap or
rootless Docker), and arm64. Without `SESSION_KEY` in its environment and with a writable config,
agentgateway rewrites its config file to add `config.session.key`. `serve` now sets a fresh
`SESSION_KEY` in the gateway's environment only, and the deployment stages the config read-only
(ADR-0023). In the live bed `serve` now does both (verified live in pod mode, ADR-0023). With
separate uids, agentgateway's config is also readable by the gateway uid only (ADR-0022).

Renders: "Model proxy" and Figure 6, edge 5
([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted;
[ADR-0020](adr/0020-agentgateway-management-baseline-and-subscription-auth.md), Accepted).
Non-normative: the text is authoritative.

## Figure 8: one run, end to end

```mermaid
flowchart LR
    CALL["REST caller"]
    subgraph CPS["Control plane process: workcell serve"]
        API["REST API: axum"]
        REG["Run registry: per-run-id guard"]
        ENG["LocalEngine"]
        EXE["AcpExecutor"]
    end
    LOG["SQLite event log: WAL"]
    subgraph SBX["srt sandbox"]
        HARN["Harness"]
    end
    MODP["Model proxy: one loopback port"]
    PROV["Model provider"]
    CPS -.->|"0. starts and watches, before accepting runs"| MODP
    CALL -->|"1. POST /v1/runs, bearer token"| API
    API -->|"2. start run id"| REG
    REG -->|"3. spawn run"| ENG
    ENG -->|"4. append events"| LOG
    ENG -->|"5. agent step"| EXE
    EXE -->|"6. ACP over stdio"| HARN
    HARN -->|"7. model call"| MODP
    MODP -->|"8. real key added"| PROV
    CALL -.->|"9. GET /v1/runs/ID"| API
    API -.->|"10. read status"| REG
    REG -.->|"11. fold events"| LOG
    CALL -->|"12. POST /v1/runs/ID/rerun"| API
    API -->|"13. rerun run id"| REG
```

*Figure 8: a REST call starts a run through the run registry and the engine, the engine records
events and drives a sandboxed harness, and a later GET reads the status back from the event log. A
failed run can be rerun under the same id (12 and 13, then 3 again).*

1. The caller sends `POST /v1/runs` with its bearer token, a workflow name, an optional `input`
   and an optional `run_id`. Without the token the answer is 401 (Figure 13). The server makes a
   UUID when there is no run id. An unknown workflow is a 404, a bad body or run id a 400.
2. The API checks that the engine can run the workflow (a 422 if not, with nothing recorded), then
   passes the run id, the workflow (loaded by name at start-up) and the input to the registry.
3. The registry refuses an id that is active or already in the log (409). Otherwise it spawns the
   run on `LocalEngine` and the API answers 202 with a `Location` header.
4. The engine appends the run's events to the SQLite log. The log is the only state.
5. For an `agent-session` step the engine asks `AcpExecutor` to run it (Figure 5). A command step
   goes to the `CommandRunner` instead (Figure 14, not drawn here). For an HTTP step the engine
   itself calls the route of the step's endpoint (Figure 15, not drawn here).
6. The executor starts the harness inside srt and drives it over ACP on stdio. There is no
   approver, so every `ask` is a deny (Figure 3).
7. The harness sends model calls through srt's proxy to the one allow-listed loopback port
   (Figure 7).
8. The model proxy adds the real key and forwards the call to the provider
   ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted). With a `gateway` block
   in `engine.json`, `serve` started the model proxy before it accepted this run and stops it
   last ([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted; Figure 10).
   Without the block, the proxy must already be running and `serve` does not check it.
9. The caller sends `GET /v1/runs/{run_id}` (dashed: the read path), with the token too.
   `GET /v1/runs` lists every known run the same way.
10. The API asks the registry for the status.
11. The registry reads the run's events and folds them into `running`, `completed`, `failed` or
    `interrupted`. Each step shows as `running`, `completed`, `failed` or `skipped`, and a skipped step
    carries its reason ([ADR-0027](adr/0027-conditional-control-flow.md)). Every loop pass and
    retry attempt is listed under its own path, and the failed steps of a caught attempt stay
    listed as failed while the run can still complete
    ([ADR-0028](adr/0028-loops-error-handling-and-waits.md)). At start-up, before it
    listens, `serve` resumes interrupted runs through the
    same registry. The status also has `reruns`, the number of reruns, and a failed step has
    `outcome: unknown` when it is not known whether its write was carried out.
12. For a failed run, the caller can send `POST /v1/runs/{run_id}/rerun`, with the token and no
    body. A body is a 400, an unknown run a 404.
13. The registry checks the run. It must be failed (else 409 `run_not_failed`), its log must store a
    workflow (409 `run_not_rerunnable`), the loaded workflow must be the stored one (409
    `workflow_changed`), and the engine must be able to run it with the present config (422). A
    refusal writes nothing. A run whose events cannot be read is listed as failed, but its rerun is
    a 500 ([ADR-0043](adr/0043-start-up-skips-a-run-it-cannot-read.md)).

    When all checks pass, the registry appends `run_rerun` to the log, spawns the run as in 3, and
    the API answers 202. The run keeps its id, workflow and input. What the log holds is replayed,
    and the step that ended the run is tried again, with no new retries for a `try`. So agent and
    command steps can repeat their side effects. The workspace is neither restored nor checked.
    HTTP steps follow Figure 15.

An older `workcell` build does not start on a database that holds a `run_rerun` event.

Status and both REST bodies also have `endpoints`, the trust classes of the named endpoints
([ADR-0041](adr/0041-ci-over-http.md)). The class is the operator's statement. Workcell records it
and cannot check it.

- `run_started` holds `endpoints`, a map from name to class, for every named endpoint the workflow
  uses, also one that is never called. The key is left out when there is none.
- The `step_started` of each call to a named endpoint holds `trust`: the class (`disposable`,
  `dedicated` or `none`) in the config when the call was made.
- Status lists `{name, trust}` sorted by name. `trust` holds every distinct class recorded for the
  run, in order. There is normally one. More than one means that the config changed before the run
  was resumed or rerun. A changed class never rewrites old events and never stops a resume or a
  rerun.
- `endpoints` is empty until the run has started. An empty `trust` list means only that the run
  was recorded before classes were. When such a run is resumed, a new call adds its class.
- `run_rerun` holds `endpoints` too, with the classes in the config at the rerun.
- `forge` has no class, because the operator states none for it. Its events name
  `endpoint: forge` and have no `trust` key, and status does not list it.

`GET /openapi.json` serves the OpenAPI document, generated with utoipa. It needs the token like
every other request (see the security model).

Renders: "Control plane" and "Workflow engine" in this document, and
`crates/workcell/src/serve.rs` ([ADR-0019](adr/0019-control-plane-rest-api.md)). Steps 12 and 13
render [ADR-0042](adr/0042-rerun-a-failed-run-through-the-rest-api.md), sections 1 to 6. The
`endpoints` part renders [ADR-0041](adr/0041-ci-over-http.md), section 1.
Non-normative: the text is authoritative.

Data between the steps of a run is shown in Figure 12.

## Figure 9: three uids and the start step

```mermaid
flowchart LR
    subgraph POD["One container, inside the pod user namespace"]
        START["Start step: setpriv, uid 0, only SETUID and SETGID"]
        subgraph GWU["Gateway uid, no capabilities"]
            AGW["agentgateway"]
            TOK["Token file and gateway config: gateway uid and gid only"]
        end
        subgraph CPU["Control-plane uid, keeps SETUID and SETGID"]
            SERVE["workcell serve: control plane and engine"]
            SESS["Session directories: owned by this uid, harness group may enter"]
        end
        subgraph HU["Harness uid, groups cleared, no capabilities"]
            subgraph SBX["srt sandbox"]
                HARN["Harness"]
            end
        end
    end
    START -->|"1. run as non-root, harness group added"| SERVE
    SERVE -->|"2. launch and stop through a drop to the gateway uid (ADR-0023)"| AGW
    AGW -->|"3. reads"| TOK
    SERVE -->|"4. per run: setpriv to the harness uid, then srt"| HARN
    HARN -->|"5. works inside, group access"| SESS
    HARN -.->|"6. cannot read, cannot switch uid"| TOK
    SERVE -->|"7. forced stop and clean-up: same drop"| HARN
```

*Figure 9: the start step splits the container into three uids. agentgateway keeps the token
behind the gateway uid, `serve` runs the harness through a drop to the harness uid, and the
harness can neither read the token file nor switch uid.*

1. The container starts as uid 0 inside the pod user namespace, with only SETUID and SETGID. The
   start step uses `setpriv` to run `workcell serve` as the non-root control-plane uid, with the
   harness group as a supplementary group. `serve` keeps SETUID and SETGID.
2. `serve` starts agentgateway through a `setpriv` drop to the gateway uid, with no capabilities
   and a cleared environment, and stops it through the same drop. Before ADR-0023 the start step
   dropped agentgateway itself. This is ADR-0022's residual (`serve` can become the gateway uid),
   now used on purpose.
3. agentgateway reads the token file and its config. Both are readable by the gateway uid and gid
   only.
4. For each harness, `serve` drops to the harness uid (groups cleared, all capabilities cleared)
   and only then starts srt and the harness. The git guard runs through the same drop, before srt
   (Figure 6).
5. The session directories stay owned by the control-plane uid. The harness enters through its
   group (Figure 6).
6. The harness uid cannot read the token file or the gateway config. srt's `deny_read` stays as a
   second layer. With no capabilities, the harness cannot switch uid.
7. A forced stop of a harness, and the removal of files it created, go through the same drop,
   because `serve` cannot signal or delete across uids.

Residual risk: `serve` holds SETUID and SETGID for its whole life, so a compromised `serve` could
become the gateway uid. The harness cannot. In a plain Docker container with no user namespace,
the start step is real host root with those two capabilities until it drops. A container run
with its own user namespace is deferred. The AppArmor profile `workcell-srt` gains `setuid setgid`
in its capability rule, and the pod needs the Pod Security `baseline` level instead of
`restricted`.

Renders: "Start step and uids" and "Security model in brief" in this document
([ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md)). Explainer:
[separate-uids.html](explainers/separate-uids.html). Non-normative: the text is authoritative.

## Figure 10: serve starts and supervises agentgateway

```mermaid
flowchart TD
    A["serve starts: signal handlers first; engine.json has a gateway block"]
    B["1. Resolve the proxy hostname (and the git route name, if any), 10 s each"]
    X1["Refuse to start"]
    P["2. Is 127.0.0.1:15021 already answering?"]
    X3["Refuse to start: something already listens"]
    C["3. Launch agentgateway: setpriv drop, SESSION_KEY only"]
    D["4. Wait for 127.0.0.1:15021/healthz/ready, 30 s"]
    X2["Stop the gateway, exit with an error"]
    E["5. Resume interrupted runs, bind the REST API, accept runs"]
    F["6. Gateway exits while serving"]
    G["7. serve shuts down gracefully, exit 1"]
    H["8. SIGTERM: stop API, stop harnesses, then TERM the gateway, KILL after 5 s"]
    A --> B
    B -->|"any address is not 127.0.0.1"| X1
    B -->|"all addresses are 127.0.0.1"| P
    P -->|"yes"| X3
    P -->|"no"| C
    C --> D
    D -->|"not ready in time, or exited"| X2
    D -->|"ready"| E
    E -.-> F
    F --> G
    E -.-> H
```

*Figure 10: `serve` checks the hostname and the readiness port, starts the gateway, waits for
readiness and only then accepts runs. If the gateway dies, `serve` exits; on SIGTERM the gateway is
stopped last.*

   Signal handlers are installed before step 1. A SIGINT or SIGTERM during steps 1 to 5 stops the
   gateway (if started) and exits 0.

1. `serve` resolves the proxy hostname, and the git route name if the config has one (10 s limit
   each), and refuses to start unless every address is IPv4 127.0.0.1.
2. It refuses to start if `127.0.0.1:15021` already answers. A leftover gateway holds that port.
3. It launches agentgateway behind a single `setpriv` drop to the gateway uid, in its own process
   group, with a cleared environment that holds only a fresh `SESSION_KEY`. Its output goes into
   serve's log with the prefix `agentgateway: ` (lines capped at 64 KiB).
4. It waits up to 30 s for the readiness endpoint. A gateway that exits or is not ready in time
   stops the start.
5. Only then does it resume interrupted runs, bind the REST API and accept runs.
6. If the gateway exits while `serve` runs, `serve` logs it. There is no restart.
7. `serve` shuts down gracefully and exits 1. Interrupted runs resume at the next start. If the
   gateway dies during a shutdown that a signal started, the exit stays 0.
8. On SIGTERM, `serve` stops the API, then the harnesses, then sends TERM to the gateway and KILL
   after 5 s. The gateway goes last so steps never lose the model proxy while they shut down.

Accepted residual (measured live, ADR-0023 point 10): a SIGKILL of `serve` leaves the gateway
running, because the parent-death signal is lost across the uid change. It keeps ports 4000 and
15021, so the next start refuses at step 2. In a deployment `serve` should be the container's main
process, so its death ends the container.

Renders: "Gateway start and supervision" in this document
([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted). Explainer:
[serve-starts-agentgateway.html](explainers/serve-starts-agentgateway.html). Non-normative: the
text is authoritative.

## Figure 11: one cell, one task (target)

Target, partly built. [ADR-0024](adr/0024-a-workcell-runs-one-task.md) is Accepted. Built and
covered by tests: the command step, the workspace (Figure 14), the three sandbox profiles, the git
route and the `.git` protection against agent steps
([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). Clone and push
ran live through the built parts in container mode and in pod mode. The API route is built and
tested against a real agentgateway, with a stub forge. The HTTP step is built
([ADR-0040](adr/0040-http-step.md), Accepted) and tested against a stub server in the engine's
tests. The live bed's check 11 ran the step against a stub forge in container mode and in pod mode
on 2026-12-28. Its check 12 did the same for a named endpoint, with a stub CI server, on
2026-12-29. The step has never run against a real forge or CI system.

```mermaid
flowchart LR
    LAUNCH["Launcher: an IDE, a scheduler or a script"]
    MODEL["Model API"]
    FORGE["Forge: git host with pull requests"]
    HAPI["HTTP APIs of named endpoints, for example a CI system"]
    subgraph POD["Cell: one container, one task"]
        CP["Control plane: REST, A2A, event stream"]
        ENG["Workflow engine"]
        GUARD["Git guard"]
        subgraph SBA["srt sandbox: agent step"]
            HARN["Harness"]
        end
        subgraph SBW["srt sandbox: workspace command, no secrets"]
            WCMD["commit, test"]
        end
        subgraph SBG["srt sandbox: forge-git command"]
            GCMD["clone, push"]
        end
        subgraph AGW["agentgateway: holds the forge and endpoint tokens"]
            MODL["Model listener on 127.0.0.1"]
            GITR["Forge git route on 127.0.0.1"]
            APIR["Forge API route on 127.0.0.1"]
            EPR["Endpoint routes on 127.0.0.1"]
        end
    end
    LAUNCH -->|"1. start run, answer input"| CP
    CP -->|"2. state: working, input-required, done"| LAUNCH
    CP -->|"3. start and track the run"| ENG
    ENG -->|"4. agent step, ACP over stdio"| HARN
    ENG -->|"5. run command"| WCMD
    ENG -->|"6. run git"| GCMD
    HARN -->|"7. model calls, placeholder token"| MODL
    GCMD -->|"8. smart HTTP, no credential"| GITR
    ENG -->|"9. HTTP step"| APIR
    ENG -->|"9. HTTP step"| EPR
    MODL -->|"10. model credential injected"| MODEL
    GITR -->|"11. Basic auth injected"| FORGE
    APIR -->|"12. Bearer token injected"| FORGE
    ENG -->|"13. before an agent step"| GUARD
    EPR -->|"14. Bearer token injected"| HAPI
```

*Figure 11: a launcher starts one cell for one task. The engine runs agent steps and two kinds of
deterministic step in separate sandboxes. Only the forge-git sandbox reaches the git route, only the
engine calls the API route and the endpoint routes, and their credentials stay in agentgateway.*

1. The launcher starts the run with its input (`POST /v1/runs` today, with the bearer token of
   Figure 13; A2A send-message as the target) and later sends the human's answers.
2. The control plane reports the run state to the launcher: `working`, `input-required` or a
   terminal state. The launcher reads it by stream, push notification or polling.
3. The control plane hands the run to the engine. There is one top-level run per cell.
4. For an agent step the engine drives the harness over ACP, as in Figure 1.
5. For a command step such as commit or test, the engine runs the command in its own srt sandbox
   with no harness and no secrets. It runs as the harness uid, never in the engine's process.
6. For clone and push, the engine runs git in a third sandbox that may reach the git route only.
7. The harness calls the model through the model listener, as in Figure 1 (edge 5).
8. Git in the forge-git sandbox speaks smart HTTP to the git route and sends no credential.
9. For an HTTP step (create issue, open pull request, post comment, watch checks) the engine
   itself calls the API route. It holds a reference, not the token. A step that names an endpoint,
   for example to start a CI run, goes to that endpoint's route.
10. The model listener injects the model credential and calls the model API.
11. The git route injects Basic auth and forwards to the forge. It is limited to the cell's one
    repository path.
12. The API route injects a Bearer token and forwards to the forge. It is limited to the listed
    operations under `base_path`, which the operator sets to the cell's repository.
13. Before an agent step the git guard protects `.git` (see "`.git` in agent steps").
14. An endpoint route injects that endpoint's token. It is limited to the endpoint's listed
    operations.

There is no edge from the agent sandbox or the workspace sandbox to either forge route. The
network profile is set per step kind through the srt allow-list:

| Profile | Used by | Reaches |
|---|---|---|
| agent | every agent step | model listener and configured hosts; controlled egress when built |
| workspace | commit, test | no forge route; hosts in `command_allowed_domains` |
| forge-git | clone, push | the git route only |

**Confused deputy.** A route that injects a token acts for whoever can call it. If an agent
sandbox could reach the API route, a prompt-injected agent could open pull requests or post
comments with the cell's token. So the API route is on no sandbox's allow-list, and only the
engine process calls it. The same holds for the endpoint routes, and for the git route and the
workspace sandbox. That closes
the confused deputy for sandboxed steps only. Two residual risks remain.

- The push step runs git over a `.git` that an agent may have influenced. Git in command steps runs
  with hardening settings, but they answer only some of the known vectors. A command step that runs
  agent-written code, such as `test`, can write all of `.git`, and some holes stay open against
  agent steps too. So no later step may rely on `.git` being clean. The bound is confinement: the
  forge-git sandbox holds no secret and reaches one route for one repository. Code that runs there
  can still create, move or delete any ref the token may write, so the token's scope and branch
  protection on the forge are what limit it
  ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), D6, Accepted). This
  narrows ADR-0024, which asked for the protection in every step that runs agent-controlled code.
- The forge routes are unauthenticated loopback listeners. Any process in the container that runs
  outside srt can reach them. The design relies on every agent step and every command step running
  under srt. That other loopback ports are refused was measured with throwaway setups (ADR-0018;
  ADR-0037, M2), and with the engine and the generated files together in container mode (ADR-0037,
  "Live results") and in pod mode (live checks 3 and 9, 2026-12-24).

**Lifecycle.** The launcher starts the container with the cell's config and secret references. It
starts the run. The run works through its steps and may pause as `Waiting` (the engine's planned
outcome, [ADR-0014](adr/0014-workflow-engine-skeleton.md)), which shows as A2A `input-required`.
The human's answer arrives as a message with the same task id, and the run resumes. When the run
reaches a terminal state, the launcher reads the result and removes the container. The workspace
lives and dies with the container. The cell never merges a pull request; a human does, after
review on the pull request.

Apart from the parts named at the top of this section, all of this is target, not built. Git
through the gateway is measured: the git-route spike
(Spike F below) showed that agentgateway passes smart HTTP, including large pushes, with injected
Basic auth, behind a strict route per endpoint. It did not run git under srt. The weaker fallback
(the engine holds the token and hands it to git through a credential helper outside the sandbox) is
not needed.

Renders: [ADR-0024](adr/0024-a-workcell-runs-one-task.md) (Accepted),
[ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md) (Accepted) and
[reference-workflow.md](reference-workflow.md). Non-normative: the text is authoritative.

## Figure 12: data flow between steps

```mermaid
flowchart TD
    IN["Run input: POST body, any JSON"]
    WIN["Workflow input.from"]
    subgraph TASK["For each task, in order"]
        TIN["Task input.from"]
        RUN["Task runs: expressions in its own fields, such as with.prompt"]
        LOG["Event log: step_completed holds the raw result"]
        TOUT["Task output.as"]
        EXP["Task export.as"]
    end
    CTX["Context: $context"]
    WOUT["Workflow output.as"]
    OUT["Run output"]
    IN -->|"1. raw input"| WIN
    WIN -->|"2. first task input"| TIN
    WIN -.->|"3. initial context"| CTX
    TIN -->|"4. transformed input"| RUN
    RUN -->|"5. result, 1 MiB at most"| LOG
    LOG -->|"6. raw output"| TOUT
    TOUT -->|"7. next task input"| TIN
    TOUT -->|"8. transformed output"| EXP
    EXP -.->|"9. replaces"| CTX
    CTX -.->|"10. read by later expressions"| TIN
    TOUT -->|"11. last task"| WOUT
    WOUT -->|"12. result"| OUT
```

*Figure 12: the run input passes through the workflow `input.from`, then each task transforms its
input, runs, stores its raw result in the event log and passes a transformed output on. `export.as`
replaces the shared `$context`. The last output becomes the run output.*

Data between steps follows the Serverless Workflow data model
([ADR-0025](adr/0025-run-input-step-results-and-expressions.md), Accepted). Values in
`with.prompt`, `with.cwd`, `run.shell.arguments`, `run.shell.environment`, `metadata.path`,
`with.query` and `with.body` of an HTTP step, `input.from`, `output.as` and `export.as` can be jq
expressions, evaluated by the engine with jaq. `agent`, `session`, `permissions` and
`run.shell.command` stay literals.

1. The caller's `input` (any JSON, default null) is the raw run input. It is also `$workflow.input`
   for the whole run. The input is not typed or validated.
2. The workflow `input.from` (default: identity) gives the first task's raw input.
3. Its result is also the initial `$context`.
4. A task's `input.from` (default: identity) gives the transformed input. It is `.` and `$input` in
   the task definition, so `with.prompt`, `with.cwd` and a command step's values read it.
5. The task runs. An agent step's raw result is `{ stop_reason, text, denied }`, where `text` is
   all the agent's message text. With `with.result: json` the engine also takes the last fenced
   `json` block of the text (or all of it when there is none), parses it and adds it as `json`.
   If it does not parse, the step fails. A command step's raw result is `{ code, stdout, stderr,
   stdoutTruncated, stderrTruncated }` (Figure 14). An HTTP step's raw result is the response
   body, or `{ status, headers, body }` with `output: response`. A result over 1 MiB (1,048,576
   bytes) fails the step. Nothing is cut short or moved to a file.
6. The raw result lives in the `step_completed` event. Nothing else is stored. A `set` task's raw
   output is its evaluated value, and a `switch` records its decision. A task skipped by its `if`
   passes its raw input through as its output, and its `output.as`, `export.as` and `then` do not
   apply ([ADR-0027](adr/0027-conditional-control-flow.md)).
7. `output.as` (default: identity) gives the transformed output. It is the next task's raw input.
8. `export.as` sees the transformed output as `.`, and `$output`.
9. Its result replaces `$context`. The default keeps it. A step that wants to be read later must
   export, for example `${ $context + { plan: .json } }`. Nothing is kept by step name.
10. Later expressions read `$context`, so a task can use what an earlier one exported.
11. After the last task, the workflow `output.as` runs over its transformed output.
12. Its result is the run output, which a status read returns.

An expression is a string that is wholly `${ ... }`. A string with `${` anywhere else is refused
when the workflow is parsed, as are bad syntax, unknown functions and unknown variables. Text with
values uses jq interpolation: `${ "Refine: \(.ask)" }`. Expressions are deterministic and see no
secrets, no environment and no clock: `$secrets`, `env`, `$ENV` and `now` do not exist
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). An expression that fails while running fails
the step and so the run. The error names the expression, not the data.

A `do`, `for` or `try` container takes `input.from`, `output.as` and `export.as` with the spec's
meaning ([ADR-0028](adr/0028-loops-error-handling-and-waits.md), Accepted). `input.from` shapes
what the first inner task receives. For a `for` that is the loop input, and each pass gets the
output of the pass before. For a `try` it is the input of every attempt and of `catch.do`. The raw
output of a container is the output of the last inner task that ran, and a container where
nothing ran passes its input through. `output.as` and `export.as` then apply to it. Nothing is
stored for them. A rerun evaluates them again. A `switch` still refuses these keys.

On resume the engine does not read stored transforms. It replays `input.from`, `output.as` and
`export.as` over the raw results in the log, which rebuilds `$context`. That is sound because the
expressions are deterministic. The workflow author is trusted and the data is bounded: jaq has no
CPU or stack limit, so an expression that loops forever hangs its run, and there is no cancel API
yet.

Renders: "Workflow engine" in this document and
[ADR-0025](adr/0025-run-input-step-results-and-expressions.md). Non-normative: the text is
authoritative.

## Security model in brief

- "Sandbox" means one srt (sandbox-runtime) instance and everything inside it: the harness, the
  model's tool calls, and the files and environment the agent can see. It is not the container.
  The control plane, the workflow engine and the proxies run in the container, outside the
  sandbox.
- The trust boundary is the sandbox. Whatever runs in it, including model output and tool
  results, is untrusted.
- Secrets live in three zones ([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)):
  - Inside the sandbox: no secret values, ever, only references.
  - The proxy layer: holds secret values and injects them on egress.
  - The control plane and workflow engine: allowed to hold secrets, but the goal is that they
    carry references only. How far we get is still open; see the open questions.
- The harness child that the engine starts has a cleared environment. The engine's own
  environment may hold secrets (the third zone above), so inheriting it would break the first
  zone's rule. The child gets only an allow-list: variables the harness lists by name, its fixed
  pairs, a small per-platform base and engine-owned variables that point its home and scratch
  directories into a per-run, per-agent session directory. The event log records names only, never
  values. A variable that is passed by name still passes its value, so the engine config loader
  refuses credential names as pass-through names, and allows a credential-named fixed pair only
  with the fake placeholder value. Engine-owned and proxy names cannot be set by config. srt itself
  adds proxy and tool variables inside the sandbox; they carry srt's own per-session proxy login,
  not a model or service secret. The name list can miss a name, so the sandbox and the proxies
  stay the boundary. Real harness auth goes through the proxies, not the environment
  ([ADR-0015](adr/0015-acp-step-executor.md),
  [ADR-0017](adr/0017-harness-environment-contract.md), Accepted).
- The engine wraps the harness in srt with a settings file it writes for each session. srt lets a
  harness read anywhere outside the paths listed as unreadable, so generated config is readable
  and must never hold a secret. Other sessions' directories are readable too, unless `deny_read`
  lists the sessions root. The live bed lists it; a deployment must do the same, with a
  group-readable sessions root
  ([ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md), Accepted; Figure 6).
  Writes are limited to the step's working directory and the session's own home and scratch
  directory.
- The container runs three uids: gateway, control plane and harness
  ([ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md); Figure 9). The
  token file and agentgateway's config are readable by the gateway uid and gid only, so srt is no
  longer the only thing between the harness and the token. srt's `deny_read` is the second layer.
  The harness uid has no capabilities and cannot switch uid. The split also protects `serve`'s
  files (database, event log, state), its process (signals, ptrace, memory) and its environment
  from a harness outside srt. A port is not protected by uids: a harness-uid or gateway-uid
  process outside srt can reach the REST API, and is stopped there by the bearer token it cannot
  read (see below); inside srt the port is blocked. Residual: `serve` holds SETUID and
  SETGID for its whole life, so a compromised `serve` could become the gateway uid. In a plain
  Docker container with no user namespace the start step is real host root with those two
  capabilities until it drops. The pod needs Pod Security `baseline`, not `restricted`, and the
  `workcell-srt` AppArmor profile gains `setuid setgid`. Without `harness_user`, everything runs
  as one uid.
- Egress is an allowlist, enforced once today: by the sandbox runtime, for sandboxed steps. The
  second layer, agentgateway at the container edge (ADR-0009), is a target and not built. Until
  then nothing at the edge limits a process that runs outside srt.
- The sandbox privileges inside a pod are decided in
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md). The agentgateway hardening baseline is
  mandatory ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md)). References are
  expressed as named secrets in the config, each with one source, `file` or `env`, and no field for
  a value ([ADR-0016](adr/0016-workcell-config-and-generator.md), Accepted). A value is never
  emitted. A reference (a file path or a variable name) appears only in the generated agentgateway
  file, and only for the model proxy so far
  ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted). Not yet decided: how
  references are resolved for the other proxies, and how the allowlist is configured and audited.
- Each sandbox profile opens at most one loopback address and port in srt's allow-list: the model
  listener for agent steps, the git route for forge-git steps, none for workspace steps
  ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). Other loopback
  ports, the container's own addresses and unlisted names stay refused. The model path needs no
  change to the AppArmor or seccomp profiles (Figure 7).
  Threat modelling and logging are not yet written down.
- Every request to the REST API needs `Authorization: Bearer <token>`, on loopback too, with no
  open route ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted; Figure 13).
  A valid token may start runs and read their status, which includes run output. `serve` reads the
  token from a file that the deployment keeps readable by the control-plane uid only; on Unix
  `serve` refuses a file that group or others can access, but it does not check the owner. `serve`
  adds the file to every harness's srt read deny-list (`filesystem.denyRead`), so a harness inside
  srt cannot read it, even without `harness_user`. Under sandbox kind `none` nothing is denied.
  A process of the same uid outside srt can still read the file, so the uid split is what protects
  the token from a harness that gets out of srt. `serve` listens on `127.0.0.1` by default and
  refuses any other address unless `--allow-non-loopback` is given. It speaks plain HTTP: any use
  beyond loopback must put TLS in front, or the token crosses the network in clear text. Failed
  attempts are not logged or rate-limited. Error bodies carry no file paths or configuration.
- The sandbox stays the security boundary. The permission policy
  ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted) is a least-privilege and audit
  layer above it. It keeps a well-behaved harness inside what a step is meant to do and gives a
  human a say. It must never be relied on to contain a compromised or misbehaving harness, to limit
  paths or hosts, to protect secrets, or to limit what an allowed shell command does.
- [ADR-0024](adr/0024-a-workcell-runs-one-task.md) (Accepted; Figure 11) and
  [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md) (Accepted). Built and
  covered by tests, shown live in container mode and in pod mode: the three sandbox profiles,
  the git route with the forge credential in agentgateway only, and the `.git` deny list for agent
  steps. No sandbox profile
  lists the forge API route or an endpoint route; only the engine calls them. That closes the
  confused deputy for sandboxed steps only. The forge and endpoint routes are unauthenticated
  loopback listeners, so a process that runs outside srt can reach them. Command steps have no `.git` rule, so a later git step must not rely on `.git`
  being clean; confinement bounds it (ADR-0037, D6 and its residual risks).
- `serve` refuses to start when the workflows directory, a config file or a program it starts
  lies inside a directory an agent can write, or when its `PATH` or an agent's fixed `PATH` has an
  empty or relative entry. The config loader refuses a relative command path. These checks are
  made at load and start-up and have limits (ADR-0037, D2 and its residual risks). That the harness
  uid cannot write those files stays a rule for the deployment (ADR-0022).

## Figure 13: who can reach the REST API and how a call is authenticated

```mermaid
flowchart LR
    LAUNCH["Launcher or other caller: holds the token"]
    OTHER["Harness-uid or gateway-uid process outside srt: cannot read the token file"]
    subgraph SBX["srt sandbox"]
        HARN["Harness: port blocked, token file on the read deny-list"]
    end
    TOKF["API token file: control-plane uid only"]
    subgraph SRV["workcell serve"]
        CHK["Constant-time compare, before routing"]
        ROUTE["Routes: the run endpoints and /openapi.json"]
        DENY["401 unauthorized"]
    end
    TOKF -->|"1. read once at start-up"| CHK
    LAUNCH -->|"2. Authorization: Bearer token"| CHK
    OTHER -->|"3. no valid token"| CHK
    HARN -.->|"4. blocked: cannot connect"| SRV
    CHK -->|"5. match"| ROUTE
    CHK -->|"6. no match"| DENY
```

*Figure 13: every request that reaches `serve` is checked against the token from the file before
it is routed. A sandboxed harness does not reach the port at all, and cannot read the file.*

1. `serve` reads the token once, at start-up, from the file the deployment staged.
2. A caller sends the token in the `Authorization` header. From another host this needs
   `--allow-non-loopback`, and TLS in front of `serve`.
3. A local process outside srt can connect over loopback, but it cannot read the file (with the
   three uids of Figure 9), so it has no token to send.
4. A harness inside srt cannot connect: the port is on no profile's allow-list (Figure 7). It
   cannot
   read the token file either: `serve` puts the file on its read deny-list. A command step's
   sandbox gets the same list (Figure 14).
5. A matching token goes on to the routes.
6. Anything else gets the same 401, for every path and method.

Renders: "Security model in brief" in this document, `crates/workcell/src/api/auth.rs` and, for the
read deny-list, `crates/workcell/src/serve.rs` (`deny_token_file`)
([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted). Non-normative: the text
is authoritative.

## Figure 14: a command step next to an agent step

A command step runs a shell script without a harness. It shares the workspace with the agent
steps, and it has its own sandbox.

```yaml
- test:
    run:
      shell:
        command: cd repo && eval "$TEST_COMMAND"   # a literal script, run by /bin/sh -c
        environment:
          TEST_COMMAND: '${ $workflow.input.test_command }'
    timeout: { after: PT30M }               # optional
    metadata: { nonZeroExit: result }       # optional; fail (default) or result
    # metadata.profile: workspace (default) or forge-git
```

**The step.** `command` is a literal script and never an expression, so run values cannot become
script text. `arguments` (a list) and `environment` (a map) take literals or whole-string
expressions. They reach the script as `$1`, `$2` and so on, and as variables. `timeout` and
`metadata` are accepted on `run` and `call: http` tasks only. On a `run` task, the `metadata` keys
are `nonZeroExit` and `profile`. The keys for `call: http` are in
[ADR-0040](adr/0040-http-step.md).

**The sandbox.** The script runs under srt as the harness uid, with no harness and no secrets. A
command is the workflow author's own action, so the sandbox is as open as srt allows. srt is kept
for the network: the gateway's routes are unauthenticated loopback listeners that add real
credentials, a test command runs code an agent wrote, and a separate uid does not block loopback.
srt does. What it may reach is the step's profile. In the workspace profile that is only the hosts
in `command_allowed_domains`, and none by default. In the forge-git profile it is the git route
only, not even those hosts. srt is
started in a scratch directory, `start`, inside the command session directory, and the command
changes into the workspace. So srt's mask files, such as `.bashrc` and `.mcp.json`, do not land in
the workspace. The script may write the workspace and its session `home/`, `tmp/` and `start/`,
which all command steps of the run share, and it may read everywhere outside `deny_read`. That is
the list agent steps get, so under `serve` it holds the API token file (Figure 13). The
environment is cleared. It holds `PATH`, `LANG`, an engine-owned `HOME` and `TMPDIR`, git
hardening variables (no system or global config, `core.hooksPath=/dev/null`,
`core.fsmonitor=false`, no prompts, and local files only; files and HTTPS for a workspace step
when hosts are listed; files and HTTP for a forge-git step),
git's `safe.directory` for the workspace and the step's own
variables. A step may not set an engine-owned name, a hardening variable or a `GIT_CONFIG*` name.
Under srt, a script, arguments and variables of more than 100,000 bytes together fail the step
before it starts. All command steps of a run share one session directory,
`<sessions_root>/<run_id>/_command/`, so no agent may be named `_command`; each profile has its own
srt settings file there. With sandbox kind `none` there is no sandbox and no network limit, so a
forge-git step is refused.

**Did not start.** The fixed wrapper that changes into the workspace prints a start marker to
stderr right before it runs the script. The engine takes the marker out of the stored stderr. When
it is missing, the sandbox, `setpriv` or the change of directory failed, and the step fails as "did
not start", whatever `nonZeroExit` says.

**The result.** It is `{ code, stdout, stderr, stdoutTruncated, stderrTruncated }`. Each stream
keeps its tail, at most 256 KiB as JSON text, so the result fits the 1 MiB limit. A non-zero exit
fails the step, unless `nonZeroExit: result` makes it part of the result. Without a sandbox, a
command ended by a signal always fails. Under srt such a death arrives as an ordinary exit code of
128 plus the signal number, and is treated as one. The time limit is the step's `timeout`, else
`command_timeout_seconds` (default 600). On expiry the process group gets TERM, then KILL. A
command that started and has no recorded result runs again when the run is run again, so it should
be safe to repeat.

**The workspace.** `workspace` in `workcell.yaml` is one absolute path. The engine creates it, if
missing, before the first step of a run and never deletes it. It may not equal, contain or lie
inside `sessions_root`. Without it, a workflow with a command step is refused before the run
starts. Put the repository in a subdirectory that a command step creates, for example with
`git clone <url> repo` or `git init repo`. The engine uid owns the workspace itself. A
subdirectory made by a command step is owned by the harness uid, so git accepts it in agent steps
too.

```mermaid
flowchart LR
    ENG["Workflow engine"]
    MODP["Model listener in agentgateway"]
    GITR["Git route in agentgateway"]
    HOSTS["Listed hosts, none by default"]
    WS[("Shared workspace")]
    subgraph AS["srt sandbox: agent profile"]
        HARN["Harness"]
    end
    subgraph CS["srt sandbox: workspace profile, started in its scratch directory"]
        SH["sh, in the workspace, no harness"]
    end
    subgraph FS["srt sandbox: forge-git profile"]
        FSH["sh that runs git"]
    end
    ENG -->|"1. create if missing"| WS
    ENG -->|"2. agent step over ACP"| HARN
    HARN -->|"3. model calls"| MODP
    HARN <-->|"4. read and write"| WS
    ENG -->|"5. command step"| SH
    SH <-->|"6. read and write"| WS
    SH -.->|"7. allowed hosts only"| HOSTS
    ENG -->|"8. forge-git step"| FSH
    FSH <-->|"9. read and write"| WS
    FSH -->|"10. git smart HTTP only"| GITR
```

*Figure 14: command steps run next to an agent step: same workspace, own sandbox, no harness.
A workspace step has no network by default (dashed: only when hosts are listed). A forge-git step
reaches the git route only.*

1. The engine creates the workspace directory if it is missing, before the first step of the run.
2. For an agent step the engine drives a harness inside srt over ACP (Figures 5 and 6).
3. The harness calls its model through the model route (Figure 7).
4. The harness reads and writes the workspace, when the step's `cwd` is in it and its permissions
   allow it.
5. For a command step the engine runs `/bin/sh -c` in its own srt sandbox.
6. The script reads and writes the same workspace.
7. A workspace script may reach the hosts in `command_allowed_domains`. The list is empty by
   default, and then nothing is reachable, loopback included. A loopback entry in the list is
   refused when the config is loaded.
8. A step with `metadata: { profile: forge-git }` runs in the forge-git profile.
9. It reads and writes the same workspace, for example to clone into it or push from it.
10. It may reach the git route and nothing else (Figure 1, edges 15 and 16).

An agent step is kept from writing `.git/config`, `.git/hooks` and the other protected paths (see
"`.git` in agent steps"). A command step has no such rule. An agent that commits by itself cannot
set `user.name` in the config, so it needs `GIT_AUTHOR_*` and `GIT_COMMITTER_*` in its environment
([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), D5). The generator writes
them from `agents.<name>.git_identity`. Clone and
push through the git route were shown live in container mode and in pod mode (N5).

Renders: `crates/workcell-engine/src/command.rs`, `launch/profile.rs`, `engine.rs`,
`engine/steps.rs` and `config.rs`, and the "Workflow engine" and "Sandbox profiles" parts above
([ADR-0034](adr/0034-command-step.md), Accepted; ADR-0037, Accepted). Non-normative: the text is
authoritative.

## Figure 15: resume and rerun of an HTTP step

A write is a `post`, `patch`, `put` or `delete`. The forge or the endpoint has no idempotency key,
so a write that may have been carried out is not sent again unprompted
([ADR-0040](adr/0040-http-step.md), section 6). The same rules hold when `serve` resumes an
interrupted run at start-up and when a caller reruns a failed run through the API (Figure 8).

```mermaid
flowchart TD
    REC{"1. What does the log hold for this step path?"}
    REPLAY["2. Replay it, send nothing"]
    HELD{"3. Write, without onResume: rerun?"}
    FAIL["4. Fail the step, send nothing"]
    SEND["5. Record step_started, then send once"]
    REC -->|"result or caught failure"| REPLAY
    REC -->|"started with no result, or outcome: unknown"| HELD
    REC -->|"nothing, or any other failure"| SEND
    HELD -->|"yes"| FAIL
    HELD -->|"no: get or onResume: rerun"| SEND
```

*Figure 15: what the engine does with an HTTP step when a run is run again with the same run id.
Only a write with an unknown outcome, without `onResume: rerun`, is held back.*

1. The engine reads the log before it evaluates anything, the step's `if` included.
2. A recorded result is replayed. So is a failure that a `try` caught.
3. A write has an unknown outcome when it failed after sending began and no status outside 2xx
   arrived: a timeout, a cut connection, an unreadable or too large response, or a step result over
   1 MiB after a 2xx. A status outside 2xx counts as an answer even when its body is late, cut off
   or unusable. A write that was in flight when the engine stopped is also unknown. `step_failed`
   records it as `outcome: unknown`.
4. A recorded failure is raised again, with no new step event. A write still in flight is recorded now,
   as `step_failed` with `$error.type` `interrupted`. That is Workcell's own error type. Other
   failures keep their type, and `$error.status` holds an answered status.
5. A `get`, and a write with `onResume: rerun`, run again. So does a write that was not sent, or
   that was answered with an error status, when a failed run is run again. A 5xx can still mean
   that the forge or the endpoint carried it out.

A `try` with `retry` around the step uses a new step path for each attempt, so it can send a write
again, also one with an unknown outcome. So can a `catch` that calls again. Look the object up
first.

A held write with no `try` to take its failure fails the run again on every rerun. The run status
shows it with `outcome: unknown`. The API cannot release it. An `onResume: rerun` that is added to
the workflow later does not help: `serve` then refuses the rerun with 409 `workflow_changed`
([ADR-0042](adr/0042-rerun-a-failed-run-through-the-rest-api.md), sections 4 and 5).

The `step_started` of node 5 also holds the trust class of a named endpoint (see Figure 8).

Renders: [ADR-0040](adr/0040-http-step.md), section 6,
[ADR-0042](adr/0042-rerun-a-failed-run-through-the-rest-api.md), section 4,
[ADR-0041](adr/0041-ci-over-http.md), section 3, and
`crates/workcell-engine/src/engine/http_step.rs`. Non-normative: the text is authoritative.

## Platforms and hardware

Accepted, not built:

- A cell runs on Linux only. On a Windows or macOS host it runs inside a Linux VM.
- Work that needs another system or a device runs in a named external environment outside the
  cell. With the tool server in the environment, it is reached only through the gateway. With the
  tool server in the cell, the SSH connection must leave through the cell's controlled egress, and
  that route is undecided.

The design, its figure and the trust classes are in
[platforms-and-hardware.md](platforms-and-hardware.md). The decision is in
[ADR-0033](adr/0033-linux-cells-and-named-external-environments.md) (Accepted).

One route is built: a workflow can drive an existing CI system over HTTP. It has not run against a
real CI system. See [ci-over-http.md](ci-over-http.md).

## Spikes

Eight spikes are done. Each is throwaway code in its own directory under `spikes/` and ended with
an ADR.

- **Spike A, sandbox in a pod** (`spikes/sandbox-in-pod/`): sandbox-runtime runs in a pod. See
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md) (Accepted).
- **Spike B, ACP drive** (`spikes/acp-drive/`): the Rust engine drives opencode and Claude Code
  over stdio ACP. See [ADR-0010](adr/0010-drive-harnesses-over-acp.md).
- **Spike C, secret-injecting proxies** (`spikes/secret-proxies/`): agentgateway checked as MCP
  proxy, model proxy and edge egress. See the amended
  [ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md).
- **Spike D, subscription auth** (`spikes/subscription-auth/`): Claude Code on a subscription
  through the model proxy. See [ADR-0011](adr/0011-claude-subscription-auth.md).
- **Spike E, permission policy** (`spikes/permission-policy/`): with an ask-for-everything config,
  the engine can decide harness tool calls over ACP. See
  [ADR-0013](adr/0013-harness-permission-policy.md) (Accepted).
- **Spike F, git route** (`spikes/git-route/`): git clone, fetch and push through agentgateway
  with the forge credential injected there, one strict route per endpoint. See
  [ADR-0026](adr/0026-forge-token-only-in-agentgateway.md).
- **Spike G, visual editor** (`spikes/visual-editor/`): a visual canvas editor over the workflow
  YAML fits the accepted ADRs, with layout in a sidecar file. See
  [ADR-0029](adr/0029-visual-workflow-editor.md) (Accepted).
- **Spike H, remote tools** (`spikes/remote-tools/`): a game built and run on a Windows machine
  with a GPU from a Linux cell, in two ways. Workcell builds the route, not the tool server. See
  [ADR-0038](adr/0038-remote-tools-workcell-builds-the-route.md) (Accepted).

## Open questions

Answered by the spikes: sandbox in a pod and whether Node stays (ADR-0012), driving harnesses
(ADR-0010), proxy fit and hardening (ADR-0009), subscription auth (ADR-0011), harness permission
policy (ADR-0013).

- **MCP rules per agent and step.** Per-tool MCP rules would be enforced at the MCP proxy. How the
  proxy learns the rules for each agent and each step is open.
- **agentgateway bearer injection.** The generator now emits it (`model_proxy.gateway.auth:
  subscription`), and it was measured against agentgateway with a stub and fake credentials
  ([ADR-0020](adr/0020-agentgateway-management-baseline-and-subscription-auth.md)).
  The generated files were also run as written, including a token file with a trailing newline. The
  live run of 2026-12-20 confirmed it against the real upstream with a real subscription token and
  real Claude Code. Still open: the OAuth client-credentials path once a stable agentgateway
  release has it.
- **ACP adapter auth path.** How the Claude Code ACP adapter takes its token and base URL, so the
  placeholder and the proxy hold end to end.
- **Model proxy reachable through srt.** Decided by
  [ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md) (Accepted). One
  allow-listed loopback port, with agentgateway's model listener bound to `127.0.0.1`; ADR-0001
  stands. Measured with a stub upstream and a fake key, including the engine and the generated
  config. A live run on 2026-12-20 then used a real upstream (ADR-0018, "Live run 2026-12-20").
  opencode 2.6.6 ran through it with an OpenAI-compatible server on the same day. Still open:
  opencode with provider `anthropic`, and arm64. The generated file now binds stats and
  readiness to loopback and turns admin off (ADR-0020). ADR-0023 (Accepted) adds the header
  allowlist, `SESSION_KEY` owned by `serve` and an opt-in egress port pin; the MCP stdio wrapper
  is not done.
- **srt in the loop.** ADR-0012 tested srt start-up. The live run happened: real Claude Code under
  real srt asked the engine before a tool call, with the engine-placed settings (ADR-0017, "Live
  run"). A real model round trip against a real upstream was done on 2026-12-20 (ADR-0017, "Live
  run through `serve`"). opencode 2.6.6 under srt ran on 2026-12-20 (live-e2e README). Still open:
  arm64 and SELinux hosts. The
  seccomp profile has been narrowed: it allows the resolved default plus five extra syscalls
  (unshare, clone, mount, umount2, pivot_root) to every process in the container. The profile is
  checked in under `spikes/sandbox-in-pod/seccomp/`. See "Seccomp narrowing" in
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md#seccomp-narrowing-measured-2026-12-19).
- **bubblewrap versions**
  ([ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md), Accepted). The
  start failure with 0.12.0 is fixed by one AppArmor mount rule. Still open: a version check in
  `workcell serve` and a new measurement of both profiles before 0.13 is listed.
- **Uid split gaps** ([ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md)).
  `serve` keeps SETUID and SETGID for its whole life, so a compromised `serve` could become the
  gateway uid. A container with its own user namespace (userns-remap or rootless Docker) is
  deferred; in a plain Docker container the start step is real host root until it drops. One
  harness uid and gid serve every run, so a harness process of one run, outside srt, can read and
  write another run's `home` and `tmp`; a uid per run is a possible later step, not decided. A
  harness can make its own next step fail by replacing an engine-placed entry in its `home` with
  one it owns; the engine refuses it (`ForeignOwner`) and does not repair it. A harness that
  cannot be stopped is reported (`HarnessStuck`) and left running. A harness-uid process outside
  srt can reach the REST API port, but needs the bearer token
  ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted). Inside a one-task
  cell, "harness uid per run" is moot (ADR-0024, Accepted, not built).
- **Who holds the session key.** Answered by
  [ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md) (Accepted): `serve` generates a
  fresh key per gateway start and holds it only in the gateway's environment.
- **Engine data flow.** Settled in
  [ADR-0025](adr/0025-run-input-step-results-and-expressions.md) (Accepted): jq expressions
  (jaq), the spec's data model, step results in the event log (Figure 12). Still open: validating
  the run input against a JSON Schema (`input.schema` is refused for now, so a bad input fails
  the first step that reads it) and a configurable result size limit. The data flow of
  containers is settled for `do`, `for` and `try`
  ([ADR-0028](adr/0028-loops-error-handling-and-waits.md), Accepted). `switch` still refuses it.
- **Loops, retries and waits** ([ADR-0028](adr/0028-loops-error-handling-and-waits.md),
  Accepted). A loop that hits its cap fails the run for now. It should become a pause for a human
  once the `Waiting` state and the approval API exist. A `wait` and a retry delay are in-process
  timers and start again in full after a restart of `serve`, until durable waits (roadmap N11).
  A retry delay is skipped on a rerun when the next attempt already has events. A `try` catches
  every failure and cannot filter by error. `listen` and `fork` are still
  refused.
- **ACP executor gaps** ([ADR-0015](adr/0015-acp-step-executor.md)). The approval API shape and
  timeouts (also ADR-0013). Cancel, including `session/cancel` for a held request. What the
  `session` field means; it is refused for now. On Windows only the harness child is killed, so a
  grandchild it started can outlive it; Windows is a development platform only
  ([ADR-0017](adr/0017-harness-environment-contract.md)). Decided and deferred: a start-up time
  limit for ACP `initialize`, and removing the session directories of failed runs that are never
  retried.
- **Control plane gaps** ([ADR-0019](adr/0019-control-plane-rest-api.md),
  [ADR-0032](adr/0032-rest-api-bearer-token-authentication.md)). REST authentication is a bearer
  token; still open are TLS (the deployment's job, and nothing enforces it), logging and rate
  limiting of failed attempts, and token reload without a restart. Cancel of a run. `serve` now
  starts agentgateway and checks that the proxy hostname resolves only to `127.0.0.1`
  ([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted). A2A and MCP on
  the control plane. A lock that keeps a second `serve` process off the same database file;
  today it is an assumption and not enforced.
  [ADR-0024](adr/0024-a-workcell-runs-one-task.md) (Accepted) decides A2A on the control plane as
  the human-in-the-loop channel; not built (Figure 11).
- **Agents that coordinate several cells.** Some uses need an agent above single tasks: it splits
  a goal into tasks, decides which run in parallel, and follows their results. Where does it run,
  how does it ask for a cell, and what may it decide alone? Options: it runs in the launcher; it
  runs in a cell with a narrow tool through the MCP proxy that starts cells; or it runs in a cell
  and only returns a plan. The second gives a sandboxed agent a tool that starts containers,
  which widens the sandbox boundary and needs its own ADR. Not decided
  ([ADR-0024](adr/0024-a-workcell-runs-one-task.md), Accepted).
- **Live session attach.** A2A covers answering an input request. It does not cover watching or
  steering the live harness session. That would need an ACP session relay or an A2A extension.
- **Git route and profiles, live.** Smart HTTP through agentgateway with injected Basic auth is
  measured ([ADR-0026](adr/0026-forge-token-only-in-agentgateway.md)), and git through srt's proxy
  was measured against a plain git server
  ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), M2). The generated files
  ran under srt in container mode on 2026-12-23 (ADR-0037, "Live results"). The live bed's checks 9
  (git route) and 10 (`.git` protection) are permanent and passed there, and in pod mode on
  2026-12-24. The API route and the HTTP step are built, and check 11 covers the route with the step
  (slice 5 of [ADR-0040](adr/0040-http-step.md)). Check 11 passed in container mode and in pod mode
  on 2026-12-28, which completes that slice. Check 12 covers a named endpoint with a stub CI server;
  it passed in both modes on 2026-12-29. Still open: a real forge and a real CI system.
- **Forge route exposure.** The forge routes and the endpoint routes are unauthenticated
  loopback listeners, so any process in the container outside srt can use them
  ([ADR-0024](adr/0024-a-workcell-runs-one-task.md), Accepted).
- **A2A payload convention.** A2A has no way to mark a message as an approval request rather than
  a free question, so the payload needs a convention (a structured data part). The task state
  after a reply is presumed `working`; the spec text is not verified.
- **One run per cell.** Whether the engine enforces it or it stays a deployment rule
  ([ADR-0024](adr/0024-a-workcell-runs-one-task.md), Accepted).
- **Config split.** Which parts of the config have open standards (AGENTS.md and Agent Skills do)
  and which do not (MCP config differs across harnesses)? Permissions and launch now have a
  generic form ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted;
  [ADR-0016](adr/0016-workcell-config-and-generator.md), Accepted). How the generator maps
  referenced instruction files, skills, MCP servers and model choice to each harness is open.
- **The proxy config.** The model proxy consumes the named secrets by reference
  ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted). Open: the same for the
  MCP proxy and the egress allowlist, and how srt's proxy chains to the CONNECT egress.
- **External environments** ([platforms-and-hardware.md](platforms-and-hardware.md), accepted, not
  built). Two spikes, one run. `spikes/remote-tools/`, a game run on a Windows machine with a GPU,
  once through a tool server there and once over SSH from the cell, was run (see its
  [README](../spikes/remote-tools/README.md) and
  [ADR-0038](adr/0038-remote-tools-workcell-builds-the-route.md)). Not run: one configured Windows
  or macOS environment end to end (roadmap, "Platforms and hardware", stages 1 and 5).

## Placeholders

The engine crate and the workflow crate hold the first slice described above. The generator crate
reads the config directory and writes the output tree of Figure 2. The `workcell` binary has
two subcommands,
`generate` and `serve` (REST only, Figure 8), and a hidden helper, `git-guard`, that the engine
runs as the harness uid (Figure 6). There is no product Dockerfile or manifest yet. The
only ones are test-bed files under `scripts/live-e2e/` and `spikes/`. The product ones follow the
spikes, because the spikes decided what the image contains and which privileges the pod needs.
