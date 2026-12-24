# 0021. The model proxy supports an OpenAI-compatible provider

- Status: Accepted
- Date: 2026-12-20
- Amended: 2026-12-23 (ADR-0037, Accepted: item 6, the engine config no longer lists the loopback
  literal)

<!-- Status: Proposed, Accepted, Superseded by ADR-NNNN, or Rejected. -->

## Context

The generated model proxy so far knows one upstream: the Anthropic API. The key goes out as
`x-api-key`, or, for a subscription token, as `Authorization: Bearer` with the OAuth beta header
([ADR-0018](0018-model-proxy-over-one-loopback-port.md),
[ADR-0020](0020-agentgateway-management-baseline-and-subscription-auth.md)). The generator emits
model settings for Claude Code only. For opencode it emits the ask-everything config and nothing
else, because opencode model settings were untested with opencode 2.x
([ADR-0017](0017-harness-environment-contract.md), item 8).

A self-hosted model server that speaks the OpenAI chat completions API is a common upstream. It
needs a Bearer key, and the harness must not hold that key
([ADR-0003](0003-no-secrets-in-the-sandbox.md)). agentgateway v1.8.1 has an `openAI` provider
with `params.baseUrl` and `params.apiKey` that fits this
([ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md)). opencode can talk to such a
server through its OpenAI-compatible provider package. Claude Code speaks the Anthropic API only.

## Decision

We will let the model proxy front an OpenAI-compatible server, and let opencode use it.

1. `model_proxy.gateway.provider` accepts `openai-compatible` next to `anthropic`. It means any
   server that speaks the OpenAI chat completions API at a base URL, such as a self-hosted model
   server.
2. With it, `auth` must be `api-key` (the default). The key comes from the named entry in
   `secrets` (a file or env reference, never a value). agentgateway sends it as
   `Authorization: Bearer <key>` and replaces whatever the client sent. `auth: subscription` is
   refused: it is the Anthropic subscription token mode of ADR-0011 and ADR-0020.
3. `upstream` is required. There is no default server. Plain `http://` is accepted as well as
   `https://`.
4. A new key, `model_proxy.gateway.model`, names the model the server serves. It is required with
   `openai-compatible` and refused with `anthropic`.
5. The generated agentgateway config uses `provider: openAI` with `params.baseUrl` and
   `params.apiKey` (agentgateway v1.8.1). The ADR-0020 management baseline is unchanged: admin
   off, readiness and stats on loopback, the model listener on `127.0.0.1`.
6. Harness side, for opencode (2.x only) with this provider, the generator now writes model
   settings: a provider `workcell` that uses opencode's OpenAI-compatible provider package, with
   `baseURL` set to the model proxy URL plus `/v1`, a fixed placeholder as the api key (not a
   secret), one model `default` whose `modelID` is the configured model, and the top-level
   `model: workcell/default`. The srt allow-list gets the proxy host and the gateway's loopback
   literal, as for Claude Code ([ADR-0018](0018-model-proxy-over-one-loopback-port.md)). This
   supersedes the "none yet" statement about opencode model settings in ADR-0017 for this
   provider only. opencode with provider `anthropic` still gets no model settings (untested).
7. Claude Code with provider `openai-compatible` is refused at generate time. Claude Code speaks
   the Anthropic API.

## Alternatives considered

- Name the provider `openai`. Rejected: it suggests a default hosted endpoint, which we did not
  test, and `upstream` has no default here.
- A generic free-form header setting for the auth. Rejected: more ways to get it wrong, and
  ADR-0020 keeps auth a closed set.
- Reuse `auth: subscription` to mean a Bearer key. Rejected: it has a different meaning (the
  Anthropic subscription token and its beta header).
- Pin the model in agentgateway (`params.model`) instead of in the harness settings. Not chosen:
  the harness needs a model name anyway. It could be added later.
- Let agentgateway translate, so that Claude Code can use such a server. Not tested, so refused
  for now.

## Consequences

- opencode can now run through the model proxy with no key in the sandbox. Only a placeholder is
  there, and the real key is added outside it.
- With a plain `http://` upstream the key crosses the network between the container and the
  server in clear text. That is the operator's choice. It belongs with the unbuilt edge egress
  work (ADR-0009).
- Only the chat completions path is covered. Other OpenAI-style endpoints are not.
- The model is one per environment: `default` maps to the one configured model.
- A new config key, `model`, with its own rules: required for one provider, refused for the
  other.
- ADR-0017's statement that opencode gets no model settings no longer holds for this provider.
  The Accepted ADRs are not rewritten; this ADR is the record.
- The opencode 2.x settings shape and the path through agentgateway were confirmed by the live
  run of 2026-12-20, recorded in
  [scripts/live-e2e/README.md](../../scripts/live-e2e/README.md). The run was one short step
  against one llama.cpp server over plain http. What it did not cover is listed under "Not
  verified" there.
