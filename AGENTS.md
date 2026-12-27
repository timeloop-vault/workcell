# AGENTS.md

Canonical guidelines for everyone who changes this repo, human or coding agent. Read it before
you start.

## What this repo is

Workcell is a general-purpose, self-contained unit that takes a task and works through it with a
designable workflow and agent definitions, inside one container, with security built in. It is
early design with a first implementation: a Rust workspace with a workflow engine, an ACP step
executor, a config generator and a harness environment (srt launch, session directories), plus an
ADR log and an architecture doc. The control plane has a REST API (`workcell serve`). The proxy is
agentgateway; its MCP part is not built yet. A canvas prototype of the visual workflow editor sits
beside the workspace.

- Architecture: [docs/architecture.md](docs/architecture.md)
- Decisions: [docs/adr/README.md](docs/adr/README.md)
- Roadmap: [docs/roadmap.md](docs/roadmap.md)
- How to contribute: [CONTRIBUTING.md](CONTRIBUTING.md). Vulnerabilities:
  [SECURITY.md](SECURITY.md).

## Repo layout

```
AGENTS.md                 canonical agent/contributor guidelines
CLAUDE.md                 short; points to AGENTS.md
README.md  CONTRIBUTING.md  SECURITY.md
.github/workflows/ci.yml  CI: `just check`, `just wasm`, `just outside-tests`, editor,
                          shellcheck, gitleaks; on Linux
.githooks/                pre-commit and pre-push hooks, enabled by `just hooks`
Cargo.toml                workspace root (edition 2024, resolver 3)
rustfmt.toml  justfile  .gitignore  .gitleaks.toml
crates/workcell/          binary crate `workcell` (`generate`; `serve`, the REST control plane;
                          `git-guard`, a hidden helper that the engine runs as the harness uid)
crates/workcell-engine/   lib: workflow engine, SQLite event log, run registry and run status,
                          permission policy, ACP step executor, command step runner, harness
                          environment (session dirs, srt launch), git guard, engine config loader
crates/workcell-workflow/ lib: workflow model, strict YAML parser, expressions, static checks,
                          step paths, source positions, task addresses, text edits; no async,
                          storage or process dependencies, builds for wasm32
crates/workcell-config/   lib: generic config loader, validation and generator
crates/workcell-file-size/ bin: the file size check and its allowlist; behind `just file-size`
crates/workcell-live-checks/ lib+bin: the live end-to-end checks, and the bed's start, stop,
                          egress wait, config rendering and isolation probe
crates/workcell-live-host/ bin+lib: the live bed's host side (ADR-0039); so far settings, path
                          guards, the work dir, the command runner, stop signals, the
                          teardown steps, the secret checks, the AppArmor profile, the builder
                          and image, the throwaway containers with their archive reader, the
                          stage dir, the check run, the token copy, cluster access, the pod
                          manifest, the node's seccomp file, the image import into k3s,
                          container mode's commands, which `scripts/live-e2e/container.sh` runs,
                          and pod mode's commands, which nothing calls yet
crates/workcell-stress/   bin: runs every test binary many at a time; behind `just stress`
crates/workcell-testkit/  lib: temporary directories, port claims and the spawn lock for tests;
                          only ever a dev-dependency, depends on no workspace crate
crates/workcell-editor/   bin+lib: visual editor canvas prototype on GPUI; excluded from the
                          workspace, own Cargo.lock; checked with `just editor-check`
docs/architecture.md      components, data flows, Mermaid diagram, open questions, spikes
docs/roadmap.md
docs/adr/README.md        index + how to add an ADR
docs/adr/template.md
docs/adr/NNNN-title.md
spikes/<name>/            throwaway; each ends with a proposed ADR (eight done, see Spikes)
scripts/live-e2e/         live end-to-end bed: a shell driver for a k3s pod (run.sh), a wrapper
                          for a plain Docker container (container.sh), stub tests, one image,
                          README, CHECKS.md. The drivers judge no check result; run.sh holds
                          host-side safety logic (moves to Rust next)
```

## Build, test, lint

```
cargo build --workspace
cargo test --workspace
cargo fmt --check
cargo run -q -p workcell-file-size
cargo clippy --workspace --all-targets -- -D warnings
```

`just check` runs all five. All five must pass before you call any change done. `just file-size`
runs the file size check alone (see "Rust conventions").

`just check` and the git hooks do not build `workcell-editor`, because it is outside the
workspace. The CI job `editor` does. A change to it must also pass `just editor-check`.

When you change `workcell-workflow`, also run `just wasm`, which builds it for
`wasm32-unknown-unknown`. It is not part of `just check`. Run
`rustup target add wasm32-unknown-unknown` once first.

`just stress` runs every test binary of the workspace many at a time (default 32 processes, 10
rounds; `just stress 16 5` for less). It loads the machine fully while it runs. It is not part of
`just check` and CI does not run it. To stress only some test binaries, run
`cargo run -p workcell-stress -- --filter <part of the name>`; a name is
`<package>.<kind>.<target>`, such as `workcell.test.serve`. Logs go under `target/stress/`.
It does not run ignored tests; repeat those by hand.

`just outside-tests` runs the tests that need a program a machine may lack: a real agentgateway,
git and setsid. A normal `cargo test` and `just check` report these tests as ignored. Set
`AGENTGATEWAY_BIN` for one command, such as
`AGENTGATEWAY_BIN=/usr/local/bin/agentgateway just outside-tests`. Without a program that a test
needs, the test fails.

`just shellcheck` runs [shellcheck](https://github.com/koalaman/shellcheck) on the tracked shell
scripts in `scripts/` and `.githooks/`. Spikes are left out. It is not part of `just check`, and
shellcheck must be installed separately. Run it when you change one of those scripts. A
`# shellcheck disable=` needs its reason on the same line.

`just driver-test` runs the stub tests of the live bed's pod mode shell driver. It needs Linux,
but no root, docker or k3s. It is not part of `just check`. Run it when you change `run.sh` or
`lib.sh`.

`just leaks` runs [gitleaks](https://github.com/gitleaks/gitleaks) over the full git history. It is
not part of `just check`, and gitleaks must be installed separately. Run `just leaks` before you
land on `main` or push anything. Run `just hooks` once per clone to enable the git hooks.

## Git hooks

`just hooks` sets `core.hooksPath` to `.githooks` for the clone.

- pre-commit runs a gitleaks scan of the staged changes, `cargo fmt --check`, the file size check
  and clippy with warnings denied (which compiles the workspace).
- pre-push runs the full-history gitleaks scan, the same as `just leaks`.

gitleaks is required. The hooks fail with an install hint if it is missing.

- Enable the hooks in every clone you commit from.
- Never bypass them (`--no-verify` or similar). Fix the problem instead.
- Hooks do not replace `just check`. Tests are not in the hook.

## Languages

- Rust for everything: the product, tests, tools, stub and fake servers, and spike code.
- Shell only as thin glue that calls CLIs (such as kubectl, docker or git), with no logic of its
  own. `justfile` recipes count as glue.
- Temporary exception: `run.sh`, `lib.sh` and their stub tests in `scripts/live-e2e/` hold
  host-side safety logic in shell until pod mode moves to the Rust host program.
- Any other language only when a library the work needs exists only in that language. State the
  reason in the README or the commit message.
- Existing code in other languages in completed spikes stays as history. The rule applies to new
  work.

## Rust conventions

- Edition 2024, stable toolchain.
- Rust files have at most 1,000 lines, tests included. New files aim for at most 600. One concern
  per file.
- `just file-size` blocks a tracked `*.rs` file under `crates/` (the editor too, `spikes/` not)
  that is over 1,000 lines and not in `crates/workcell-file-size/allowlist.txt`.
- A listed file may only shrink. Its entry states its exact line count: lower it when the file
  shrinks, and remove it at 1,000 lines or fewer. Never raise an entry or add one. When a listed
  file moves, change the path in its entry.
- `cargo fmt` clean. Clippy with warnings denied, and `clippy::pedantic` denied workspace-wide
  (`[workspace.lints.clippy]` in the root `Cargo.toml`,
  `pedantic = { level = "deny", priority = -1 }`). Every workspace crate inherits workspace lints
  with `[lints] workspace = true`. `workcell-editor` is outside the workspace and keeps a copy.
- Fix the code rather than allow a lint. No crate-, module- or workspace-level allows of pedantic
  lints. When an allow is truly needed, put `#[allow(clippy::<lint>)]` on the one item, with a
  comment saying the specific reason. This includes `too_many_lines`: use an item-level allow with
  a reason, not a `clippy.toml` threshold.
- `unsafe` is forbidden by workspace lint (`unsafe_code = "forbid"`). Lifting it needs an ADR.
- Libraries return typed errors (`thiserror` once the first real error type is added). Use
  `anyhow` only in binary crates.
- No `unwrap` or `expect` outside tests, unless a comment says why it cannot fail.
- No new dependency without a stated reason in the commit message or the ADR. Prefer the crates
  named in [ADR-0006](docs/adr/0006-implementation-language-rust.md).

## Testing

- Unit tests sit next to the code in `#[cfg(test)]` modules.
- Integration tests go in each crate's `tests/` directory.
- New behaviour comes with tests.
- A test that needs a program a machine may lack is `#[ignore = "reason"]`, never an early return
  that passes. It fails when run without the program. Add it to `just outside-tests` and to the
  same step in `.github/workflows/ci.yml`: the test binary and the test name.
- Fixtures never contain real secrets.

### No flaky tests

- No flaky tests. A test's result must not depend on the wall clock, CPU speed, scheduling order,
  or a resource it shares with another test or process.
- Tests carry no time limits of their own: no timeout, deadline or elapsed-time upper bound that
  can decide a result. Only the CI job timeout stops a hang. `cargo test` names a test that runs
  over 60 seconds.
- Wait on an explicit signal: a channel, a line of output, a process exit, a file. Never sleep to
  let something happen. A sleep inside an unbounded poll loop is fine, because it cannot change
  the result. Every wait also ends on the failure signal (the child exited, the stream closed).
- A test of a product timeout sets it so that it fires for certain (the other side never answers)
  or cannot fire (hours, through a test-only setter). It may assert a lower bound on elapsed time,
  never an upper bound.
- Tests that need a real process stay in the normal suite and follow the same rules.
- Each test takes resources of its own: a unique temp directory, a claimed port, no environment
  variables set, no executable written at run time (commit it as a fixture).
- `just stress` runs every test binary many at a time. Run it when you add or change a test that
  starts a process, waits, or uses a port, and before you land such a change.

## Change size

A change is the whole branch against `main`. One change stays within all of these limits:

| Kind | Limit per change |
|---|---|
| Code: product, live checks, shell | 800 added lines |
| Tests | 1,200 added lines |
| Docs | 500 added lines |
| Code files (not tests, not docs) | 12 |
| Crates | 2 |

- Count added lines. Deletions, pure moves, lock files and `spikes/` are free.
- No tool checks this. Whoever makes the change measures the branch, starting from
  `git diff --numstat -M main...HEAD`, and states the numbers when handing it over for review.
  Lines of inline `#[cfg(test)]` modules count as tests, which `--numstat` cannot see.

Stop and split:

1. Before you start, list the slices. If the estimate is over any limit, propose the split first
   and take only the first slice.
2. After each commit, measure the branch against `main`.
3. At 75% of any limit, finish the current unit and start nothing new.
4. At the limit, stop adding. Hand over for review the largest part that works alone, passes
   `just check` and has its tests and docs.
5. Write the rest down as a follow-up: what is left, why it was cut, where to start. Do not build
   it in the same branch.
6. Review fixes may go over the limit. New features found in review go to a follow-up.
7. Never meet a limit by dropping tests or docs, or by compressing code. A change that cannot be
   split (a port, a crate move) needs the owner's yes before it starts. Moves go in a change of
   their own.

## Commits

- Short imperative subject, about 72 characters at most, then a blank line, then a body that says
  why.
- One logical change per commit.
- Do not commit generated files or `target/`.

## Branches, remotes and landing

- The GitHub repository `timeloop-vault/workcell` is canonical.
- Work on a branch, never directly on `main`.
- `main` is linear. Changes land by fast-forward only, never a merge commit. Rebase your branch
  on the latest `main` first, then fast-forward.
- Landing pushes `main` to the GitHub remote only. Any other remote is a mirror the maintainer
  updates separately. Never push to it.
- In a clone where GitHub is not called `origin`, push to the remote that points at GitHub.
- Outside contributors open a pull request against `main` on GitHub. The maintainer lands it by
  rebase and fast-forward, keeping history linear.
- Before landing: `just check`, `just leaks`, and CI green.
- Never force-push `main`.

## CI

GitHub Actions runs on every push to `main` and every pull request: build, test, fmt check, the
file size check, clippy, a wasm32 build of `workcell-workflow`, shellcheck and gitleaks over the
full history, on Linux. The workflow is `.github/workflows/ci.yml`. Actions are pinned by commit
SHA and the workflow has read-only permissions. Keep it that way. Pin a new action by its full SHA,
with the tag in a comment. A separate job, `editor`, builds, tests, format-checks and lints
`workcell-editor`. Build, test, clippy and the file size check use `--locked`; `cargo fmt` has no
such flag. It opens no window. The `check` job also installs a pinned, checksum-verified
agentgateway and runs the tests of `just outside-tests`, requiring each one by name to pass. The job
`shellcheck` runs the command of `just shellcheck` with the shellcheck that comes with the
`ubuntu-latest` runner image, prints its version and fails if it is missing. The same job then runs
the command of `just driver-test`. The `check`, `editor` and `shellcheck` jobs have a 60 minute job
timeout. It is the only thing that stops a hung test, since tests carry no time limits.

## Decisions and ADRs

When a change makes or alters an architectural decision, write an ADR in the same change.

1. Read [docs/adr/README.md](docs/adr/README.md) for the index and the rules.
2. Copy [docs/adr/template.md](docs/adr/template.md) to `docs/adr/NNNN-title.md`, using the next
   free number.
3. Fill in every section: Context, Decision, Alternatives considered, Consequences.
4. Add the ADR to the index in `docs/adr/README.md`.
5. A new ADR starts as `Proposed`. It becomes `Accepted` only when the project owner accepts it.

Accepted ADRs are not rewritten. To change a decision, write a new ADR that supersedes the old
one and update the old one's status to point at it.

## Spikes

Spikes answer open questions. They are throwaway code.

- A spike lives in `spikes/<name>/`.
- It is exempt from the testing expectations. It is not exempt from the security rules below.
- `crates/` never imports code from `spikes/`.
- Each spike ends with a proposed ADR that records what it found.

Completed spikes:

- `spikes/sandbox-in-pod/`: the sandbox runtime inside a kind/k8s pod.
  [ADR-0012](docs/adr/0012-sandbox-runtime-in-the-pod.md).
- `spikes/acp-drive/`: a Rust engine driving opencode and Claude Code over stdio ACP.
  [ADR-0010](docs/adr/0010-drive-harnesses-over-acp.md).
- `spikes/secret-proxies/`: agentgateway as MCP proxy, model proxy and edge egress. Amendment of
  [ADR-0009](docs/adr/0009-reuse-agentgateway-for-proxies-and-egress.md).
- `spikes/subscription-auth/`: subscription auth for Claude Code.
  [ADR-0011](docs/adr/0011-claude-subscription-auth.md).
- `spikes/permission-policy/`: a generic permission policy answering ACP permission requests.
  [ADR-0013](docs/adr/0013-harness-permission-policy.md).
- `spikes/git-route/`: git smart HTTP through agentgateway with injected forge auth.
  [ADR-0026](docs/adr/0026-forge-token-only-in-agentgateway.md).
- `spikes/visual-editor/`: a visual canvas editor over the workflow YAML.
  [ADR-0029](docs/adr/0029-visual-workflow-editor.md).
- `spikes/remote-tools/`: a game built and run on a Windows machine with a GPU from a Linux cell,
  in two ways. [ADR-0038](docs/adr/0038-remote-tools-workcell-builds-the-route.md).

## Docs and diagrams

- A change to the architecture updates [docs/architecture.md](docs/architecture.md) and its
  Mermaid diagram in the same change. Never leave the diagram contradicting the text.
- Keep markdown lines wrapped near 100 columns. Plain English, short sentences.

## Security rules

- No secrets, tokens or credentials in the repo: not in code, configs, docs or test fixtures.
- Secrets are passed by reference (a name the proxies resolve), never by value. See
  [ADR-0003](docs/adr/0003-no-secrets-in-the-sandbox.md).
- No private hostnames or internal URLs.
- No details of the maintainer's or any contributor's own environment: machine and VM names,
  LAN or tailnet addresses and names, home-directory paths, usernames in paths, private remotes
  and mirror URLs, private notes repos. Use example values (`example.com`, `/home/user/...`,
  `192.0.2.x` from the documentation range). This applies to code, docs, commit messages, issues
  and pull requests.
- Report vulnerabilities as described in [SECURITY.md](SECURITY.md), not in public issues.
- Use obviously fake values in examples, such as `example.com`. A placeholder like
  `sk-test-not-a-real-key` is fine only when it is clearly fake.
- "Sandbox" means the srt instance that wraps a harness, not the container. The secret zones are
  in [ADR-0003](docs/adr/0003-no-secrets-in-the-sandbox.md).
- Do not weaken the sandbox boundary without an ADR.

## Hard rule: no employer or client details

No employer-internal or client-internal details ever go into this repo. This covers code, docs,
commit messages, issues and examples. It applies to any employer or client of a contributor.

Use public, general knowledge only. If in doubt, leave it out and ask.
