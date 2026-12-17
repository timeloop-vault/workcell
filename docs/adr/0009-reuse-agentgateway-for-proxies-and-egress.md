# 0009. MCP proxy, model proxy and egress: reuse agentgateway

- Status: Proposed
- Date: 2026-12-17

## Context

[ADR-0003](0003-no-secrets-in-the-sandbox.md) needs three things on the trust boundary: an MCP
proxy, a model proxy and a controlled egress. They inject secrets on the way out, so that no secret
enters the sandbox.

[ADR-0006](0006-implementation-language-rust.md) chose Rust, but left open whether we build these
or reuse them. Our preference is to reuse a permissively licensed (MIT or Apache style) component
where one exists. We build our own only if the available components are far bigger than we need.

## Decision

We propose to run agentgateway (github.com/agentgateway/agentgateway) for all three roles.

Every fact about agentgateway in this ADR is as reported by its documentation or repository. We
have not tested any of it. That is why this ADR is Proposed and not Accepted.

According to its documentation, agentgateway is Apache-2.0 licensed, written in Rust, and under a
Linux Foundation charter. Its repository reports the current release as v1.8.1, of 2026-12-01.

We run it as a separate process in the same container (not a sidecar container). It is still one
container ([ADR-0001](0001-one-container.md)). We use standalone mode:
`agentgateway -f config.yaml`. We do not embed it as a library, because according to its
documentation it has no stable library API.

It fills three roles:

- **MCP proxy.** It supports stdio, streamable HTTP and SSE upstreams, and can federate several MCP
  servers. For backend auth it supports a static header, or a bearer token read from a file or an
  environment variable, and OAuth token exchange.
- **LLM (model) proxy.** It supports OpenAI, Anthropic, OpenAI-compatible and other providers. Keys
  are read from files and can be rotated without a restart.
- **Edge egress.** It acts as a CONNECT forward proxy with a hostname allowlist. Loopback and
  link-local destinations are refused by default.

Egress is layered. The sandbox runtime (srt) runs its own proxies, which enforce the allowlist
inside the sandbox. agentgateway is the allowlist at the container edge.

## Alternatives considered

| Option | What it would have given us | Why not chosen |
|--------|-----------------------------|----------------|
| Our own small Rust proxy | Exactly the features we need, full control of the secret path. | More code for us to write and secure. It is the fallback if verification fails or agentgateway proves far too big. |
| Stripe smokescreen (MIT, Go) | A reuse option for egress only. | Covers egress only, so we would still need the MCP and model proxies. |
| Envoy | A mature general-purpose proxy. | Not evaluated in detail. A general-purpose proxy that would need separate MCP and model-provider handling on top; kept as an option if agentgateway fails verification. |
| Squid, tinyproxy | Well-known forward proxies. | Excluded because they are GPL-licensed. |

## Consequences

- The binary is reported as roughly 100 MB and linked against glibc; the real size and libc
  dependency are measured in Spike C. It carries features we do not use: a UI, xDS and Kubernetes
  integration, and guardrails.
- We write glue only: generating the agentgateway config from the generic config
  ([ADR-0004](0004-generic-config-and-generator.md)), supervising the process, and providing the
  secret files.
- Secrets still never enter the sandbox ([ADR-0003](0003-no-secrets-in-the-sandbox.md)).
- We depend on an external project's release cadence and config format.
- The secret path runs through code we do not own. We pin its version, and upgrades are deliberate.

## To verify before acceptance

Spike C (`spikes/secret-proxies/`) checks:

- Direct Anthropic `/v1/messages` passthrough.
- SSE streaming.
- Backend auth on MCP targets.
- OAuth client-credentials.
- Config hot reload.

If these hold, this ADR moves to Accepted. If not, the spike proposes the fallback.
