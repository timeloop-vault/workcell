# 0009. MCP proxy, model proxy and egress: reuse agentgateway

- Status: Accepted
- Date: 2026-12-17
- Amended: 2026-12-19 (Spike C findings)
- Amended: 2026-12-19 (ADR-0018, Accepted, adds the model path chaining and a tested loopback
  bind)
- Amended: 2026-12-20 (ADR-0020, Accepted, generates the management block: admin off, stats and
  readiness on loopback; the rest of the baseline is still not generated)
- Amended: 2026-12-20 (ADR-0023, Accepted: `serve` owns `SESSION_KEY`, the header allowlist is
  generated, the egress port pin is generated but off by default; the MCP stdio wrapper is still
  open)

## Context

[ADR-0003](0003-no-secrets-in-the-sandbox.md) needs three things on the trust boundary: an MCP
proxy, a model proxy and a controlled egress. They inject secrets on the way out, so that no secret
enters the sandbox.

[ADR-0006](0006-implementation-language-rust.md) chose Rust, but left open whether we build these
or reuse them. Our preference is to reuse a permissively licensed (MIT or Apache style) component
where one exists. We build our own only if the available components are far bigger than we need.

This ADR first proposed agentgateway from its documentation alone. Spike C then ran the real v1.8.1
release binary against local stub servers, with fake keys and tokens only. Four of the five planned
checks passed: Anthropic passthrough, SSE streaming, per-target MCP credentials and config hot
reload. OAuth client-credentials did not: it is merged upstream (PR #4861, 2026-12-11) but not in a
stable release. The spike also found weaknesses that configuration can close. The evidence and the
reproduction steps are in the [spike README](../../spikes/secret-proxies/README.md). This
amendment folds those findings in. The decision to reuse agentgateway is unchanged, and the
fallback proxy was not needed.

## Decision

We run agentgateway (github.com/agentgateway/agentgateway) for all three roles, with the
hardening baseline below. We pin the version and the checksum. The version tested is v1.8.1, of
2026-12-01.

agentgateway is Apache-2.0 licensed, written in Rust, and under a Linux Foundation charter, as
reported by its documentation.

We run it as a separate process in the same container (not a sidecar container). It is still one
container ([ADR-0001](0001-one-container.md)). We use standalone mode:
`agentgateway -f config.yaml`. We do not embed it as a library, because according to its
documentation it has no stable library API.

It fills three roles:

- **MCP proxy.** Verified in the spike: stdio and streamable HTTP upstreams, federating several
  MCP servers behind one endpoint, and per-target credentials (a static header, or a bearer token
  read from a file or an environment variable). Per upstream documentation only, not tested: SSE
  upstreams.
  OAuth client-credentials was not verified either (see below).
- **LLM (model) proxy.** Verified in the spike: direct Anthropic `/v1/messages` passthrough and SSE
  streaming, with the key read from a file and rotated without a restart. Per upstream
  documentation only, not tested: OpenAI, OpenAI-compatible and other providers.
- **Edge egress.** It acts as an HTTPS CONNECT forward proxy. The hostname allowlist matches the
  TLS SNI, without decrypting. Loopback and link-local destinations are refused by default.

Egress is layered. The sandbox runtime (srt) runs its own proxies, which enforce the allowlist
inside the sandbox. agentgateway is the allowlist at the container edge.

### Mandatory hardening baseline

The config generator ([ADR-0004](0004-generic-config-and-generator.md)) must always emit all of
the following. This is required, not optional.

- The admin interface off (`adminAddr: "off"`), and stats and readiness on loopback.
- `SESSION_KEY` supplied in the process environment, and the config directory read-only.
- Header removal plus a header allowlist on every route, layered, because a broken CEL expression
  fails open silently.
- The egress port pinned to 443 with the CEL `dynamic.target`. Unpinned, the allowlist does not
  check the port.
- The default refusal of loopback and link-local destinations left on.
- Credentials only as `{file: ...}` references to mounted secret files (environment variable names
  are acceptable).
- stdio credentials passed through a wrapper command that reads a file, with `clear_env: true`.
- No listener port changes by hot reload.

The generator also needs a test that proves the header allowlist is active, by checking the headers
a target actually receives. We re-run the spike scripts on each upgrade as a regression check.

### OAuth client-credentials

OAuth client-credentials waits for the first stable agentgateway release that contains PR #4861.
We never run a main-branch alpha build in a real deployment. Until then, a token-minting sidecar
that rewrites a key file is the interim option.

### Secrets and the control plane

The control plane and engine can stay free of secret values. They pass names and file paths, and
values go from mounted files straight to agentgateway. This is a design conclusion, not a tested
result: no control plane was run.

## Alternatives considered

| Option | What it would have given us | Why not chosen |
|--------|-----------------------------|----------------|
| Our own small Rust proxy | Exactly the features we need, full control of the secret path. | More code for us to write and secure. Four of five checks pass and the fifth is merged upstream. It stays the fallback if the release slips, the hardening proves fragile, or agentgateway proves far too big. |
| Stripe smokescreen (MIT, Go) | A reuse option for egress only. | Covers egress only, so we would still need the MCP and model proxies. |
| Envoy | A mature general-purpose proxy. | Not evaluated in detail. A general-purpose proxy that would need separate MCP and model-provider handling on top; kept as an option if agentgateway fails verification. |
| Squid, tinyproxy | Well-known forward proxies. | Excluded because they are GPL-licensed. |
| agentgateway for MCP and model proxy only, with a separate egress proxy | A simpler allowlist model and no CEL pin. | Not needed once the port is pinned. Revisit if non-443 or plain-HTTP egress is ever required. |
| Run a main-branch agentgateway build now, for OAuth | The client-credentials grant today. | Unreleased code on the secret path. Only per-commit alpha builds exist. |

## Consequences

Easier:

- One process serves all three roles. It starts in about 60 ms and was measured at 34 to 45 MB
  RSS.
- We write glue only: generating the agentgateway config, supervising the process, and providing
  the secret files.
- Secrets stay as references. File rotation and Kubernetes-style symlink swaps reach a running
  gateway in under a second, and open sessions survive.
- Secrets still never enter the sandbox ([ADR-0003](0003-no-secrets-in-the-sandbox.md)).

Harder, and risks:

- The release binary is a static musl build of about 96 MiB (not stripped), and it carries features
  we do not use: a UI, xDS and Kubernetes integration, and guardrails. Worker threads scale with
  the host core count.
- We depend on CEL expressions that fail open on error. A CEL error in the allowlist degrades it
  silently to the denylist alone, so unlisted non-credential headers then reach a target without
  `backendAuth`. The denylist must name every credential-bearing header.
- We depend on a project with roughly monthly minor releases, 12 published security advisories to
  date (one rated high; five published on 2026-12-01), across nine stable releases in about six
  months (<https://github.com/agentgateway/agentgateway/security/advisories>), and no
  config-format stability promise. Every upgrade needs the spike scripts re-run and a review of
  the config generator.
- The secret path runs through code we do not own. We pin its version, and upgrades are deliberate.
- Request bodies are re-serialised, so anything that signs the body would break.
- The data-plane bind listens on all interfaces under the `binds` form used in the spike. The
  newer `gateways` form has a `bindAddress` field (from the schema, not tested). Until that is
  tested, network policy must confine it.
- Who generates and holds `SESSION_KEY`, and how it reaches agentgateway's environment, is open.
  Without it the gateway rewrites its own config file to add a session key. With a read-only
  config directory and no key, MCP session IDs are not encrypted.
- The admin `config_dump` shows stdio `env` values in clear text. This is why `adminAddr: "off"`
  and the credential-reading wrapper command are in the baseline.
- Environment-variable expansion runs over the whole config text, including comments, and an unset
  variable aborts startup. The generator must not leave `$NAME` text in comments.
- The OAuth token cache subtracts a fixed 15 s safety margin from `expires_in`, so a token with
  `expires_in` of 15 s or less is never cached.
- No signature or SBOM was found for release assets, only a `.sha256` file.

## Known gaps

- **glibc and musl.** The earlier text of this ADR called the binary glibc-linked. The release
  binary is a static musl build, while upstream's own container image
  (`cr.agentgateway.dev/agentgateway`) is built on a glibc-dynamic base. Which artifact we take
  into the Workcell image, and whether the musl binary behaves the same there, is not tested and
  is open.
- **CONNECT-only egress.** Egress is HTTPS on port 443 only. Plain-HTTP proxy requests and non-443
  ports are refused. Denied connections look like TLS failures to clients, not HTTP errors. The
  Host header inside the tunnel is not checked, so domain fronting through a shared CDN is
  possible for names on the same front end. Revisit the egress option above if plain-HTTP or
  non-443 egress is ever required.
- **Not tested** (see "Not tested" in the spike README): TLS to the real Anthropic API and real
  model names, `privateKeyJwt`, removing a target under an open session, a ConfigMap-style symlink
  swap of the config file itself, arm64, behaviour under srt and inside a pod, and long-run
  memory. Also untested: any real MCP client or harness (only curl handshakes were used; the
  header allowlist drops every unlisted header, including `mcp-protocol-version`, so it must be
  re-tested with each real harness), MCP SSE upstreams, and non-Anthropic providers. The real-API
  check needs a real key, supplied outside the repo. Answered in part 2026-12-20: TLS to the
  real API and behaviour under srt in a pod, with a subscription token and not an API key. See
  "Live run 2026-12-20" below.

## Live run 2026-12-20

Added after acceptance. The decision is unchanged. A live run answered part of the "Not tested"
list above. The facts, the test bed and the result table are in the "Live run 2026-12-20" section
of [ADR-0020](0020-agentgateway-management-baseline-and-subscription-auth.md#live-run-2026-12-20)
and in [`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md).

Answered, for agentgateway 1.8.1 on amd64, run from the generated config in a strict pod next to
a harness under srt:

- TLS to the real Anthropic API. A request with only the placeholder credential got HTTP 200
  through the model proxy. The same request sent direct got 401.
- Behaviour under srt and inside a pod. A real Claude Code step ran through the model proxy.
- A real-credential check, with a real subscription token supplied from a mounted Secret file.

Still untested: a run with `auth: api-key` against the real API, the MCP proxy and edge egress
roles, arm64, and every other item in the "Not tested" list above that ADR-0020 does not cover.

Update 2026-12-20 (plain container): the same checks were run again with agentgateway 1.8.1 in
one plain Docker container, with no pod. The result was the same: HTTP 200 through the model
proxy against 401 direct, and the proxy ports not reachable from the sandbox. See the container
section of [`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md). The items still
untested are unchanged.
