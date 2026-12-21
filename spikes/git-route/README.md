# Spike: git smart HTTP through agentgateway

This spike ran git clone, fetch and push through agentgateway v1.8.1, with the forge credential
injected by the gateway. The git client holds no credential. It answers roadmap item N6 in
[docs/reference-workflow.md](../../docs/reference-workflow.md) and feeds N5 (forge routes and
per-step network profiles). It tests the forge-git profile of
[ADR-0024](../../docs/adr/0024-a-workcell-runs-one-task.md) and builds on
[ADR-0009](../../docs/adr/0009-reuse-agentgateway-for-proxies-and-egress.md) and
[ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md).

Verdict: the route works, end to end, on a local fake forge and on real GitHub. A prefix route is
not safe. A strict route per endpoint is. The ADR, accepted by the
project owner, is [ADR-0026](../../docs/adr/0026-forge-token-only-in-agentgateway.md).

Evidence (the source of truth for every row ID below):
[results/local-run.txt](results/local-run.txt) and
[results/live-github.txt](results/live-github.txt).

Versions: agentgateway 1.8.1 (rev b22a72a, musl build), git 2.39.5, Python 3.11.2, OpenSSL 3.0.22,
curl 7.88.1, Debian 12 on WSL2.

## Answers

1. End to end: yes.
   - Local bed: a fake HTTPS forge (git http-backend behind a Python TLS server that requires
     auth). G1 clone, G2 fetch and G3 push pass. All three endpoints (info/refs, upload-pack,
     receive-pack) were hit with auth ok and no auth failures. G1 reports `upload-pack-POST=2`;
     that counter counts POSTs only. The forge saw `Host: localhost`, the
     backend host, not the gateway address (G1h).
   - Live GitHub: a scratch public GitHub repository and a fine-grained token with Contents
     read/write on that repository only. The token sat only in agentgateway's file. H1 clone, H2
     small push, H3 20 MiB push, H4 fetch and H5 branch delete all pass.
2. Header: Basic `x-access-token:<token>` works locally and on GitHub. Bearer does not work on
   GitHub: info/refs returned 401 for both services (B1, measured), and ls-remote and push both
   failed. Locally, Bearer works only if the forge accepts it (G4a passes against a bearer-only
   forge; G4b shows a bearer-only forge refuses Basic with 401).
   agentgateway's `backendAuth` only prepends a prefix. It does not base64-encode. So the file
   must hold the value pre-encoded: base64 of `x-access-token:<token>`. Whether a CEL
   `expression` could do the encoding was not checked. This is input for N5.
3. Large pushes are streamed, not buffered.
   - Local 200 MiB push (L1): the forge received all 209779680 bytes, chunked, in 7 s. Gateway
     VmHWM went 44288 kB to 49964 kB. A 50 MiB push through the strict route (L1-s) grew
     48640 kB to 49920 kB.
   - Live 20 MiB push (H3): 4 s, VmHWM 45568 kB to 50432 kB (growth 4864 kB).
   - git sends a 4-byte `Content-Length` probe POST, then a chunked POST (its `postBuffer`
     behaviour). The gateway passed both on (`Transfer-Encoding: chunked` upstream).
   - From the agentgateway v1.8.1 schema and source, not measured here: there is no request
     timeout by default, the connect timeout is 11 s, and `frontendPolicies.http.maxBufferSize`
     (2 MiB) applies only to paths that buffer: retry, buffer and body transforms. Sources:
     [schema/config.md](https://github.com/agentgateway/agentgateway/blob/v1.8.1/schema/config.md);
     `crates/agentgateway/src/proxy/httpproxy.rs` (the request body is replayable only when
     retry is configured); `crates/agentgateway/src/client.rs` (a deadline applies only when a
     timeout is set). Rule: no retry, buffer or body transformations on git routes.
   - Not measured: pushes beyond 200 MiB, slow upstreams.
4. The client never sees the credential.
   - S1: 0 hits locally and live. Live ran 9 scans (clones' `.git`, temp HOME, `.git-credentials`,
     captured client output); locally the scan included `GIT_TRACE` and `GIT_CURL_VERBOSE`
     output.
   - G5: direct to the forge, with prompts off, fails (rc=128, forge saw 401).
   - S2: a client-supplied `Authorization` is replaced by the injected one.
   - E1: a wrong token in the file gives a clean failure with no token in the client output.
   - The gateway log and the admin `config_dump` had 0 hits locally (file values are redacted).
   - The file is watched. A changed value took effect in about 290 to 340 ms (E1: 288 ms in the
     table, 335 ms for the restore). That suits 1-hour GitHub App installation tokens. Not
     tested with those.
5. The path limit needs a strict route.
   - A `pathPrefix` route on `/owner/repo.git/` is not enough. `..` and `%2e%2e` traversal (P1a,
     P1b) and dumb-HTTP paths (P2: `/HEAD`, `/objects/info/packs`, bare `/info/refs`) were
     forwarded to the forge with the credential. For P1a and P1b the fake forge's git
     http-backend answered 500, so no read of `other.git` was shown. But the request did carry
     the injected credential to the forge. On a forge that resolves `..` this would be a
     cross-repo request with the credential.
   - A regex route fixes traversal (P1a-r to P1e-r) but still forwards bare `/info/refs` (P2-r).
   - The strict shape (below) is one route per endpoint, exact path and method, and a `service`
     query regex on info/refs. It blocks everything: W1-s to W4-s, P1a-s to P1e-s and P2-s all
     got 404 at the gateway and the forge saw nothing. On GitHub, another repository gets 404 at
     the gateway (P1 live).
   - `frontendPolicies.http.normalize` exists in 1.8.1. The schema lists five options. Four
     were configured and tested in `configs/route-strict-normalize.yaml` (`dotSegment`,
     `decodeUnreserved`, `mergeSlash`, `rejectEscapedSlash`). `unescapeSlash` was not tested. It
     works with the strict routes
     (P1a-n to P2-n pass; P1c-n becomes 400). Recommended as defence in depth.
   - A clone-only variant (info/refs `service` exactly `git-upload-pack`, no receive-pack route)
     refuses a push at the gateway: C2-c locally, C1 live. This maps to the forge-git split:
     clone steps get the clone route, push steps the push route.
6. Config shape: see "Route shape" below, and the generator note under it.

## Findings

### How a request flows

```mermaid
sequenceDiagram
    participant C as git client
    participant G as agentgateway route
    participant F as forge
    C->>G: GET /owner/repo.git/info/refs?service=git-upload-pack
    G->>G: match exact path, method, service
    G->>F: same request plus Authorization injected
    F-->>C: 200 ref advertisement
    C->>G: POST /owner/repo.git/git-upload-pack
    G->>F: streamed body plus Authorization
    F-->>C: 200 pack
    C->>G: GET info/refs?service=git-receive-pack
    G->>F: plus Authorization
    C->>G: POST git-receive-pack, chunked
    G->>F: streamed, never buffered
    C->>G: GET /owner/other.git/info/refs
    G-->>C: 404, forge sees nothing
```

Caption: one repository, one route per endpoint. Renders the strict route in
`configs/github-strict.yaml` and rows G1 to G3, P1 and P2-s. Non-normative; the text is
authoritative.

### Route shape

Three routes per repository, as in [configs/github-strict.yaml](configs/github-strict.yaml). The
`@...@` values are placeholders that the script fills in.

```yaml
binds:
- port: @GW@
  protocol: HTTP
  listeners:
  - name: git
    protocol: HTTP
    routes:
    - name: refs
      matches:
      - path: {exact: /@OWNER_REPO@.git/info/refs}
        method: GET
        query:
        - name: service
          value: {regex: '^git-(upload|receive)-pack$'}
      backends:
      - host: github.com:443
      policies:
        backendTLS:
          hostname: github.com          # system roots; use `root:` for a private CA
        backendAuth:
          key:
            value: {file: @SECRET_DIR@/auth-basic}   # base64 of x-access-token:<token>
            location: {header: {name: authorization, prefix: "Basic "}}
    - name: upload-pack     # same policies; match exact .../git-upload-pack, method POST
    - name: receive-pack    # same policies; match exact .../git-receive-pack, method POST
frontendPolicies:           # defence in depth, see configs/route-strict-normalize.yaml
  http:
    normalize: [dotSegment, decodeUnreserved, mergeSlash, rejectEscapedSlash]
```

Note for the generator (N5):

- Per repository and per profile. The routes come from the repo slug. The clone profile gets
  the `refs` route with `service` exactly `git-upload-pack`, plus `upload-pack`. The push profile
  adds `receive-pack` and widens the `service` regex.
- The secret is by reference, as a file. The file holds the pre-encoded Basic value.
- Public forges use the system roots. A private forge uses `root:` with its CA.
- No retry, buffer or body-transform policy on these routes.

### Other findings

- Bind address. The data-plane port binds on `*:port` (all interfaces). Admin, readiness and
  stats are on 127.0.0.1 in this config. No bind-address field that changes the data-plane bind
  was found. This matches [the secret-proxies spike](../secret-proxies/README.md) and matters for
  [ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md): the port must be
  reachable only by the intended sandbox.
- GitHub default branch. On an empty repository the first pushed branch becomes the default
  branch, and GitHub refuses to delete it. The first live run failed at H5 for that reason (H0
  records the default). That first run's output was not kept. The kept results file holds the
  second run, which passed once a default existed.
- Branch delete works through the route (H5). So the token can delete branches in that
  repository. The bound is the token scope plus branch protection, as
  [reference-workflow.md](../../docs/reference-workflow.md) says for the push step.
- D1: the scratch repository was public, so the anonymous direct read succeeded. That is
  expected and says nothing about private repositories.
- The [ADR-0020](../../docs/adr/0020-agentgateway-management-baseline-and-subscription-auth.md)
  baseline applies to this gateway too. Nothing here changes it.

## Not tested

- Other forges (Gitea, GitLab).
- GitHub App installation tokens (only the file-reload speed was measured).
- HTTP/2 to the upstream.
- Redirects. A renamed repository gives a 301. From the source, agentgateway does not rewrite
  `Location`. Unverified.
- git LFS.
- Pushes above 200 MiB, slow upstreams and timeouts.
- The route behind an srt sandbox allow-list (one port per sandbox, ADR-0018).
- Shallow and partial clone filters.

## Reproduce

Run both in a Linux filesystem (WSL Debian); inotify does not work on `/mnt/c`. They fetch the
agentgateway binary with `../secret-proxies/scripts/fetch-agentgateway.sh`.

```
# local bed, fake credentials only; writes results/local-run.txt
LARGE_MB=200 spikes/git-route/run.sh
# rows P1a, P1b, P2 and P2-r print `FAIL (expected)`: they show the prefix and regex routes
# are unsafe. The script exits non-zero only on an unexpected FAIL.

# live GitHub; needs a scratch repository and a fine-grained token (Contents read/write on
# that repository only) in a mode-600 file. Delete the file and revoke the token afterwards.
GH_REPO=owner/name GH_TOKEN_FILE=~/.workcell-git-route/token LIVE_MB=20 \
  spikes/git-route/live-github.sh
```

Files: `configs/` (route variants: basic, basic-regex, strict, strict-clone, strict-normalize,
bearer, and the GitHub ones), `forge/fake_forge.py` (the fake forge), `forge/logq.py` (log
queries).
