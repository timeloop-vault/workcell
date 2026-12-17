# Roadmap

The order of work, not a schedule. There are no dates. Decisions live in [`adr/`](adr/README.md);
the design is in [`architecture.md`](architecture.md).

## Now: foundation

- Repository guidelines (`AGENTS.md`) and the Rust workspace skeleton with placeholder crates.
- ADRs 0001 to 0008 for the decisions made so far.
- Architecture and roadmap documents (this change).

## Next: three spikes

The spikes are independent and can run in parallel. Each lives in `spikes/<name>/` as throwaway
code and ends with a proposed ADR.

- Spike A, `spikes/sandbox-in-pod/`: run the sandbox runtime inside a pod, find the needed
  privileges, and decide whether Node stays in the image.
- Spike B, `spikes/acp-drive/`: drive opencode and Claude Code over ACP from Rust.
- Spike C, `spikes/secret-proxies/`: validate
  [ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md) (agentgateway as MCP proxy,
  model proxy and edge egress). The fallback is our own small Rust proxy.

## Then: first end-to-end prototype

One path through the whole design. It must show:

- One workflow YAML (a subset of Serverless Workflow) is loaded by the engine.
- One harness runs in the sandbox and is driven over ACP.
- Model calls go through the model proxy, and the secret is injected outside the sandbox. The
  sandbox never sees it.
- The harness has no other route out of the pod.
- A REST call starts the run, and step state is recorded in SQLite.

## Later, unscheduled

- A2A and MCP on the control plane, beyond the first REST call.
- The generator: generic config to harness-specific files and engine config.
- A visual editor as a view over the workflow YAML.
- An outer orchestrator that starts Workcells.
- Dockerfile and Kubernetes manifests, shaped by the spike results.
