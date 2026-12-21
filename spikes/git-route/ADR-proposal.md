# The forge token lives only in agentgateway behind per-repository git routes

- Status: Accepted by the project owner on 2026-12-21. Not numbered yet: a follow-up change
  moves it into `docs/adr` with the next free number.
- Date: 2026-12-21

## Context

The forge-git profile in [docs/reference-workflow.md](../../docs/reference-workflow.md) lets clone
and push steps reach the forge through one gateway route, with the forge token injected there.
[ADR-0024](../../docs/adr/0024-a-workcell-runs-one-task.md) and
[ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md) say the sandbox must never hold the
token. Until now, git smart HTTP through
[agentgateway](../../docs/adr/0009-reuse-agentgateway-for-proxies-and-egress.md) was unproven
(N6).

The [git-route spike](README.md) measured it on a local fake forge and on real GitHub:

- Clone, fetch and push work with the token injected by the gateway; the client holds nothing.
- GitHub accepts Basic `x-access-token:<token>` and answers 401 to Bearer on git endpoints.
- Large pushes stream (200 MiB local, 20 MiB live; gateway memory grew by about 5 MB).
- A prefix route forwards `..` traversal and dumb-HTTP paths to the forge with the credential.
  For `..` the fake forge's git http-backend answered 500, so no read of another repository was
  shown; but the request did carry the credential to the forge, and a forge that resolves `..`
  would serve a cross-repo request. A strict route per endpoint blocks all of them.
- agentgateway only prepends a prefix to the header value. It does not encode.

## Decision

We will keep the forge credential only in agentgateway. The engine and the sandboxes never hold
it. The engine-held-token fallback is not needed.

Rules:

1. Git routes are per repository and per profile. Each route is one endpoint: exact path and
   method, and a `service` query regex on info/refs. Never a prefix or a regex over the repo
   path. The clone profile has only the `git-upload-pack` routes. The push profile adds
   `git-receive-pack`.
2. The gateway sets `frontendPolicies.http.normalize` (dot segments, unreserved decoding, merged
   slashes, rejected escaped slashes) as defence in depth. The schema lists five options; these
   four were tested, `unescapeSlash` was not.
3. The gateway injects `Authorization: Basic <base64 of x-access-token:token>`. The secret is
   referenced as a file. The file holds the pre-encoded value, because agentgateway does not
   encode.
4. No retry, buffer or body-transform policy on git routes, so pushes stream. From the
   agentgateway v1.8.1 schema and source, not measured here: there is no request timeout by
   default, the connect timeout is 11 s, and `frontendPolicies.http.maxBufferSize` (2 MiB)
   applies only to buffering paths (retry, buffer, body transforms). Sources:
   [schema/config.md](https://github.com/agentgateway/agentgateway/blob/v1.8.1/schema/config.md);
   `crates/agentgateway/src/proxy/httpproxy.rs` (replay body only when retry is configured);
   `crates/agentgateway/src/client.rs` (deadline only when a timeout is set).
5. Public forges use the system trust roots. A private forge uses `root` with its CA.
6. The bound on what a push can do is the token's scope plus branch protection on the forge. The
   route does not limit refs.

## Alternatives considered

- Engine-held token passed to the step with `http.extraHeader` or a credential helper. This was
  the fallback. It puts the token in the step's environment, which ADR-0003 forbids. Not needed
  now that the route works.
- Prefix or regex route per repository. Rejected on measurement: the prefix forwards `..` and
  `%2e%2e` traversal and dumb-HTTP paths with the credential (P1a, P1b, P2); the regex still
  forwards bare `/info/refs` (P2-r).
- Bearer header. Rejected: GitHub returns 401 on git endpoints (B1).
- SSH deploy keys. The key would sit in the sandbox, or an SSH proxy would be needed, and
  agentgateway does not provide one.

## Consequences

Good:

- The token never enters a sandbox, a clone's `.git` or a client log (S1: 0 hits, local and live).
- A route for one repository cannot reach another (404 at the gateway, forge sees nothing).
- A clone step cannot push, even with the right token: the gateway refuses at the route.
- The file is watched, so a rotated token takes effect in about 300 ms. That suits short-lived
  GitHub App installation tokens, which were not tested.
- Large pushes use little gateway memory.

Bad or costly:

- The secret store or the config generator must store the Basic value pre-encoded. A CEL
  `expression` might avoid this; not checked.
- The generator (N5) must emit three routes per repository and per profile, and keep them in
  step with the repo slug.
- The data-plane port binds on all interfaces (admin, readiness and stats stay on loopback). Only
  the surrounding network and the sandbox allow-list limit who can use the route
  ([ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md)). Any process that can
  reach the port can use the credential for that repository.
- A push step can still delete or overwrite branches the token can write (H5 passed). Branch
  protection on the forge is required.
- Config format of agentgateway has no stability promise
  ([ADR-0020](../../docs/adr/0020-agentgateway-management-baseline-and-subscription-auth.md)).

## Open questions

- Open until a second forge is tried: whether Gitea and GitLab accept the same Basic header and
  route shape.
- Open until installation tokens are tried: whether GitHub App installation tokens work with the
  file reload.
- Open until a later measurement: HTTP/2 upstream, redirects (a renamed repository gives a 301),
  git LFS, shallow and partial clones, pushes above 200 MiB, and slow upstreams.
- Open until the route is built into the sandbox slice: how it behaves behind an srt sandbox
  allow-list.
- Open until the generator slice (N5): whether a CEL `expression` can encode the Basic value, so
  the file need not be pre-encoded.
