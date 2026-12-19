# Roadmap

The order of work, not a schedule. There are no dates. Decisions live in [`adr/`](adr/README.md);
the design is in [`architecture.md`](architecture.md).

## Now: foundation

- Repository guidelines (`AGENTS.md`) and the Rust workspace skeleton with placeholder crates.
- ADR-0001 to ADR-0014 for the decisions made so far (see the [index](adr/README.md)).
- Architecture and roadmap documents.

## Done: four spikes

Each spike lived in `spikes/<name>/` as throwaway code and ended with a proposed ADR.

- Spike A, `spikes/sandbox-in-pod/`: the sandbox runtime inside a pod. Result:
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), Accepted (tight AppArmor profile
  written and tested). The seccomp profile was narrowed to the resolved default plus five
  syscalls, see ADR-0012.
- Spike B, `spikes/acp-drive/`: drive opencode and Claude Code over ACP from Rust. Result:
  [ADR-0010](adr/0010-drive-harnesses-over-acp.md), Accepted.
- Spike C, `spikes/secret-proxies/`: validate agentgateway as MCP proxy, model proxy and edge
  egress. Result: an amendment of
  [ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md), Accepted.
- Spike D, `spikes/subscription-auth/`: subscription auth for Claude Code. Result:
  [ADR-0011](adr/0011-claude-subscription-auth.md), Accepted.

## Built on the branch: first implementation slices

- The generator, first version
  ([ADR-0016](adr/0016-workcell-config-and-generator.md), Accepted): config model, validation,
  harness permission files, engine config, and the `workcell generate` subcommand.

## Next

- Test what ADR-0012 leaves untested: arm64, SELinux hosts, a model round trip in a harness, and a
  comparison against containerd's own default profile.
- Tighten the seccomp profile further: argument filters for the `clone` and `unshare` flags, or a
  traced allowlist. Do it once a harness does real tool use in the sandbox, because start-up
  tests alone cannot show what a harness needs. See
  [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md).
- Work through the open questions in [`architecture.md`](architecture.md).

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
- Generator follow-ups (see ADR-0016):
  - Place the Claude Code settings file in each session directory (harness-environment slice).
  - agentgateway config for the proxies, and a consumer for the named secrets.
  - Instruction files and skills, MCP servers and model choice in the config.
  - Wire the engine config loader into the control plane.
- A visual editor as a view over the workflow YAML.
- An outer orchestrator that starts Workcells.
- Dockerfile and Kubernetes manifests, shaped by the spike results.
