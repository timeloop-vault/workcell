# 02 - agentgateway as MCP proxy: per-target credentials, OAuth client credentials, hot reload

Run: `./mcp-proxy/run.sh` from WSL (Debian). Binary: the real agentgateway v1.8.1 release
(`agentgateway-linux-amd64`). Backends: local fake MCP servers (`mcp-proxy/stubs/`). Client: curl
doing the MCP handshake by hand. Raw evidence: `out/mcp-proxy/` (gitignored). All token values are
fake (`tok-test-*-not-a-real-token`).

## Verdicts

| Check | Question | Verdict |
|-------|----------|---------|
| 3a | Different backend credential per MCP target | yes |
| 3b-override | Client cannot override a target's `backendAuth` | yes |
| 3b-passthrough | Client `Authorization` is NOT forwarded when a target has no `backendAuth` | **no** (it is forwarded) |
| 3c | stdio target gets its credential by env, `clear_env` hides the gateway env | yes |
| 3d | Token file rotation seen by a running gateway, open session survives | yes (0.6 s) |
| 3e | Token values not exposed in log or admin dump | conditional (HTTP key values redacted; stdio env values are not) |
| 4a | Client-credentials grant toward an MCP target on v1.8.1 | **no** (config rejected) |
| 4b | Same on a post-v1.8.1 main build | yes (image `v0.0.0-alpha.e739a55b`) |
| 5b | Hot reload keeps an open MCP session | yes; invalid config is rejected, old one kept |

## Working config shape (v1.8.1)

See `mcp-proxy/config.yaml`. Differences from the snippet in the brief:

- `mcp: {host: 127.0.0.1:4111, path: /mcp}` fails with `if port or path is set, both must be set;
  otherwise, use only host`. Working form: `mcp: {host: 127.0.0.1, port: 4111, path: /mcp}`.
  (Or `host` alone as a URI.)
- Target-level `policies.backendAuth` is accepted on `mcp` targets (confirmed). The schema says
  target `policies` are "not supported on stdio targets".
- `backendAuth.key` with `value: $TOKEN_A` (env expansion over the whole file) and with
  `value: {file: /abs/path}` both work. `location: {header: {name: Authorization, prefix:
  "Bearer "}}` works.
- stdio: `stdio: {cmd, args, env: {UPSTREAM_TOKEN: "${TOKEN_S}"}, clear_env: true}` works as given.
- The gateway writes `config.session.key` next to the config file at start (warns to set
  `SESSION_KEY`). Harmless in the tmpdir.
- Federated tool names are `<target>_<tool>`: `a_echo b_echo c_echo s_env_probe`.
- A client request that arrives on `/` is fine; no path match is needed on a bare route.

## 3a - per-target credential

```
tools=[a_echo b_echo c_echo s_env_probe]
stub a saw 'Bearer tok-test-a-not-a-real-token'   (from env TOKEN_A)
stub b saw 'Bearer tok-test-b-not-a-real-token'   (from file token_b)
cross-leak=0
```

The gateway opens its own session to every target when the client initializes (fan-out): each stub
sees `initialize`, `notifications/initialized`, `tools/list` carrying that target's credential.
`tools/call` goes only to the target named by the prefix. The `Host` header is passed through
unchanged (`localhost:4100`). The gateway adds `mcp-method`.

## 3b - what the sandboxed client can do

The client sent `Authorization: Bearer tok-client-supplied` and `x-probe: probe-1` on every call.

```
stub a: authorization=[Bearer tok-test-a-not-a-real-token] x-probe=[probe-1]
stub b: authorization=[Bearer tok-test-b-not-a-real-token] x-probe=[probe-1]
stub c (no backendAuth): authorization=[Bearer tok-client-supplied] x-probe=[probe-1]
```

- Where a target has `backendAuth.key`, the gateway's credential replaces the client's header.
  The client cannot override it.
- Where a target has no `backendAuth`, the client's `Authorization` goes upstream untouched, and
  so does every other client header (`x-probe`).

Security consequence: the sandboxed client can smuggle credentials to a no-auth target, and any
extra header reaches every upstream. For the design: give every target an explicit `backendAuth`
(even a dummy), or strip client headers with a route policy (not tested here), or make the
client side unable to hold credentials in the first place (ADR-0003 already says it cannot).

## 3c - stdio target

```
{"env_names": ["LC_CTYPE", "UPSTREAM_TOKEN"], "upstream_token_matches": true}
```

The gateway process had `TOKEN_A`, `TOKEN_S` and `GW_CANARY_SECRET` in its environment. The child
saw only `UPSTREAM_TOKEN` (plus `LC_CTYPE`, which Python adds itself). `clear_env: true` works.

## 3d - rotate token B (atomic rename of the watched file)

```
stub b saw new token after 0.58s; old session still answered (tools/call ok)
state_manager  resource changed, reloading  resource="file:/tmp/.../token_b"
state_manager  loaded config from File("/tmp/.../config.yaml")
```

A change to a referenced file triggers a full config reload, not a partial refresh. The session
opened before the rotation kept working and the next upstream request carried the new token.

## 3e - exposure

- Gateway log (info level): zero `tok-test` hits. Request log lines carry no headers.
- Admin dump: `GET http://127.0.0.1:19100/config_dump` (200). `backendAuth.key.value` is shown as
  `"<redacted>"` for both the env-expanded and the file-based key.
- But the stdio target's env is shown in clear text in the dump:
  `"env": {"UPSTREAM_TOKEN": "tok-test-s-not-a-real-token"}`.

So: any secret passed through a stdio target `env` is readable by whoever can reach the admin
port. Bind the admin address to loopback only (default) and keep the admin port out of the
sandbox, or avoid stdio env for secrets.

## 4a - client credentials on v1.8.1

Schema at v1.8.1 lists `backendAuth` variants: passthrough, key, gcp, aws, azure, credentials,
jwtSign, oauthTokenExchange, crossAppAccess. The words `clientCredentials` and `client_credentials`
do not occur in it. A config using `backendAuth.oauthClientCredentials` fails to load:

```
Error: binds[0].listeners[0].routes[0].backends[0]: data did not match any variant of untagged
enum BackendAuthCompat at line 16 column 9
exit=1
```

`oauthTokenExchange` is RFC 8693 token exchange, not a client-credentials grant, so it is not a
substitute. Working around it on v1.8.1 means a separate token-minting sidecar plus
`backendAuth.key` with a file the sidecar rewrites (3d shows file rotation works).

## 4b - post-v1.8.1 build (no compile)

A prebuilt image exists: `ghcr.io/agentgateway/agentgateway:v0.0.0-alpha.e739a55b` (tags
`v0.0.0-alpha.<commit8>` are per-commit main builds; latest tags are Dec 18, PR #4861 merged
Dec 11). Image version string `0.0.0-alpha.e739a55b`, 44 MB, entrypoint `/app/agentgateway`.
Config: `mcp-proxy/config-oauth.yaml` (the shape in the brief worked unchanged):

```yaml
backendAuth:
  oauthClientCredentials:
    host: 127.0.0.1:4120        # host:port in one string
    path: /token
    clientAuth: {clientId: client-test-not-real, clientSecret: {file: /cfg/client_secret},
                 method: clientSecretBasic}
    scopes: [scope-a, scope-b]
    cache: {maxEntries: 100}
```

Evidence (token stub):

```
path=/token grant_type=client_credentials auth=client_secret_basic basic_user=client-test-not-real
scope=scope-a scope-b secret_in_form=False
upstream saw: Bearer at-test-not-a-real-token
target o: 5 upstream requests, 1 grant (cached)
clientSecretPost: seen as client_secret_post
target r (expires_in=20): 1 grant, then 2 grants after 7 s
```

- Caching: the gateway subtracts a fixed 15 s safety margin from `expires_in` (source:
  `CACHE_SAFETY_MARGIN` in `oauth/cache.rs`). A token with `expires_in <= 15` is never cached
  (first try with 15 gave 3 grants for 4 requests). Real IdPs issue 300 s or more, so this is fine.
- Neither the client secret nor the access token appears in the container log.
- Not tested: `privateKeyJwt`, `audiences`, `resources`, a non-default `authorizationLocation`.

## 5b - hot reload with an open session

Reload trigger: write the new file and `mv` it over the config (watched by inotify, hence the
Linux tmpdir). Log: `state_manager loaded config from File(...)`.

```
old session (opened before reload): tools/call a_echo ok
old session tools/list after reload: includes d_echo (the new target)
new session: tools/list includes d_echo; d_echo call ok
```

- The open MCP session survives a reload and picks up the added target. After the reload no new
  upstream `initialize` reached stub a for the old session (the single extra `initialize` is the
  new session's own).
- Invalid config (`listeners: [ {{{ not valid`):

```
error  state_manager  Failed to reload config: binds[0].listeners[0]: invalid type: map,
expected field identifier at line 3 column 17
```

  The gateway kept running and kept serving the previous (valid) config: an existing session and a
  brand-new session both still listed `a b c d s` tools.
- Not tested: removing a target that an open session is using, or reload under in-flight calls.

## Surprises and caveats

- Client headers pass through to targets without `backendAuth` (3b).
- stdio env values appear in the admin `config_dump` in clear text (3e).
- Editing a referenced key file is treated as a whole-config reload (3d).
- Docker here is colima (a VM). `--network host` is the VM's network, not WSL's, and bind mounts
  must be under `$HOME`. The 4b container therefore runs with `-p 127.0.0.1:4100:4100` and reaches
  the stubs at `host.docker.internal`, not with `--network host`.
- The first GET probe to the MCP listener returns 406 and logs an error line; harmless.
- Only v1.8.1 was used for checks 3 and 5b; 4b used a main build only for the OAuth feature.
