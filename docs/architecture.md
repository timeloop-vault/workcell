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
later step can continue it. Planned
crate: [`crates/workcell-engine`](../crates/workcell-engine).

**Sandboxed harness.** A sandbox runtime (Anthropic sandbox-runtime, which uses bubblewrap on
Linux) wrapping a coding agent such as opencode or Claude Code through its ACP adapter. The
harness holds no secrets and has no direct path out of the pod
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). Inside a pod, the sandbox runs in strict mode
(the target) or a weak-mode fallback, under a tight AppArmor profile; Node stays in the image for
now ([ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), Accepted).

**MCP proxy.** The harness reaches MCP servers only through this proxy. It receives secret
references, adds the real credentials on the way out, and forwards the call. Proposed: agentgateway
as a separate process in the same container (not a sidecar container), run under a mandatory
hardening baseline ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed).

**Model proxy.** Same idea for model APIs, including streamed (SSE) responses. Proposed:
agentgateway as a separate process
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed)
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)). For Claude subscription auth, the model proxy
holds the token and attaches it as a bearer header; the sandbox holds only a placeholder. This is
a normal supported mode ([ADR-0011](adr/0011-claude-subscription-auth.md)). A credential inside
the sandbox would need its own ADR amending ADR-0003.

**Controlled egress.** The route out for the harness's own HTTPS traffic. It allows CONNECT to
listed hosts and refuses the rest, and it holds no secret. The two proxies call the upstreams
directly, with secrets injected. Proposed: agentgateway as a separate process
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed). Egress has two
layers: the sandbox runtime enforces an allowlist inside the sandbox, and agentgateway would
enforce an allowlist at the container edge (proposed, ADR-0009). Known gaps: the egress is
CONNECT-only, and it is open which agentgateway artifact goes into the image (its release binary
is static musl, upstream's container image is glibc-based) and whether the musl binary behaves the
same there.

**Generator.** Turns the generic config into the files a specific harness needs, plus the engine
config ([ADR-0004](adr/0004-generic-config-and-generator.md)). Planned crate:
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
        subgraph AGW["agentgateway (proposed, ADR-0009), hardening baseline"]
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
   ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed). The upstreams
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
- Egress is an allowlist, to be enforced twice: by the sandbox runtime inside the sandbox, and, if
  proposed ADR-0009 is accepted, by agentgateway at the container edge. The harness's own
  HTTPS traffic leaves the pod only through the controlled egress to listed hosts.
- The sandbox privileges inside a pod are decided in
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md). The agentgateway hardening baseline is
  mandatory once ADR-0009 is accepted
  ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md)). Not yet decided: how
  references are expressed and resolved, how the allowlist is configured and audited, and the
  harness permission policy. Threat modelling and logging are not yet written down.

## Spikes

Four spikes are done. Each is throwaway code in its own directory under `spikes/` and ended with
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

## Open questions

Answered by the spikes: sandbox in a pod and whether Node stays (ADR-0012), driving harnesses
(ADR-0010), proxy fit and hardening (ADR-0009), subscription auth (ADR-0011).

- **Harness permission policy.** ACP permission requests do not map cleanly to per-step policy.
  Workcell may need to own the harness config. A later ADR decides.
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
- **Config split.** Which parts of the config have open standards (AGENTS.md and Agent Skills do)
  and which do not (MCP config and permissions differ across harnesses)? How does the generator
  map generic config to each harness?

## Placeholders

No Dockerfile or Kubernetes manifests exist yet. They follow the spikes, because the spikes decided
what the image contains and which privileges the pod needs.
