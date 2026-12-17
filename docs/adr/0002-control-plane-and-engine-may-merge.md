# 0002. Control plane and workflow engine may merge

- Status: Accepted
- Date: 2026-12-17

## Context

Workcell has two logical parts. The control plane (CP) is the face to external clients: it speaks
A2A, MCP and REST. The workflow engine (WFE) sequences steps and starts sandboxed harnesses.

Inside a single container ([ADR-0001](0001-one-container.md)) there is no need for them to be
separate deployables. Neither is meant to be used on its own: the CP exists to drive this engine,
and the engine exists to serve this CP. Splitting them would force us to design an internal
API between two things that only ever talk to each other.

## Decision

The CP and the WFE may be one component and one process. Neither is a standalone product. We
design them as separate modules with a clear interface between them, and we are free to compile
and run them together. The first implementation does so: the `workcell` binary crate hosts the
control plane and links the engine library.

The module boundary stays in the code (separate crates), so a later split remains possible
without a rewrite.

## Alternatives considered

- **Two separate services with an internal API.** Cleaner on paper and independently scalable.
  In one pod it buys nothing: both scale with the pod. It costs an internal protocol to design,
  version and secure, plus a second process to supervise and a second place state can live.
- **Adopt an external engine as its own process.** Run an off-the-shelf workflow engine next to
  the CP. This is the same split in a different form, and it adds a second source of truth for
  state. We weigh it on its merits in
  [ADR-0007](0007-own-minimal-workflow-engine.md).

## Consequences

- No internal network API to design or secure, and one source of truth for run state.
- Fewer moving parts to start, supervise and debug in the pod.
- The module boundary is still enforced in code through separate crates and a narrow interface.
  This keeps a split possible if needs change, and it keeps the engine testable on its own.
- The engine is not reusable outside Workcell. This is intended. If another product needs a
  workflow engine, it should use an existing one.
- A crash or bug in one part takes the other down with it, because they share a process. We
  accept this, since the pod is the failure unit anyway.
