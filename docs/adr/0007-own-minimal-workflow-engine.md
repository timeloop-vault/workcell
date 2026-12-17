# 0007. Build our own minimal workflow engine

- Status: Accepted
- Date: 2026-12-17

## Context

A Workcell workflow is a graph of steps. Each step usually runs a coding agent in a sandboxed
harness and talks to it over ACP. A step is therefore a long-lived, stateful session, not a short
function call.

Everything runs in one container ([ADR-0001](0001-one-container.md)). The control plane and the
engine may be one component ([ADR-0002](0002-control-plane-and-engine-may-merge.md)). Concurrency
of harness instances is decided by the workflow, not limited by the engine
([ADR-0005](0005-concurrency-is-the-workflows-concern.md)).

We looked at adopting an existing durable workflow engine.

## Decision

We build our own minimal, in-process workflow engine. It has exactly these primitives:

1. Step states stored in SQLite as an event log.
2. Dependency edges between steps.
3. A parallel or foreach step that expands at runtime from the output of a prior step.
4. A wait-for-approval state, resolved by an API call.
5. Retry and loop.
6. Resume on restart, by re-running incomplete steps.

A thin `Engine` trait hides the implementation. Temporal or Restate could be swapped in behind it
later without changing the callers.

## Alternatives considered

Adopt an existing engine: Temporal, Restate, DBOS, Hatchet, Inngest, Dapr Workflow. We group them
because the reasons are shared:

- Replay-based engines recover by replaying code against recorded history. They cannot resurrect a
  live harness session. A restarted ACP session is a new session. Supervision and resume of the
  harness are ours to write anyway, so the engine saves less than it first appears.
- Each one adds a second process, or a second runtime, and a second source of truth for state
  inside the one container. That conflicts with [ADR-0001](0001-one-container.md) and makes
  failure modes harder to reason about.

Node-RED is a different case: it is not durable, so it does not meet the resume requirement.

Temporal fits best outside Workcell. It can act as an outer orchestrator that starts Workcells and
collects results. That use needs no change to this ADR.

We do not make detailed per-product claims here. Fit is judged against our shape of workload, not
against the products in general.

## Consequences

Good:

- One process, one store (SQLite), one source of truth.
- The engine is shaped for harness sessions: supervision, approval and resume are first-class.
- Small enough to read and test fully.
- The `Engine` trait keeps the door open to adopt Temporal or Restate later.

Bad:

- We own the bugs in a durable engine: crash recovery, ordering, event log correctness.
- Resume by re-running means steps can run twice. Steps must tolerate that.
- No ready-made tooling or UI.

Main risk: slowly rebuilding a worse Temporal. Timers, versioning of in-flight workflows and
observability each look small and each grows. The Non-goals below exist to stop that.

## Non-goals

This section freezes the scope. The engine does not provide:

- Durable timers and cron scheduling, beyond a simple wait.
- Versioning or migration of in-flight workflows.
- Deterministic replay of step code.
- Distributed or multi-node execution.
- A general-purpose engine usable outside Workcell.
- A built-in observability UI.
- Exactly-once side effects. Steps must tolerate being re-run.

Rule: adding any primitive beyond the six listed in the Decision needs a new ADR. That ADR must
also reconsider adopting an existing engine through the `Engine` trait before building more.

The workflow file format is set in
[ADR-0008](0008-workflow-format-serverless-workflow-subset.md), which maps these primitives to
constructs.
