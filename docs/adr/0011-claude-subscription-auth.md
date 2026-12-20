# 0011. Claude subscription auth: proxy-held token first, in-sandbox credential by exception

- Status: Accepted
- Date: 2026-12-18
- Amended: 2026-12-20 (ADR-0020, Proposed, generates the proxy-held token mode and measures it
  against agentgateway with a stub)

## Context

Workcell runs Claude Code as a harness inside the sandbox.
[ADR-0003](0003-no-secrets-in-the-sandbox.md) forbids secret values there: the proxy layer (zone 2)
holds credentials and injects them on egress. Spike C (`spikes/secret-proxies/`) showed this works
for an API key, which agentgateway injects as `x-api-key`
([ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md)).

Owner input (2026-12-18): subscription support is a requirement, even if that means `/login` with
the credential in the sandbox. API key must be supported too.

Owner decision (2026-12-18, after the live check passed): the proxy-held subscription token is a
normal supported mode, documented for any user, each with their own token ("accept for everyone").
The owner made this choice knowing that Anthropic's terms do not say whether a self-run proxy may
hold and attach the user's own subscription token.

Spike D ([README](../../spikes/subscription-auth/README.md), the evidence for this ADR) looked at
how Claude Code authenticates with a subscription and whether a proxy can supply that credential.
The evidence is stubs, one live check and third-party reports:

- Claude Code does not start with no credential. It starts with a placeholder in
  `CLAUDE_CODE_OAUTH_TOKEN`, sends the OAuth beta itself, and a proxy that replaces `Authorization`
  with a fake upstream token made a strict stub accept it.
- agentgateway v1.8.1 injects `Authorization: Bearer` from a watched file with `auth.key` and picks
  up a change in about 0.3 s.
- A `claude setup-token` token lasts one year and has no refresh token. A stored `/login` is
  refreshed by Claude Code, so its refresh token sits next to the harness.
- Anthropic documents a user signing in to the unmodified binary with their own subscription, and a
  gateway that forwards the harness's own token. Its legal page says developers may not "collect,
  store, or intermediate Claude.ai credentials or session tokens". Whether that covers a proxy a
  user runs on their own token is not stated. The Usage Policy fragments we saw mention services
  that "route requests through consumer subscriptions".
- Live result (2026-12-18, measured once by the token owner): Claude Code 2.1.353 holding only a
  placeholder, with the spike's stub proxy attaching the owner's real `setup-token` as
  `Authorization: Bearer`, sent one `POST /v1/messages` to `api.anthropic.com` and got HTTP 200.
  The limits: one request, one account, one day, mode F only, through the stub proxy and not
  agentgateway, `-p` mode only. It says nothing about the terms.
- Other projects report the same design working (Docker sbx) or propose it, and no server-side
  rejection of an unmodified Claude Code was found. These are not Anthropic statements.

## Decision

1. We will support two auth modes for Claude Code: an API key (the baseline, injected by the proxy
   as `x-api-key`, per Spike C) and the user's own Claude subscription.
2. **Subscription, proxy-held token (the supported mode).** The user creates the token with
   Anthropic's own `claude setup-token`, outside Workcell. It is mounted as a secret file read
   only by the proxy layer (zone 2). agentgateway's llm route injects it with `auth.key` as
   `Authorization: Bearer`.
   The sandboxed harness gets a clearly fake placeholder in `CLAUDE_CODE_OAUTH_TOKEN`, so it runs in
   OAuth mode and sends the OAuth beta itself (case F), and gets `ANTHROPIC_BASE_URL` at the proxy.
   The proxy also ensures the OAuth beta is present. This keeps ADR-0003 intact. The shape passed
   one live check (see Context) and is otherwise stub-verified. It is a normal supported mode, not
   experimental. Its standing under Anthropic's terms is unclear, and the owner has accepted that
   risk for everyone (see Consequences).
3. **Subscription, fallback shape.** The credential goes inside the sandbox, as described in the
   spike (one dedicated `setup-token` per Workcell as `CLAUDE_CODE_OAUTH_TOKEN`, or `/login` with a
   per-sandbox `CLAUDE_CONFIG_DIR`). We use it only when the proxy-held shape is unusable, and only
   through a separate ADR that amends ADR-0003 explicitly and is accepted by the owner. This
   ADR records the cost. It does not grant the exception. The live result means the fallback
   is not currently needed.
4. **Rules in all modes.**
   - Use the unmodified Claude Code binary.
   - Workcell never implements its own Claude login flow and never removes an auth method.
   - Each user brings their own credential.
   - No token appears in the repo, in config text, in logs or in `config_dump`.
   - Never share one `.credentials.json` between sandboxes.
   - Set `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, or route every Anthropic host the harness
     uses through the proxy.
   - Workcell's user documentation for the proxy-held subscription mode must state plainly that
     Anthropic's terms do not address a self-run proxy holding the user's own subscription token,
     link Anthropic's legal-and-compliance page
     (<https://code.claude.com/docs/en/legal-and-compliance>), and say that the user decides for
     their own account. This is an honesty rule, not a gate.

## Alternatives considered

- **API key only.** Simple and fits ADR-0003. Rejected: the owner requires subscription support.
- **In-sandbox credential as the default.** What most setups do, and it works with no proxy
  changes. Rejected as the default: it breaks ADR-0003 where a proxy path appears to exist. It stays
  the recorded fallback.
- **Placeholder `ANTHROPIC_AUTH_TOKEN`, with the proxy adding the beta (case E).** It works on the
  stub. But the harness then behaves as a gateway client, with a different default model and no
  OAuth beta of its own, so the upstream sees a less ordinary request.
- **Proxy holds a refreshable `/login` and terminates the refresh.** It would keep the refresh
  token out of zone 1. Rejected: it is our own code, it intermediates more, and agentgateway does
  not support it.
- **Proxy-held token for the owner's own use only, gated for other users until Anthropic
  confirms.** Declined by the owner: subscription support is a requirement as a normal feature, not
  a private exception.
- **Keep the proxy-held mode experimental until Anthropic answers.** Declined by the owner: waiting
  on Anthropic has no known end.
- **Header transformation instead of `auth.key`.** It leaks the secret into the config dump,
  because the value must be expanded into the config text, and the token is rewritten into
  `x-api-key`. Rejected.

## Consequences

Good:

- Subscription users keep ADR-0003: no credential in the sandbox, and no refresh token anywhere.
- The mechanism is the same as for API keys (a mounted file, `auth.key`, rotation in about 0.3 s),
  so the proxy layer gains no new component.
- The tested pieces are Anthropic's own tools: `claude setup-token` and the unmodified binary.

Bad, risky or costly:

- A `setup-token` lasts one year, so rotation is manual and yearly.
- A setup-token cannot establish Remote Control sessions or fetch claude.ai connectors. Those
  features are lost in the preferred shape.
- Accepted risk (owner decision). Whether a self-run injecting proxy is allowed is not settled.
  Anthropic "reserves the right to take measures to enforce these restrictions and may do so
  without prior notice". Users of this mode could have their account limited. By documenting this
  mode for others, the project documents a configuration closest to the "intermediate Claude.ai
  credentials" wording. Only Anthropic can settle it. The live check does not reduce this risk.
- The `auth` block is mandatory on the llm route. Without it a client `x-api-key` passes through.
- The proxy must cover every Anthropic host the harness uses, or the harness fails with 401 (as
  reported for `mcp-proxy.anthropic.com`).
- If the fallback is ever used, it weakens the central security claim of ADR-0003: a real,
  long-lived, account-wide credential in zone 1, readable by any prompt injection, with a blast
  radius of the whole subscription for up to a year. The egress allowlist does not prevent
  exfiltration. Mitigations (a dedicated token per Workcell, rotation, no Anthropic host except
  through the proxy, never logging it) reduce this but do not remove it.

Follow-up work:

- Verify agentgateway against Anthropic's real API in the first prototype.
- The ACP adapter path.
- Running under srt and in a pod.

## Open questions

- Does agentgateway work live against Anthropic's real API, with the same result as the stub proxy?
- What is the terms standing of a self-run injecting proxy on the user's own token?
- Does the ACP adapter (`@agentclientprotocol/claude-agent-acp`) honour the same environment
  variables?
- How is a `setup-token` revoked before it expires?
- Which Anthropic hosts do interactive use and ACP need beyond `api.anthropic.com`?
