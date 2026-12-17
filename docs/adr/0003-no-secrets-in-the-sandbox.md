# 0003. No secrets in the sandbox

- Status: Accepted
- Date: 2026-12-17

## Context

Coding agents read untrusted input: repository contents, web pages, tool output, issue text. Any
of it can carry a prompt injection. An agent may also simply misbehave. If the sandbox holds a
real credential, a compromised agent can read it and send it out.

Agents still need to call model APIs and tools, and those calls need credentials. Something has
to hold them, and it should not be the thing we are trying to contain.

## Decision

### Terms

"Sandbox" means one srt (sandbox-runtime) instance and everything inside it: the harness, the
model's tool calls, and the files and environment the agent can see. It is not the container. The
container also holds the control plane, the workflow engine and the proxies, which are outside the
sandbox.

### Zones

1. **Inside the sandbox.** No secret values, ever, only references. This is the hard rule.
2. **The proxy layer.** It holds secret values and injects them on egress. This is where secrets
   are meant to live.
3. **The control plane and the workflow engine.** They are outside the sandbox and are allowed to
   hold secrets. The design goal is that they do not need to: workflow definitions and step inputs
   carry references only, and secret values go straight from their source (for example mounted
   secret files) to the proxy layer. How far we reach that goal is an open question below.

### Rule

The sandbox never holds secret values. Layers pass references to secrets, never the values
themselves. Inside the pod, a model proxy and an MCP proxy sit between the sandbox and the
outside. They resolve the references and inject the real credentials on the way out. All other
traffic from the sandbox leaves through a controlled egress with an allowlist of destinations.

The rule covers more than environment variables. It also applies to the repository, to generated
config ([ADR-0004](0004-generic-config-and-generator.md)) and to test fixtures: none of them may
contain a real secret.

## Alternatives considered

- **Environment variables or mounted secrets in the sandbox.** The simplest approach and what
  most tools expect. Any code in the sandbox can read them, so one prompt injection is enough to
  leak them.
- **Short-lived, scoped tokens in the sandbox.** Limits the damage and the window, but the token
  can still be used or exfiltrated during its lifetime, and scoping is only as good as each
  provider's token model. Rejected: a scoped token inside the sandbox is still a secret the model
  can reach. A tool that cannot work through the proxies needs a new ADR, not an exception.
- **Trusting the harness permission settings.** Harnesses can ask before risky actions or deny
  them. That is a useful layer, but it is policy inside the process we are trying to contain,
  not an enforced boundary. We keep it as defence in depth, not as the control.

## Consequences

- A compromised or prompt-injected agent cannot exfiltrate credentials it never had.
- The proxy layer is security-critical and must cover every protocol the agents need, whichever
  component supplies it: plain HTTP APIs, streamed responses (SSE) and MCP. A gap either breaks
  a tool or tempts someone to put a secret back into the sandbox.
- Whether the proxies and egress are reused or our own is proposed in
  [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md) (reuse agentgateway), to be
  validated by Spike C.
- Tools that insist on a local credential file or variable need a proxy path, or they do not
  work in Workcell. This limits which tools we can support out of the box.
- Egress is deny by default. Each new destination is an explicit, reviewed allowlist entry.
- Spike C (`spikes/secret-proxies/`) validates the design with a model proxy and an MCP proxy
  behind an allowlist, with the sandbox holding only references.
- The choice of Rust is discussed in [ADR-0006](0006-implementation-language-rust.md).

## Open questions

- How far can the control plane and the workflow engine stay free of secret values? The goal is
  references only, with values going from their source straight to the proxy layer. Spike C and
  the first prototype should show what is practical.
