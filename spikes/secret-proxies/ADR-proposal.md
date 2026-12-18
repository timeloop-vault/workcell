# NNNN. agentgateway validated for the proxies and egress, with required hardening

- Status: Proposed
- Date: 2026-12-18

<!-- Status: Proposed, Accepted, Superseded by ADR-NNNN, or Rejected. -->

The number is assigned later, by a follow-up change that moves this file into `docs/adr/`.

## Context

[ADR-0009](../../docs/adr/0009-reuse-agentgateway-for-proxies-and-egress.md) proposed agentgateway
for the MCP proxy, the model proxy and the container-edge egress. It stayed Proposed until Spike C
tested its claims.

The spike ran the real agentgateway v1.8.1 release binary against local stub servers, with fake
keys and tokens only. It checked Anthropic passthrough, SSE streaming, per-target MCP credentials,
OAuth client-credentials, hot reload, secrets by reference, a CONNECT egress allowlist, all three
roles in one process, and the footprint. A second round tried to close the weaknesses found by
configuration alone. The evidence and exact reproduction steps are in the
[spike README](README.md) and its four notes.

Four of the five planned checks pass on v1.8.1. OAuth client-credentials does not: it is merged
upstream (PR #4861, 2026-12-11) but not in a stable release.

## Decision

We recommend that ADR-0009 be amended and then accepted. It is still Proposed, so it may be edited
before acceptance. It is not superseded, and the fallback Rust proxy is not needed.

The amendments to ADR-0009:

1. **Correct the facts.** The release binary is a static musl build of about 96 MiB, not glibc. The
   forward proxy is HTTPS CONNECT only, and its allowlist matches the TLS SNI.
2. **OAuth client-credentials.** We adopt agentgateway now for the four verified capabilities.
   Before any backend needs the client-credentials grant, we pin the first stable release that
   contains PR #4861. We never run a main-branch alpha build in a real deployment.
3. **Mandatory hardening baseline.** The config generator
   ([ADR-0004](../../docs/adr/0004-generic-config-and-generator.md)) must always emit:
   - the admin interface off (`adminAddr: "off"`), and stats and readiness on loopback;
   - `SESSION_KEY` supplied in the environment, and the config directory read-only;
   - header removal plus a header allowlist on every route, layered, because a broken CEL
     expression fails open silently;
   - the egress port pinned to 443 with the CEL `dynamic.target`;
   - the default refusal of loopback and link-local destinations left on;
   - credentials only as `{file: ...}` references to mounted secret files (environment variable
     names are acceptable);
   - stdio credentials passed through a wrapper command that reads a file, with
     `clear_env: true`;
   - no listener port changes by hot reload.
4. **Pin and re-test.** We pin the version and the checksum. Upgrades are deliberate. We re-run
   this spike's scripts on each upgrade as a regression check.

This also answers the open question in
[ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md): the control plane and engine can stay
free of secret values. They pass names and file paths, as the spike's run scripts did, and values
go from mounted files straight to agentgateway. This is a design conclusion, not a tested result:
no control plane was run. `SESSION_KEY` must be supplied in agentgateway's process environment.
Who generates and holds it is open.

## Alternatives considered

| Option | What it would have given us | Why not chosen |
|--------|-----------------------------|----------------|
| Accept ADR-0009 unchanged | No more work now. | It states wrong facts (glibc, the egress model) and has no hardening baseline. The spike found real weaknesses. |
| Supersede with our own small Rust proxy | Full control of the secret path. | Not justified: four of five checks pass and the fifth is merged upstream. Keep it as the fallback if the release slips or the hardening proves fragile. |
| Run a main-branch build now, for OAuth | The client-credentials grant today. | Unreleased code on the secret path. Only per-commit alpha builds exist. |
| agentgateway for MCP and model proxy only, with a separate egress proxy | A simpler allowlist model and no CEL pin. | Not needed once the port is pinned. Revisit if non-443 or plain-HTTP egress is ever required. |

## Consequences

Easier:

- One process serves all three roles. It starts in about 60 ms and was measured at 34 to 45 MB
  RSS.
- Secrets stay as references. File rotation and Kubernetes-style symlink swaps reach a running
  gateway in under a second, and open sessions survive.
- The control plane and engine can stay free of secret values (a design conclusion, not tested).

Harder, and risks:

- We depend on CEL expressions that fail open on error. A CEL error in the allowlist degrades it
  silently to the denylist alone, so unlisted non-credential headers (the test's `x-probe`) then
  reach a target without `backendAuth`. The denylist must therefore name every credential-bearing
  header, and the generator needs a test that proves the allowlist is active, by checking the
  headers a target actually receives.
- We depend on a project with roughly monthly minor releases, 12 published security
  advisories to date (one rated high; five published on 2026-12-01), across nine stable releases in
  about six months (<https://github.com/agentgateway/agentgateway/security/advisories>), and no
  config-format stability promise. Every upgrade needs the
  spike scripts re-run and a review of the config generator.
- Egress is HTTPS on port 443 only. Denied connections look like TLS failures to clients, not
  HTTP errors. The Host header inside the tunnel is not checked, so domain fronting through a
  shared CDN is possible for names on the same front end.
- Request bodies are re-serialised, so anything that signs the body would break.
- The binary is about 96 MiB, and worker threads scale with the host core count.
- The data-plane bind listens on all interfaces under the `binds` form used in the spike. The
  newer `gateways` form has a `bindAddress` field (from the schema, not tested). Until that is
  tested, network policy must confine it.
- Who generates and holds `SESSION_KEY`, and how it reaches agentgateway's environment, is open.
- No signature or SBOM was found for release assets, only a `.sha256` file.
- OAuth client-credentials stays unavailable until a stable release carries it. A token-minting
  sidecar that rewrites a key file is the interim option.

Not verified, so still open (see "Not tested" in the README): TLS to the real Anthropic API and
real model names, `privateKeyJwt`, removing a target under an open session, a ConfigMap-style
symlink swap of the config file itself, arm64, behaviour under srt and inside a pod, and long-run
memory. Also untested: any real MCP client or harness (only curl handshakes were used; the
mandatory header allowlist drops every unlisted header, including `mcp-protocol-version`, so it
must be re-tested with each real harness), MCP SSE upstreams, and non-Anthropic providers (OpenAI,
OpenAI-compatible) that ADR-0009 lists. The real-API check needs a real key,
supplied outside the repo.

Follow-up work: amend ADR-0009, assign this ADR its number, and add the hardening baseline to the
config generator design.
