# Workcell

Workcell is a general-purpose, self-contained unit that takes a task and works through it using a designable workflow and agent definitions, all inside one container (a kind or Kubernetes pod) with security built in. A workflow engine and a small control plane (A2A, MCP, REST) start sandboxed agent harnesses over ACP. MCP and model proxies inject secrets on the way out through a controlled egress, so no secrets enter the sandbox. Harness and workflow config is generic and generated per harness. Chat is possible but secondary. The name comes from manufacturing: a work cell is one fenced station where a controller sequences several workers.

Status: early design. The foundation is in place (guidelines, ADR log, architecture doc, Rust
workspace skeleton). There is no implementation yet. Next are three spikes, see
[docs/roadmap.md](docs/roadmap.md).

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
