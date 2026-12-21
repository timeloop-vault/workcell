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
([ADR-0017](docs/adr/0017-harness-environment-contract.md)). The control plane has a REST API
(`workcell serve`, [ADR-0019](docs/adr/0019-control-plane-rest-api.md)) that starts, reads and
lists runs. The proxies are not built yet. See [docs/roadmap.md](docs/roadmap.md).

```
workcell serve --config <engine.json> --workflows <dir> --db <file> \
    [--listen <addr:port>] [--allow-non-loopback]
```

The API has no authentication and listens on `127.0.0.1:8080` by default. A non-loopback address
is refused unless you pass `--allow-non-loopback`. Workflows are loaded by name from the
directory. `serve` does not start the model proxy.

```
curl -X POST http://127.0.0.1:8080/v1/runs -H 'content-type: application/json' \
    -d '{"workflow": "example-flow", "input": {"task": "say hello"}, "run_id": "demo-1"}'
curl http://127.0.0.1:8080/v1/runs/demo-1
```

## Docs

- [docs/architecture.md](docs/architecture.md): components, data flows, open questions
- [docs/adr/README.md](docs/adr/README.md): architecture decision records
- [docs/roadmap.md](docs/roadmap.md): what comes next
- [AGENTS.md](AGENTS.md): guidelines for contributors and coding agents
- [CONTRIBUTING.md](CONTRIBUTING.md): how to open issues and pull requests
- [SECURITY.md](SECURITY.md): how to report a vulnerability privately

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
