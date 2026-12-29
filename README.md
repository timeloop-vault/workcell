# Workcell

Workcell is a general-purpose, self-contained unit that takes a task and works through it using a
designable workflow and agent definitions, all inside one container (a kind or Kubernetes pod)
with security built in. A workflow engine and a small control plane (A2A, MCP, REST) start
sandboxed agent harnesses over ACP. By design, MCP and model proxies inject secrets on the way
out and a controlled egress limits the rest, so no secrets enter the sandbox. Harness and
workflow config is generic and generated per harness. Chat is possible but secondary. The name
comes from manufacturing: a work cell is one fenced station where a controller sequences several workers.

Status: early design with a first implementation. The foundation is in place (guidelines, ADR log,
architecture doc). The Rust workspace has a workflow engine, an ACP step executor and a config
generator (`workcell generate [--harness <name>] <config-dir> <out-dir>`). The harness
environment is built too: srt launch and per-run session directories
([ADR-0017](docs/adr/0017-harness-environment-contract.md)). The control plane has a REST API
(`workcell serve`, [ADR-0019](docs/adr/0019-control-plane-rest-api.md)) that starts, reads and
lists runs. The proxy is agentgateway: the generator writes its model listener and forge git route,
and the MCP proxy and the edge egress layer are not built yet. See
[docs/roadmap.md](docs/roadmap.md).

```
workcell serve --config <engine.json> --workflows <dir> --db <file> \
    --auth-token-file <path> [--listen <addr:port>] [--allow-non-loopback]
```

Every request needs `Authorization: Bearer <token>`
([ADR-0032](docs/adr/0032-rest-api-bearer-token-authentication.md), accepted). `serve` reads the
token from the file: 32 to 512 visible ASCII characters, and on Unix no access for group or others.
It listens on `127.0.0.1:8080` by default. A non-loopback address is refused unless you pass
`--allow-non-loopback`. `serve` speaks plain HTTP, so put TLS in front of it for any use beyond
loopback. Workflows are loaded by name from the directory. `serve` starts agentgateway only when
the engine config has a `gateway` block.

```
(umask 077; openssl rand -hex 32 > api-token)
(umask 077; printf 'Authorization: Bearer %s\n' "$(cat api-token)" > api-auth.header)
# start serve with --auth-token-file api-token, then:
curl -X POST http://127.0.0.1:8080/v1/runs -H @api-auth.header \
    -H 'content-type: application/json' \
    -d '{"workflow": "example-flow", "input": {"task": "say hello"}, "run_id": "demo-1"}'
curl -H @api-auth.header http://127.0.0.1:8080/v1/runs/demo-1
```

## Platform support

- A cell runs in a Linux container. Only x86_64 has been measured; arm64 is untested.
- On a Windows or macOS host, a cell runs inside a Linux VM (WSL 2, or a container machine).
  A cell under WSL 2 has not been measured.
- The `workcell` binary also builds and runs its tests on Windows, for development only. There is
  no sandbox there and no security promise. CI runs on Linux only.
- Native macOS is not supported or tested.
- Work that needs Windows, macOS or particular hardware is not supported yet. The design is in
  [docs/platforms-and-hardware.md](docs/platforms-and-hardware.md).

## Docs

- [docs/architecture.md](docs/architecture.md): components, data flows, open questions
- [docs/adr/README.md](docs/adr/README.md): architecture decision records
- [docs/roadmap.md](docs/roadmap.md): what comes next
- [docs/ci-over-http.md](docs/ci-over-http.md): for operators, building on an existing CI system
- [docs/codebase-review.md](docs/codebase-review.md): the code base review of 2026-12-23, with
  findings and a suggested order of work
- [AGENTS.md](AGENTS.md): guidelines for contributors and coding agents
- [CONTRIBUTING.md](CONTRIBUTING.md): how to open issues and pull requests
- [SECURITY.md](SECURITY.md): how to report a vulnerability privately

## Build

```
just check
```

This runs the five commands below. All must pass.

```
cargo build --workspace
cargo test --workspace
cargo fmt --check
cargo run -q -p workcell-file-size
cargo clippy --workspace --all-targets -- -D warnings
```

## License

MIT, see `LICENSE`.
