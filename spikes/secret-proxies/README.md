# Spike C: secret proxies (agentgateway)

This spike ran the real agentgateway v1.8.1 release against local stub servers and fake keys. It
tests the claims in [ADR-0009](../../docs/adr/0009-reuse-agentgateway-for-proxies-and-egress.md).

Verdict: ADR-0009 should be amended and then accepted. Four of the five planned checks pass on
v1.8.1. The fifth (OAuth client-credentials) is merged upstream but not yet in a stable release.
Several weaknesses need a mandatory hardening baseline. The proposed ADR is in
[ADR-proposal.md](ADR-proposal.md).

Evidence notes (the source of truth for every result below):
[01 model proxy](notes/01-model-proxy.md), [02 MCP proxy](notes/02-mcp-proxy.md),
[03 reload and egress](notes/03-reload-egress.md), [04 mitigations](notes/04-mitigations.md).
Where notes disagree, the later one wins. On the data-plane bind address, the README section
"Data-plane bind address" below overrides both notes 03 and 04.

## Answers

| Question | Answer | Evidence | Note |
|----------|--------|----------|------|
| 1. Anthropic `/v1/messages` passthrough with injected key | yes | Upstream saw `x-api-key: sk-test-not-a-real-key`; client keys are replaced | [01](notes/01-model-proxy.md) |
| 2. SSE streaming intact | yes | Events arrive about 300 ms apart, names and order unchanged | [01](notes/01-model-proxy.md) |
| 3. Backend auth per MCP target | yes | Stub a saw token A, stub b saw token B, cross-leak 0 | [02](notes/02-mcp-proxy.md) |
| 4. OAuth client-credentials for a backend | no on v1.8.1; yes on a main build (`v0.0.0-alpha.e739a55b`) | Config rejected on v1.8.1; grant seen and cached on the main build | [02](notes/02-mcp-proxy.md) |
| 5. Hot reload without dropping sessions | yes for keys, routes, targets, allowlist; a listener port change cuts in-flight streams | 20/20 deltas across a reload; port change gave 5/20 | [02](notes/02-mcp-proxy.md), [03](notes/03-reload-egress.md) |
| Secret by reference: env name | yes | `apiKey: $ANTHROPIC_API_KEY`; unset variable aborts startup | [01](notes/01-model-proxy.md) |
| Secret by reference: file path, rotation | yes | New key seen after about 400 ms, no restart | [01](notes/01-model-proxy.md), [02](notes/02-mcp-proxy.md) |
| Kubernetes-style symlink swap of a secret file | yes | New token seen 0.35 s after the swap | [04](notes/04-mitigations.md) |
| Egress allowlist at the container edge | conditional | Works on TLS SNI; port not pinned until the CEL `target` fix | [03](notes/03-reload-egress.md), [04](notes/04-mitigations.md) |
| All three roles in one process | yes | llm:4200, mcp:4230 and CONNECT:4220 all answer | [03](notes/03-reload-egress.md) |
| Resource footprint | acceptable | 96 MB static binary, RSS 34 MB idle, 45 MB with 20 streams | [03](notes/03-reload-egress.md) |
| Licence and release maturity | conditional | Apache-2.0, monthly minors, 12 advisories to date, no config stability promise | see below |

### Measured in this spike

- Release binary: static-pie musl, 96 MB (100,952,616 bytes), not stripped
  ([note 03](notes/03-reload-egress.md), section F).
- Default ports and bind addresses: admin 127.0.0.1:15000, stats `*:15020`, readiness `*:15021`,
  and data-plane binds on all interfaces ([note 03](notes/03-reload-egress.md),
  [note 04](notes/04-mitigations.md), M3). The admin UI is embedded in the binary.
- OAuth client-credentials: rejected on v1.8.1, works on the main build
  `v0.0.0-alpha.e739a55b` ([note 02](notes/02-mcp-proxy.md), checks 4a and 4b).

### From upstream, not tested

These facts were researched on 2026-12-18. Nothing here was verified by a test.

- Latest stable v1.8.1, published 2026-12-01. Nine stable releases from 2026-06-18 to 2026-12-01,
  roughly monthly minors (<https://github.com/agentgateway/agentgateway/releases>).
- Apache-2.0 (<https://github.com/agentgateway/agentgateway/blob/main/LICENSE>).
- Governance: the README says "Agentgateway is a Linux Foundation project" and CHARTER.md says
  "a Series of LF Projects, LLC" (both in <https://github.com/agentgateway/agentgateway>).
- Release assets: `agentgateway-linux-amd64` (100,952,616 bytes) and `agentgateway-linux-arm64`
  (92,431,200 bytes), each with a `.sha256` file. No signature or SBOM asset was found
  (<https://github.com/agentgateway/agentgateway/releases>).
- Container image base: `cr.agentgateway.dev/agentgateway:v1.8.1` is built on a Chainguard
  glibc-dynamic base (the release binaries target musl).
- SECURITY.md exists, with GitHub private vulnerability reporting
  (<https://github.com/agentgateway/agentgateway/blob/main/SECURITY.md>). 12 published security
  advisories to date (one rated high; five published on 2026-12-01), across nine stable releases in
  about six months (<https://github.com/agentgateway/agentgateway/security/advisories>). No
  config-format stability guarantee was found.
- OAuth client-credentials was added on main by PR #4861, merged 2026-12-11
  (<https://github.com/agentgateway/agentgateway/pull/4861>), as
  `backendAuth.oauthClientCredentials`.

## Secret zones

```mermaid
flowchart LR
    FILES["Mounted secret files"]
    ENVV["Process environment"]
    UP["Upstreams: model API, MCP servers, token endpoint"]
    subgraph SBX["Zone 1, sandbox: references only"]
        HARN["Harness: sends no key"]
    end
    subgraph PRX["Zone 2, proxy layer: agentgateway"]
        MODP["Model proxy"]
        MCPP["MCP proxy"]
        EGR["Egress: holds no secret"]
        WRAP["stdio wrapper command"]
    end
    subgraph CPL["Zone 3, control plane and engine: names and paths only"]
        CP["Control plane and engine"]
    end
    CP -->|"A. names and file paths"| PRX
    HARN -->|"model call, no key"| MODP
    HARN -->|"MCP call, no key"| MCPP
    HARN -->|"HTTPS via CONNECT"| EGR
    FILES -->|"B. model API key"| MODP
    ENVV -->|"B. or key by env name"| MODP
    FILES -->|"C. per-target MCP token"| MCPP
    FILES -->|"D. stdio credential"| WRAP
    FILES -->|"E. OAuth client secret, main build only"| MCPP
    ENVV -->|"F. SESSION_KEY"| PRX
    MODP -->|"x-api-key injected"| UP
    MCPP -->|"Authorization injected"| UP
    EGR -->|"allowlisted SNI, port 443"| UP
```

*Figure 1: secret values go from mounted files or the environment straight to agentgateway and out
to the upstreams. No arrow carries a secret value into the sandbox, and the egress role holds
none.*

A. The control plane and engine pass names and file paths to the proxy layer (in the generated
   config). They can stay free of secret values, as the spike's run scripts did by passing only
   names and file paths. This is a design conclusion, not a tested result: no control plane was
   run. It bears on the open question in
   [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md).

B. The model API key is a `{file: ...}` reference to a mounted file, or an environment variable
   name. agentgateway reads it and injects `x-api-key`. The client key is replaced.

C. Each MCP target has its own token, read from a file or an environment variable and injected
   as `Authorization`.

D. A stdio MCP credential is read from a file by a wrapper command into the child's environment
   only. `clear_env: true` hides the gateway environment.

E. The OAuth client secret is a file used at the token endpoint. This works on a main-branch build
   only, not on v1.8.1.

F. `SESSION_KEY` is agentgateway's own secret. It must be supplied in agentgateway's process
   environment. Who generates and holds it is open.

Renders: "Secret zones" of ADR-0003 and the "Decision" of ADR-0009, as tested by notes 01 to 04.
Non-normative: the text is authoritative.

## Findings

### 1. Anthropic passthrough with an injected key: yes

The client sent no key. The upstream saw the gateway's key and a default API version
([note 01](notes/01-model-proxy.md), check 1a):

```
x-api-key: sk-test-not-a-real-key
anthropic-version: 2023-06-01      (client sent none; gateway added it)
anthropic-beta: test-beta-1        (client header, forwarded)
```

A client-supplied `x-api-key` and `Authorization` were replaced and stripped (check 1b). The body
is parsed and re-serialised, so key order changes and `content-length` is recomputed. Unknown
fields survive.

```yaml
llm:
  models:
  - name: "*"
    provider: anthropic
    params:
      baseUrl: http://127.0.0.1:9999/v1   # the stub
      apiKey: {file: /abs/path/key}
```

### 2. SSE streaming: yes

Per-event arrival times at the client, from note 01, check 2:

```
0.001 event: content_block_delta   chunk0
0.293 event: content_block_delta   chunk1
0.593 event: content_block_delta   chunk2
```

Events arrive as the stub emits them, not in one burst. Names, order and data lines match.

### 3. Backend auth per MCP target: yes

([Note 02](notes/02-mcp-proxy.md), check 3a.)

```
stub a saw 'Bearer tok-test-a-not-a-real-token'   (from env TOKEN_A)
stub b saw 'Bearer tok-test-b-not-a-real-token'   (from file token_b)
cross-leak=0
```

```yaml
binds:
- port: 4100
  listeners:
  - routes:
    - backends:
      - mcp:
          prefixMode: always
          targets:
          - name: b
            mcp: {host: 127.0.0.1, port: 4112, path: /mcp}
            policies:
              backendAuth:
                key:
                  value: {file: /abs/path/token_b}
                  location: {header: {name: Authorization, prefix: "Bearer "}}
```

Where a target has `backendAuth`, the client cannot override it (3b). A stdio target gets its
credential in `env`, and `clear_env: true` hides the gateway's environment (3c). Token file
rotation took 0.58 s and the open session kept working (3d).

### 4. OAuth client-credentials: no on v1.8.1, yes on a main build

A config with `backendAuth.oauthClientCredentials` fails to load on v1.8.1
([note 02](notes/02-mcp-proxy.md), check 4a):

```
Error: binds[0].listeners[0].routes[0].backends[0]: data did not match any variant of untagged
enum BackendAuthCompat at line 16 column 9
```

On the image `ghcr.io/agentgateway/agentgateway:v0.0.0-alpha.e739a55b` (check 4b) it works:

```
path=/token grant_type=client_credentials auth=client_secret_basic basic_user=client-test-not-real
upstream saw: Bearer at-test-not-a-real-token
target o: 5 upstream requests, 1 grant (cached)
```

```yaml
backendAuth:
  oauthClientCredentials:
    host: 127.0.0.1:4120
    path: /token
    clientAuth: {clientId: client-test-not-real, clientSecret: {file: /cfg/client_secret},
                 method: clientSecretBasic}
    scopes: [scope-a, scope-b]
```

Neither the client secret nor the access token appeared in the container log.

### 5. Hot reload: yes, with one exception

An in-flight SSE stream survived a config reload, both in place and by atomic rename
([note 03](notes/03-reload-egress.md), check 5a):

```
in-place:    OK deltas=20/20 contiguous=yes message_stop=yes max_gap=1.00s
write -> new key    0.32 s
```

An open MCP session survives a reload and sees a newly added target
([note 02](notes/02-mcp-proxy.md), check 5b). An invalid config is rejected and the old one stays
active (`agentgateway_config_synchronized 0` in the metrics). Adding a host to the egress
allowlist took effect 0.4 s after the write. A reload that changes a listener port cuts the
in-flight stream: `deltas=5/20 message_stop=no`. Change keys, models and routes by reload. Never
move a listener while streams run.

### Secret by reference

- Env name: the config holds `$ANTHROPIC_API_KEY`. An unset variable aborts startup with
  `environment variable not found` ([note 01](notes/01-model-proxy.md), S1).
- File path: `{file: ...}` re-reads on change in about 400 ms, in place or by rename (S2).
- Redaction: the admin dump shows `"<redacted>"` for HTTP keys and 0 hits for the key in the logs
  (S3). The stdio `env` values are the exception (see weaknesses).
- Kubernetes-style symlink swap: new token seen 0.35 s after the swap
  ([note 04](notes/04-mitigations.md), M4b).
- A change to a referenced file is a whole-config reload, not a partial refresh.

### Egress allowlist at the container edge: conditional

Clients set `HTTPS_PROXY` to a CONNECT bind. Routing is by TLS SNI, without decrypting
([note 03](notes/03-reload-egress.md), E1):

```
curl -x http://127.0.0.1:4220 https://example.com/  -> HTTP 200   (same issuer as a direct call)
curl -x http://127.0.0.1:4220 https://example.org/  -> curl: (35) SSL_ERROR_SYSCALL
gateway: error ... tls.sni=example.org protocol=tcp error="route not found"
```

IP literals, plain-HTTP proxy requests, non-TLS bytes in the tunnel, and names that resolve to
loopback or link-local addresses are all refused (E2). Unpinned, the port is not checked:
`example.com:80` and `:8443` were dialled. The fix (note 04, M2) pins 443:

```yaml
binds:
- port: 4220
  tunnelProtocol: connect
  listeners: []
- mode: internal
  listeners:
  - name: public-egress
    hostname: "*"
    protocol: TLS
    tcpRoutes:
    - name: allowlist
      hostnames: [example.com]
      backends:
      - dynamic:
          target: 'destination.port == 443 ? destination.hostname + ":443" : ""'
```

With the fix, `:8443`, `:22` and `:80` got no dial at all (0 dials).

### All three roles in one process: yes

One config with `llm:`, an MCP bind and the CONNECT binds started cleanly. `POST :4200/v1/messages`
gave 200, `initialize` on `:4230/mcp` gave 200, and CONNECT on `:4220` allowed example.com and
refused example.org ([note 03](notes/03-reload-egress.md), E4).

### Resource footprint

From [note 03](notes/03-reload-egress.md), section F:

| Item | Value |
|------|-------|
| Binary | 96 MB (100,952,616 bytes), static-pie, musl, not stripped |
| Startup to readiness | about 60 ms |
| RSS idle / after 200 requests / 20 streams | 34 MB / 41 MB / 45 MB |
| Threads | 45 idle; one tokio worker per visible core |

### Licence and maturity

See the upstream facts above. They are research, not test results.

## Weaknesses found and how to close them

All fixes below were run in [note 04](notes/04-mitigations.md) unless marked otherwise.

- Client headers reach MCP targets that have no `backendAuth`, and arbitrary client headers pass
  everywhere (note 02, 3b). Fix: `requestHeaderModifier.remove` as a denylist, plus a CEL
  `transformations.request.replace` allowlist. Layer both. A broken CEL expression fails open and
  silently. Unlisted non-credential headers (the test's `x-probe`) then reach a target without
  `backendAuth`. So the denylist must name every credential-bearing header, and the generator
  needs a test that proves the allowlist is active by checking the headers a target receives.
- The egress allowlist matches TLS SNI only, so the port is not pinned (note 03, E2). Fix: the CEL
  `dynamic.target` shown above, which only yields `:443`.
- A denied CONNECT still answers 200 and then drops the handshake. Clients see a TLS error, not a
  403 (note 03, E1).
- The Host header inside the tunnel is not checked, because TLS is not decrypted (note 03, E2).
  Domain fronting through a shared CDN is possible for names that share a front end.
- The admin `config_dump` shows stdio `env` values in clear text (note 02, 3e). Fix:
  `adminAddr: "off"`, and a wrapper command that reads the credential from a file (note 04, M3).
- Stats, readiness and data-plane binds default to all interfaces (notes 03 and 04). Fix: set
  `statsAddr` and `readinessAddr` to loopback. The data-plane bind needs network policy; see the
  schema note below.
- The gateway rewrites its config file to add `config.session.key` under `config:`, unless the
  `SESSION_KEY` environment variable is set (note 04, M4a, which corrects notes 01 and 02). With a
  read-only directory and no key, MCP session IDs are not encrypted.
- Env expansion runs over the whole config text, including comments. An unset variable aborts
  startup (note 04, M3; note 01, S1).
- Request bodies are re-serialised (note 01, 1a). Anything that signs the body would break.
- The OAuth token cache subtracts a fixed 15 s safety margin from `expires_in`, so a token with
  `expires_in` of 15 or less is never cached (note 02, 4b).

### Data-plane bind address: from the schema, not tested

Note 03 mentions a `bindAddress` field on binds. Note 04 says a bind has no address field. The
v1.8.1 schema
(<https://raw.githubusercontent.com/agentgateway/agentgateway/v1.8.1/schema/config.md>) says both
are partly right:

- `binds[]`, which the spike used, has no `bindAddress`. The schema marks `binds` as "Deprecated;
  usage of `gateways` and `routes` is recommended instead".
- The newer `gateways.*` form has `bindAddress`: "the IPv4 or IPv6 address to listen on. Use
  `127.0.0.1` or `::1` for loopback. When omitted, listens on all interfaces."

So a data-plane bind could probably be narrowed with the `gateways` form. This was not tested. The
spike's egress config needs `mode: internal` with inline `tcpRoutes`, and note 03 found the
`gateways` form failing on port 443 as a normal user, so moving to it needs its own check. The
baseline stays: confine the port with network policy.

## Not tested

- TLS to the real Anthropic API and real model names (no real key was used).
- `privateKeyJwt`, `audiences`, `resources` and a non-default `authorizationLocation` for OAuth.
- Removing a target that an open MCP session is using, and reload under in-flight calls.
- A ConfigMap-style symlink swap of the config file itself.
- arm64.
- Behaviour under srt and inside a pod.
- Long-run memory.
- The `gateways.*.bindAddress` field (schema only).
- A real MCP client or harness. Only curl handshakes were used. The mandatory header allowlist
  drops every unlisted header, including `mcp-protocol-version`, so it must be re-tested with each
  real harness.
- MCP SSE upstreams, and non-Anthropic providers (OpenAI, OpenAI-compatible), although ADR-0009
  lists them.

## Reproduce

Prerequisites: Linux or WSL with `python3`, `curl`, `openssl` and `ss` (iproute2). Docker is
needed only for the optional OAuth check (4b), which uses a main-branch image. The scripts use
fixed local ports, which must be free: 4000, 4100 to 4125, 4200 to 4240, 4300 to 4321, 9999,
15000, 15020, 15021 (agentgateway defaults) and 19000 to 19302. The scripts copy configs to a
`mktemp -d` directory on the Linux filesystem, because the gateway watches files with inotify and
that does not work on a Windows mount such as `/mnt/c`.

From `spikes/secret-proxies/`, in this order:

```
scripts/fetch-agentgateway.sh   # downloads v1.8.1, checks the sha256, prints the binary path
model-proxy/run.sh              # checks 1a, 1b, 2, S1, S2, S3; prints PASS or FAIL per check
mcp-proxy/run.sh                # checks 3a to 3e, 4a, 4b, 5b; prints PASS, FAIL or SKIP per check
reload-egress/run.sh            # checks 5a, E1 to E4, F; prints PASS, FAIL or SKIP per check
mitigations/run.sh              # checks M1 to M4; prints MITIGATED, NOT-MITIGATED, PARTIAL or SKIP
```

Every script still exits 0 when it prints the expected findings below. They show the weaknesses
the spike found. They do not mean the reproduction is broken.

- `mcp-proxy/run.sh`: `FAIL 3b-no-passthrough-without-auth` and `FAIL 3e-no-secret-exposure`.
- `reload-egress/run.sh`: `FAIL 5a-port-inflight-stream`, `FAIL E2-other-port` and
  `FAIL E2-fronting`.
- `mitigations/run.sh`: `NOT-MITIGATED M1b-mcp-cel-error-alone`, and the `PARTIAL` lines
  `M1b-mcp-cel-error-layered`, `M2-alt-host-backend` and `M3-stdio-inherit`. The `INFO` lines are
  baselines.
- `model-proxy/run.sh`: none. Every line is PASS.

The binary is cached in `~/.cache/workcell-spike-secret-proxies/`. Set `AGENTGATEWAY_BIN` to use
another path (`mcp-proxy/run.sh`, `reload-egress/run.sh` and `mitigations/run.sh`). If it is
set and the file is missing, the script fails. If it is unset, the script calls the fetch
script. Every script clears and rewrites
its own `out/<name>/` directory, and writes a `results.txt` with the printed lines. `out/` is
gitignored.

Checks that need the internet:

- The fetch script (GitHub release download).
- `reload-egress/run.sh`: the real `example.com` and `example.org` CONNECT checks, and the
  `sslip.io` loopback and link-local names. Offline they print SKIP.
- `mitigations/run.sh`: the `https://example.com/` success check and the `sslip.io` names. Offline
  they print SKIP or PARTIAL. The refusal checks still run.
- `mcp-proxy/run.sh` check 4b: pulls the image
  `ghcr.io/agentgateway/agentgateway:v0.0.0-alpha.e739a55b`. It prints SKIP if Docker or the
  image is not available.

Directory map:

```
scripts/fetch-agentgateway.sh   download and verify the release binary
stubs/                          fake Anthropic upstream and helpers for model-proxy
model-proxy/                    config and run.sh for notes 01
mcp-proxy/                      configs, run.sh and MCP/OAuth stubs for note 02
reload-egress/                  configs, run.sh and stubs for note 03
mitigations/                    configs and run.sh for note 04
notes/                          the four evidence notes
out/                            raw evidence, written by the scripts (gitignored)
ADR-proposal.md                 the proposed ADR
```

All keys and tokens in this spike are obviously fake (`sk-test-not-a-real-key`,
`tok-test-*-not-a-real-token`). The spike never used a real credential.
