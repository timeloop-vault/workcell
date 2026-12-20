# 0020. Generated agentgateway config: management endpoints on loopback, and subscription token injection

- Status: Proposed
- Date: 2026-12-20

Relates to [ADR-0003](0003-no-secrets-in-the-sandbox.md),
[ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md),
[ADR-0011](0011-claude-subscription-auth.md),
[ADR-0016](0016-workcell-config-and-generator.md) and
[ADR-0018](0018-model-proxy-over-one-loopback-port.md).

## Context

[ADR-0018](0018-model-proxy-over-one-loopback-port.md) made the generator write
`agentgateway/config.yaml` for the model path. It left two gaps, both listed in its "Not tested /
known gaps":

- agentgateway's stats (15020) and readiness (15021) ports bind all interfaces by default, and the
  generated file did not change that. [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md)
  makes the management baseline mandatory: admin off, stats and readiness on loopback. The
  generator was therefore short of a rule it must always meet.
- Only API-key injection (`x-api-key`) was generated. ADR-0011's supported mode, the proxy-held
  subscription token sent as `Authorization: Bearer`, had no generated form and had never been run
  through agentgateway.

Facts that shape the decision:

- The management endpoints are set by a top-level `config:` block: `adminAddr`, `readinessAddr`
  and `statsAddr`. Without it, admin listens on loopback port 15000 and the other two listen on
  all interfaces (measured below).
- agentgateway's `llm` route can attach a header from a named secret with `auth.key`, with a
  `location.header` that names the header and a prefix. It can also run a request transformation
  written in CEL.
- A Claude Code client in OAuth mode sends `anthropic-beta` itself (ADR-0011, case F). The proxy
  still has to make sure `oauth-2025-04-20` is in that header. It must not list it twice, and it
  must not drop a value the client sent.
- [ADR-0003](0003-no-secrets-in-the-sandbox.md) and [ADR-0016](0016-workcell-config-and-generator.md)
  stand: a secret is named once in `secrets`, has one source, and its value is never written.

## Decision

### 1. The management block is always emitted

Every generated `agentgateway/config.yaml` starts with:

```yaml
config:
  adminAddr: "off"
  readinessAddr: 127.0.0.1:15021
  statsAddr: 127.0.0.1:15020
```

- The admin interface is off. Stats and readiness listen on `127.0.0.1` only.
- The two ports are fixed by decision. They are agentgateway's own defaults. They are not
  configurable. A later change can make them configurable if something else needs 15020 or 15021.
- Readiness is served at `/healthz/ready`. It is how the control plane will later learn that the
  proxy is up. Nothing in `serve` checks it yet.
- A `model_proxy.url` whose port is 15020 or 15021 is refused at config load, because the model
  listener would collide with a management port. The error does not quote the URL.
- This closes the management item of ADR-0009's baseline for the generated file. It does not
  close the baseline. The header allowlist, the egress port pin, `SESSION_KEY` and the MCP stdio
  wrapper are still not generated, because the MCP proxy and the egress config are not generated
  yet.

### 2. `model_proxy.gateway.auth`

`model_proxy.gateway` gets one optional key, `auth`:

- `api-key` is the default. Behaviour is unchanged: the secret is written as `params.apiKey` and
  agentgateway sends it upstream as `x-api-key`.
- `subscription` sends the secret as `Authorization: Bearer <value>`.
- Any other value is refused. Unknown keys stay refused, as in ADR-0018.
- `auth: subscription` is accepted for either selected harness. The agentgateway file does not
  depend on the harness, and the token never enters the sandbox in either case.

### 3. Generated form for `auth: subscription`

```yaml
llm:
  gateways: models
  policies:
    transformations:
      request:
        set:
          anthropic-beta: '"anthropic-beta" in request.headers ? (request.headers["anthropic-beta"].contains("oauth-2025-04-20") ? request.headers["anthropic-beta"] : request.headers["anthropic-beta"] + ",oauth-2025-04-20") : "oauth-2025-04-20"'
  models:
  - name: "*"
    provider: anthropic
    params:
      baseUrl: https://api.example.com/v1
    auth:
      key:
        value:
          file: /run/secrets/example-subscription-token
        location:
          header:
            name: Authorization
            prefix: "Bearer "
```

- `baseUrl` appears only when `upstream` is set, as in ADR-0018. The `gateways` listener block
  and the management block are the same as for an API key.
- The `anthropic-beta` expression has three outcomes. If the header is absent, it is set to
  `oauth-2025-04-20`. If it holds other values, `,oauth-2025-04-20` is appended. If it already
  contains `oauth-2025-04-20`, it is left as it is, so the value appears exactly once.
- The snippet above shows the expression single-quoted for reading. The generator writes the same
  string double-quoted with escapes. The parsed value is identical.
- An `env` source is written as `value: $NAME`, agentgateway's environment form.
- The sandboxed Claude Code keeps only the placeholder `CLAUDE_CODE_OAUTH_TOKEN` it already gets
  ([ADR-0011](0011-claude-subscription-auth.md),
  [ADR-0017](0017-harness-environment-contract.md)). Its client bearer is replaced by the proxy's.
- In `engine.json`, with the srt sandbox, a `file` source is appended to `deny_read`, as for the
  API key.

### 4. One secret reference

Both modes use the same `secret` key. It names an entry in `secrets`, with a `file` source (an
absolute path) or an `env` source. The generator never reads the file or the variable. The token
reaches agentgateway only by reference. No token value is written to any generated file, which
keeps ADR-0003 and ADR-0016 intact.

## Alternatives considered

- **Configurable stats and readiness ports.** Rejected for now. Nothing needs it, and each knob is
  one more way to collide with the model port. The fixed defaults are known to every operator. A
  later ADR can add them if a deployment needs it.
- **Turning stats and readiness off.** Not chosen. Admin is off because it can dump config.
  Readiness is how the control plane will know the proxy is up. The two ports are not on the srt
  allow-list ([ADR-0018](0018-model-proxy-over-one-loopback-port.md)), so the sandbox is not
  expected to reach them. This was not measured.
- **A plain route with `requestHeaderModifier` and `backendAuth`**
  (`spikes/subscription-auth/agentgateway/configs/v3-plain-route.yaml`). It also works as a
  stub-level shape. It is not the `llm` route that ADR-0018 uses for the API key, so the two modes
  would differ in route type, listener form and policy layout. The `llm` route keeps one structure
  and changes only the credential block and one transformation.
- **Setting the header from an env value in a transformation** (spike variant 2). It puts the
  token value into the config text, because the expansion runs over the whole file. That is the
  opposite of a reference. Rejected on ADR-0003 grounds.
- **A separate key per auth mode** (for example `api_key_secret` and `token_secret`). It would
  allow both to be set and leave the conflict to a runtime check. One `secret` plus `auth` makes
  the pairing a single choice and reuses the validation from ADR-0018.

## Consequences

Good:

- The generated file now meets the management part of ADR-0009's baseline. The admin port and the
  all-interfaces stats and readiness ports are gone from the generated deployment.
- ADR-0011's supported mode has a generated form. Switching between an API key and a subscription
  token is one key in `workcell.yaml`. The port, the secret and `deny_read` still come from the
  same source.
- The beta header cannot be duplicated and cannot lose a client value.

Bad:

- Two ports are now reserved. A deployment that already uses 15020 or 15021 for something else
  cannot change them.
- The CEL expression is long and sits in a YAML string. ADR-0009 notes that a broken CEL
  expression fails open silently, so any change to it must be re-measured.
- ADR-0009's baseline is only partly met. A reader must not take "management block generated" to
  mean "baseline generated".
- The terms-of-service risk of ADR-0011 is unchanged. This ADR only makes the mode easier to turn
  on.

### Not tested / known gaps

- A request with a real subscription token through agentgateway to the real API. Only fake
  credentials and a stub were used.
- The run under srt in a pod with this mode.
- A real Claude Code client in subscription mode through agentgateway. The requests were
  hand-made with curl.
- Non-default agentgateway log levels. At the default level no token value appeared in the log.
- arm64.
- Whether the sandbox can reach the stats and readiness ports (15020 and 15021). They are not on
  the srt allow-list, so it is not expected to. This was not measured. It is a named check for the
  planned live end-to-end run.
- opencode with `auth: subscription` is untested. Only Claude-Code-style requests were measured.
- Without `SESSION_KEY` in its environment, agentgateway generates a session key and writes
  `config.session.key` into its working directory. Supplying `SESSION_KEY` and a read-only config
  directory is an ADR-0009 baseline item for whatever starts agentgateway (the control plane), not
  for the generated file. It is not done yet.
- Everything ADR-0009 lists that is still not generated: header allowlist, egress port pin,
  `SESSION_KEY`, MCP stdio wrapper.

## Measured (2026-12-20)

Test bed: agentgateway v1.8.1 (static musl binary) run natively on Debian under WSL2, with a
local stub upstream that logs request headers. Credentials were obviously fake. No real model API
was contacted. This is not the pod test bed of ADR-0018.

| Check | Result |
| --- | --- |
| No `config:` block | Admin on `127.0.0.1:15000` and `[::1]:15000`. Readiness (15021) and stats (15020) on all interfaces |
| With the `config:` block above | The only listening sockets are `127.0.0.1:15020`, `127.0.0.1:15021` and the model port on `127.0.0.1`. Port 15000 refuses connections |
| `/healthz/ready` on 15021 | 200 |
| `/metrics` on 15020 | Answers |
| API-key mode | The upstream received only the proxy's `x-api-key`. The client's `x-api-key` and `Authorization` were both dropped |
| Subscription mode, headers | The upstream received `Authorization: Bearer <proxy-held value>` and no `x-api-key`. The client's placeholder bearer was replaced |
| `anthropic-beta` absent | `oauth-2025-04-20` |
| `anthropic-beta` holds another value | That value plus `,oauth-2025-04-20` |
| `anthropic-beta` already holds `oauth-2025-04-20` | Unchanged, so it appears exactly once |
| Streaming (SSE) in subscription mode | Works |
| Token from a file, and token from `$NAME` | Both work |
| agentgateway's log | No token value appeared |

### Second measurement: the generated files, byte for byte

The files that `workcell generate` produced from the working tree were run as they are, not
hand-written configs. Same test bed: agentgateway v1.8.1 on Debian under WSL2, a stub upstream,
obviously fake credentials, no real model API.

Six variants: api-key with a file secret; subscription with a file secret; subscription with an
env secret; subscription with a token file that ends in a newline; subscription with no
`upstream`; api-key with no `upstream`.

| Check | Result |
| --- | --- |
| Start-up, all six variants | No config error. Listening only on `127.0.0.1:<model port>`, `127.0.0.1:15020` and `127.0.0.1:15021`. The admin port refused connections |
| Headers, first four variants | As in the table above. API key: only the proxy's `x-api-key` reaches the upstream. Subscription: `Authorization: Bearer <proxy-held value>`, no `x-api-key`, `anthropic-beta` has `oauth-2025-04-20` exactly once. SSE works |
| Token file ending in a newline | The request succeeded. The bearer value arrived without the newline |
| The two variants with no `upstream` | Start-only checks. The config loads, including subscription mode with no `params` key. No request was sent, because it would have gone to the real API |
| agentgateway's log | No fake credential string appeared |
| `model_proxy.url` on port 15020 | The generator refuses it. The message names both reserved ports and does not quote the URL |

## Non-goals

- The MCP proxy config and the egress config.
- The rest of ADR-0009's baseline.
- Configurable management ports.
- A credential inside the sandbox. That needs its own ADR that amends ADR-0003
  ([ADR-0011](0011-claude-subscription-auth.md)).
