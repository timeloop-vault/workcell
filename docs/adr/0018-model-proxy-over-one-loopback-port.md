# 0018. Model proxy in the same container: one allow-listed loopback port

- Status: Accepted
- Date: 2026-12-19
- Amended: 2026-12-20 (ADR-0020, Accepted, closes the stats and readiness gap and adds
  subscription token injection to the generated file)
- Amended: 2026-12-23 (ADR-0037, Accepted: the loopback literal comes from `model_loopback_port`,
  not from `allowed_domains`)

## Context

[ADR-0017](0017-harness-environment-contract.md) (item 5 and "Not tested / known gaps") recorded a
blocker. A harness inside srt could not reach a model proxy that runs in the same container, which
is where [ADR-0001](0001-one-container.md) and
[ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md) put it. ADR-0017 measured the
refusal and left the fix to the proxy slice.

The mechanism, read from the srt 0.0.83 source (the refusals, the exemption and the `NO_PROXY`
bypass were then measured in the live runs below; the exact `NO_PROXY` value and the Linux
settings were only read):

- Both srt proxies, HTTP and SOCKS, run a guard after DNS resolution. It drops loopback,
  unspecified, link-local, multicast and cloud-metadata addresses, and the host's own interface
  addresses. The proxy dials only an address that survives the guard, so DNS rebinding cannot get
  around it.
- An IP literal with a port in `allowedDomains`, such as `127.0.0.1:4000`, is exempt from the
  guard. A hostname that resolves to exactly that address and port is then let through.
- srt sets `NO_PROXY` in the sandbox to
  `localhost,127.0.0.1,::1,169.254.0.0/16,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16`. A base URL
  with such a host bypasses srt's proxy. The sandbox has no network interface, so the call fails.
- On Linux the srt settings `allowLocalBinding` and `allowUnixSockets` are ignored (read from the
  source, not run).

Constraints from earlier ADRs:

- [ADR-0003](0003-no-secrets-in-the-sandbox.md): no secret value inside the sandbox. The proxy
  layer holds secrets and injects them.
- [ADR-0001](0001-one-container.md): exactly one container.
- [ADR-0011](0011-claude-subscription-auth.md): the harness gets a placeholder token. The model
  proxy holds the real credential.
- [ADR-0012](0012-sandbox-runtime-in-the-pod.md): srt runs in the pod with custom seccomp and
  AppArmor profiles. This ADR leaves them as they are.
- [ADR-0016](0016-workcell-config-and-generator.md): the generator turns a root `workcell.yaml`
  into a fixed output tree. Secrets are named, each with one source.

The project owner chose the approach on 2026-12-19: open one loopback port in srt's allow-list and
keep ADR-0001. "Sandbox" means the srt instance that wraps a harness, not the container.

## Decision

A harness inside srt reaches the in-container model proxy through exactly one allow-listed
loopback address and port. srt's allow-list and address guard stay on for everything else.

### 1. The srt allow-list

For a Claude Code agent under the srt sandbox, `allowed_domains` holds two entries for the model
proxy:

- the dotted hostname from `model_proxy.url`, such as `model-proxy.workcell.internal`;
- the literal `127.0.0.1:<port>`, where the port is the one in the URL.

Both are needed. The hostname alone fails, because the guard refuses its loopback address. The
literal alone fails, because the hostname is then not on the list. The base URL uses the hostname,
for example `http://model-proxy.workcell.internal:4000`. It does not use the IP, because
`127.0.0.1` is in `NO_PROXY` and the call would bypass srt's proxy. The generator appends the
literal once, after the host, and keeps the configured order. For opencode neither entry is added,
as today ([ADR-0017](0017-harness-environment-contract.md), item 8).

### 2. agentgateway's model listener

agentgateway runs in the same container and its model (LLM) listener binds to `127.0.0.1` on that
port. This is the `gateways.<name>.bindAddress` form with `llm.gateways: <name>`, which was
measured. The default binds all interfaces, which would offer a key-injecting port to the pod
network. The listener must therefore always be bound to loopback.

### 3. Config: `model_proxy.gateway`

`workcell.yaml` gets an optional `gateway` section under `model_proxy`:

```yaml
secrets:
  example-model-key:
    file: /run/secrets/example-model-key
model_proxy:
  url: http://model-proxy.workcell.internal:4000
  gateway:
    provider: anthropic
    secret: example-model-key
    upstream: https://api.example.com/v1
```

- `provider` is required. `anthropic` is the only value for now.
- `secret` is required and must name an entry in `secrets`. If it has a `file` source, the path
  must be absolute and may not contain control characters.
- `upstream` is optional. It is the base URL of the model API. A path such as `/v1` is allowed. It
  passes the same URL checks as `model_proxy.url`, except that srt's host rules do not apply, and
  it may not contain control characters.
- Without `gateway`, nothing changes. The model proxy may be somewhere else, such as another pod
  behind a Service name, as in ADR-0017.
- With `gateway`, `url` is both the harness's base URL and the gateway's listen port. The scheme
  must be `http`, since the hop is loopback inside the container. The port is required. The URL
  has no path (or a single `/`). Unknown keys are refused. The existing srt host rules for `url`
  stay.
- Errors never quote a URL or a secret source.

### 4. Generated output

With `gateway` present the generator writes `agentgateway/config.yaml`, for both harnesses. It is
deterministic. It holds the loopback-bound listener, the model route and the key reference:

```yaml
gateways:
  models:
    port: 4000
    bindAddress: "127.0.0.1"
llm:
  gateways: models
  models:
  - name: "*"
    provider: anthropic
    params:
      baseUrl: https://api.example.com/v1
      apiKey:
        file: /run/secrets/example-model-key
```

- `baseUrl` appears only when `upstream` is set.
- The key is a reference only. A `file` source is written as the path. An `env` source is written
  in agentgateway's environment form, `$NAME`. The file never holds a value.
- In `engine.json`, with the srt sandbox, a `file` source of the gateway's secret is appended to
  `deny_read`, when it is not there already. The harness cannot read the key file. Measured for a
  single file: srt binds an empty device over it. Listing its directory and reading a sibling
  file still work.
- With sandbox `none`, nothing is added to the sandbox config. The agentgateway file is still
  written.
- Claude Code's environment is unchanged: `ANTHROPIC_BASE_URL` is the URL and
  `CLAUDE_CODE_OAUTH_TOKEN` is the placeholder.

### 5. Deployment contract

This is documented here and is not code:

- The hostname in `url` resolves to `127.0.0.1` inside the container, for example through pod
  `hostAliases` or a hosts entry.
- agentgateway is started with the generated file.
- The secret file is mounted where `secrets` says.

### 6. Effect on the sandbox boundary

This change opens a path out of the sandbox, so the effect is stated in full.

What is opened:

- Exactly one loopback address and port, `127.0.0.1:<port>`, to whatever listens there. The
  harness can open a connection to it through srt's proxy. It is meant to be agentgateway's model
  listener.

What stays closed:

- Every other loopback port. Measured: the stub on 4010 and agentgateway's 15000, 15020 and 15021
  all gave 403, as did other `127.0.0.1` ports.
- The container's own addresses (the pod IP), `localhost` and `[::1]`.
- Every name and address that is not on the allow-list.
- srt's allow-list and address guard stay on. Nothing is turned off. The new entry is one exempt
  literal.
- The AppArmor and seccomp profiles are unchanged ([ADR-0012](0012-sandbox-runtime-in-the-pod.md)).
  No capability, syscall or file permission is added.

Why the loopback bind matters: if the listener bound all interfaces, the key-injecting port would
also be offered to the pod network. Anything that could reach the pod could then spend the key.
The generated file therefore always sets `bindAddress: 127.0.0.1`.

What this does not change: the sandbox still holds no secret value. The key reaches agentgateway
from a mounted file. It is not in the harness's environment, and the file is under `deny_read`,
which was measured to refuse reads of that one file.
Whatever listens on the allowed port is trusted by construction. A process in the container that
takes the port before agentgateway would receive the harness's placeholder-bearing requests.

### 7. What this changes in earlier wording

Accepted ADRs are not rewritten. Where this ADR differs, it says so here.

- ADR-0017, item 5, says a same-container model proxy cannot be reached through srt's proxy.
  With this ADR it can, through the one allowed port. ADR-0017's generator rule set gains the
  literal `127.0.0.1:<port>` entry in `allowed_domains`.
- ADR-0009 puts agentgateway in the same container as a separate process. This ADR adds the
  concrete chaining for the model path: the harness calls srt's proxy, which forwards to the
  loopback-bound model listener. ADR-0009 noted that the `gateways` form's `bindAddress` was
  untested. It is now tested for the model listener.
- ADR-0016 says secrets appear in no generated file, so "secrets are never emitted". With this
  ADR a secret value is still never emitted. (ADR-0016 carries an "Amended" header line that
  points here; its text is unchanged.) A reference, a file path or a variable name, appears
  in the agentgateway file, and only there. `engine.json` still holds no secret reference of the
  gateway except the `deny_read` path.
- ADR-0001 stands unchanged. The model proxy stays in the one container.
- Not decided here: chaining srt's proxy to agentgateway's CONNECT egress, and the MCP proxy.
  ADR-0009's remaining text stands for them.

## Alternatives considered

- **srt `mitmProxy` over a unix socket.** It would open no loopback port, and srt skips the
  address guard for the named host (read from the srt 0.0.83 source, not run). agentgateway has
  no tested unix-socket listener, so it needs a bridge process between the socket and the
  loopback listener. That is one more process on the secret path.
- **srt `httpProxyPort` pointing at agentgateway.** srt would stop filtering, because its own
  proxy would be replaced (read from the srt 0.0.83 source, not run). agentgateway's egress is
  CONNECT-only and, per ADR-0009, does not check the Host header, so it cannot replace srt's
  allow-list for plain HTTP.
- **The model proxy in a second pod behind a Service name.** It works and was measured in
  ADR-0017. It gives up ADR-0001 and adds a second pod to run and secure.
- **`allowAllUnixSockets` with a socket.** It removes srt's seccomp protection for unix sockets
  for the whole sandbox, a much larger opening than one port (read from the srt 0.0.83 source,
  not run).
- **An IP literal as the base URL, with a `NO_PROXY` override.** It is untested. It fights srt's
  own environment, which sets `NO_PROXY`.

## Consequences

Good:

- The model proxy stays in the one container. ADR-0001 is kept.
- The opening is one loopback port. srt's allow-list and guard stay on.
- The sandbox profiles do not change.
- Claude Code reaches agentgateway, and the real key is added outside the sandbox.
- The agentgateway config comes from the same `workcell.yaml`, so the port, the secret and the
  `deny_read` path cannot drift apart.

Bad:

- The sandbox now has a standing hole to whatever listens on one port. Safety rests on
  agentgateway owning that port and being bound to loopback only.
- The hostname must resolve to `127.0.0.1` in the container. That is a deployment duty that
  Workcell does not check.
- The harness and agentgateway share one set of names and a port. A wrong `url` is found only
  at run time.

### Not tested / known gaps

- A real upstream. Only a stub was used. Answered: see "Live run 2026-12-20".
- Subscription (OAuth bearer) injection through agentgateway. Answered: see "Live run 2026-12-20".
- opencode. It gets no model settings, as in ADR-0017.
- arm64.
- agentgateway started without a `SESSION_KEY` variable. Both runs set a dummy one.
- agentgateway's stats (15020) and readiness (15021) ports still bind all interfaces by default.
  ADR-0009's baseline wants them on loopback. The generated file does not set that yet.
- Only provider `anthropic` with an API key is supported.

## Live run

### First probe: hand-written settings and agentgateway file

Test bed: k3s v1.35.0 in a colima VM, a pod with the unchanged strict settings of ADR-0012
(uid 1000, no capabilities, Localhost seccomp, AppArmor `workcell-srt`, `hostUsers: false`,
`procMount: Unmasked`), plus pod `hostAliases` that map `model-proxy.workcell.internal` to
`127.0.0.1`. Versions: srt 0.0.83, agentgateway v1.8.1 (static musl binary, run on the Debian 12
image), Claude Code 2.1.353. The upstream was a local stub on `127.0.0.1:4010`. The key was the
fake `sk-test-not-a-real-key`, read from a file. No real credential was used.

| Check (inside srt unless noted) | Result |
| --- | --- |
| `allowedDomains` = `model-proxy.workcell.internal` and `127.0.0.1:4000`, URL `http://model-proxy.workcell.internal:4000` | 200. The stub saw `x-api-key` with the fake key and no `Authorization` header: agentgateway dropped the placeholder |
| Hostname entry only | 403, "resolved to a loopback address" |
| Literal entry only, hostname URL | 403, "Connection blocked by network allowlist" |
| URL `http://127.0.0.1:4000` with the default environment | Connect fails (`NO_PROXY` bypass, no network) |
| Same hostname on other loopback ports (stub 4010, agentgateway 15000, 15020, 15021) | 403 |
| `localhost:4000`, pod IP on 4000, `[::1]:4000`, other `127.0.0.1` ports, forced through the proxy | 403 |
| A name that is not in the list | 403 |
| srt SOCKS proxy | Same result: 4000 reaches agentgateway, 4010 is refused |
| `env` in the sandbox | No key |
| Key file under a `denyRead` directory | Not readable in the sandbox |
| agentgateway `/proc/<pid>/environ` and `cmdline` | Not reachable (srt strict mode has its own PID namespace). The key is passed by file, so they hold no key anyway |
| Claude Code 2.1.353 in srt, print mode, `ANTHROPIC_BASE_URL=http://model-proxy.workcell.internal:4000`, `CLAUDE_CODE_OAUTH_TOKEN=workcell-placeholder-not-a-secret` | It answered. The stub saw `POST /v1/messages?beta=true`, streaming, with the injected `x-api-key` and no `Authorization` |
| agentgateway default listeners | The model port, stats (15020) and readiness (15021) bind all interfaces. Admin (15000) binds loopback only |
| `gateways.<name>.{port, bindAddress: 127.0.0.1}` with `llm.gateways: <name>` | The model port binds loopback only. The pod IP is refused. The sandboxed call is still 200 |

### Second run: the engine and the generated config

Same test bed, plus claude-agent-acp 0.118.1 and node v22.24.0. The slice was built for Linux.
`workcell generate` ran on a `workcell.yaml` with an srt sandbox, a file-source secret,
`model_proxy.url: http://model-proxy.workcell.internal:4000` and a `gateway` section whose
`upstream` was a local stub. The generated `agentgateway/config.yaml` and `engine.json` were used
unmodified. A throwaway driver ran one agent step through the engine. The key was the fake
`sk-test-not-a-real-key`.

| Check | Result |
| --- | --- |
| `workcell generate` | Emits `agentgateway/config.yaml`, `claude-code/.claude/settings.json` and `engine.json`. No generated file holds the key value |
| agentgateway started with the generated file | Starts. Port 4000 binds 127.0.0.1 only. The pod IP on port 4000 refuses the connection |
| One Claude Code step through the engine under srt | Completes. The approver was asked once (`PermissionDecided`, kind `edit`, action `ask`), the file was written and the turn ended normally |
| What the stub upstream saw | Three `POST /v1/messages?beta=true` requests, streaming. Each carried the injected key in `x-api-key` and no `Authorization` header |
| The `srt-settings.json` the engine wrote | `network.allowedDomains` = the hostname and `127.0.0.1:4000`. `filesystem.denyRead` = the secret file path. Both equal `engine.json` |
| Reading the secret file inside srt (`denyRead` on a single file) | Refused ("Permission denied"). srt binds an empty device over the file. Listing the directory and reading a sibling file still work |
| `env` inside srt | No key, no key variable |
| Recursive search for the key value from inside srt (session directory, generated output, staging directory) | Nothing found |
| Session directory searched from outside srt during the run | Nothing found |
| Same hostname on other loopback ports (stub 4010, agentgateway 15000 and 15020) | 403, "resolved to a loopback address" |
| A name not in the list | 403 |
| Secret with an `env` source: generated `apiKey: $EXAMPLE_MODEL_KEY` | agentgateway exits at start when the variable is unset. With the variable set in agentgateway's own environment only, a sandboxed call returns 200 with the injected key. `env` inside srt has no such variable. agentgateway's `/proc` entry is not reachable from the sandbox |
| Processes after each step | None left from the harness |

Notes:

- The engine removes the run's session directory when the run ends. The settings file was copied
  while the run existed, and the later sandbox checks used that copy.
- agentgateway was started with a dummy `SESSION_KEY` variable in its environment, as in Spike C.
  Starting it without that variable was not tested.
- The run was made before two later changes: the config file is now written by the YAML
  serializer, and control characters in the key path or the upstream are refused. Neither touches
  the network path.

The second run closed three items of the first probe's "not measured" list: the engine driving the
harness over ACP on this path, a secret with an `env` source, and `denyRead` on a single file.

### Live run 2026-12-20

Added after acceptance. The decision is unchanged. This run used the real Anthropic API and a real
subscription token, in the pod bed described in
[ADR-0020](0020-agentgateway-management-baseline-and-subscription-auth.md) and
[`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md). It confirms the loopback model
path under srt in a pod with a real upstream:

- Inside srt, direct TCP connects to 127.0.0.1:15020, 15021, 8080, 4000, a closed port and
  `model-proxy.workcell.internal` were all refused or timed out.
- Through the proxy that srt sets, only 127.0.0.1:4000 and `model-proxy.workcell.internal:4000`
  got through (agentgateway answered). 15020, 15021, 8080 and the closed port got HTTP 403
  "Connection blocked by network allowlist".
- A real Claude Code step through `workcell serve` completed over this path with a real upstream.
- The two earlier "not measured" items, a real upstream and subscription injection, are answered
  in ADR-0020: HTTP 200 through the proxy against 401 direct with the same placeholder request.
  The outgoing header was not observed. `SESSION_KEY` was set by the script from a fresh random
  value and passed only in agentgateway's environment. The key value was not found in any file
  under the state dir. Starting without the variable is still not tested.
- One pod, one run, amd64.

Update 2026-12-20 (plain container): the same loopback model path was run again in one plain
Docker container, with `model-proxy.workcell.internal` set by `--add-host` instead of a pod
`hostAliases`. The results matched: direct connects inside srt were refused, and only
127.0.0.1:4000 and the host name on port 4000 got through srt's proxy. One container, one run.
See the container section of [`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md).

## Non-goals

- Chaining srt's proxy to agentgateway's CONNECT egress.
- The MCP proxy.
- Changes to the AppArmor or seccomp profiles.
- Starting agentgateway or resolving the hostname. Those are deployment work.
