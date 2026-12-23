# 0032. REST API authentication: a bearer token read from a file

- Status: Proposed
- Date: 2026-12-23

## Context

[ADR-0019](0019-control-plane-rest-api.md) gave `workcell serve` a REST API with no
authentication. It listened on loopback by default, and that was the only protection. It left
authentication as an open question, to be answered before any use beyond loopback.
[ADR-0024](0024-a-workcell-runs-one-task.md) has a launcher that talks to a cell over REST and,
later, A2A. A launcher on another host needs authentication.

Loopback is also not enough inside the container.
[ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md) splits the gateway, the control
plane and the harness into three uids, and records that a harness-uid process outside srt can
still call the API.

What earlier ADRs settled:

- [ADR-0003](0003-no-secrets-in-the-sandbox.md): no secret value enters the sandbox. Secrets are
  passed by reference.
- [ADR-0017](0017-harness-environment-contract.md) and
  [ADR-0023](0023-serve-starts-and-supervises-agentgateway.md): the harness and agentgateway each
  get a cleared environment.
- [ADR-0018](0018-model-proxy-over-one-loopback-port.md): inside srt only the model proxy port is
  allowed, so a sandboxed harness cannot reach the API.
- ADR-0022: file ownership by uid keeps files of the control plane from the other two uids.

Who may want to call the API, and what stops them:

| Caller | Reaches the port? | What stops it |
| --- | --- | --- |
| Harness inside srt | No (ADR-0018) | srt: port blocked, token file on the read deny-list |
| Harness-uid process outside srt | Yes, over loopback | It cannot read the token file |
| Gateway-uid process | Yes, over loopback | It cannot read the token file |
| Other pods or hosts | Only with `--allow-non-loopback` | The token. It can be sniffed without TLS |
| The launcher | Yes | Nothing: it holds the token |

The two "cannot read the token file" rows hold only when the deployment keeps the file readable by
the `serve` uid alone and the three uids are in use.

The project owner decided the points below on 2026-12-23. Where this ADR describes behaviour, it
describes the code. It is verified by `cargo test` on Windows and on Linux (WSL). The live-e2e bed
was run once with it, in container mode, on 2026-12-23, with a placeholder model token, on a Debian
13 host with Docker 29 and AppArmor
([result](../../scripts/live-e2e/README.md#result-of-the-container-run-with-the-api-token-on-2026-12-23)):

- Passed: authenticated readiness, check 6, and check 7 items A to C. Only the `serve` uid could
  read the token file. A call without a credential got 401. The engine's `srt-settings.json` listed
  the token file in `denyRead`.
- Failed, for a cause outside this change: srt could not start in the container (AppArmor denied
  bubblewrap's mount of `/proc`). So checks 2 and 3 and check 7 items D, E, F and H failed.
- Not run: checks 1, 4 and 5, check 7 item G, and pod mode.
- So still unverified: that real srt enforces the deny-list entry for the token file, a real agent
  run started with authentication, and `start.sh restart` rewriting the token files.

## Decision

We will require a bearer token on every request to the REST API.

### 1. Method

Every request carries `Authorization: Bearer <token>`. There is exactly one such header. The
scheme name is matched without regard to case, and one space separates it from the token. The token
must match exactly. Over real HTTP, the HTTP layer trims whitespace around the whole header value
before the check (RFC 9110 section 5.5), so a space after the token is accepted.

This is the HTTP bearer scheme that an A2A server can declare later (ADR-0024). A2A itself is not
part of this decision.

### 2. The token comes from a file

```
workcell serve --config <engine.json> --workflows <dir> --db <file>
               --auth-token-file <path>
               [--listen <addr:port>] [--allow-non-loopback]
```

- The token is passed by reference. The deployment stages the file, for example at
  `/run/workcell/api-token`.
- The content is 32 to 512 visible ASCII characters. At most one trailing `\n` or `\r\n` is
  stripped. A second newline or a lone `\r` is refused.
- On Unix `serve` refuses a path that is not a regular file, or a file with any group or other
  permission bit. A symlink is followed, and its target is checked.
- The file is opened once. On Unix the two checks above run on the open handle. The open does not
  block, so a FIFO or a device is refused at once.
- At most 515 bytes are read. A longer file is refused without reading the rest.
- Only the mode is checked, not the owner. Keeping the file readable by the `serve` uid only
  (ADR-0022) is the deployment's job.
- A Kubernetes secret mount has mode 0644 by default, and `fsGroup` adds group read. Both are
  refused. The deployment must set mode and owner, for example by copying the secret at container
  start.
- There is no mode check on Windows.

### 3. What `serve` does with the token

- It reads the file once, at start-up, and holds the token only in its own memory.
- The token is never put in an environment variable, never passed to agentgateway or a harness,
  and never written to a log or an error message. The type that holds it prints as redacted in
  debug output.
- Comparison is constant-time, with the `subtle` crate. A token of the wrong length is refused
  early, so timing can show the length of the token but not its content.
- To rotate the token, stop `serve`, replace the file and start `serve`. Interrupted runs resume
  (ADR-0019 section 7). The order is a precaution, not an observed behaviour: the read deny-list is
  bound to the file as it was when a harness started, so a harness still running while the file is
  replaced (for example by a rename over the path) might be able to read the new token.
- It adds the token file to the srt read deny-list of every harness (`filesystem.denyRead` in the
  session's srt settings). The deployment does not have to. The list holds the absolute path as
  given and also the resolved (canonical) path when it differs from the absolute path: a symlinked
  file or parent directory, `..` components, and always on Windows because of the `\\?\` form. So a
  harness inside srt cannot read the token, even when it runs as the same uid as `serve` (no
  `harness_user`).

The deny-list has limits:

- Under sandbox kind `none` there is no srt, so nothing is denied. That is the opt-out for
  Windows development and tests (ADR-0017).
- We did not verify whether srt follows symlinks for a denied path. That is why both forms are
  listed. We also did not verify how srt treats a denied path that looks like a glob.
- That real srt enforces the entry for the token file has not been observed. In the one live run
  nothing ran inside a sandbox.
- A process of the same uid outside srt can still read the file. The uid split (ADR-0022) is what
  protects the token from a harness that gets out of srt.

### 4. Always on

- `serve` does not start without `--auth-token-file` (usage error, exit 2) or with a bad file
  (exit 1). There is no way to switch authentication off, on loopback either.
- `--allow-non-loopback` stays as a separate explicit choice. Without it a non-loopback address is
  still refused. With such an address `serve` prints a warning on stderr that it listens beyond
  loopback over plain HTTP.

### 5. No open routes

The check runs before routing. The three run endpoints, `/openapi.json`, unknown paths and wrong
methods all give the same answer without a valid token:

```
401 Unauthorized
WWW-Authenticate: Bearer
{"error": {"code": "unauthorized", "message": "missing or invalid credentials"}}
```

There is no `Allow` header. A missing, a malformed and a wrong credential are not told apart. There
is no health route, so a liveness probe has to be a TCP check. The OpenAPI document declares the
`bearerAuth` scheme and the 401 responses.

### 6. One caller role

A valid token may do everything the API offers. There are no roles and no user accounts.

### 7. TLS is the deployment's job

`serve` speaks plain HTTP. Any use beyond loopback must put TLS in front of it, with an ingress, a
service mesh or an encrypted port forward. Otherwise the token crosses the network in clear text.
Nothing enforces this.

### 8. New dependency

`subtle` 2.6, without default features: constant-time comparison of the credential, so that no
hand-rolled code does it.

## Alternatives considered

- **A unix socket with file permissions.** No secret to manage. It cannot be reached from another
  host, is Unix-only and does not fit A2A over HTTP.
- **A token on TCP and a unix socket for local callers.** Two listeners to build and secure, for
  little gain now.
- **Leave it to the deployment.** A proxy or a network policy in front covers the network. It does
  not stop a harness-uid or gateway-uid process outside srt from calling the loopback API.
- **`serve` generates the token.** A launcher on another host cannot get it, and it changes at
  every restart.
- **The token in an environment variable.** The value would sit in the environment of `serve` and
  in the pod spec. ADR-0023 avoided that for `SESSION_KEY`.
- **A file, or a generated token when there is none.** Two paths to build, test and explain.
- **A flag that switches authentication off on loopback.** Loopback is exactly where the other
  uids can call. It would also give a deployment a way to run open by mistake.
- **An open health route or an open `/openapi.json`.** A probe can use TCP. One rule for every
  request is easier to check.
- **TLS inside `serve`.** A TLS stack, certificate handling and rotation are a design of their
  own. It was turned down for this change.
- **Only document that the token file must be denied, and leave it to the deployment.** Turned
  down because the default would be unsafe without the uid split.
- **Log one line per failed attempt, or log with a cap.** See the consequences below. No logging
  now.

## Consequences

Good:

- Reaching the port is no longer enough to start runs or read results.
- A harness-uid or gateway-uid process outside srt cannot call the API, when the file is kept from
  its uid.
- The launcher has a defined way to authenticate, and it maps to A2A later.
- The token never appears in the config, in `engine.json`, in an environment or in a log.

Bad:

- A breaking change: `serve` no longer starts without `--auth-token-file`. Every deployment and
  script must stage a token and send it.
- The deployment has to set the file's mode and owner. A plain Kubernetes secret mount does not
  work as it is.
- The protection against local processes outside srt rests on file ownership. Without
  `harness_user`, everything runs as one uid. Inside srt the harness can neither reach the port
  nor read the token file. A harness that gets out of srt can read the file and call the API.
  Under sandbox kind `none` nothing is denied. Windows has no mode check.
- The owner of the file is not checked.
- No TLS in `serve`. Beyond loopback without TLS in front, anyone on the path can read the token.
- A changed token needs a restart. Restarting drops runs in flight, and they resume.
- Failed attempts are not logged and not rate-limited. An unauthenticated caller could otherwise
  grow the log without limit. The 32-character minimum makes guessing impractical.
- The token is held in memory in the clear. Anyone who can read the memory of `serve`, or run as
  its uid, has it.
- One token for every caller. It cannot be limited or revoked per caller.
- A liveness probe cannot use an HTTP route.

## Non-goals

- Roles, user accounts and per-caller tokens.
- TLS inside `serve`.
- A2A and MCP on the control plane.

## Open questions

- Logging and rate limiting of failed attempts.
- Reload of the token without a restart.
- An owner check on the token file.
- Whether anything should enforce TLS before a non-loopback bind.
- The live checks that did not pass or did not run: the sandbox and model checks in container
  mode, and all of pod mode.
