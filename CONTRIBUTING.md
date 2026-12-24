# Contributing

Thanks for helping with Workcell. The rules for humans and coding agents are in
[AGENTS.md](AGENTS.md). It is the canonical source. Read it before you start. This file is the
short version.

## Issues

- Open an issue for bugs and ideas.
- Discuss larger changes in an issue before you write code.
- Security issues do not go in issues. See [SECURITY.md](SECURITY.md).

## Pull requests

1. Fork the repo and create a branch.
2. Open a PR against `main`.

History is linear. The maintainer lands PRs by rebase and fast-forward. Keep your commits clean
and rebased on `main`. One logical change per commit.

## Before you open a PR

- `just check` runs build, test, fmt check, the file size check and clippy with warnings denied.
- `just wasm` builds `workcell-workflow` for wasm32. Run it when you change that crate. It needs
  `rustup target add wasm32-unknown-unknown` once.
- `just outside-tests` runs the ignored tests that need git, setsid and a real agentgateway. Set
  `AGENTGATEWAY_BIN` to the agentgateway binary. CI runs these tests on every PR.
- `just leaks` scans the full history with
  [gitleaks](https://github.com/gitleaks/gitleaks#installing). Install gitleaks first.
- `just shellcheck` checks the shell scripts in `scripts/` and `.githooks/`. Run it when you change
  one. Install [shellcheck](https://github.com/koalaman/shellcheck#installing) first.
- `just driver-test` runs the stub tests of the live bed's shell drivers. Run it when you change
  one of them. It needs Linux, but no root, docker or k3s.
- `just hooks` enables the git hooks. Pre-commit runs a staged gitleaks scan, a fmt check, the file
  size check and clippy. Pre-push runs a full-history gitleaks scan.
- `just editor-check` builds, tests, format-checks and lints `workcell-editor`. A change to
  `crates/workcell-editor` must also pass it.
- `just stress` runs every test binary many at a time. Tests follow the "Testing" rules in
  [AGENTS.md](AGENTS.md): no flaky tests, no time limits in tests. CI does not run `just stress`.

CI runs the same checks on every PR. It runs `just editor-check`'s steps as the separate `editor`
job.

## Commits

- A short imperative subject, about 72 characters at most.
- A blank line.
- A body that says why.
- A new dependency needs a stated reason in the commit message or the ADR.

## Architectural changes

A change that makes or alters an architectural decision needs an ADR. See
[docs/adr/README.md](docs/adr/README.md) and the "Decisions and ADRs" section of
[AGENTS.md](AGENTS.md).

## Rules that matter most

See "Security rules" and "Hard rule" in [AGENTS.md](AGENTS.md).

- No secrets in the repo. Pass them by reference.
- No details of your own environment: machine names, LAN addresses, home paths, private remotes.
- No employer-internal or client-internal details, ever.

## Licence

Contributions are under the repo's MIT licence. See [LICENSE](LICENSE).

## Tools

- Rust stable, edition 2024
- [just](https://github.com/casey/just)
- [gitleaks](https://github.com/gitleaks/gitleaks)
