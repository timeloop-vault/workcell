# 0001. Exactly one container

- Status: Accepted
- Date: 2026-12-17

## Context

Workcell takes a task and works through it with a workflow and a set of coding agents. The parts
involved are a control plane that talks to outside clients, a workflow engine, sandboxed agent
harnesses, an MCP proxy, a model proxy and a controlled egress.

Agents run untrusted or semi-trusted actions, so the security boundary matters more than
throughput. We want a unit that is easy to start, easy to reason about and easy to fence in. The
name comes from a factory work cell: one fenced station where a controller sequences several
workers.

## Decision

A Workcell is exactly one container: one kind cluster node or one Kubernetes pod. The control
plane, the workflow engine, the sandboxed harnesses, the MCP proxy, the model proxy and the
egress all run inside it.

There is one network boundary around the whole unit and one lifecycle. Everything that leaves the
pod goes through the egress. To do more work in parallel at the Workcell level, someone outside
starts more Workcells. Workcell itself does not orchestrate other Workcells.

## Alternatives considered

- **A pod per harness, with an operator.** Each agent runs in its own pod and an operator
  schedules them. Isolation between agents is stronger and scaling is finer. We rejected it
  because it adds an operator, an internal network API between pods and a much larger surface to
  secure, for a tool whose first goal is a small, self-contained unit.
- **Sidecar containers in one pod.** Proxies and engine as separate containers in the same pod.
  This gives per-process images and restarts, but the pod is still the trust boundary, so we gain
  packaging and lose simplicity. Rejected: exactly one container means one container, with the
  components as processes inside it. Splitting the pod into several containers would need a new
  ADR that supersedes this one.
- **A hosted multi-tenant service.** One shared service for many users. It would need tenant
  isolation, quotas and billing concerns that are out of scope, and it makes the secrets story
  much harder.

## Consequences

- Simple to deploy, reason about and fence. One image, one network policy, one lifecycle.
- Scaling out means more Workcells, started from outside, for example by an outer orchestrator.
  Workcell has no built-in fleet management.
- Sandboxing has to work inside one pod. Whether the sandbox tool can run there, and with what
  privileges, is an open question for spike A (`spikes/sandbox-in-pod/`), described in
  [architecture](../architecture.md).
- Everything shares the pod's CPU, memory and fate. A runaway agent can starve the control plane,
  and a pod crash stops all work. See
  [ADR-0005](0005-concurrency-is-the-workflows-concern.md) for who owns that risk.
- Because the engine lives in the same unit, we can keep it embedded. See
  [ADR-0002](0002-control-plane-and-engine-may-merge.md) and
  [ADR-0007](0007-own-minimal-workflow-engine.md).
