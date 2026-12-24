# Security policy

Workcell is built to run agents with security built in. We want to hear about flaws in that
security.

## Report a vulnerability

Report privately through GitHub private vulnerability reporting. Open the Security tab of the
repo and press "Report a vulnerability", or go straight to
<https://github.com/timeloop-vault/workcell/security/advisories/new>.

Do not open a public issue, pull request or discussion for a vulnerability.

Please include:

- The affected commit (a hash from `main`).
- Steps to reproduce.
- The impact: what an attacker gains, and what they need to start.

## Supported versions

There are no released versions yet. Only the latest `main` is supported. Fixes land on `main`.

## In scope

- The sandbox boundary. "Sandbox" means the srt instance that wraps a harness, not the container.
  Examples: an escape from the sandbox, or filesystem or network reach beyond policy.
- Secret handling. Any path where a secret value reaches the sandbox, logs, the event log or the
  repo. Secrets are passed by reference and resolved by the proxies. See
  [ADR-0003](docs/adr/0003-no-secrets-in-the-sandbox.md).
- The proxies and egress. See
  [ADR-0009](docs/adr/0009-reuse-agentgateway-for-proxies-and-egress.md). Built: the model proxy,
  the forge git route and the sandbox's own egress allowlist. Not built: the MCP proxy and the edge
  egress layer. Design flaws in the ADRs are welcome too.
- The permission policy. See [ADR-0013](docs/adr/0013-harness-permission-policy.md).
- The control-plane REST API (`workcell serve`).

## Out of scope

- `spikes/`. It is throwaway code. A leaked secret there still counts.
- Vulnerabilities in third-party tools themselves. Report those upstream.
- Findings that need an already compromised host.

## What to expect

This is a small project. We acknowledge reports on a best-effort basis and make no promise on
timing. We use coordinated disclosure through a GitHub security advisory. There is no bounty.

For general contribution rules, see [CONTRIBUTING.md](CONTRIBUTING.md).
