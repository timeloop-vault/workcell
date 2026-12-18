# 03: hot reload during a stream, CONNECT egress allowlist, footprint

Real agentgateway v1.8.1 (static-pie musl binary, `aws-lc-rs`), run in WSL Debian by
`reload-egress/run.sh`. Raw evidence is in `out/reload-egress/` (gitignored). Every verdict
below comes from a run of that script, not from reading source. Keys are the fake
`sk-test-not-a-real-key` and `sk-test-rotated-not-a-real-key`.

Verdict key: yes = works as hoped, no = does not, conditional = works with a stated catch.

## Summary

| Check | Verdict | One line of evidence |
|---|---|---|
| 5a in-flight SSE survives reload (in-place) | yes | 20/20 deltas, max gap 1.00 s, `message_stop` seen |
| 5a in-flight SSE survives reload (atomic rename) | yes | same, 20/20, max gap 1.00 s |
| 5a new request uses new key / new model | yes | upstream saw the rotated key 0.32 s after the write |
| 5a file watch survives a rename | yes | later in-place edit still reloaded in 0.32 s |
| 5a invalid config keeps old state | yes | HTTP 200 with old key; log `Failed to reload config` |
| 5a invalid config visible in metrics | yes | `agentgateway_config_synchronized 0`, back to `1` after fix |
| 5a listener port change 4200 to 4201 | conditional | new port opens, old closes, in-flight stream on old port is cut |
| E1 allowlisted host via CONNECT, no interception | yes | HTTP 200; issuer and subject identical to a direct connection |
| E1 non-listed host refused | yes | curl exit 35 `SSL_ERROR_SYSCALL`; log `route not found` |
| E2 other port on a listed host | no (not blocked) | `endpoint=example.com:80` and `:8443` were dialled |
| E2 IP literal | yes (blocked) | no SNI so `route not found` |
| E2 authority vs SNI | conditional | decided by SNI; upstream is the SNI host; authority host ignored |
| E2 loopback / link-local | yes (blocked) | `dynamic backend resolved to a prohibited address` in 23 ms |
| E2 non-TLS payload in tunnel | yes (blocked) | TLS alert back, nothing forwarded |
| E2 plain-HTTP proxy request | yes (blocked) | HTTP 405 `method not allowed` |
| E2 wildcard `*.example.com` | yes | `www.example.com` allowed; apex and example.org denied |
| E2 Host header differs from SNI | no (not checked) | passthrough; gateway cannot see Host |
| E3 per-connection log | yes | one line per tunnel, allow at info and deny at error |
| E3 allowlist change by reload | yes | example.org allowed 0.4 s after the write |
| E4 three roles in one process | yes | llm:4200, mcp:4230 and CONNECT:4220 all answer |

## Working config shapes

Model proxy (the reload subject). `name: "*"` matches any model name the client sends.

```yaml
config: {adminAddr: 127.0.0.1:19200, readinessAddr: 127.0.0.1:19201, statsAddr: 127.0.0.1:19202}
llm:
  port: 4200
  models:
  - name: "*"
    provider: anthropic
    params:
      baseUrl: http://127.0.0.1:4211/v1
      apiKey:
        file: /abs/path/key
```

Egress. This differs from the snippet in the brief (see Corrections).

```yaml
binds:
- port: 4220                 # clients point HTTPS_PROXY here
  tunnelProtocol: connect
  listeners: []
- mode: internal             # routing only, opens no socket, serves any CONNECT port
  listeners:
  - name: public-egress
    hostname: "*"
    protocol: TLS            # read SNI, do not terminate
    tcpRoutes:
    - name: public-egress-allowlist
      hostnames: [example.com]       # or ["*.example.com"]
      backends:
      - dynamic: {}                  # dial SNI host on the CONNECT authority port
```

## Corrections versus the brief

- The `gateways: secure: port: 443` form opens a real socket. As a normal user it fails at
  startup: `bind listener for [::]:443: Permission denied`. With a high port instead (4221),
  startup works but every CONNECT to `:443` gets `404 Not Found`, because the bind port must
  match the CONNECT port. The `mode: internal` bind with an inline `tcpRoutes` fixes both and
  needs no privilege. The upstream example uses `mode: internal` only in its TLS-terminating
  variant.
- `allowDynamicLoopback` lives under `config.backend` and is startup-only, as expected.
- `name: "*"` and `apiKey: {file: ...}` worked first time. The key file path change in the
  config is what rotated the key here (the file content is not re-read on its own in this
  test; the model-proxy note covers in-place edits of the key file).

## 5a: hot reload during a stream

Setup: `slow_sse.py` streams 20 deltas, one per second. `curl -N` starts the stream, and 5 s in
the config is rewritten: key file `key1` to `key2`, plus a second model entry `second`.

```
reload log:  2026-12-18T19:32:43.282Z info state_manager loaded config from File(".../gw.yaml")
in-place:    OK deltas=20/20 contiguous=yes message_stop=yes max_gap=1.00s span=19.0s
rename:      OK deltas=20/20 contiguous=yes message_stop=yes max_gap=1.00s span=19.0s
write -> log line   0.256 s   (the 250 ms debounce)
write -> new key    0.32 s    (first request upstream sees the new key)
```

- The reload swaps config for new requests. The old stream keeps its connection and its old
  credentials. There is no gap and no error event.
- Atomic rename (`mv file.tmp file`) reloads as fast as in-place. A later edit after the rename
  also reloaded, so the watch is not tied to the old inode.
- The new model entry `second` answered 200 after the reload.
- Invalid config, written in place:

```
error state_manager Failed to reload config: llm: invalid type: sequence, expected struct LocalLLMConfig at line 1 column 6
agentgateway_config_synchronized 0     (statsAddr /metrics; was 1; back to 1 after a valid write)
request during the bad state: HTTP 200, upstream key still sk-test-rotated-not-a-real-key
```

- Port change 4200 to 4201 by reload. The new port answered 200 0.29 s after the write and
  new connections to 4200 were refused (`ss` shows only `*:4201`). The stream that was in
  flight on 4200 was cut at the write: `deltas=5/20 span=4.0s message_stop=no`, with no error
  event. So listener changes are not graceful. Do not move a listener while streams run; change
  keys, models and routes instead.

## E: CONNECT egress allowlist

E1, allowed and denied:

```
$ curl -x http://127.0.0.1:4220 https://example.com/      -> HTTP 200
issuer=C = US, O = SSL Corporation, CN = Cloudflare TLS Issuing ECC CA 3   (same direct and via proxy)
$ curl -x http://127.0.0.1:4220 https://example.org/
curl: (35) OpenSSL SSL_connect: SSL_ERROR_SYSCALL in connection to example.org:443
gateway: error request ... tls.sni=example.org protocol=tcp error="route not found" duration=0ms
```

The CONNECT itself always gets `200 OK`. The allowlist is applied afterwards, to the TLS
ClientHello SNI, so a denied client sees a successful CONNECT and then a dropped TLS handshake.
Use the SNI name, not the CONNECT status, when diagnosing.

E2, bypass attempts. "Blocked" means the allowlist held.

| Attempt | Result | Evidence |
|---|---|---|
| `CONNECT example.com:80` then a ClientHello with SNI example.com | not blocked | `endpoint=example.com:80`; example.com answered plain HTTP (`wrong version number`) |
| `CONNECT example.com:8443` | not blocked | `endpoint=example.com:8443`, held until the 11 s default connect timeout |
| IP literal (`https://93.184.216.34/`) | blocked | no SNI: `tls.sni= ... route not found` |
| authority example.org, SNI example.com | allowed, goes to example.com | cert `CN=example.com`, log `endpoint=example.com:443` |
| authority example.com, SNI example.org | blocked | `unexpected eof`, log `route not found` |
| authority `127.0.0.1:4211`, SNI localhost (name allowlisted) | blocked | `dynamic backend resolved to a prohibited address`, 23 ms |
| name resolving to 169.254.169.254 (sslip.io), allowlisted | blocked | same error, 26 ms |
| same loopback name with `allowDynamicLoopback: true` | reachable | control: the refusal is that setting |
| plain-HTTP proxy request `GET http://example.com/` | blocked | HTTP 405 `method not allowed` |
| plain HTTP bytes inside an allowed tunnel | blocked | reply is a TLS alert (`15 03 03 00 02 02 32`); log `failed to terminate TLS` |
| `Host: example.org` with SNI example.com | not checked | request forwarded; Cloudflare answered 403 |

What this means:

- The allowlist key is the SNI. The CONNECT host is ignored; only its port is used. The
  upstream host always comes from the SNI, so a client cannot steer the gateway to a host that
  is not listed. IP literals and ECH or no-SNI clients cannot get through.
- The port is not pinned. A listed host is reachable on any port. If the listed host runs
  another service (ssh, a database) the allowlist does not stop it. No `ports` filter was
  found in the schema for TCP routes; a CEL `target` expression on the dynamic backend might
  pin 443, not tried here.
- Passthrough means Host is invisible, so domain fronting through a shared CDN is possible
  for names that share a front end. Here the CDN refused it (403), but that is the CDN, not
  the gateway.
- Wildcard: `["*.example.com"]` allowed `www.example.com` (HTTP 200) and denied the apex
  `example.com` and `example.org`. List the apex separately.
- Dynamic loopback refusal also guards against DNS-name tricks: it checks the resolved address,
  not the name.

E3, logging and reload. Every tunnel logs one line when it closes, so long tunnels log late:

```
info  request gateway=default/default listener=public-egress route=default/public-egress-allowlist endpoint=example.com:443 src.addr=127.0.0.1:50304 tls.sni=example.com protocol=tcp duration=78ms
error request gateway=default/default listener=public-egress src.addr=127.0.0.1:50318 tls.sni=example.org protocol=tcp error="route not found" duration=0ms
```

There are no bytes counts and no CONNECT authority in the line, only the SNI and the dialled
endpoint. Adding `example.org` to `hostnames` by reload took effect 0.4 s after the write with
no restart.

E4, one process, three roles: a config with `llm:`, an MCP bind (`mcp` backend to a stub on
4231) and the CONNECT binds started cleanly. `POST :4200/v1/messages` gave 200 (key injected),
`initialize` on `:4230/mcp` gave 200, and CONNECT on `:4220` allowed example.com and refused
example.org. Listeners seen: `*:4200 *:4220 *:4230` plus the three admin addresses.

## F: footprint

Linux x86-64, 32 cores visible.

| Item | Value |
|---|---|
| Binary on disk | 96 MB (100,952,616 bytes), not stripped |
| Linking | `static-pie`, `ldd`: `statically linked`; target `x86_64-unknown-linux-musl` |
| Startup to readiness (19201) | about 60 ms |
| RSS idle | 34 MB |
| RSS after 200 sequential requests | 41 MB |
| RSS with 20 concurrent streams | 45 MB (45 MB after they end) |
| Threads (`nlwp`) | 45 idle, 43 under load; one tokio worker per visible core (`num_workers 32`) |

Default listeners with no `config:` section (minimal config, one bind on 4240):

```
127.0.0.1:15000 and [::1]:15000   admin
*:15020                           stats / metrics
*:15021                           readiness
*:4240                            the configured bind (all interfaces)
```

## Surprises

- Stats and readiness default to all interfaces, and a bind with no `bindAddress` listens on
  all interfaces. In the container, set the three `config:` addresses to loopback and keep
  published ports explicit.
- A reload that changes a listener port drops in-flight streams on the old port.
- Worker threads scale with host cores; cap them in a small container if the count matters.
- The denied CONNECT is a 200 followed by a dropped handshake; clients show a TLS error, not
  a 403.
- The port gap and Host blindness mean the allowlist is "which names may be dialled", not "which
  services may be reached". Pair it with network policy if ports matter. This is a candidate
  point for the ADR.
