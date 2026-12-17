# 0005. Concurrency is the workflow's concern

- Status: Accepted
- Date: 2026-12-17

## Context

A workflow may run several steps at once. A fork step runs branches in parallel, and a for step
may expand at run time into one branch per item of an earlier result. Each branch can start its
own sandboxed harness. So the number of live sandbox and harness instances depends on the
workflow and on data that is only known while it runs.

Someone has to decide how many may run at the same time. The candidates are the engine, a
scheduler, or the workflow author.

## Decision

The workflow decides how many sandbox and harness instances run at once, through its own
structure, for example its fork and for steps. The engine does not impose a concurrency cap of
its own. It runs what the workflow asks for.

The pod's resource limits (CPU and memory) are the real ceiling. Workflow authors own the
responsibility of staying within them.

## Alternatives considered

- **A fixed engine-wide limit.** Easy to explain and protects the pod. But one number is wrong
  for most workflows: too low for light steps, too high for heavy ones. It also hides the
  concurrency in a setting away from the workflow that depends on it.
- **A global scheduler or queue with quotas.** The most flexible and fair option. It is also
  the largest piece of new machinery: queueing, priorities, quotas and fairness, in a unit that
  is meant to stay small. It moves us toward building a general scheduler, which we want to
  avoid (see [ADR-0007](0007-own-minimal-workflow-engine.md)).

## Consequences

- The engine stays simple and unopinionated. Concurrency is visible in the workflow definition,
  which is where a reader will look for it.
- A badly written workflow can exhaust the pod's CPU or memory, for instance a for step over a
  large list with no bound. The container's limits stop it from harming the node, but they do
  not make the workflow succeed. Out-of-memory kills take the whole pod down, because everything
  shares it ([ADR-0001](0001-one-container.md)).
- Workflow authors need guidance on sizing fan-out. Documentation and examples should show how
  to bound a for step.
- If experience shows that a safety cap is needed, an engine-level limit can be added later by a
  new ADR. It would supersede or refine this one.
