# 0013. Harness permission policy: the engine decides, by tool kind

- Status: Proposed
- Date: 2026-12-19

## Context

[ADR-0010](0010-drive-harnesses-over-acp.md) made the engine an ACP client and deferred the
permission policy. It found that harnesses only ask the client for permission when their config
forces it, and that user-level config leaked into a session. Until a policy exists, the srt
sandbox is the only enforced boundary.

The permission-policy spike (Spike E)
([README](../../spikes/permission-policy/README.md), the evidence for this ADR) tested an "ask
for everything" config on both harnesses, with the engine answering from one small generic
policy. Findings, in short:

- Ask-everything works for ordinary tools on both harnesses. Every read, search, edit, execute and
  fetch call produced a request with a reliable ACP `kind`.
- The harnesses ask one request at a time. Holding a request open for 20 s worked, and a cancel
  while held ended the turn in under 100 ms.
- opencode sends all MCP calls through one code-execution tool (kind `other`, code string only),
  and its MCP discovery call does not ask. The engine cannot tell MCP tools apart there. Claude
  Code names the MCP server and tool in `_meta`.
- A deny has a different effect: opencode ends the whole turn (`cancelled`), Claude Code carries
  on (`end_turn`).
- Config set through the environment won over a relocated opencode config directory. Claude Code's
  ask-beats-allow rule is taken from its docs, not tested live.

Related: [ADR-0003](0003-no-secrets-in-the-sandbox.md) (secrets),
[ADR-0004](0004-generic-config-and-generator.md) (generator),
[ADR-0007](0007-own-minimal-workflow-engine.md) (engine primitives),
[ADR-0008](0008-workflow-format-serverless-workflow-subset.md) (workflow format),
[ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md) (proxies, still Proposed),
[ADR-0012](0012-sandbox-runtime-in-the-pod.md) (sandbox profiles).

## Decision

We will make the engine the single decision point for harness tool calls. Every call asks the
engine over ACP, and the engine answers from the agent and step policy, by tool kind.

1. **Layers.** The sandbox is the security boundary: srt with the seccomp and AppArmor profiles of
   ADR-0012, the egress allowlists, and no secrets in the sandbox (ADR-0003). The permission
   policy is a least-privilege and audit layer above it.

   The policy covers:
   - keeping a well-behaved harness inside what the step is meant to do (a review step does not
     edit);
   - catching accidental actions;
   - giving a human a say;
   - an audit trail.

   The policy must never be relied on for:
   - containing a compromised, prompt-injected or buggy harness, or one that ignores its config;
   - limiting which paths can be read or written;
   - limiting which hosts can be reached;
   - protecting secrets;
   - limiting what an allowed `execute` does. An allowed shell command can write files and use the
     network as far as the sandbox allows, so `execute: allow` in effect includes edit and fetch.

   | Threat | Covered by |
   | --- | --- |
   | Harness escapes or abuses the container | Sandbox (srt, seccomp, AppArmor) |
   | Harness reads or writes outside intended paths | Sandbox |
   | Harness reaches an unwanted host | Egress allowlists |
   | Harness obtains a secret | No secrets in the sandbox, proxies |
   | Harness ignores its config or is prompt-injected | Sandbox, not the policy |
   | Well-behaved harness does more than the step intends | Policy |
   | Accidental edit or command in a read-only step | Policy |
   | A human should approve a risky action | Policy (`ask`) |
   | Who did what, and when | Policy decisions in the event log |

2. **One decision point.** The generator (ADR-0004) writes every harness's config so that every
   tool call asks the ACP client. The current known forms, per harness version, are:
   - opencode: env `OPENCODE_CONFIG_CONTENT` =
     `{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}`
   - Claude Code: `<cwd>/.claude/settings.json` =
     `{"permissions":{"ask":["*"],"defaultMode":"default"}}`

   This harness config is the same for every workflow and step. Workcell owns the harness config
   directories. No user or global harness config is present in the container.

3. **Vocabulary.** There are three actions: `allow`, `deny` and `ask`. They are keyed by ACP
   tool-call kind: `read`, `search`, `edit`, `delete`, `move`, `execute`, `fetch`, `think`,
   `other`, and any kind ACP adds later. A kind that is not listed, or a request with no kind, is
   denied. There are no path, command or host matchers.

4. **Where it is written.** The agent definition in the generic config carries `permissions`, a
   map of kind to action. This is the ceiling. An agent step's `with.permissions` (the field
   ADR-0010 reserved) uses the same map and may only narrow it. The order is
   `deny` < `ask` < `allow`, and the effective action per kind is the lower of the two. A step
   that tries to widen is rejected when the workflow is validated, not ignored.

   ```yaml
   # agent definition (generic config)
   agents:
     reviewer:
       harness: claude
       permissions:
         read: allow
         search: allow
         execute: ask
         edit: ask
         other: allow
   ```

   ```yaml
   # workflow step
   - review:
       call: agent-session:1.0.0@default
       with:
         agent: reviewer
         prompt: "Review the change and list problems."
         cwd: /work
         permissions:
           edit: deny      # narrows ask to deny
           execute: ask    # same as the ceiling
   ```

   The agent-definition shape above is illustrative. Only the `permissions` map is decided here.
   The `{default, allow, ask}` list shape in the ACP spike's example was illustrative too. This
   map form replaces it.

5. **Answering.** The engine picks the option by option kind, never by id or position. `allow`
   selects `allow_once`. `deny` selects `reject_once`. If the needed option kind is missing, the
   engine answers with a one-time reject, or cancels the request if there is none. It never
   answers with any "always" option, allow or reject, because opencode would store a standing
   rule.

6. **Ask escalates to a human.** The engine holds the request open, raises an approval through the
   control plane using the engine's wait-for-approval primitive (ADR-0007), and answers when it
   resolves. It becomes a deny on timeout, and immediately when no approver is configured, so an
   unattended run never hangs. Cancelling the step while a request is held uses `session/cancel`.
   Harnesses ask one request at a time, so at most one approval is pending per session.

7. **Deny effect.** The effect of a deny is the harness's own, and the engine does not hide it:
   opencode ends the turn, Claude Code continues. The step result always lists the denied
   requests. When a turn ends because of a deny, the step ends with a distinct
   `permission_denied` outcome that a workflow can catch (`try`/`catch`), not a plain cancel.

8. **MCP tools.** Which MCP servers and tools an agent may call is enforced at the MCP proxy
   (ADR-0009), not by the engine over ACP. opencode sends all MCP calls through one
   code-execution tool, and its discovery call does not ask. Over ACP, MCP use falls under kind
   `other` (on Claude Code this includes its tool-search step). An agent that uses MCP therefore
   needs `other` set to `allow` or `ask`. Until the proxy enforces per-tool rules, MCP is
   all-or-nothing per the servers configured for the agent.

9. **Event log.** Every request and decision is logged: kind, title, the effective action and
   whether the agent or the step set it, the answer, and for `ask` the approver and timings. Raw
   tool input is not stored by default. A tool call that the engine sees in updates without a
   preceding request is logged as `unasked`.

## Alternatives considered

- No policy, sandbox only. Simple, but a review step could edit, nobody could approve a risky
  action, and there would be no audit trail.
- Compile the policy into each harness's native allow and deny rules, with the engine only for
  `ask`. Two rule languages to track per harness version, uneven coverage (opencode cannot see
  MCP tools), and the decision is split from the audit log.
- Engine decides plus native denies in the harness config. It may avoid opencode's turn ending on
  a deny, but it is untested and needs per-step harness files. Kept as a possible later
  refinement.
- Harness permission modes only (default, acceptEdits, plan, bypass). Coarse, differ per harness,
  and a mode does not give the engine an audit point.
- Step overrides agent. A step could widen what the agent definition allows, so the agent
  ceiling could not be reviewed on its own.
- Policy only on the step. Every workflow repeats the same rules and a mistake widens access.
- Policy only on the agent. Cannot narrow a single step (a review step in an agent that can edit).
- Path, command or host matchers. They look like security but are not: an allowed shell command
  bypasses them. That job belongs to the sandbox and egress allowlists.
- Per-tool MCP rules in the engine. Not possible on opencode, which hides the tool inside a code
  string.
- Allow and deny only, no escalation. The spike showed a held request works, and a human check is
  the main reason to have a policy at all.

## Consequences

Good:

- One implementation decides for both harnesses.
- The harness config is the same for every workflow and step, so it is simple to generate and
  review.
- Every tool call is in the audit log.
- Per-step least privilege, and agent ceilings that can be reviewed on their own.

Bad:

- A round trip to the engine for every tool call.
- It depends on each harness honouring ask-everything. This must be re-checked for each pinned
  harness version.
- A deny ends opencode's turn, so the same policy behaves differently on the two harnesses.
- `other` is a coarse bucket (MCP, tool search and anything unclassified).
- No fine-grained rules, by design.
- Per-tool MCP rules depend on ADR-0009, which is still Proposed.
- The spike ran on Windows only and not under srt. Holds longer than 30 s and a late answer after
  cancel are untested. Subagent tools were not exercised. Claude Code's user-config override was
  not tested live. Claude Code's ask-beats-allow rule is from its docs.

## Open questions

- How the MCP proxy learns the per-agent and per-step MCP rules.
- The approval API shape and the timeouts.
- Holds of minutes to hours.
- Whether native denies avoid opencode's turn ending.

ADR-0010's open question on how Claude's permission modes map to step policy is answered here: the
mode does not matter once every tool is under an ask rule.
