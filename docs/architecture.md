# Architecture

Workcell is a general-purpose, self-contained unit that takes a task and works through it by
following a designable workflow and agent definitions. It runs inside one container (a kind or
Kubernetes pod) with security built in. A factory work cell is one fenced station where a
controller sequences several workers. Workcell is the same idea for coding agents. Chat is
possible but secondary.

This is the design before any implementation. The decisions behind it are recorded as ADRs in
[`adr/`](adr/README.md). When this document and an ADR disagree, the ADR wins.

## Components

**External clients.** Anything outside the pod that asks Workcell to do work: a person, a script,
another agent, or a later outer orchestrator. They only talk to the control plane.

**Control plane.** The front door. It exposes A2A, MCP and REST to external clients and passes
work to the workflow engine. It may be the same process as the engine
([ADR-0002](adr/0002-control-plane-and-engine-may-merge.md)). Planned crate:
[`crates/workcell`](../crates/workcell).

**Workflow engine.** A small in-process engine. It keeps step states in an SQLite event log, runs
steps in dependency order, expands parallel and foreach steps at runtime, waits for approvals,
retries, and resumes after a restart by re-running incomplete steps. It starts harnesses and talks
to them over ACP on stdio ([ADR-0010](adr/0010-drive-harnesses-over-acp.md),
[ADR-0007](adr/0007-own-minimal-workflow-engine.md),
[ADR-0005](adr/0005-concurrency-is-the-workflows-concern.md)). Workflows are YAML, a subset of
Serverless Workflow ([ADR-0008](adr/0008-workflow-format-serverless-workflow-subset.md)). An agent
step is the custom call `agent-session:<version>@default`; a session lives inside one task, and a
later step can continue it. The engine is the single decision point for harness permission requests
and answers each one from the step's policy ([ADR-0013](adr/0013-harness-permission-policy.md),
Accepted). Crate: [`crates/workcell-engine`](../crates/workcell-engine). A first slice exists
([ADR-0014](adr/0014-workflow-engine-skeleton.md), Proposed): a strict parser and typed model for
the whole workflow subset, an append-only SQLite event log, and a run-to-outcome `Engine` that
executes sequential `do` and agent steps through a pluggable `StepExecutor`. The other constructs
(`fork`, `for`, `switch`, `listen`, `wait`, `try`/`catch`) are parsed but fail up front as not
executable yet. No real executor exists yet, so nothing starts a harness; the ACP driver, approvals
and the permission policy are still to build. The rest of this paragraph is the design target.

**Sandboxed harness.** A sandbox runtime (Anthropic sandbox-runtime, which uses bubblewrap on
Linux) wrapping a coding agent such as opencode or Claude Code through its ACP adapter. The
harness holds no secrets and has no direct path out of the pod
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). Inside a pod, the sandbox runs in strict mode
(the target) or a weak-mode fallback, under a tight AppArmor profile; Node stays in the image for
now ([ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), Accepted).

**MCP proxy.** The harness reaches MCP servers only through this proxy. It receives secret
references, adds the real credentials on the way out, and forwards the call. It is agentgateway
as a separate process in the same container (not a sidecar container), run under a mandatory
hardening baseline ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted).
Per-tool MCP rules would be enforced here, not in the engine
([ADR-0013](adr/0013-harness-permission-policy.md), Accepted).

**Model proxy.** Same idea for model APIs, including streamed (SSE) responses. It is agentgateway
as a separate process ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted)
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). For Claude subscription auth, the model proxy
holds the token and attaches it as a bearer header; the sandbox holds only a placeholder. This is
a normal supported mode ([ADR-0011](adr/0011-claude-subscription-auth.md)). A credential inside
the sandbox would need its own ADR amending ADR-0003.

**Controlled egress.** The route out for the harness's own HTTPS traffic. It allows CONNECT to
listed hosts and refuses the rest, and it holds no secret. The two proxies call the upstreams
directly, with secrets injected. It is agentgateway as a separate process
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted). Egress has two
layers: the sandbox runtime enforces an allowlist inside the sandbox, and agentgateway enforces
an allowlist at the container edge (ADR-0009). Known gaps: the egress is CONNECT-only, and it is
open which agentgateway artifact goes into the image (its release binary is static musl, upstream's
container image is glibc-based) and whether the musl binary behaves the same there.

**Generator.** Turns the generic config into the files a specific harness needs, plus the engine
config ([ADR-0004](adr/0004-generic-config-and-generator.md)). It writes the same
ask-for-everything permission config for every harness and carries the agents' permission ceilings
to the engine config ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted). Planned crate:
[`crates/workcell-config`](../crates/workcell-config).

Everything above except the external clients and upstreams lives in one container
([ADR-0001](adr/0001-one-container.md)). The implementation language is Rust
([ADR-0006](adr/0006-implementation-language-rust.md)).

## Figure 1: runtime data flow

```mermaid
flowchart LR
    EXT["External clients"]
    UP["Upstreams: model APIs, MCP servers"]
    subgraph POD["Pod: the single container"]
        CP["Control plane"]
        ENG["Workflow engine"]
        subgraph SBX["srt sandbox: strict mode (target), weak mode (fallback), AppArmor (ADR-0012)"]
            HARN["Harness: coding agent, placeholder token only"]
        end
        subgraph AGW["agentgateway (ADR-0009), hardening baseline"]
            MCPP["MCP proxy"]
            MODP["Model proxy: holds subscription token"]
            EGR["Controlled egress: HTTPS CONNECT only, holds no secret"]
        end
    end
    EXT -->|"1. A2A / MCP / REST"| CP
    CP -->|"2. start and track work"| ENG
    ENG -->|"3. agent-session step, ACP over stdio"| HARN
    HARN -->|"4. MCP calls, secret refs only"| MCPP
    HARN -->|"5. model calls, placeholder token"| MODP
    MCPP -->|"6. secrets injected"| UP
    MODP -->|"7. bearer injected"| UP
    HARN -->|"8. HTTPS via CONNECT, through srt's proxy"| EGR
    EGR -->|"9. allowlisted hosts, port 443"| UP
```

*Figure 1: a request enters the control plane, the engine drives a sandboxed harness, and the
harness reaches the outside through the two secret-injecting proxies or, for its own HTTPS traffic,
through the allowlisting egress.*

1. External clients call the control plane over A2A, MCP or REST.
2. The control plane hands the work to the workflow engine, which records step state in SQLite.
3. For an `agent-session` step the engine starts the harness inside the sandbox and drives it over
   ACP on stdio ([ADR-0010](adr/0010-drive-harnesses-over-acp.md)). The sandbox runs in strict mode
   (the target) or a weak-mode fallback under a tight AppArmor profile
   ([ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), Accepted).
4. The harness calls tools through the MCP proxy. It sends only secret references, never values.
5. The harness calls models through the model proxy. For Claude subscription auth it sends only a
   placeholder token; the proxy holds the real one
   ([ADR-0011](adr/0011-claude-subscription-auth.md)).
6. The MCP proxy replaces the secret references with real secrets and sends the call straight to
   the MCP server upstream.
7. The model proxy replaces the placeholder with the real token (an `Authorization: Bearer`
   header) and sends the call straight to the model API upstream.
8. For its own HTTPS traffic the harness uses HTTPS CONNECT through srt's proxy, which enforces an
   allowlist inside the sandbox, to the edge egress.
9. The egress lets the connection through only if the host is on the allowlist, on port 443, and
   only as HTTPS CONNECT. It holds no secret. agentgateway runs under a hardening baseline
   ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted). The upstreams
   (model APIs, MCP servers) are outside the pod.

The harness's only routes out are the ACP link to the engine, the two proxies, and HTTPS through
srt's proxy to the edge egress allowlist. No route carries a secret value.

Renders: "Components" and "Security model" in this document. Non-normative: the text is
authoritative.

## Figure 2: config generation

```mermaid
flowchart LR
    GEN["Generic config in the repo"]
    GENR["Generator"]
    HF["Harness files, one set per harness"]
    EC["Engine config"]
    GEN -->|"1. read"| GENR
    GENR -->|"2. write per harness"| HF
    GENR -->|"3. write for the engine"| EC
```

*Figure 2: one generic config in the repo is turned into harness-specific files and engine
config.*

1. The generator reads the generic config: AGENTS.md, Agent Skills, MCP servers, settings,
   permissions and the workflow YAML.
2. For each harness it writes the files that harness expects (for example opencode or Claude
   Code).
3. It also writes the configuration for the workflow engine.

Renders: "Generator" and "Open questions" in this document
([ADR-0004](adr/0004-generic-config-and-generator.md)). Non-normative: the text is authoritative.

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
    LIM["Sandbox boundary: files, egress, MCP proxy"]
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
   workflow and step ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted).
2. The engine looks up the effective policy by ACP tool-call kind (read, search, edit, delete,
   move, execute, fetch, think, other). Unlisted kinds are denied.
3. The policy is the agent definition's ceiling, narrowed by the step. A step may only narrow it,
   and widening is rejected when the workflow is validated. The result is allow, deny or ask.
4. For ask, the engine holds the request open and raises an approval through the control plane.
5. The control plane puts the question to a human approver. A timeout, or no approver
   configured, means deny.
6. The approver approves or denies.
7. The control plane returns the result to the engine.
8. The engine answers the harness, once only and never "always". A deny has the harness's own
   effect: opencode ends the turn, Claude Code continues. A turn ended by a deny gives the step a
   `permission_denied` outcome that the workflow can catch.
9. Every request and decision goes to the event log.
10. The policy is a least-privilege and audit layer, not the security boundary. An allowed call
    still runs inside the sandbox: files are limited by the sandbox, network by the egress, and
    MCP calls by the MCP proxy, which is where per-tool MCP rules would be enforced.

Renders: "Workflow engine", "Generator" and "Security model in brief" in this document
([ADR-0013](adr/0013-harness-permission-policy.md), Accepted). Non-normative: the text is
authoritative.

## Figure 4: inside the workflow engine

```mermaid
flowchart LR
    YAML["Workflow YAML"]
    PAR["Parser and validator"]
    ERR["Typed error: outside the subset"]
    MOD["Typed model"]
    ENG["LocalEngine, behind the Engine trait"]
    NEX["Check: not executable yet"]
    EXE["StepExecutor: fake in tests"]
    ACP["ACP driver: not built yet"]
    LOG["Event log: SQLite events table"]
    YAML -->|"1. read"| PAR
    PAR -->|"2a. accepted"| MOD
    PAR -.->|"2b. rejected"| ERR
    MOD -->|"3. run(run_id, workflow, input)"| ENG
    ENG -->|"4. check the whole tree first"| NEX
    ENG -->|"5. run each agent step"| EXE
    EXE -.->|"6. later"| ACP
    ENG -->|"7. append events, fold to resume"| LOG
```

*Figure 4: workflow YAML is parsed into a typed model, the engine refuses what it cannot run yet,
runs agent steps through a pluggable executor, and records everything in the event log.*

1. The parser reads the YAML. It rejects a repeated key, and an unquoted `no` or `on` stays a
   string.
2. Every key is checked against the accepted subset
   ([ADR-0014](adr/0014-workflow-engine-skeleton.md)). 2a: a valid document becomes the typed
   model. 2b: anything outside the subset, unknown or malformed gives a typed error with a path
   into the document. Nothing is ignored.
3. The caller gives `LocalEngine` a run id, the workflow and an input. It decides the run id and
   whether to spawn the call.
4. Before it writes anything, the engine walks the whole tree. `fork`, `for`, `switch`, `listen`,
   `wait`, `try`, an `if`, and a `then` that names a task fail with a typed "not executable yet"
   error.
5. The engine runs each agent step in order, through the `StepExecutor` trait. Tests use a fake.
   A failed step ends the run as `Failed`; the caller gets an outcome, not an error.
6. The real executor is the ACP driver of [ADR-0010](adr/0010-drive-harnesses-over-acp.md). It is
   not built yet.
7. The engine appends `run_started`, `step_started`, `step_completed`, `step_failed`,
   `run_completed` and `run_failed` events. State is derived by folding a run's events, with no
   state table. Calling `run` again with the same run id skips completed steps. A step can run
   twice after a crash, so executors must tolerate it.

Renders: "Workflow engine" in this document
([ADR-0014](adr/0014-workflow-engine-skeleton.md), Proposed). Non-normative: the text is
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
- Egress is an allowlist, enforced twice: by the sandbox runtime inside the sandbox, and by
  agentgateway at the container edge (ADR-0009). The harness's own HTTPS traffic leaves the pod
  only through the controlled egress to listed hosts.
- The sandbox privileges inside a pod are decided in
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md). The agentgateway hardening baseline is
  mandatory ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md)). Not yet decided:
  how references are expressed and resolved, and how the allowlist is configured and audited.
  Threat modelling and logging are not yet written down.
- The sandbox stays the security boundary. The permission policy
  ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted) is a least-privilege and audit
  layer above it. It keeps a well-behaved harness inside what a step is meant to do and gives a
  human a say. It must never be relied on to contain a compromised or misbehaving harness, to limit
  paths or hosts, to protect secrets, or to limit what an allowed shell command does.

## Spikes

Five spikes are done. Each is throwaway code in its own directory under `spikes/` and ended with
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

## Open questions

Answered by the spikes: sandbox in a pod and whether Node stays (ADR-0012), driving harnesses
(ADR-0010), proxy fit and hardening (ADR-0009), subscription auth (ADR-0011), harness permission
policy (ADR-0013).

- **MCP rules per agent and step.** Per-tool MCP rules would be enforced at the MCP proxy. How the
  proxy learns the rules for each agent and each step is open.
- **agentgateway bearer injection.** Injecting `Authorization: Bearer` works against a stub with
  explicit removal of client headers. Confirm it against the real upstream, and the OAuth
  client-credentials path once a stable agentgateway release has it.
- **ACP adapter auth path.** How the Claude Code ACP adapter takes its token and base URL, so the
  placeholder and the proxy hold end to end.
- **srt in the loop.** ADR-0012 tested srt start-up only. A model round trip and model-driven
  tool use inside srt are untested, as are arm64 and SELinux hosts. The seccomp profile still
  allows eight extra syscalls to every process in the container; narrowing it is open.
- **Who holds the session key.** agentgateway needs a session key for MCP sessions. Which
  component generates and holds it, and where it is stored.
- **Engine data flow.** The first engine slice stores expressions as opaque strings and rejects
  `input`, `output` and `export`. How data moves between steps, and the expression language, are
  open ([ADR-0014](adr/0014-workflow-engine-skeleton.md)).
- **Config split.** Which parts of the config have open standards (AGENTS.md and Agent Skills do)
  and which do not (MCP config differs across harnesses)? Permissions now have a generic form
  ([ADR-0013](adr/0013-harness-permission-policy.md), Accepted). How does the generator map the
  rest of the generic config to each harness?

## Placeholders

The engine crate holds the first slice described above; the control plane and generator crates are
still placeholders. No Dockerfile or Kubernetes manifests exist yet. They follow the spikes,
because the spikes decided what the image contains and which privileges the pod needs.
