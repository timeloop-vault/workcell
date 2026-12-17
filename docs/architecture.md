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
to them over ACP ([ADR-0007](adr/0007-own-minimal-workflow-engine.md),
[ADR-0005](adr/0005-concurrency-is-the-workflows-concern.md)). Workflows are YAML, a subset of
Serverless Workflow ([ADR-0008](adr/0008-workflow-format-serverless-workflow-subset.md)). Planned
crate: [`crates/workcell-engine`](../crates/workcell-engine).

**Sandboxed harness.** A sandbox runtime (Anthropic sandbox-runtime, which uses bubblewrap on
Linux) wrapping a coding agent such as opencode or Claude Code through its ACP adapter. The
harness holds no secrets and has no direct path out of the pod
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)).

**MCP proxy.** The harness reaches MCP servers only through this proxy. It receives secret
references, adds the real credentials on the way out, and forwards the call. Proposed: agentgateway
as a separate process in the same container (not a sidecar container)
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed).

**Model proxy.** Same idea for model APIs, including streamed (SSE) responses. Proposed:
agentgateway as a separate process
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed)
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)).

**Controlled egress.** The only way out of the pod. It allows connections to listed hosts and
refuses the rest. Proposed: agentgateway as a separate process
([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Proposed). Egress has two
layers: the sandbox runtime enforces an allowlist inside the sandbox, and agentgateway would
enforce an allowlist at the container edge (proposed, ADR-0009).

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
        subgraph SBX["Sandbox: no secrets, no direct path out"]
            HARN["Harness: coding agent"]
        end
        subgraph AGW["agentgateway (proposed, ADR-0009)"]
            MCPP["MCP proxy"]
            MODP["Model proxy"]
            EGR["Controlled egress"]
        end
    end
    EXT -->|"1. A2A / MCP / REST"| CP
    CP -->|"2. start and track work"| ENG
    ENG -->|"3. ACP over stdio"| HARN
    HARN -->|"4. MCP calls, secret refs only"| MCPP
    HARN -->|"5. model calls, secret refs only"| MODP
    MCPP -->|"6. secrets injected"| EGR
    MODP -->|"6. secrets injected"| EGR
    EGR -->|"7. allowlisted hosts only"| UP
```

*Figure 1: a request enters the control plane, the engine drives a sandboxed harness, and every
call the harness makes leaves the pod through a proxy and the egress allowlist.*

1. External clients call the control plane over A2A, MCP or REST.
2. The control plane hands the work to the workflow engine, which records step state in SQLite.
3. The engine starts the harness inside the sandbox and drives it over ACP on stdio.
4. The harness calls tools through the MCP proxy. It sends only secret references, never values.
5. The harness calls models through the model proxy, again with secret references only.
6. Both proxies replace the references with real secrets and pass the call to the egress.
7. The egress lets the call through only if the host is on the allowlist. The upstreams (model
   APIs, MCP servers) are outside the pod.

The harness has no other route out. Its only connections are the ACP link to the engine and the
two proxies.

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
    carry references only. How far we get is open (Spike C).
- Egress is an allowlist, to be enforced twice: by the sandbox runtime inside the sandbox, and, if
  proposed ADR-0009 is accepted, by agentgateway at the container edge. Nothing leaves the pod
  except through the controlled egress to listed hosts.
- Not yet decided: the exact sandbox privileges inside a pod (Spike A), how references are
  expressed and resolved, how the allowlist is configured and audited, and how permission
  requests from the harness map to approvals. Threat modelling and logging are not yet written
  down.

## Open questions

Three spikes are planned. Each is throwaway code in its own directory and ends with a proposed
ADR. The directories do not exist yet.

- **Spike A, sandbox in a pod** (`spikes/sandbox-in-pod/`). Can sandbox-runtime (bubblewrap, user
  namespaces) run inside a kind or Kubernetes pod, and with which privileges and
  `securityContext`? Does it force Node into the image, or is driving bubblewrap or landlock
  directly viable?
- **Spike B, ACP drive** (`spikes/acp-drive/`). Can the Rust engine launch opencode and Claude
  Code (through its ACP adapter) over stdio ACP, with sessions, streamed updates and permission
  requests?
- **Spike C, secret-injecting proxies** (`spikes/secret-proxies/`). Validate
  [ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md) (agentgateway as MCP proxy,
  model proxy and edge egress). Five checks: direct Anthropic `/v1/messages` passthrough, SSE
  streaming, backend auth on MCP targets, OAuth client-credentials, and config hot reload. The
  fallback is our own small Rust proxy.

Other open questions:

- Which parts of the config have open standards (AGENTS.md and Agent Skills do) and which do not
  (MCP config and permissions differ across harnesses)?
- How does the generator map generic config to each harness?
- Is Node needed in the image? sandbox-runtime is an npm package. This depends on Spike A.

## Placeholders

No Dockerfile or Kubernetes manifests exist yet. They follow the spikes, because the spikes decide
what the image contains and which privileges the pod needs.
