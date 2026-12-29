# Architecture decision records

An architecture decision record (ADR) is a short document that captures one significant decision:
the situation that forced it, what was decided, what else was considered, and what follows from
it. The log is append-only history. It lets a later reader see why the project looks the way it
does, not only what it looks like.

## Format

We use a trimmed [MADR](https://adr.github.io/madr/) format. It is lightweight, plain markdown,
and it always shows the alternatives that were weighed. That last part is the reason for the
choice: a decision without its rejected options is hard to revisit, because the reader cannot
tell whether an option was ignored or rejected for good reasons. The template is in
[template.md](template.md).

## Index

| ADR | Title | Status | Date |
| --- | --- | --- | --- |
| 0001 | [Exactly one container](0001-one-container.md) | Accepted | 2026-12-17 |
| 0002 | [Control plane and workflow engine may merge](0002-control-plane-and-engine-may-merge.md) | Accepted | 2026-12-17 |
| 0003 | [No secrets in the sandbox](0003-no-secrets-in-the-sandbox.md) | Accepted | 2026-12-17 |
| 0004 | [Generic config and a generator](0004-generic-config-and-generator.md) | Accepted | 2026-12-17 |
| 0005 | [Concurrency is the workflow's concern](0005-concurrency-is-the-workflows-concern.md) | Accepted | 2026-12-17 |
| 0006 | [Implementation language: Rust](0006-implementation-language-rust.md) | Accepted | 2026-12-17 |
| 0007 | [Build our own minimal workflow engine](0007-own-minimal-workflow-engine.md) | Accepted | 2026-12-17 |
| 0008 | [Workflow format: YAML subset of Serverless Workflow](0008-workflow-format-serverless-workflow-subset.md) | Accepted | 2026-12-17 |
| 0009 | [MCP proxy, model proxy and egress: reuse agentgateway](0009-reuse-agentgateway-for-proxies-and-egress.md) | Accepted | 2026-12-17 |
| 0010 | [Drive harnesses over ACP; an agent step is a custom call task](0010-drive-harnesses-over-acp.md) | Accepted | 2026-12-18 |
| 0011 | [Claude subscription auth: proxy-held token first, in-sandbox credential by exception](0011-claude-subscription-auth.md) | Accepted | 2026-12-18 |
| 0012 | [Sandbox runtime in the pod: srt with custom seccomp and AppArmor profiles](0012-sandbox-runtime-in-the-pod.md) | Accepted | 2026-12-18 |
| 0013 | [Harness permission policy: the engine decides, by tool kind](0013-harness-permission-policy.md) | Accepted | 2026-12-19 |
| 0014 | [Workflow engine skeleton: sequential steps, strict parser, SQLite event log](0014-workflow-engine-skeleton.md) | Accepted | 2026-12-19 |
| 0015 | [ACP step executor: event sink, agent table, approver seam, resume order](0015-acp-step-executor.md) | Accepted | 2026-12-19 |
| 0016 | [Workcell config and generator: root YAML, output tree, engine config, named secret references](0016-workcell-config-and-generator.md) | Accepted | 2026-12-19 |
| 0017 | [Harness environment contract: session directory, settings placement, srt launch, environment rules](0017-harness-environment-contract.md) | Accepted | 2026-12-19 |
| 0018 | [Model proxy in the same container: one allow-listed loopback port](0018-model-proxy-over-one-loopback-port.md) | Accepted | 2026-12-19 |
| 0019 | [Control plane REST API: start, status and list of runs](0019-control-plane-rest-api.md) | Accepted | 2026-12-19 |
| 0020 | [Generated agentgateway config: management endpoints on loopback, and subscription token injection](0020-agentgateway-management-baseline-and-subscription-auth.md) | Accepted | 2026-12-20 |
| 0021 | [The model proxy supports an OpenAI-compatible provider](0021-openai-compatible-model-provider.md) | Accepted | 2026-12-20 |
| 0022 | [Separate uids for the gateway, the control plane and the harness](0022-separate-uids-for-gateway-serve-and-harness.md) | Accepted | 2026-12-20 |
| 0023 | [`workcell serve` starts and supervises agentgateway, and the generator emits the hardening baseline](0023-serve-starts-and-supervises-agentgateway.md) | Accepted | 2026-12-20 |
| 0024 | [A Workcell runs one task](0024-a-workcell-runs-one-task.md) | Accepted | 2026-12-21 |
| 0025 | [Run input, step results and runtime expressions](0025-run-input-step-results-and-expressions.md) | Accepted | 2026-12-21 |
| 0026 | [The forge token lives only in agentgateway behind per-repository git routes](0026-forge-token-only-in-agentgateway.md) | Accepted | 2026-12-21 |
| 0027 | [Conditional control flow: `if`, `switch`, `set` and forward `then`](0027-conditional-control-flow.md) | Accepted | 2026-12-21 |
| 0028 | [Loops, error handling and waits: `for`, `try`/`catch`/`retry`, `wait`, container data flow](0028-loops-error-handling-and-waits.md) | Accepted | 2026-12-21 |
| 0029 | [Visual workflow editor: a visual canvas over the workflow YAML](0029-visual-workflow-editor.md) | Accepted | 2026-12-21 |
| 0030 | [The `workcell-workflow` crate: one workflow core for the engine and the editor](0030-workcell-workflow-crate.md) | Accepted | 2026-12-21 |
| 0031 | [Editor crate outside the workspace build, with gpui-component for text input](0031-editor-crate-outside-the-workspace.md) | Accepted | 2026-12-23 |
| 0032 | [REST API authentication: a bearer token read from a file](0032-rest-api-bearer-token-authentication.md) | Accepted | 2026-12-23 |
| 0033 | [Linux cells and named external environments](0033-linux-cells-and-named-external-environments.md) | Accepted | 2026-12-23 |
| 0034 | [The command step: `run: shell`](0034-command-step.md) | Accepted | 2026-12-23 |
| 0035 | [bubblewrap 0.12.0: one more AppArmor mount rule, and a version policy](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) | Accepted | 2026-12-23 |
| 0036 | [Workflow positions, task addresses and text edits](0036-workflow-positions-and-text-edits.md) | Accepted | 2026-12-23 |
| 0037 | [Per-step sandbox profiles and `.git` protection in agent steps](0037-per-step-sandbox-profiles-and-git-protection.md) | Accepted | 2026-12-23 |
| 0038 | [Remote tools: Workcell builds the route, not the tool server](0038-remote-tools-workcell-builds-the-route.md) | Accepted | 2026-12-23 |
| 0039 | [Live bed host program: a Rust crate that runs as root on the host](0039-live-bed-host-program.md) | Accepted | 2026-12-24 |
| 0040 | [The HTTP step: `call: http`](0040-http-step.md) | Accepted | 2026-12-27 |
| 0041 | [CI over HTTP: named endpoints and a watched run](0041-ci-over-http.md) | Accepted | 2026-12-28 |
| 0042 | [Rerun a failed run through the REST API](0042-rerun-a-failed-run-through-the-rest-api.md) | Accepted | 2026-12-29 |
| 0043 | [Start-up skips a run it cannot read](0043-start-up-skips-a-run-it-cannot-read.md) | Accepted | 2026-12-29 |

## Status vocabulary

- **Proposed**: written, not yet accepted by the user. Not binding.
- **Accepted**: in force.
- **Superseded**: replaced by a later ADR. The status line names it, for example
  `Superseded by ADR-0012`.
- **Rejected**: considered and turned down. Kept so the question is not reopened blindly.

"Amended" is not a status. It is a dated line in the header of an ADR that stays in force. It names
the later ADR, or the finding, that changed a part of it.

## How to add an ADR

1. Copy `template.md` to `NNNN-short-title.md`. Use the next free four-digit number and a
   kebab-case title.
2. Fill in every section. Name real alternatives and the honest downsides of the choice.
3. Set the status to Proposed. It becomes Accepted only when the user accepts it.
4. Add a row to the index table above.
5. Never rewrite the decision of an accepted ADR. If the decision changes, write a new ADR that
   supersedes it, and mark the old one `Superseded by ADR-NNNN`. Small fixes to wording or links
   are fine.

Every spike under `spikes/<name>/` ends with a proposed ADR that records what the spike found
and what it recommends.
