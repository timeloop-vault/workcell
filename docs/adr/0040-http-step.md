# 0040. The HTTP step: `call: http`

- Status: Accepted
- Date: 2026-12-27
- Amended: 2026-12-28, by the finding on assumption 1 (see "Measured in slice 2").
- Amended: 2026-12-28 (ADR-0041, Accepted: adds endpoint names beside `forge` and designs CI
  start)

## Context

[ADR-0024](0024-a-workcell-runs-one-task.md) decided two generic kinds of deterministic step: the
command step and the HTTP step, an HTTP call made by the engine itself (section 3). Calls to the
forge go through an agentgateway API route that injects the token, limited to the cell's one
repository, on no sandbox's allow-list (section 5).
[ADR-0026](0026-forge-token-only-in-agentgateway.md) keeps the forge credential only in
agentgateway. [ADR-0034](0034-command-step.md) built the command step. The HTTP step is roadmap
item N2 and the API route is part of N5. Neither is built, and the parser rejects `call: http`.

What was not decided is the syntax, how a call is held to the forge and the repository, what bounds
the token, the config, what is recorded, and what failure, time and resume mean. Values in a
request come partly from agents, so they must never change where a call goes or add to what it
asks.

## Decision

### 1. Workflow syntax

We will use the Serverless Workflow `call: http` task.

```yaml
- comment:
    call: http
    with:
      method: post
      endpoint: forge:/issues/{number}/comments
      query: { per_page: 100 }
      headers: { accept: application/vnd.github+json }
      body:
        body: ${ $context.intent.text }
      output: response
    metadata:
      path:
        number: ${ $context.pr.number }
      nonSuccess: result
    timeout: { after: PT30S }
```

The `with` keys in the subset are these, and no others:

| Key | Rule |
|---|---|
| `method` | A literal: `get`, `post`, `patch`, `put` or `delete`. |
| `endpoint` | A literal string `<endpoint name>:<path template>`. |
| `query` | Literal names, each once. A value is a literal or a whole-string expression that evaluates to a string, number or boolean. The engine percent-encodes. |
| `headers` | Literal names and literal values. A name is `accept` or one the operator lists (section 4). |
| `body` | Any JSON. Object keys are literal; only values may be expressions. |
| `output` | `content` (default, the body) or `response` (`{status, headers, body}`). `nonSuccess: result` needs `response`. |

- `endpoint` is a valid URI whose scheme is the endpoint name. The only name in this ADR is
  `forge`. The path template is relative to the endpoint's base path from config. The workflow
  never writes a scheme such as `http`, a host, a port or the repository. A later ADR can add names
  without changing the syntax.
- A `{name}` placeholder fills exactly one path segment from `metadata.path.<name>`. Workcell
  settings sit under `metadata`, as in ADR-0034; `with` keeps only DSL keys.
- A whole body, or a whole object, taken from one expression is refused at parse time. So data can
  fill a field but never add one. A serialised body over 1 MiB fails the step before anything is
  sent.
- A body value's expression must evaluate to a string, a number, a boolean, null, or an array of
  those. An object, or an array holding an object or array, fails the step before anything is sent.
  This is a run-time check, since the parser cannot know.
- `metadata` is closed and strict: `path`, `nonSuccess: result` and `onResume: rerun`. The last
  suits a repeatable write, such as a `patch` that sets a field.
- `timeout.after` works as on `run`. ADR-0034 accepted `metadata` and `timeout` on `run` only; we
  extend both to `call: http`.
- Expressions are allowed only in `metadata.path` values, `query` values and `body` values. These
  are new expression places under
  [ADR-0025](0025-run-input-step-results-and-expressions.md).

Refused at parse time:

- an expression in `method`, `endpoint`, a header or a key;
- `endpoint` as an object (`uri`, `authentication`), `redirect`, `output: raw` and unknown keys;
- a placeholder without a `metadata.path` entry, or an entry without a placeholder;
- an unknown method;
- `nonSuccess: result` with `output: content` or no `output`;
- a `body` on `get` or `delete`;
- a header named `content-type`, `content-length`, `host` or `user-agent`.

Refused at run start, as 422, as for the forge-git profile in
[ADR-0037](0037-per-step-sandbox-profiles-and-git-protection.md):

- an endpoint name not bound in the cell's config;
- a pair of method and path template not on the endpoint's operation list;
- a header that is neither `accept` nor listed by the operator.

### 2. Where the call may go

The engine builds the URL as `http://127.0.0.1:<port>` + base path + filled template + query. Host
and port come only from the engine config the generator wrote. It is plain HTTP on loopback, and
the gateway does TLS to the forge.

A path value must be a string or a non-negative integer, and must match the placeholder's kind from
the operation list:

| Kind | Pattern |
|---|---|
| `number` (default) | `[0-9]{1,20}` |
| `hex` | `[0-9a-f]{7,64}` |
| `name` | `[A-Za-z0-9._-]{1,128}`, and not `.` or `..` |

- Anything else fails the step before a request is made. No value ever needs percent-encoding.
- `name` is opt-in per placeholder, because a free name can select a sibling endpoint (for example
  `comments` in place of an issue number).
- The client follows no redirect and reads no proxy environment variable. It sends only the
  workflow's listed headers, `content-type: application/json` when there is a body,
  `content-length`, `host` and a fixed `user-agent`.
- The forge's `Link` header for pagination holds absolute URLs. The step cannot follow them. A
  workflow pages with `query` values.
- The gateway is the second layer (section 4). An unlisted method or path gets the gateway's own
  404 and the forge sees nothing. This is measured for exact routes (git-route spike). For regex
  routes it is assumption 1 of section 7.
- The route does not bound the query: agentgateway matches only listed query parameters and lets
  others pass. This is read from the v1.8.1 source, not measured. The engine bounds the query,
  with literal names only.

### 3. What the token allows

**The operation list.** The operator lists each allowed operation in config. The engine checks
workflows against it at run start, and the gateway has one route per operation.

What bounds a call is the operation list, then the token's scope on the forge. It is a bound per
repository object, not per intent. This residual risk remains:

- Field values are free data. A pull request `head` can name a branch in another repository of the
  same network (`other-owner:branch`). The route sees paths, not bodies.
- A number from agent output picks any issue or pull request in the repository.
- Text in a comment or description can mention people or trigger chat-ops on the forge under the
  token's identity.

The operator must not list these:

- merge (ADR-0024: the cell never merges);
- delete and settings operations;
- operations that return secrets;
- CI start, which needs a separate endpoint credential, so not this endpoint
  ([ADR-0033](0033-linux-cells-and-named-external-environments.md), decision 8).

Workcell does not know the forge, so it cannot refuse these. The docs say it.

**The credential.** The API route has its own secret entry: a file holding the raw token, injected
as `Authorization: Bearer`. The generator refuses the git route's secret name. The docs recommend a
separate, narrower token: pull requests and issues write, checks read, no contents write, no admin.
Workcell cannot see whether two files hold the same token and does not claim to. From GitHub's
public documentation, checked 2026-12-27: a fine-grained personal access token cannot call the
Checks API, and a GitHub App installation token can.

**Sandboxed steps.** The API listener is on no srt allow-list (agent, workspace, forge-git). srt
refuses loopback ports that are not listed, measured for the model listener
([ADR-0018](0018-model-proxy-over-one-loopback-port.md) and ADR-0037). The secret file is added to
srt `deny_read`.

**`sandbox: none`.** The generator and the engine's config loader refuse `forge.api` together with
`sandbox: none`, whatever the workflow holds. The listener exists as soon as it is configured, and
every step could then reach it.

**Accepted by design.** The listener is unauthenticated loopback TCP, so any process outside srt can
use it (ADR-0024, residual risks). ADR-0037's residual risk about code that `serve` runs outside
srt reaches this route too.

### 4. Config and the gateway route

```yaml
forge:
  api:
    port: 4100
    upstream: https://api.forge.example.com
    base_path: /repos/acme/allowed
    secret: forge-api-token
    headers: [x-forge-api-version]
    operations:
      - { method: post, path: "/pulls" }
      - { method: post, path: "/issues/{number}/comments" }
      - { method: get,  path: "/commits/{sha}/check-runs", params: { sha: hex } }
      - { method: get,  path: "/pulls/{number}/reviews" }
```

The generator checks the following. The engine's loader checks again the ones about what
`engine.json` holds: the port, the paths and the operations. It sees no upstream and no secret:

- the port differs from the model, git, egress, stats and readiness ports;
- `base_path` and operation paths are `/`-led segments of `[A-Za-z0-9._-]`, with no `.` or `..`
  and no `%`, `?` or `#`. A segment of an operation path may instead be one placeholder;
  `base_path` has none;
- `base_path` is not empty or `/`;
- the upstream is `https`, a host and an optional port; no path, query or user information;
- the secret is a file source and not the git route's;
- no operation is listed twice.

**Operations.** `params` is an optional map from placeholder name to kind: `number`, `hex` or
`name`. A placeholder without an entry is `number`. An unknown kind, or an entry for a placeholder
the path does not have, is refused. A placeholder name may appear once in a template. A workflow's
method and path template must equal an operation's as strings, placeholder names included.

**Headers.** A workflow may set only `accept` and the names the operator lists under `headers`.
The engine itself sets `content-type`, `content-length`, `host` and `user-agent`; a workflow that
names one of them is refused at parse time. The gateway's allow-list is those four plus `accept`
plus the operator's names. The operator may list at most four names, because the allow-list form
ADR-0023 measured grows with each optional header. Slice 2 may choose another form if it measures
one. These can never be listed: `authorization`, `content-type`, `content-length`, `host`,
`user-agent`, `cookie`, `proxy-*`, `connection`, `transfer-encoding`, `forwarded` and
`x-forwarded-*`.

**What is generated.**

- A third loopback listener in the `gateways:` form, with `bindAddress: "127.0.0.1"`.
- One route per operation, with the exact method. It uses `path.exact` when the template has no
  placeholder. Otherwise it uses a regex over the whole path, in which every literal byte is
  escaped and each placeholder is its kind's class. ADR-0026 rule 1 ("never a prefix or a regex")
  is about git routes. Here the regex is needed for numbers and commit ids, and each class matches
  inside one segment only.
- On each route: `backendTLS`; `backendAuth` Bearer from the file; a request header allow-list (the
  [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md) baseline, in the form
  [ADR-0023](0023-serve-starts-and-supervises-agentgateway.md) measured on the model route); no
  `retry` and no `buffer`. The file-wide normalize rules apply as they do today.

`engine.json` gets the port, base path, operations and header list. It never gets the secret.

Noted and not fixed here: the generated git routes carry no header allow-list today, which the
ADR-0009 baseline asks for on every route. A follow-up is proposed.

### 5. Who calls, and what is recorded

The engine makes the call in `serve`'s process, as the serve uid, outside srt. It holds the port,
never the token. That the engine cannot read the token is enforced only with the uid split of
[ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md). With one uid it rests on
`deny_read` for sandboxed steps. The "reference" that ADR-0024 says the engine holds is here the
endpoint name and the listener's port.

```mermaid
flowchart LR
    W["Workflow step"] -->|"(1) task"| E["Engine in serve: serve uid, outside srt, port but no token"]
    E -->|"(2) step_started"| D[("Event log")]
    E -->|"(3) HTTP request"| L["API listener on 127.0.0.1: gateway uid, one route per operation"]
    T[["Token file: held for the gateway"]] -->|"(4) token"| L
    L -->|"(5) HTTPS with Bearer"| F["Forge"]
    E -->|"(6) outcome"| D
    S["Sandboxed agent and command steps"] --x|"refused by srt"| L
```

Figure: the path of one HTTP step. Renders sections 4 and 5 of this ADR; the text is
authoritative.

1. The engine takes the `call: http` task, evaluates its expressions and resolves the request.
2. It records `step_started` with the resolved request.
3. It sends the request to the API listener over plain HTTP on loopback.
4. The gateway reads the token from the file. The engine never holds it.
5. The route for that operation sends the request to the forge over HTTPS, with Bearer.
6. The response returns the same way, and the engine records `step_completed` or the failure.

A sandboxed agent or command step cannot reach the listener, because srt does not list its port.

**The client** speaks HTTP/1.1 only, opens a new connection per call, and has no pool, TLS, proxy
or redirect. One connection per call is what makes "the engine never resends" true. It depends on
`hyper` and `hyper-util`, both already in `Cargo.lock`; `hyper` is what `axum`, which
[ADR-0006](0006-implementation-language-rust.md) names, is built on. It is not `reqwest`, whose
TLS, proxy and redirect code is what this client must not have.

**The event log.**

- `step_started` holds the resolved request: method, endpoint name, filled path, query, headers,
  body, timeout and settings (as written if preparation failed, as the command step does). It holds
  no credential, because the engine has none.
- `step_completed` holds `{output}`. A body is parsed when the content type is JSON: the media
  type is `application/json` or ends in `+json`, and parameters are ignored. A response with no
  content type is not JSON. A parse failure fails the step. A body that is not JSON is a string
  when it is valid UTF-8; if not, the step fails. An empty body is null.
- The recorded response headers are a fixed list: `content-type`, `etag`, `last-modified`, `link`
  and `retry-after`. Never `location` or `set-cookie`.

**Size.** The engine reads at most 1 MiB of response body, then stops and fails the step (ADR-0025:
no truncation, no spill). A list call must ask for a small page.

**Untrusted data.** A response is data, like an agent's output. Workcell has no taint marking; the
protection is structural. Data flows only through `output.as` and `export.as` and is never parsed
as an expression. It cannot add a body key, a header, a query name or a path segment, and as a path
value it must pass the placeholder's pattern.

### 6. Failure and time

**Status.** 200 to 299 succeeds. Anything else fails the step: `$error.type` is `runtime`, a new
`$error.status` holds the status, and the message carries the status and the first 2 KiB of the
body. `nonSuccess: result`, which needs `output: response`, makes any status a normal result in that
shape. Redirects are never followed, so a 3xx is outside 2xx in both modes.

**Timeout.** It is `timeout.after`, else `http_timeout_seconds` from `workcell.yaml` (default 60), a
top-level key beside `command_timeout_seconds` (ADR-0034). Zero is refused. It covers the whole
call, from connect to the last body byte. On expiry the engine closes the connection and fails the
step with type `timeout`. ADR-0033 decision 11 says the engine asks the target to cancel; for one
request, closing the connection is the only cancel there is. Its rule about an external run id is
for runs the engine starts (CI over HTTP, roadmap stage 2), which this ADR does not design.

**Retries.** Neither the engine nor the gateway retries. Only `try` with `retry` does, and it
reruns the whole body ([ADR-0028](0028-loops-error-handling-and-waits.md)).

**Outcome unknown.** A write is a `post`, `patch`, `put` or `delete`. An outcome-unknown write is
any failure of a write once sending began, except a fully received status outside 200 to 299. That
covers: started with no result after an engine stop; timeout; cut connection; a response body over
1 MiB; an unreadable body; and a result that fails the 1 MiB step-result limit of ADR-0025 after a
2xx.

A fully received status outside 200 to 299 wins over a body failure. Such a write counts as
answered with an error status, even if its body was too large or unreadable. The error message
then carries no body. With `nonSuccess: result` the step fails too, since no result can hold it.

**Resume and rerun.**

- An outcome-unknown write fails with a new `$error.type`, `interrupted`, after an engine stop. In
  the other cases it keeps its own failure type. In every case the engine never sends it again
  unprompted: on resume and on every later run of the same run it is replayed as failed, unless
  the step has `onResume: rerun`. Use that only for a call that is safe to repeat. A `try` with
  `retry` around it, or a `catch` that calls again, still can send it (see the list below).
- A write that failed before sending (preparation, a path value that does not match), or that the
  forge answered with a status outside 200 to 299, is retried when a failed run is run again, as
  ADR-0014 says for every failed step.
- A `get` always runs again.
- To get past an outcome-unknown write, the workflow catches it with `try` and looks the object
  up, or a new run is started. That is the cost.

This differs from the command step, which always reruns (ADR-0034), because a repeated create is
visible outside the cell and the forge has no idempotency key (GitHub documents none; from its
public documentation, checked 2026-12-27). For writes of this step kind only, it departs from:

- ADR-0014: "A failed run is retried from its failed step", and its resume of a started step.
- ADR-0034 section 6: a started step with no result runs again, "for every step". ADR-0027 states
  the same resume of a started step.
- ADR-0028: a step that failed with no `error_caught` after it (a crash in between, or an uncaught
  failure) runs again on a rerun. An outcome-unknown write does not.

The full type is `https://serverlessworkflow.io/spec/1.0.0/errors/interrupted`, with the title
"Interrupted Error". ADR-0028 uses the standard type URIs. `interrupted` departs from that: it is
Workcell's own type, written in the same form. The spec's standard types, such as `timeout`, do
not include it.

**Calls that may happen twice:**

1. Any `get`, on resume or when a failed run is run again.
2. A write with `onResume: rerun`, the same.
3. Any call inside a `try` body that is retried, writes included. The author chose that.
4. A write that failed before sending or with an error status, when the failed run is run again.
   As far as the answer says, it was not carried out the first time, but a 5xx can lie.
5. Not by the engine: a workflow that catches an outcome-unknown write and sends the call again in
   its `catch` makes a duplicate. Look the object up first.

`$error.status` and `interrupted` extend the `$error` of ADR-0028.

### 7. Tests, and what is assumed

| Part | Tested by |
|---|---|
| Parser and static checks | Unit tests in `workcell-workflow`. |
| Generator | A fixture with the expected gateway config, and the refusals. |
| Engine | Integration tests against a stub HTTP server in the test, on a claimed port, playing the gateway. No time limits in tests. |
| Gateway | A real agentgateway with a stub forge, in `just outside-tests`. |

The engine tests cover statuses, a server that never answers (the timeout fires for certain), an
over-size body, a 3xx that is not followed, resume from a log with a started step (`get` reruns,
`post` fails `interrupted`, `onResume: rerun`), a failed run run again (an outcome-unknown write
stays failed, an error-status write is retried), and `try` with `retry`.

The gateway behaviour is measured in the gateway slice, with no spike. Until then these are
assumptions read from the agentgateway v1.8.1 schema and source, not measured in this repo:

1. Regex path routes together with the normalize rules: an unlisted path or method gets 404 and the
   stub forge sees nothing, including for a repository name with a dot.
2. The header allow-list on a `routes:` entry: the stub forge receives only listed headers.
3. Bearer injection for a REST call, replacing a client `Authorization`.
4. A 3xx is passed back with `Location` and not followed.
5. No resend of a request.
6. Three listeners that do not serve each other's paths, with different credentials.

If one fails, the slice stops and the design comes back to the owner.

Measured in this repo already:

- loopback bind in the `gateways:` form (ADR-0037);
- exact method and path routes with 404 for the rest, `Authorization` replacement and file secrets
  ([git-route spike](../../spikes/git-route/README.md), ADR-0026);
- srt refusing unlisted loopback ports (ADR-0018, ADR-0037).

Only the live bed can prove that a sandboxed agent or command step cannot reach the API port or
read the secret file, the uid split, and, against a real forge, that the Bearer token and its scope
work. A real forge is still open.

## Alternatives considered

| Option | Why not chosen |
|---|---|
| A free URL in the workflow, checked by the engine against an allow-list | Data would build the URL, and one parser difference reaches another host or port. |
| One prefix route over the repository | It allows merge, delete and settings calls within the token's scope. The git-route spike measured prefix routes forwarding traversal with the credential. |
| A built-in set of forge operations | Forge knowledge inside Workcell, against ADR-0024. |
| The engine holds the token and calls the forge directly | Refused by ADR-0026. |
| A command step with curl and a sandbox profile that reaches the API route | It puts the route on a sandbox allow-list, against ADR-0024 ("on no sandbox's allow-list"). |
| General named endpoints now | It decides ADR-0033's unbuilt config before a second endpoint exists. The syntax leaves room. |
| Always rerun on resume, as commands do | Duplicate issues and pull requests. |
| A shared secret header that the engine sends and the listener checks | The engine would hold a secret, and it is not measured. The accepted residual risk of ADR-0024 stays as it is. |
| `reqwest` as the client | It brings TLS, proxy and redirect handling the client must not have. |
| A spike first | The gateway slice writes the same measurements as permanent tests. |
| Free request bodies | An agent's output could add any field the forge accepts. |

## Consequences

Good:

- Opening a pull request, commenting and reading checks can be steps the engine runs.
- A workflow and its data cannot choose the host, the port or the repository in the path.
- The token stays in agentgateway. No sandboxed step is meant to reach the route.
- A workflow that needs an unlisted operation fails at run start, not halfway.

Bad or costly:

- The operator must keep the operation list, and keep merge, delete, settings, secret and CI start
  operations off it. Workcell cannot check this.
- Field values stay free data (section 3).
- A write with an unknown outcome stays failed, on resume and on rerun, unless the step opts in.
  The engine never sends it again unprompted, though `try` with `retry` or a `catch` that calls
  again can. To get past it, the workflow must catch it, or a new run is needed.
- Workcell does not tie `base_path` to the git route's repository. That the calls stay in the
  cell's one repository depends on the operator writing it so.
- A list call over 1 MiB fails, and the step does not follow pagination links.
- The client is a new direct dependency on `hyper` and `hyper-util`.

Which accepted ADRs this extends or departs from. None is superseded.

| ADR | Extension or departure |
|---|---|
| ADR-0024, sections 3 and 5 | The design of the HTTP step and the API route. |
| ADR-0025, expression places | `metadata.path`, `query` and `body` values. |
| ADR-0014, failed runs and started steps | Departs: an outcome-unknown write is not sent again. |
| ADR-0027, started steps | Departs, in the same way. |
| ADR-0028, `$error` | `$error.status`, which its shape did not have, and the type `interrupted`. Departs on rerunning an uncaught outcome-unknown write, and from its standard type URIs: `interrupted` is Workcell's own. |
| ADR-0034, `metadata` and `timeout` on `run` only | Both also apply to `call: http`. |
| ADR-0034, section 6 | Departs: an outcome-unknown write does not run again. |

ADR-0014, ADR-0027, ADR-0028 and ADR-0034 each carry a dated `Amended:` line that names this ADR,
as the [ADR index](README.md) describes.

Follow-ups:

- Give the git routes the header allow-list of the ADR-0009 baseline.
- Redesign the mark-ready step of the [reference workflow](../reference-workflow.md) (see
  Non-goals).

## Non-goals

- GraphQL. It names its target in the body, so a route cannot hold it to one repository. GitHub
  cannot mark a draft pull request ready over REST (public documentation, checked 2026-12-27), so
  the last step of the [reference workflow](../reference-workflow.md) cannot run as sketched.
  Follow-up: redesign that step. The reference workflow is not edited in this change. Its sketches
  also differ in syntax (literal `http://127.0.0.1:4100` URLs, a whole body from one expression)
  and are aligned when the step is built (slice 5).
- Endpoints other than the forge, CI start, and the monitor workflow's targets.
- Polling helpers, pagination following, streaming, non-JSON uploads and `head`.
- The MCP proxy and the A2A server.

## Slice plan

Each slice stays within the "Change size" limits of [AGENTS.md](../../AGENTS.md).

| # | Slice | Crates | Verified by | Live run |
|---|---|---|---|---|
| 1 | Model, parser and static checks for `call: http`; the engine refuses the kind at run start as not executable yet | workcell-workflow, workcell-engine | `just check`, `just wasm`, `just editor-check` | no |
| 2 | `forge.api` config, the generated listener and routes, the `engine.json` fields, the `http_timeout_seconds` key, the checks of section 4 in the generator and, in the engine's loader, the ones section 4 names, and measurements 1 to 6 of section 7 | workcell-config, workcell-engine | `just check`, `just outside-tests` with a real agentgateway, the same step in CI | no |
| 3 | Engine: the run-start checks and the client as a module of its own, tested against a stub server, not yet wired to a step. The run-start checks are tested with a config given in the test, not yet wired in `serve` | workcell-engine | `just check`, `just stress` | no |
| 4 | Engine: the step, its events, result, status, timeout, the resume and rerun rule, `interrupted` and `$error.status`, and the wiring in `serve` | workcell-engine, workcell | `just check`, `just stress` | no |
| 5 | Live check with a stub forge in the bed; architecture figure and reference workflow sketches aligned | workcell-live-checks, docs | the live bed | yes |

Slices 1 and 2 do not depend on each other. Slice 3 needs both, and slice 4 needs 3. No slice
sends a write before slice 4, so the resume rule is never missing. The first slice is 1. If slice
4 passes a limit, `nonSuccess: result` and `$error.status` move to a slice of their own.
`parse.rs` and `gateway.rs` are on the file size allowlist and may only shrink, so slices 1 and 2
add new modules.

## Measured in slice 2

2026-12-28, agentgateway v1.8.1, with a plain-HTTP stub forge. The TLS hop to a forge is not
covered. The numbers are the assumptions of section 7.

1. **Differs from the wording.** The gateway cleans up a path before it matches it. So a
   non-canonical spelling of a listed path (`x/../`, `//`, `%70ulls`, a backslash) is forwarded as
   the clean listed path. `%2f`, `%5c` and `%00` get 400, not 404. The forge received only listed
   methods and clean listed paths. The project owner accepted this on 2026-12-28, because the
   engine is to check every path value (section 2) and so never sends such a spelling.
2. Holds. The generated allow-list is one `filterKeys` expression, not the enumerated form. A
   broken expression fails open, and agentgateway's `--validate-only` does not notice. A permanent
   test guards it.
3. Holds.
4. Holds.
5. Holds.
6. Holds for the git and API listeners. The model listener forwards other POST paths to the model
   upstream. Checking that is already on the [roadmap](../roadmap.md).

Also measured: unlisted query parameters pass unchanged.

Slice 2 was split in two, the engine's loader and then the generator, because of the size limit.
The main rules that go beyond section 4: an empty operation list is refused, operations that differ only
in placeholder names count as the same, and the API route's secret may not be the model gateway's
either, so that the model key never goes to the forge. `forge.api` works without `forge.git`; a
`forge` section with neither is refused. The loader does not check the stats or egress port,
since `engine.json` holds neither. The generator does.
