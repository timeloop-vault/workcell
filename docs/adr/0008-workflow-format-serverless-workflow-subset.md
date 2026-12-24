# 0008. Workflow format: YAML subset of Serverless Workflow

- Status: Accepted
- Date: 2026-12-17
- Amended: 2026-12-21 (ADR-0024, Accepted: the subset gains `run: shell` and `call: http`)

## Context

Users design workflows, so Workcell needs a workflow definition format. The engine is small and
fixed in scope ([ADR-0007](0007-own-minimal-workflow-engine.md)). The format must express that
engine's primitives and no more. Inventing a new vocabulary costs design work and gives users
nothing familiar to lean on. Config in general is meant to use open standards where they exist
([ADR-0004](0004-generic-config-and-generator.md)).

## Decision

Workflows are written in YAML, using a subset of the vocabulary of the CNCF Serverless Workflow
specification (v1.x).

- Full conformance with the specification is a non-goal.
- The subset is the constructs needed for the engine primitives of ADR-0007, listed below.
- A visual editor may come later as a view over the same YAML. The YAML stays the source of truth.

Subset, by engine primitive:

| Engine primitive (ADR-0007) | Construct |
|-----------------------------|-----------|
| Sequence of steps, dependency edges | `do` |
| Parallel steps | `fork` |
| Foreach, expanding at runtime from prior output | `for` |
| Branching and loop | `switch`, with flow directives |
| Wait for approval, resolved by an API call | `listen` (an event the API call delivers) |
| Simple pause | `wait` |
| Retry | `try` / `catch` with retry |
| Run an agent step | A task. Exact form is open (see below). |

The keyword mapping above is to be confirmed against the specification text when the engine is
implemented. This ADR fixes the intent, not the exact keywords or their fields.

Open: the form of an agent step. It could be a `call` with a Workcell-specific function, or a
`run` task. Spike B (`spikes/acp-drive/`) decides, since it drives agent sessions over ACP.

## Non-goals

Out of the subset for now:

- Full specification conformance.
- The complete runtime-expression language.
- The event and CloudEvents machinery, beyond the one approval event.
- HTTP, gRPC, OpenAPI and AsyncAPI call types.
- Scheduling.
- Anything the non-goals of [ADR-0007](0007-own-minimal-workflow-engine.md) exclude.

A workflow that uses a construct outside the subset is rejected with a clear error, not ignored.

## Alternatives considered

- Our own YAML format. Fits exactly and has no spec to track, but we design everything, document
  everything and get no existing editors or validators.
- A general-purpose language or SDK as the definition (code-first). Very flexible, but it needs a
  runtime for user code, pulls toward deterministic replay (a non-goal), and is hard to show in a
  visual editor or to validate before running.
- A visual-first format, for example Node-RED flows. Easy to start, but the files are tied to one
  tool, are hard to review as text, and Node-RED is not durable
  ([ADR-0007](0007-own-minimal-workflow-engine.md)).
- Another existing standard, such as BPMN or Argo Workflows or GitHub-Actions-style YAML. They
  are mature, but they are larger or aimed at other jobs (business process, container pipelines,
  CI). Serverless Workflow is closer to our primitives.

## Consequences

Good:

- Familiar vocabulary and less design work.
- Possible reuse of editors, validators and documentation from the ecosystem.
- A clean path to a visual editor over the same YAML.

Bad:

- A subset can confuse users who expect full conformance. The docs must list the subset
  explicitly, and the validator must reject what is not in it.
- We depend on a specification we do not control. Changes upstream may force changes here.
- The mapping of agent steps is still open until spike B.
