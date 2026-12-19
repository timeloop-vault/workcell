# 0006. Implementation language: Rust

- Status: Accepted
- Date: 2026-12-17
- Amended: 2026-12-19 (the Node question is answered by ADR-0012)

## Context

The Workcell core, in one container (see [ADR-0001](0001-one-container.md)), is a control plane and
a workflow engine, next to a security-critical proxy layer that may be reused or built (see
[ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md)). The control plane and engine may be
one component ([ADR-0002](0002-control-plane-and-engine-may-merge.md)). The proxy layer is an MCP
proxy, a model proxy and a controlled egress. They inject secrets on the way out so that no secret
enters the sandbox ([ADR-0003](0003-no-secrets-in-the-sandbox.md)).

The proxies sit on the trust boundary. A bug there can leak a secret or open egress that should be
closed. We want a language that makes such bugs harder to write, and that ships as something simple
to put in one container image.

## Decision

We implement Workcell in Rust.

Reasons:

- It is the preference of the project owner, who will maintain it.
- It builds to a single static binary, which suits a one-container image.
- Strong typing, ownership and the absence of data races help in security-critical code: the
  control plane, the engine and whatever sits on the secret path.

## Alternatives considered

| Option | What it would have given us | Why not chosen |
|--------|-----------------------------|----------------|
| Go | Most reuse: `goproxy` for egress, possibly `docker/mcp-gateway` or `bifrost`. Most mature A2A SDK. A community ACP SDK. | Reuse is real, but the owner prefers Rust, and we want Rust's typing for the security-critical code. |
| TypeScript (strict) | `srt` usable as a library. Official ACP, MCP and A2A SDKs. Node is already in the container. | Needs a Node runtime in the image and gives weaker guarantees for security-critical code. Not the owner's preference. |

Go is the strongest alternative on reuse. We accept that Rust has less ready-made code. TypeScript is the
strongest on SDK coverage and on using `srt` directly. We accept that we must integrate it
differently (see open questions).

## Consequences

Choosing Rust does not decide how the MCP proxy, the model proxy and the egress are supplied. A
reused component may be a separate binary in the same container, written in any language. If we
do build our own small proxy, it will be in Rust.

Crates we expect to use. These are expectations to confirm during the spikes, not verified facts:

- `agent-client-protocol` for ACP, the official crate.
- `rmcp` for MCP, the official crate.
- `a2a-lf` for A2A. It is pre-1.0 and its official status is unclear. If it does not fit, the
  fallback is a thin A2A layer of our own on top of axum.
- `axum` with `utoipa` for REST and OpenAPI.
- `kube` for Kubernetes.

Rules that follow from this ADR:

- `unsafe` is forbidden by workspace lint (`unsafe_code = "forbid"`). Lifting it needs a new ADR.
- Libraries return typed errors. `anyhow` is for the binary crate only.

Trade-offs we accept:

- Less ready-made library code in Rust than Go would give.
- Compile times and a steeper learning curve for contributors.
- Some SDKs are younger or less certain in Rust than in Go or TypeScript.

## Open questions

- `srt` is an npm package. The container image may still need Node, unless we drive bubblewrap (or
  landlock) directly from Rust. This is for spike A (`spikes/sandbox-in-pod/`): can `srt` run in a
  pod, and is driving bubblewrap directly viable? The spike ends with a proposed ADR.
- Build or reuse for the MCP proxy, the model proxy and the egress allowlist. We prefer to reuse
  an existing permissively licensed solution, and to build our own small proxy only if those are
  far bigger than we need. This is proposed in
  [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md) (reuse agentgateway), to be
  validated by spike C (`spikes/secret-proxies/`).
- The exact crate choices above are confirmed in spikes B and C, not here.
