# 0004. Generic config and a generator

- Status: Accepted
- Date: 2026-12-17

## Context

Workcell runs more than one coding agent harness, for example opencode and Claude Code. Each has
its own config files and formats for agent instructions, skills, behaviour, MCP servers,
settings and permissions. The workflow engine needs configuration too.

If we author config per harness, the same intent is written several times and drifts apart.
Some parts have open standards that several harnesses read: AGENTS.md for agent instructions and
Agent Skills for skills. Others, such as MCP server config and permissions, may have no shared
standard.

## Decision

Config is written once, in a generic form. Where an open standard exists we use it (AGENTS.md,
Agent Skills). The generic form covers agent instructions, skills, behaviour, MCP servers,
settings and permissions.

A generator turns the generic config into the files a specific harness expects, and into the
workflow engine's own config. The generator lives in the `workcell-config` crate. Generated files
are build output. They are not edited by hand and not treated as a source of truth.

## Alternatives considered

- **Hand-maintain per-harness config.** No tooling to build, but every change is made several
  times, and the copies drift. Reviews cannot tell whether two harnesses behave the same.
- **Support one harness only.** Removes the problem entirely. It ties Workcell to one vendor's
  format and roadmap, and it gives up the point of ACP, which is to drive more than one agent.
- **A lowest-common-denominator runtime adapter without generated files.** The engine would
  translate at run time and the harnesses would see no files. It hides the real harness features
  behind a thin abstraction, makes the result harder to inspect, and still needs per-harness
  knowledge.

## Consequences

- One source of truth for agent behaviour. Adding a harness means adding a generator target, not
  rewriting config.
- The generator must track each harness's format as it changes. This is ongoing maintenance.
- Some features do not map across harnesses. The generic form may need to say "not supported
  here" or allow a harness-specific escape hatch. Which parts do and do not map is an open
  question.
- Generated output can be diffed and reviewed, which helps security review of permissions.
- Secret handling stays as in [ADR-0003](0003-no-secrets-in-the-sandbox.md): generated config
  carries references, never values.

## Open questions

- Which config parts have open standards, and which do not? MCP config and permissions are the
  likely gaps.
- How exactly does the generator map generic config to each harness, and where does it need an
  escape hatch?
