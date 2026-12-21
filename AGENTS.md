# AGENTS.md

Canonical guidelines for everyone who changes this repo, human or coding agent. Read it before
you start.

## What this repo is

Workcell is a general-purpose, self-contained unit that takes a task and works through it with a
designable workflow and agent definitions, inside one container, with security built in. It is
early design with a first implementation: a Rust workspace with a workflow engine, an ACP step
executor, a config generator and a harness environment (srt launch, session directories), plus an
ADR log and an architecture doc. The control plane has a REST API (`workcell serve`). The proxies
are not built yet.

- Architecture: [docs/architecture.md](docs/architecture.md)
- Decisions: [docs/adr/README.md](docs/adr/README.md)
- Roadmap: [docs/roadmap.md](docs/roadmap.md)

## Repo layout

```
AGENTS.md                 canonical agent/contributor guidelines
CLAUDE.md                 short; points to AGENTS.md
README.md
Cargo.toml                workspace root (edition 2024, resolver 3)
rustfmt.toml  justfile  .gitignore  .gitleaks.toml
crates/workcell/          binary crate `workcell` (`generate`; `serve`, the REST control plane)
crates/workcell-engine/   lib: workflow engine, SQLite event log, run registry and run status,
                          permission policy, ACP step executor, harness environment (session
                          dirs, srt launch), engine config loader
crates/workcell-config/   lib: generic config loader, validation and generator
docs/architecture.md      components, data flows, Mermaid diagram, open questions, spikes
docs/roadmap.md
docs/adr/README.md        index + how to add an ADR
docs/adr/template.md
docs/adr/NNNN-title.md
spikes/<name>/            throwaway; each ends with a proposed ADR (five done, see Spikes)
scripts/live-e2e/         live end-to-end bed: a colima/k3s pod (run.sh) or a plain Docker
                          container (container.sh), six live checks, README
```

## Build, test, lint

```
cargo build --workspace
cargo test --workspace
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

`just check` runs all four. All four must pass before you call any change done.

`just leaks` runs [gitleaks](https://github.com/gitleaks/gitleaks) over the full git history. It is
not part of `just check`, and gitleaks must be installed separately. Run it before publishing a
branch.

## Rust conventions

- Edition 2024, stable toolchain.
- `cargo fmt` clean. Clippy with warnings denied.
- `unsafe` is forbidden by workspace lint (`unsafe_code = "forbid"`). Lifting it needs an ADR.
- Libraries return typed errors (`thiserror` once the first real error type is added). Use
  `anyhow` only in the binary crate.
- No `unwrap` or `expect` outside tests, unless a comment says why it cannot fail.
- No new dependency without a stated reason in the commit message or the ADR. Prefer the crates
  named in [ADR-0006](docs/adr/0006-implementation-language-rust.md).

## Testing

- Unit tests sit next to the code in `#[cfg(test)]` modules.
- Integration tests go in each crate's `tests/` directory.
- New behaviour comes with tests.
- Fixtures never contain real secrets.

## Commits

- Short imperative subject, about 72 characters at most, then a blank line, then a body that says
  why.
- One logical change per commit.
- Do not commit generated files or `target/`.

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

## Docs and diagrams

- A change to the architecture updates [docs/architecture.md](docs/architecture.md) and its
  Mermaid diagram in the same change. Never leave the diagram contradicting the text.
- Keep markdown lines wrapped near 100 columns. Plain English, short sentences.

## Security rules

- No secrets, tokens or credentials in the repo: not in code, configs, docs or test fixtures.
- Secrets are passed by reference (a name the proxies resolve), never by value. See
  [ADR-0003](docs/adr/0003-no-secrets-in-the-sandbox.md).
- No private hostnames or internal URLs.
- Use obviously fake values in examples, such as `example.com`. A placeholder like
  `sk-test-not-a-real-key` is fine only when it is clearly fake.
- "Sandbox" means the srt instance that wraps a harness, not the container. The secret zones are
  in [ADR-0003](docs/adr/0003-no-secrets-in-the-sandbox.md).
- Do not weaken the sandbox boundary without an ADR.

## Hard rule: no employer or client details

No employer-internal or client-internal details ever go into this repo. This covers code, docs,
commit messages, issues and examples. It applies to any employer or client of a contributor.

Use public, general knowledge only. If in doubt, leave it out and ask.
