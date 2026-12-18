# 04: closing four weaknesses by configuration alone

Real agentgateway v1.8.1 (same static binary as notes 02 and 03), run in WSL Debian by
`mitigations/run.sh`. It prints one line per check (MITIGATED, NOT-MITIGATED, PARTIAL; INFO lines
reproduce the original weakness first). Raw evidence is in `out/mitigations/` (gitignored). All
tokens are fake (`tok-test-...-not-a-real-token`). Configs are in `mitigations/configs/`. Field
names come from the v1.8.1 `schema/config.md`; behaviour comes from the runs.

## Summary

| Id | Weakness | Verdict | The fix |
|---|---|---|---|
| M1a | client headers reach no-auth MCP target | MITIGATED | route `requestHeaderModifier.remove` |
| M1a | same on the `llm:` route | MITIGATED | `llm.policies.transformations.request.remove` |
| M1b | allowlist instead of denylist, MCP | MITIGATED, with a fail-open catch | route `transformations.request.replace` (CEL) |
| M1b | allowlist, `llm:` | MITIGATED | `llm.policies.transformations` `conditional` + `replace` |
| M2 | egress port not pinned | MITIGATED | `dynamic.target` CEL on `destination.port` |
| M2 | loopback/link-local refusal in pinned config | MITIGATED (still holds) | unchanged |
| M3 | admin exposure | MITIGATED | `adminAddr: "off"` + loopback `readinessAddr`/`statsAddr` |
| M3 | stdio secret out of config and dump | MITIGATED via wrapper; PARTIAL via inheritance | `sh -c` reads a 0400 file |
| M4a | read-only config dir | MITIGATED | env `SESSION_KEY` |
| M4b | Kubernetes secret-volume rotation | MITIGATED | works as is, 0.35 s |

## M1: client header smuggling

Reproduced first (baseline): a target with no `backendAuth` gets the client's `Authorization`,
`Cookie`, `x-api-key` and `x-probe`. On the `llm:` route `Cookie` and `x-probe` reach the
provider; `Authorization` does not (the gateway drops it itself), and `x-api-key` is always
replaced by the configured key.

### M1a: denylist, MITIGATED

```yaml
routes:
- policies:
    requestHeaderModifier:
      remove: [authorization, cookie, x-api-key]
  backends: [{mcp: {targets: [...]}}]
```

The route policy runs before the target's `backendAuth`, so the injection is not broken:

```
c (no backendAuth): authorization=[<absent>] cookie=[<absent>] x-api-key=[<absent>] x-probe=[probe-1]
a (backendAuth):    authorization=[Bearer tok-test-a-not-a-real-token]
```

`x-probe` still passes: a denylist only removes what it names. For the `llm:` block the key is
different. It has no `requestHeaderModifier`; use `transformations`:

```yaml
llm:
  policies:
    transformations:
      request:
        remove: [authorization, cookie, x-probe]
```

Evidence: upstream saw `x-api-key=[sk-test-not-a-real-key]`, cookie and x-probe absent, HTTP 200.

### M1b: allowlist, MITIGATED with one sharp edge

The schema has no allow-list field, but `transformations.request.replace` takes a CEL
expression that "computes the full set of headers, replacing all existing headers". Return a map
and everything not in it is dropped.

```yaml
policies:
  transformations:
    conditional:
    - condition: '"mcp-session-id" in request.headers'
      request:
        replace: '{"content-type": request.headers["content-type"], "accept": request.headers["accept"], "mcp-session-id": request.headers["mcp-session-id"]}'
    - request:
        replace: '{"content-type": request.headers["content-type"], "accept": request.headers["accept"]}'
```

Evidence (MCP): target c received only `accept content-length content-type host mcp-method
mcp-name mcp-session-id` (the last is the gateway's own upstream session). Target a got the same
plus the injected `authorization`. `x-probe`, `cookie`, `x-api-key`, `mcp-protocol-version` were
gone and `initialize`, `tools/list` and two `tools/call` all worked.

Things learned on the way (attempts and errors):

- A plain `replace` with only `content-type` and `accept` broke every session: `mcp-session-id`
  was stripped before the gateway read it, so `tools/call` returned nothing. The conditional
  above fixes it. This is why the session header is on the list.
- An absent header cannot be named in a map literal. `request.headers["x"]` on a missing key is a
  CEL error. Use `conditional` with `"name" in request.headers`, one branch per optional header.
  The same works for the LLM route: `anthropic-beta` is forwarded only when the client sent it.
- Map concatenation (`{...} + {...}`) and `request.headers.filter(k, ...)` did not give a usable
  result; both silently did nothing (fail open, see below). `in`, `has(request.headers.accept)`,
  `size()` and the ternary `?:` evaluate fine.
- FAIL OPEN: if the `replace` expression errors, the gateway logs nothing at info level and
  forwards the request with all headers unchanged. Evidence: a `replace` that indexes a missing
  `x-needed` header let `Authorization: Bearer tok-client-supplied`, the cookie and `x-probe`
  through. This is the reason to layer both policies (below), and to have a test that checks the
  headers a target actually receives, as `run.sh` does.
- Layered (`requestHeaderModifier.remove` plus `transformations.replace` on the same route):
  both apply. With a broken expression the remove list still held (auth, cookie, x-api-key
  absent) and only `x-probe` leaked.

LLM route allowlist: upstream saw `anthropic-version content-length content-type host x-api-key`
(key injected), and `anthropic-beta` only in the run where the client sent it.

Recommendation: use the layered form on every route, and keep the denylist as the safety net.

## M2: egress port pinning, MITIGATED

`tcpRoutes[].backends[].dynamic.target` is a CEL expression over `destination.*`;
`destination.hostname` is the sniffed SNI and `destination.port` is the CONNECT port.

```yaml
tcpRoutes:
- name: allowlist
  hostnames: [example.com]
  backends:
  - dynamic:
      target: 'destination.port == 443 ? destination.hostname + ":443" : ""'
```

Attempts, in order:

| Attempt | Result |
|---|---|
| `target: 'destination.hostname + ":443"'` | pins: `:8443` is dialled as `example.com:443` and answers 200. Safe but not refused |
| `target: 'destination.port == 443 ? destination.hostname + ":443" : "refused.invalid:1"'` | refuses, but via a DNS lookup of a made-up name |
| same with `""` as the else branch (final) | refuses before any lookup or dial |
| `host: example.com:443` backend per name | pins like the first row, never refuses; dials 443 whatever the client asked |

Evidence of the final form:

```
curl -x http://127.0.0.1:4320 https://example.com/       -> http=200   endpoint=example.com:443
curl -x http://127.0.0.1:4320 https://example.com:8443/  -> curl rc=35 (SSL_ERROR_SYSCALL)
curl -x ... https://example.com:22/                      -> rc=35
openssl s_client -proxy ... -connect example.com:80      -> unexpected eof (nothing dialled)
gateway: error ... tls.sni=example.com error="processing failed: dynamic backend target \"\": invalid host:port: "
gateway: error ... tls.sni=example.org error="route not found"
dials to example.com:80, :8443, :22: 0
```

Baseline in the same run, with the unpinned config from note 03: `endpoint=example.com:80` dialled.

Loopback and link-local refusal still holds with the CEL target. Names `localhost`,
`127.0.0.1.sslip.io` and `169.254.169.254.sslip.io` on the allowlist: all three gave
`dynamic backend resolved to a prohibited address`. Control with
`config.backend.allowDynamicLoopback: true`: no refusals, so the refusal is that setting.

Offline, the refusal checks and the `localhost` check still run (they never need the network);
only the 200 check and the `sslip.io` names SKIP.

## M3: admin exposure

### Admin off, MITIGATED

```yaml
config:
  adminAddr: "off"               # quoted: bare off is a YAML boolean
  readinessAddr: 127.0.0.1:19301
  statsAddr: 127.0.0.1:19302
```

```
default (no config block):  [::1]:15000 127.0.0.1:15000 *:15020 *:15021 *:4300
admin off, loopback addrs:  127.0.0.1:19301 127.0.0.1:19302 *:4300      (ss -ltnp, gateway PID only)
config_dump on 19300: connection refused; readiness and stats answer on 127.0.0.1,
  not on the WSL eth0 address
hot reload with admin off: new target d appeared in tools/list after the file write
```

The default confirms the weakness: stats (15020) and readiness (15021) are on all interfaces.
Caveat: the data-plane `binds[].port` listener is also on all interfaces (`*:4300`). There is no
address field on a bind in the schema, so confine it with the network (container network
policy, or only publish the port you mean to).


> Correction: the v1.8.1 schema has a `bindAddress` field on the `gateways` form (not on the
> deprecated `binds[]` form the spike used), so a bind can be narrowed there. From the schema, not
> tested. See "Data-plane bind address" in the README.

### stdio credential out of the config text

| Variant | In config text | In `config_dump` | In gateway env | Child env |
|---|---|---|---|---|
| `env: {UPSTREAM_TOKEN: "${TOKEN_S}"}`, `clear_env: true` | no | YES, clear text | yes | token only |
| no `env`, `clear_env: false`, variable inherited | no | no | yes | whole gateway env (29 names incl. unrelated secrets) |
| wrapper `sh -c` reading a 0400 file | no | no (file path only) | no | token plus `PWD`, `LC_CTYPE` |

Verdicts: the `${VAR}` form is the known leak. Inheritance is PARTIAL: the dump is clean, but
every secret the gateway holds reaches the child. The wrapper is MITIGATED:

```yaml
stdio:
  cmd: sh
  args: ["-c", 'UPSTREAM_TOKEN=$(cat /run/secrets/stdio_token) exec python3 server.py']
  clear_env: true
```

The dump shows the command line (with the path, not the value). With `adminAddr: off` the dump
is unreachable anyway; the wrapper keeps the secret out of it if admin is ever turned on.

Other finding: `${NAME}` is expanded in the raw config text, comments included. A comment that
contained `${VAR}` made the gateway refuse to start with `environment variable not found`.

## M4: read-only config and Kubernetes secret mounts

### M4a: read-only config directory, MITIGATED

Correction to note 02: the gateway does not write a separate `config.session.key` file. It
rewrites the config file itself, adding `config.session.key` under `config:`:

```
writable dir:  config.yaml gains   session:  key: <64 hex>   (a comment says changing it invalidates sessions)
```

With the directory and file `chmod a-w` and a non-root user:

- No `SESSION_KEY`: it starts and serves, but warns
  `failed to write generated session key ... Permission denied` and
  `no session key configured; MCP session IDs are not encrypted`. Sessions work, unencrypted.
- With `SESSION_KEY=<64 hex chars>` (format from the schema: `openssl rand -hex 32`): starts,
  serves, nothing written, no warning. Verdict MITIGATED.

`config.session.key` also accepts `disabled` (sessions unencrypted, no warning), per the schema;
not run here. Do not set the key in the config text, it would sit in the manifest.

### M4b: Kubernetes secret-volume rotation, MITIGATED

Layout, as the kubelet makes it: `secret/token -> ..data/token`, `..data -> ..2026_12_18_a`.
Config uses `value: {file: <dir>/token}`. Rotation: make `..2026_12_18_b/token`, then
`ln -sfn ..2026_12_18_b ..data_tmp; mv -T ..data_tmp ..data`.

```
before: Authorization: Bearer tok-test-b1-not-a-real-token
after:  Authorization: Bearer tok-test-b2-not-a-real-token   seen 0.35 s after the swap
log:    one "loaded config" line; the old MCP session kept working
```

So the 5 s bound is met with room. As in note 02, a key-file change is a whole-config reload.

## Surprises

- `replace` fails open on a CEL error, silently. Layer it with the denylist and test it.
- `replace` strips `mcp-session-id` unless the allowlist lists it.
- Stats and readiness default to all interfaces; the data-plane bind is on all interfaces and
  cannot be narrowed by config. (Correction: it can, on the `gateways` form. See the note above
  in the bind caveat.)
- `${VAR}` is expanded inside comments.
- The session key goes into the config file itself (note 02 said a sibling file).
- Not tested: a Kubernetes ConfigMap mount for the config file itself (the same symlink swap
  applied to the watched config path).
