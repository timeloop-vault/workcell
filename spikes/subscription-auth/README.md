# Spike D: subscription auth for Claude Code

This spike asks whether Workcell can run Claude Code on the user's own Claude subscription
without breaking [ADR-0003](../../docs/adr/0003-no-secrets-in-the-sandbox.md), and what it costs if
it cannot. Every test used local stub servers and fake values, except one live check by the token
owner (see [Live check](#live-check-run-by-the-token-owner-only)). That check sent one request to
Anthropic's real API through the stub proxy, and it was accepted.

Verdict: a proxy-held `setup-token` is the preferred shape. It works against a stub, and it passed
one live check (one request, one account, one day, through the stub proxy and not agentgateway).
One issue report about Docker's sandbox tool says the same design works with a Max login (not a
`setup-token`). That is not an Anthropic statement. The design's standing under Anthropic's terms is
unclear, and the live result does not change that. The fallback puts a long-lived credential in the
sandbox, and the live result means it is not currently needed. The ADR proposal (accepted by the
project owner on 2026-12-18) is in [ADR-proposal.md](ADR-proposal.md).

Labels used below:

- **Measured in this spike**: we ran it, against stubs or, where stated, live.
- **From official docs**: a quote from an Anthropic page, fetched 2026-12-18.
- **Interpretation**: our reading. It is not legal advice and not an Anthropic statement.
- **Secondary, not verified by us**: a third-party report. None of these is an Anthropic statement.

Owner input (2026-12-18): subscription support is a requirement, even if that means `/login` with
the credential in the sandbox. API key must be supported too.

Owner decision (2026-12-18, after the live check passed): the proxy-held subscription token is a
normal supported auth mode, documented for any user, each with their own token. It is not gated as
experimental. The owner made this choice knowing that Anthropic's terms do not say whether a
self-run proxy may hold and attach the user's own subscription token. This is an accepted risk. It
is not a statement that the terms permit it.

## Answers

### Q1. Do Anthropic's terms allow this?

- **From official docs**: OAuth is for "ordinary use of Claude Code". A user may sign in to the
  unmodified Claude Code binary with their own subscription, including on a hosting platform.
  Developers may not "collect, store, or intermediate Claude.ai credentials or session tokens".
- **Interpretation**: scripted use by the subscriber of the unmodified binary, in a container on
  their own machine, and a proxy that forwards the harness's own token are all on a documented
  path. A proxy that holds the token for a harness that has only a placeholder is not addressed for
  a user's own proxy on their own token. Only Anthropic can settle that. The live check passing
  does not change what the terms say.

### Q2. What is the mechanism, and does injection work?

- **From official docs**: Claude Code takes a credential from a fixed precedence list
  (`ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, a stored `/login`).
  With a login, the upstream needs an OAuth capability in `anthropic-beta`.
- **Measured in this spike**: Claude Code does not start with no credential (cases A, G). It runs
  with a placeholder when the proxy supplies the real token (cases E, F). agentgateway v1.8.1 can
  inject `Authorization: Bearer` from a file and picks up a change in about 0.3 s (against a stub).
- **Measured in this spike, live once**: Anthropic's real API accepted one request whose token a
  proxy attached for a Claude Code holding only a placeholder (mode F, through the stub proxy, not
  agentgateway). See Live check for the result and its limits.
- **Secondary, not verified by us**: Docker sbx reports the same placeholder design working with a
  Max login. No report was found of a server-side rejection for an unmodified Claude Code whose
  token a proxy swapped. Our live check agrees for one request.

### Q3. What is the credential lifecycle?

- **From official docs**: a `setup-token` lasts one year and is used as is. It has no refresh
  token. A stored `/login` is refreshed by Claude Code and has a hard end.
- **Interpretation**: a `setup-token` fits zone 2 as a mounted secret file. A refreshable login
  would put access and refresh token in zone 1, or needs our own OAuth-refresh proxy, which
  intermediates more.

### Q4. What is the fallback, and what does it cost?

The live check passed, so this fallback is not currently needed. If injection stops being usable,
the credential goes inside the sandbox: one dedicated `setup-token`
per Workcell as `CLAUDE_CODE_OAUTH_TOKEN`. The cost is a real, long-lived, account-wide credential
in zone 1 that any prompt injection can read. ADR-0003 says such a tool "needs a new ADR, not an
exception". Detail in Findings, section Q4.

## Secret zones

```mermaid
flowchart LR
    USR["User: runs claude setup-token"]
    SECF["Secret source for zone 2: mounted file with setup-token"]
    API["api.anthropic.com"]
    subgraph SBX["Zone 1, sandbox: Claude Code"]
        HARN["Claude Code, unmodified"]
        PH["Placeholder in CLAUDE_CODE_OAUTH_TOKEN"]
        CRED["Fallback: token or .credentials.json"]
    end
    subgraph PRX["Zone 2, proxy layer: agentgateway"]
        MODP["Model proxy: auth.key"]
    end
    subgraph CPL["Zone 3, control plane and engine: path only"]
        CP["Control plane and engine"]
    end
    USR -->|"1. creates token, once a year"| SECF
    CP -->|"2. file path, no value"| MODP
    SECF -->|"3. mounted for and read by the proxy only"| MODP
    PH -->|"fake, no real value"| HARN
    HARN -->|"4. model call, base URL at proxy"| MODP
    MODP -->|"5. Authorization Bearer injected"| API
    USR -.->|"X. fallback: token or login"| CRED
    CRED -.->|"X. read by Claude Code, refresh by Claude Code"| HARN
    HARN -.->|"X. direct, credential in zone 1"| API
    classDef exception stroke-dasharray: 5 5
    class CRED exception
```

*Figure 1: preferred shape (solid arrows 1 to 5) and the fallback (dashed arrows marked X). In the
preferred shape the real token goes from the user to a mounted file to the proxy only. Zone 1 holds
a placeholder, and no refresh token exists anywhere. The fallback is the ADR-0003 exception: the
credential, and with `/login` also a refresh token, sits in zone 1.*

1. The user creates the token with Anthropic's own `claude setup-token`, outside Workcell. It lasts
   one year.
2. The control plane passes only the file path to the proxy layer.
3. The file is the secret's source for zone 2. It is mounted for the proxy layer, and only the
   proxy reads it. The value never enters zone 1 or zone 3. A change to the file is picked up in
   about 0.3 s.
4. Claude Code runs with a fake `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_BASE_URL` at the proxy.
5. agentgateway replaces `Authorization` with the real token and makes sure the OAuth beta is
   present.
X. (Fallback only, dashed arrows in the figure.) The credential is in zone 1. Claude Code reads it
   and, for a `/login`, refreshes it. This is not allowed by ADR-0003 without a new ADR.

Renders: "Findings" below, Q2 to Q4, and the zones of ADR-0003. Non-normative: the text is
authoritative.

## Findings

### Q1. Terms

All pages fetched 2026-12-18.

**From official docs.**

Consumer Terms (effective Oct 8, 2025), <https://www.anthropic.com/legal/consumer-terms>:

- Section 3 forbids, "Except when you are accessing our Services via an Anthropic API Key or where
  we otherwise explicitly permit it," access "through automated or non-human means, whether through
  a bot, script, or otherwise."
- Section 2: "You may not share your Account login information, Anthropic API key, or Account
  credentials with anyone else".
- Neither "Claude Code" nor "OAuth" appears in the Consumer Terms.

Legal and compliance page, <https://code.claude.com/docs/en/legal-and-compliance>:

- The Consumer Terms apply "for Free, Pro, Max, and Ultra users".
- "OAuth authentication is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra,
  Team, and Enterprise subscription plans and is designed to support ordinary use of Claude Code
  and other native Anthropic applications."
- "Anthropic does not permit third-party developers to offer Claude.ai login into their own
  applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of
  their users. Moreover, developers may not collect, store, or intermediate Claude.ai credentials
  or session tokens — sign-in to a Claude account must complete through Anthropic's own flow."
- "Nor does it prevent an end user from signing in to the unmodified Claude Code binary with their
  own Claude subscription, including where a platform hosts Claude Code as described under *Can
  customers offer Claude Code in their products?* above."
- Hosting conditions: "The Claude Code binary must not be modified." and "customers may not
  remove, disable, or restrict any authentication method built into it". "Customers may not pay
  for, resell, or intermediate Claude usage on their end users' behalf. Each end user must
  authenticate with their own Anthropic API key, Claude subscription plan credentials, or 3P
  inference provider credential". Running Claude Code in "products or services (e.g. in hosted
  sandboxes or other agent infrastructure) requires agreeing to our Commercial Terms of Service".
- "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of
  Claude Code and the Agent SDK."
- "Anthropic reserves the right to take measures to enforce these restrictions and may do so
  without prior notice." Questions go to "contact sales".

Authentication page, <https://code.claude.com/docs/en/authentication>:

- "For CI pipelines, scripts, or other environments where interactive browser login isn't
  available, generate a one-year OAuth token with `claude setup-token`".
- "This token authenticates with your Claude subscription and requires a Pro, Max, Ultra, Team, or
  Enterprise plan."
- Precedence item 5: "Use this for CI pipelines and scripts where browser login isn't available."

LLM gateway page, <https://code.claude.com/docs/en/llm-gateway>:

- "Setting only that variable, without a gateway credential or company sign-in, doesn't replace
  the subscription. Requests still route through the gateway, but a saved claude.ai login remains
  the active credential, so its usage limits and billing apply. Gateways that pass this traffic on
  to Anthropic must forward `Authorization` and the OAuth capability in `anthropic-beta`".

Dev container page, <https://code.claude.com/docs/en/devcontainer>:

- It documents subscription sign-in inside a container and storing "a `CLAUDE_CODE_OAUTH_TOKEN`
  from `claude setup-token` as a Codespaces secret".
- It warns dev containers "do not prevent a malicious project from exfiltrating anything
  accessible inside the container, including the Claude Code credentials stored in `~/.claude`".

Usage Policy (effective Dec 8, 2026), <https://www.anthropic.com/legal/aup>, section "Do Not Abuse
Our Platform". The fetch returned fragments, so these are fragments:

- "Resell, proxy, or otherwise provide access to Claude through unauthorized means," ...
  "including services that route requests through consumer subscriptions".
- "Intentionally bypass or interfere with capabilities, restrictions, or guardrails established
  within our products,".
- Under "Additional Use Case Guidelines": "Agentic use cases must comply with the Usage Policy."

Plan usage limits, <https://support.claude.com/en/articles/15036540-use-the-claude-plan-usage-limits>:
"the Claude Agent SDK and `claude -p` still draw from your subscription limits" when signed in
with a plan.

**Interpretation** (ours, not legal advice):

- (a) Scripted or headless use by the subscriber of the unmodified binary is documented. It is
  plausibly the "explicitly permit" exception. The limit is "ordinary, individual usage", which is
  not defined.
- (b) A container on the subscriber's own machine is on the documented path.
- (c1) A proxy that forwards the harness's own token is the documented gateway pattern.
- (c2) A proxy that holds the token and attaches it, for a harness that holds only a placeholder,
  is not addressed for a user's own proxy on their own token. The "collect, store, or intermediate"
  and AUP "proxy ... route requests through consumer subscriptions" wording is aimed at developers
  and services that give access to others. Nothing says a self-run one is fine.
- For Workcell as a project: ship the unmodified binary, implement no login flow of our own, remove
  no auth method, and have each user bring their own credential. Only Anthropic (contact sales) can
  settle (c2).

### Q2. Mechanism

**From official docs** (the authentication, env-vars, llm-gateway-connect and llm-gateway-protocol
pages under <https://code.claude.com/docs/en/>):

- `/login` is a browser OAuth flow with a paste-code fallback ("paste it into the terminal at the
  `Paste code here if prompted` prompt").
- `claude setup-token` "opens the same browser authorization flow as `/login`", prints a one-year
  token, "does not save the token anywhere", and "can't establish Remote Control sessions or fetch
  claude.ai connectors". There are also `claude auth login|logout|status`.
- Precedence, highest first: cloud provider variables; `ANTHROPIC_AUTH_TOKEN` ("Sent as the
  `Authorization: Bearer` header"); `ANTHROPIC_API_KEY` ("Sent as the `X-Api-Key` header");
  `apiKeyHelper`; `CLAUDE_CODE_OAUTH_TOKEN`; Anthropic profile or federation credentials;
  subscription OAuth from `/login`.
- Storage: macOS Keychain (fallback `~/.claude/.credentials.json`, mode 0600), Linux
  `~/.claude/.credentials.json` (mode 0600), Windows `%USERPROFILE%\.claude\.credentials.json`.
  `CLAUDE_CONFIG_DIR` moves it.
- Upstream: with a login, "`Authorization` carries the login's token" and `anthropic-beta` "also
  carries an OAuth capability that the upstream requires, and stripping it fails those requests
  with `401`". "The CLI has no credential of its own: a reachable base URL isn't one".
- Some calls ignore `ANTHROPIC_BASE_URL` and go to `api.anthropic.com` directly (fast-mode check,
  WebFetch preflight, feedback). `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` switches
  non-essential traffic off.
- Bare mode does not read `CLAUDE_CODE_OAUTH_TOKEN`.
- Not documented: the beta value, the token endpoint host, the access-token lifetime, and the
  credential file field names.

**Measured in this spike**: Claude Code 2.1.352 on Windows, run as
`claude -p ... --output-format json --max-turns 1`, with an empty isolated `CLAUDE_CONFIG_DIR`,
`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, a local stub upstream and a local stub proxy, fake
values only. Reproduced on two runs. "Strict upstream" means the stub returns 401 unless
`Authorization` is the fake upstream token and `anthropic-beta` has an `oauth-` value.

| case | proxy mode / upstream | harness credential | started | credential header seen by proxy | oauth beta from harness | outcome |
|------|----------------------|--------------------|---------|---------------------------------|-------------------------|---------|
| A | passthrough | none | no, 0 requests | - | - | "Not logged in · Please run /login", exit 1 |
| B | passthrough | `ANTHROPIC_AUTH_TOKEN=placeholder-not-a-secret` | yes | `authorization: Bearer placeholder-not-a-secret` | absent | stub-ok |
| C | passthrough | `ANTHROPIC_API_KEY=placeholder-not-a-secret` | yes | `x-api-key: placeholder-not-a-secret` | absent | stub-ok |
| D | passthrough | `CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-fake-not-a-real-token` | yes | `authorization: Bearer sk-ant-oat01-fake-not-a-real-token` | `oauth-2025-04-20` | stub-ok |
| E | inject, strict upstream | as B | yes | Bearer placeholder (proxy replaced it and added the beta) | absent | stub-ok |
| F | inject, strict upstream | as D | yes | Bearer fake (proxy replaced it) | `oauth-2025-04-20` | stub-ok |
| G | inject, strict upstream | none | no, 0 requests | - | - | "Not logged in · Please run /login" |
| H | passthrough, strict upstream | as B | yes | Bearer placeholder | absent | upstream 401 on every attempt; Claude Code kept retrying until the 30 s timeout (exit 124) |

Other measurements:

- The only path hit was `POST /v1/messages?beta=true`. There was no call before the first message,
  so a fake OAuth token is not validated at start.
- In OAuth mode (D, F) the harness inserts `oauth-2025-04-20` after `claude-code-20250219` and adds
  `extended-cache-ttl-2025-04-11`.
- The default model differed: claude-opus-5-5 in B, C, E and H, claude-sonnet-5-5 in D and F.
- The system prompt has 3 blocks. The first starts
  `x-anthropic-billing-header: cc_version=2.1.352.714; cc_entrypoint=sdk-cli;`, the same in B, C
  and D.
- Header names sent: accept, accept-encoding, anthropic-beta,
  anthropic-dangerous-direct-browser-access, anthropic-version, content-type, user-agent, x-app,
  x-claude-code-session-id, x-stainless-*.
- No onboarding workaround was needed for `-p`.

Answer to "can the harness run with no credential and a base URL": no (A, G). It runs with a
placeholder and the proxy supplying the real credential (E, F), against a stub.

**Measured in this spike: agentgateway v1.8.1**, in WSL Debian against a stub
(`agentgateway/` in this folder):

| variant | upstream Authorization | x-api-key | anthropic-beta | SSE | rotation |
|---------|------------------------|-----------|----------------|-----|----------|
| 1 llm route `auth.key` + location header Authorization prefix "Bearer ", secret from file | Bearer token | absent | client value merged with injected (`foo-1,oauth-placeholder-beta`) | yes | file change picked up in about 0.3 s, no restart |
| 1 same, secret from env var name | Bearer token | absent | merged | not run | not run |
| 2 llm route, header set by transformation | absent | token rewritten into x-api-key | none configured in this variant | not run | not run |
| 2b CEL env/file access | nothing injected | - | - | not run | not run |
| 3 plain HTTP route with `backendAuth.key` | Bearer token | absent (needs explicit remove of client authorization/x-api-key) | merged | yes | about 0.3 s |

Notes:

- Variant 1 strips the client `Authorization` and `x-api-key`. Without an `auth` block the llm
  route passes a client `x-api-key` through.
- Variant 2 leaks the secret into `config_dump`, because it must be expanded into the config text.
- Variant 3 loses the gen_ai metrics (token accounting), model matching and the
  `anthropic-version` default.
- The token was not found in `config_dump` or the gateway log in variant 1.
- Schema only, not measured: `llm.providers[].defaults.auth` and other BackendAuth variants.

The working stanza, as in `agentgateway/configs/v1-llm-bearer-file.yaml` (`@W@` is replaced by
`run.sh` with the Linux temp directory). It is verified against a stub only, not the real API:

```yaml
llm:
  port: 4400
  policies:
    transformations:
      request:
        set:
          anthropic-beta: '"anthropic-beta" in request.headers ? request.headers["anthropic-beta"] + ",oauth-placeholder-beta" : "oauth-placeholder-beta"'
  models:
  - name: "*"
    provider: anthropic
    params:
      baseUrl: http://127.0.0.1:9899/v1
    auth:
      key:
        value: {file: @W@/token.txt}
        location: {header: {name: Authorization, prefix: "Bearer "}}
```

In a real config the injected beta must be `oauth-2025-04-20`, the value Claude Code itself sent in
cases D and F. The stub config uses `oauth-placeholder-beta`.

**Secondary evidence from other projects** (2026). None is an Anthropic statement.

- Docker sbx: the sandbox holds the placeholder `sk-ant-oat01-proxy-managed`, and a proxy outside
  adds the credential on `api.anthropic.com`. An issue reporter says it works with a Max login:
  <https://github.com/docker/sbx-releases/issues/945> (Dec 2026). The same setup failed with 401 on
  `mcp-proxy.anthropic.com` until that host was added to the proxy's list, and the proxy also
  replaces `Authorization` on `platform.claude.com`:
  <https://github.com/docker/sbx-releases/issues/970> (Dec 2026). So an injecting proxy must cover
  every Anthropic host the harness uses.
- agent-mitm-proxy keeps access and refresh tokens in the proxy, gives Claude Code placeholders and
  answers refresh requests itself: <https://github.com/EddyPronk/agent-mitm-proxy/pull/8>
  (Oct 2026). It is not stated to be tested live.
- Two other projects propose the same placeholder design, tested only against stand-ins:
  <https://github.com/DavidW475/ade/issues/115> and
  <https://github.com/ramazanpolat/claude-playbooks/pull/319> (Nov 2026).
- No report was found of a server-side rejection for an unmodified Claude Code whose token was
  swapped by a proxy. Reported rejections ("This credential is only authorized for use with Claude
  Code") concern other clients:
  <https://yage.ai/share/claude-code-subscription-not-a-developer-credential-en-20260321.html>
  (blog).

### Q3. Lifecycle

- **setup-token** (from official docs): one year, used as is. "Claude Code uses the token you set
  for the whole session. To replace an expired token, generate a new one and restart." There is no
  refresh, and no refresh token exists anywhere. In the proxy design the token lives in zone 2 (a
  mounted secret file read by the proxy). Zone 3 never needs it. Zone 1 holds a placeholder.
  Rotation: the user reruns `claude setup-token` and replaces the file. agentgateway picks it up in
  about 0.3 s (measured). How to revoke one early: not found, open.
- **Stored `/login`** (from official docs): Claude Code itself refreshes. "A refresh token works
  once, because the exchange replaces it." (env-vars page, `CLAUDE_CODE_OAUTH_REFRESH_TOKEN`). The
  login has a hard end ("Using Claude Code doesn't extend the login"; `claude auth status --text`
  prints "Sign-in ends: between ... and ..."), so a human must sign in again now and then. The
  access and refresh token sit in `.credentials.json` next to the harness: zone 1.
- **Secondary, not verified by us**: sessions that share one credentials file race on the
  single-use refresh token (<https://github.com/anthropics/claude-code/issues/54443>, seen in
  search results only), and a copied credentials file failed with "OAuth token has expired"
  (<https://github.com/anthropics/claude-code/issues/21765>).
- **Interpretation**: moving a refreshable login to zone 2 needs a proxy that terminates the OAuth
  refresh itself, as agent-mitm-proxy does. agentgateway does not do that. It would be our own code
  and would intermediate more.

### Q4. Fallback and its cost

If injection stops being usable (Anthropic rejects it live, or says it is not permitted), the
credential goes inside the sandbox. The live check passed, so this is not currently needed.

- **Least-bad form**: one dedicated `setup-token` per Workcell, given to the sandboxed harness as
  `CLAUDE_CODE_OAUTH_TOKEN`, with the proxy in passthrough for `Authorization` (the documented
  gateway pattern). Never a shared or copied `.credentials.json`. Why it is least bad: no refresh
  token in the sandbox, no refresh race, and a narrower token (no Remote Control, no claude.ai
  connectors).
- **Second form**: `/login` inside the sandbox, with a per-sandbox `CLAUDE_CONFIG_DIR` on a volume.
  It is needed if Remote Control or connectors are wanted, or if the user prefers a login that ends
  sooner. It puts a refresh token in zone 1 and needs a human sign-in when the login ends.
- **Cost against ADR-0003, stated plainly**:
  - A real, long-lived, account-wide subscription credential sits in zone 1.
  - Any prompt injection can read it from the environment or the file.
  - The egress allowlist does not prevent exfiltration, because the model channel and any allowed
    destination can carry it out.
  - The blast radius is the user's whole subscription for up to a year, not one workflow.
  - ADR-0003 itself says this "needs a new ADR, not an exception".
- Mitigations reduce but do not remove the cost: a dedicated token per Workcell, rotation, denying
  all Anthropic hosts except through the proxy, and never logging it.

## Live check (run by the token owner only)

`live-check.sh` is the one script that talks to Anthropic's real API. It asks: does Anthropic
accept a subscription token that a proxy attaches for a Claude Code that holds only a placeholder?

What it does:

- Starts `stubs/inject_proxy.py` on a free localhost port. The upstream is
  `https://api.anthropic.com`.
- Runs one small `claude -p` request. Claude Code is pointed at the proxy and holds only a fake
  placeholder.
- Prints a summary that is safe to paste: statuses, error type and message, request id. It never
  prints a token.

Safety properties, from the script:

- The token is read from a file. The script refuses a file inside the git repository, and an empty
  or missing file.
- The token is handed to the local proxy process only, through one environment variable. It is
  never on a command line, never exported and never printed or logged.
- Claude Code runs in an isolated empty config dir and holds only a fake placeholder. The real
  `~/.claude` is not touched.
- One request. The proxy allows at most 3 requests and stops on the first non-2xx answer. The
  script also stops Claude Code after the first non-2xx answer, and after 60 s.
- Outside stub-test mode the upstream is `https://api.anthropic.com` and nothing else.
- It refuses to run with `xtrace` on, and it asks you to type `yes` first.

Usage:

1. In a normal terminal, create the token with `claude setup-token`.
2. Save it, alone, to a file outside the repo.
3. From the repo root in Git Bash, run
   `bash spikes/subscription-auth/live-check.sh <path-to-token-file>`. It must be Git Bash and
   not WSL bash, because `claude`, `cygpath` and `python` must be the Windows ones. From
   PowerShell, `bash` resolves to WSL, so call Git Bash explicitly, for example
   `& "C:\Program Files\Git\bin\bash.exe" spikes/subscription-auth/live-check.sh /c/path/to/token-file`.
4. Type `yes` when asked.

`MODE=F` is the default: the placeholder is `CLAUDE_CODE_OAUTH_TOKEN`. `MODE=E` uses
`ANTHROPIC_AUTH_TOKEN` as the placeholder instead, and the proxy adds the `oauth-2025-04-20` beta
value itself.

This script is never run by automation, agents or CI. One run sends one real request, billed to
your subscription. It exercises the configuration whose standing under Anthropic's terms is
unclear: see [Q1 in Answers](#q1-do-anthropics-terms-allow-this) and
[Q1 in Findings](#q1-terms).

Result (measured 2026-12-18 by the token owner, by hand, default mode F):

- Setup: Claude Code 2.1.353 on Windows, an isolated empty config dir, holding only the fake
  placeholder `CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-fake-not-a-real-token`. The stub proxy
  (`stubs/inject_proxy.py`, inject mode) held the owner's real `claude setup-token` token and
  attached it as `Authorization: Bearer`. Upstream: `https://api.anthropic.com`.
- Requests forwarded: 1, `POST /v1/messages`, answered HTTP 200.
- The harness's own `anthropic-beta` contained `oauth-2025-04-20`.
- Harness exit code 0, result text `ok`. The script printed `LIVE CHECK: PASS`.

Limits of this evidence:

- One request, one account, one day.
- Mode F only. Mode E was not run live.
- Through the stub proxy, not through agentgateway. agentgateway's bearer injection is verified only
  against a stub.
- `-p` mode only.
- It says nothing about Anthropic's terms.
- Cases A to H were measured on Claude Code 2.1.352. The live check ran on 2.1.353.

## Not tested

- agentgateway against Anthropic's real API.
- Mode E live.
- More than one request, long sessions, streaming tool use.
- The ACP adapter path.
- Interactive mode.
- Running under srt or in a pod.
- `/login` inside a container and its paste-code flow.
- Refresh behaviour and the refresh race.
- Revoking a setup-token.
- Hosts beyond `api.anthropic.com`.
- A Linux build of Claude Code (the harness test ran on Windows).
- `llm.providers[].defaults.auth`.

## Reproduce

Claude Code harness cases A to H. Run from the repo root in Git Bash, on a machine with `claude`
and `python3` on the path (the script calls `python`, `cygpath` and `timeout`):

```
bash spikes/subscription-auth/run.sh
```

agentgateway variants. Run inside WSL (Debian), with the repo on the Linux filesystem, because the
gateway watches files with inotify and that does not work on a Windows mount such as `/mnt/c`:

```
bash spikes/subscription-auth/agentgateway/run.sh
```

Live check against Anthropic's real API, for the token owner only (see "Live check" above):

```
bash spikes/subscription-auth/live-check.sh <path-to-token-file>
```

The second script above calls `spikes/secret-proxies/scripts/fetch-agentgateway.sh`, which downloads
agentgateway v1.8.1 and checks its sha256. It needs `python3` and `curl`. It uses fixed local
ports 9899, 4400 and 19400 to 19402, which must be free.

Safety properties of the scripts:

- Every `claude` run uses an empty temporary `CLAUDE_CONFIG_DIR`, so the real `~/.claude` is never
  read or written. The credential variables are unset before each case.
- `ANTHROPIC_BASE_URL` points at a local stub. Only the fake values `placeholder-not-a-secret`,
  `sk-ant-oat01-fake-not-a-real-token` and `fake-upstream-subscription-token` are used.
- Logs are redacted by `stubs/redact.py` before they are written.
- Work directories sit outside the repo. `out/` and `work/` are gitignored.
- The harness script sends at most one message per case, with a 90 s timeout (30 s for case H).
  Only `live-check.sh` contacts Anthropic. `run.sh` and the agentgateway script never do.

Directory map:

```
run.sh                  harness cases A to H against the stubs
live-check.sh           one real request via the proxy, owner only (never automated)
stubs/                  fake upstream, injecting proxy, log redaction and report table
agentgateway/run.sh     agentgateway variants 1 to 3; SSE and rotation for 1 and 3 (WSL)
agentgateway/configs/   one agentgateway config per variant
agentgateway/*.py       stub upstream, log query and SSE timing helpers
out/                    raw evidence, written by run.sh (gitignored)
ADR-proposal.md         the ADR
```
