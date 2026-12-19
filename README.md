# Workcell

Workcell is a general-purpose, self-contained unit that takes a task and works through it using a
designable workflow and agent definitions, all inside one container (a kind or Kubernetes pod)
with security built in. A workflow engine and a small control plane (A2A, MCP, REST) start
sandboxed agent harnesses over ACP. MCP and model proxies inject secrets on the way out through a
controlled egress, so no secrets enter the sandbox. Harness and workflow config is generic and
generated per harness. Chat is possible but secondary. The name comes from manufacturing: a work
cell is one fenced station where a controller sequences several workers.

Status: early design with a first implementation. The foundation is in place (guidelines, ADR log,
architecture doc). The Rust workspace has a workflow engine, an ACP step executor and a config
generator (`workcell generate [--harness <name>] <config-dir> <out-dir>`). The harness
environment is built too: srt launch and per-run session directories
([ADR-0017](docs/adr/0017-harness-environment-contract.md)). The control plane and the proxies
are not built yet. See [docs/roadmap.md](docs/roadmap.md).

## Docs

- [docs/architecture.md](docs/architecture.md): components, data flows, open questions
- [docs/adr/README.md](docs/adr/README.md): architecture decision records
- [docs/roadmap.md](docs/roadmap.md): what comes next
- [AGENTS.md](AGENTS.md): guidelines for contributors and coding agents

## Build

```
just check
```

This runs the four commands below. All must pass.

```
cargo build --workspace
cargo test --workspace
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

## License

MIT, see `LICENSE`.
