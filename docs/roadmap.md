# Roadmap

The order of work, not a schedule. There are no dates. Decisions live in [`adr/`](adr/README.md);
the design is in [`architecture.md`](architecture.md). The code base review of 2026-12-23, with
findings and a suggested order of work, is in [`codebase-review.md`](codebase-review.md).

## Done

- ADR-0023, `serve` starts and supervises agentgateway and the generator emits the hardening
  baseline, accepted 2026-12-21. Built and verified live in pod mode, both harness modes; see
  "Now" and "Next".
- ADR-0022, separate uids for agentgateway, `workcell serve` and the harness, accepted 2026-12-20.
  Built and verified live in the pod on 2026-12-20: agentgateway 1001, `workcell serve`
  1002, the harness 1000. After a round of review fixes the bed was run again: one cycle in
  claude mode and one in opencode mode, both with check 7 (items A to H) passing (one pod, one
  machine, amd64). See the [live-e2e README](../scripts/live-e2e/README.md). The plain container
  mode with the split was run twice the same day (check 7 failed on item E in the first run because
  of a rule since corrected; the second run passed every check that runs in that mode); see
  "Next".
- Foundation: repository guidelines (`AGENTS.md`), the Rust workspace, the architecture and
  roadmap documents.
- ADR-0001 to ADR-0023 (see the [index](adr/README.md)). All are Accepted.
- Run input, structured step results and runtime expressions (jq through jaq), recorded in
  [ADR-0025](adr/0025-run-input-step-results-and-expressions.md) (roadmap N4). Implemented in
  the engine.
- The command step (`run: shell`, roadmap N1) and the creation of the workspace (part of N10),
  recorded in [ADR-0034](adr/0034-command-step.md) (Accepted). See
  [Figure 14](architecture.md#figure-14-a-command-step-next-to-an-agent-step).
- Eight spikes. Each lived in `spikes/<name>/` as throwaway code and ended with a proposed ADR.
  - A, `spikes/sandbox-in-pod/`: the sandbox runtime inside a pod. Result:
    [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md), with a tight AppArmor profile and a seccomp
    profile narrowed to the resolved default plus five syscalls.
  - B, `spikes/acp-drive/`: drive opencode and Claude Code over ACP from Rust. Result:
    [ADR-0010](adr/0010-drive-harnesses-over-acp.md).
  - C, `spikes/secret-proxies/`: agentgateway as MCP proxy, model proxy and edge egress. Result:
    an amendment of [ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md).
  - D, `spikes/subscription-auth/`: subscription auth for Claude Code. Result:
    [ADR-0011](adr/0011-claude-subscription-auth.md).
  - E, `spikes/permission-policy/`: a generic permission policy for ACP requests. Result:
    [ADR-0013](adr/0013-harness-permission-policy.md).
  - F, `spikes/git-route/`: git clone, fetch and push through agentgateway with the forge
    credential injected there. Result: an accepted ADR
    ([ADR-0026](adr/0026-forge-token-only-in-agentgateway.md)).
  - G, `spikes/visual-editor/`: a visual canvas editor over the workflow YAML. Result:
    [ADR-0029](adr/0029-visual-workflow-editor.md), Accepted.
  - H, `spikes/remote-tools/`: a game built and run on a Windows machine with a GPU from a Linux
    cell, in two ways. Result:
    [ADR-0038](adr/0038-remote-tools-workcell-builds-the-route.md), Accepted.
- First implementation slices:
  - Engine skeleton: [ADR-0014](adr/0014-workflow-engine-skeleton.md).
  - ACP step executor: [ADR-0015](adr/0015-acp-step-executor.md).
  - Config generator and `workcell generate`:
    [ADR-0016](adr/0016-workcell-config-and-generator.md).
  - Harness environment (session directories, Claude Code settings placement, srt launch,
    run-end clean-up): [ADR-0017](adr/0017-harness-environment-contract.md).
  - Control plane REST API, `workcell serve`: start, status and list of runs by workflow name,
    with the engine config loader wired in, a run registry with a guard against concurrent runs
    of one run id, auto-resume of interrupted runs, and an event log in WAL mode. Loopback by
    default ([ADR-0019](adr/0019-control-plane-rest-api.md)).
  - REST authentication: a bearer token read from a file, required on every request
    ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted). Covered by tests.
    One live container run passed the authentication checks; srt could not start there, so the
    sandbox checks failed, and pod mode was not run. Both are resolved since: see the bubblewrap
    0.12.0 entry below, where both modes passed.
- First live end-to-end run, 2026-12-20, with `scripts/live-e2e/`
  ([README](../scripts/live-e2e/README.md)). One strict ADR-0012 pod in a local colima VM, a real
  subscription token, real Claude Code under srt, agentgateway and `workcell serve` in the pod.
  Five checks passed: a placeholder-only request got 200 through the proxy and 401 direct,
  secrecy of the token in the sandbox, loopback reach (the management ports and the REST API are
  not reachable from the sandbox), a real `hello` run through `POST /v1/runs`, and `SESSION_KEY`
  handling with a read-only config dir. opencode with `auth: subscription` was not run. One pod,
  one run, amd64. Results are added to ADR-0009, ADR-0017, ADR-0018 and ADR-0020.
- Live end-to-end run in one plain Docker container, without Kubernetes, 2026-12-20, with
  `scripts/live-e2e/container.sh` ([README](../scripts/live-e2e/README.md)). A Debian 13 VM with
  rootful Docker, the pod's AppArmor and seccomp profiles unchanged. Same five checks passed,
  and opencode was not run. Answers: bubblewrap gets its own user namespace without
  `hostUsers: false`; it can mount a fresh `/proc` only with `--security-opt
  systempaths=unconfined` (the equivalent of `procMount: Unmasked`); `--init` is needed to reap
  processes. The container has no user namespace of its own, so uid 1000 inside is uid 1000 on
  the host. One host, one run, amd64. Results are added to ADR-0012 and ADR-0017, with short
  notes in ADR-0009, ADR-0018 and ADR-0020.
- opencode 2.x in the live-e2e images. Both images now ship opencode v2.6.6 at
  `/usr/local/bin/opencode`, from the sha256-pinned GitHub release tarball. Pod mode builds its
  own image, `workcell-e2e-pod:dev`. The spike's Dockerfile still holds 1.19.6 as the spike's
  record. The staging path for a hand-fetched binary is gone. Both modes are now built from one
  `scripts/live-e2e/Dockerfile`.
- The sandbox starts with bubblewrap 0.12.0, a Debian security update (CVE-2026-87766), 2026-12-23
  ([ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md), Accepted). One
  AppArmor mount rule was added, the two older bind rules were tightened, the bed's sessions root
  changed mode and is hidden by srt, and both beds refuse a bubblewrap version that was not
  measured. One run per configuration: container mode on a Debian 13 Docker host passed checks 1,
  2, 3, 4, 6, 7 and 8; pod mode on a local k3s VM passed checks 1, 2, 3, 4, 6 and 7 in claude mode
  and checks 1 to 7 in opencode mode. Check 8 was not run in pod mode: one of its outside controls
  could not reach its host from that network.
- The live bed's check logic moved from shell and JavaScript to Rust
  (`crates/workcell-live-checks`). The scripts judge no check result, but still hold host-side
  safety logic, which breaks the shell rule (see "Next"). Pod mode runs on a Docker host with
  k3s, and the control host of check 8 is configurable. The weak spots listed for the old checks
  are closed. [CHECKS.md](../scripts/live-e2e/CHECKS.md) maps every old assertion and lists where
  the port is looser. Covered by unit tests. The ported checks and drivers are proven live in
  container mode with Claude Code (2026-12-23). No version of these drivers has run on k3s (see
  "Next"). The weak spots that remain are in the
  [live-e2e README](../scripts/live-e2e/README.md).

## Now: proxy slice (in progress)

The control plane slice is done (see Done). The work in progress is the proxy slice.

- The same-container model proxy is reached through one allow-listed loopback port, with the
  listener bound to `127.0.0.1`
  ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md), Accepted). Measured with a stub
  upstream, including one engine-driven Claude Code step. A real upstream was tested in the live
  run of 2026-12-20 (see Done).
- Generated agentgateway config for both injection forms and the management endpoints
  ([ADR-0020](adr/0020-agentgateway-management-baseline-and-subscription-auth.md)):
  an API key as `x-api-key`, or a subscription token as `Authorization: Bearer` with the OAuth
  beta header ensured. Stats and readiness are bound to loopback and admin is off. Measured with
  a stub and fake credentials, then live with a real token on 2026-12-20. The rest of ADR-0009's
  baseline is built and verified live in pod mode, both harness modes
  ([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted): the header
  allowlist is always generated, the egress port pin is generated but off by default (it needs the
  edge-egress network policy first), and `serve` owns `SESSION_KEY`. The MCP stdio wrapper
  (`clear_env`) is still not done.
- agentgateway config generation, and a consumer for the named secrets in the generator
  ([ADR-0016](adr/0016-workcell-config-and-generator.md)). The model path is covered by ADR-0018.
  The MCP proxy and the egress are not.
- Secret injection on the way out, so the sandbox never sees a secret.
- Check what the model listener forwards for paths that are not model API paths, and whether the
  credential is attached (seen during a live measurement on 2026-12-23, not caused by the change
  of [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md)).
- An OpenAI-compatible model provider
  ([ADR-0021](adr/0021-openai-compatible-model-provider.md)): generated agentgateway
  config for a self-hosted server with a Bearer key, and opencode model settings through the
  model proxy. The generator support is implemented, covered by tests, and confirmed by the live
  run of 2026-12-20 (one step, one llama.cpp server over http; what it left out is listed in the
  [live-e2e README](../scripts/live-e2e/README.md)).

## Next

- First: port the logic of the live bed's drivers (`lib.sh`, `run.sh`, `container.sh`) to a Rust
  host program: ownership checks before a delete, the completed-`up` marker, the shared AppArmor
  profile, recovery of an interrupted import. It is shell today, against the shell rule of
  [AGENTS.md](../AGENTS.md). The shell then only builds the image, copies the program out and
  starts it. The stub tests in `scripts/live-e2e/test-drivers.sh` become unit tests. Also: `purge`
  leaves a copy of the AppArmor profile text in `/run/workcell-e2e/apparmor/<name>/profile` until
  the next reboot, and does not print that.
- Then, on a Linux Docker host with k3s: run the ported live checks in pod mode, in claude
  mode and in opencode mode, with check 5 (opencode mode) and check 8. Until then the proof that
  no check got weaker is open in pod mode, and no version of these drivers has run on k3s. Record
  the results in the [live-e2e README](../scripts/live-e2e/README.md).
- Control plane follow-ups ([ADR-0019](adr/0019-control-plane-rest-api.md)):
  - REST authentication follow-ups
    ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md)): TLS in front before a launcher
    on another host, logging of failed attempts, and token reload without a restart.
  - Mark caught failures in the run status
    ([ADR-0028](adr/0028-loops-error-handling-and-waits.md)).
  - Built, verified live in pod mode, both harness modes: `serve` starts and supervises
    agentgateway, checks that the proxy hostname resolves only to `127.0.0.1`, refuses to start
    if the readiness port already answers, owns a fresh `SESSION_KEY` in the gateway's
    environment only, and fails fast if the gateway dies
    ([ADR-0023](adr/0023-serve-starts-and-supervises-agentgateway.md), Accepted). The deployment
    stages the config read-only.
  - Accepted and recorded, not open: a SIGKILL of `serve` leaves the gateway running, because
    the parent-death signal is lost across the uid change (measured live, ADR-0023 point 10).
    The next start refuses because the readiness port answers. In a deployment `serve` should be
    the container's main process.
  - The MCP stdio wrapper (`clear_env`) from ADR-0009's baseline is still open.
  - The OpenAI-compatible header allowlist variant is covered by the real-binary header test
    (it passed on Linux against agentgateway 1.8.1) but not by a live run with a real
    OpenAI-compatible client.
  - Keep the agentgateway process and its token file out of the harness's reach by more than
    srt. Built and verified in the pod: three uids in the one container (gateway, control plane,
    harness), a `setpriv` start step, the AppArmor `setuid setgid` change and live check 7
    ([ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md)). Opencode mode
    with the split is done: run in the pod on 2026-12-20, seven checks pass. The plain container
    mode with the split was run twice on 2026-12-20: the first run failed check 7 item E because of
    an acceptance rule that has since been corrected, and the second run passes all checks that
    run in that mode. Remaining: a container run with its own user namespace (deferred, below).
    Also missing, not decided: a live observation of the `0 1000 1` acceptance of the corrected
    rule. It is covered only by the rule's decision table, not seen in any live run.
    Residual: `serve` keeps SETUID and SETGID for its whole life. Open: whether `serve` removes
    the session directory of a run killed by stopping it (see the clean-up item below).
    A harness-uid process outside srt can still reach the REST API port; the bearer token
    stops it (ADR-0032, Accepted).
  - A harness uid per run, or another way to isolate runs outside srt, so one run's harness cannot
    touch another run's `home` and `tmp` (ADR-0022), or list run ids (ADR-0035). Not decided. Moot
    inside a one-task cell (ADR-0024).
  - Repair or remove harness-owned entries that block a later step (the engine now refuses them
    with `ForeignOwner` and does not repair them; ADR-0022). Not decided.
  - Restrict the pod's egress (edge-egress). In the live run agentgateway reached the API
    directly. This work also enables the generated egress listener (ADR-0023), together with a
    network policy, because the listener cannot bind to loopback in agentgateway 1.8.1.
- Sandbox follow-ups
  ([ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md)):
  - A bubblewrap version check in `workcell serve`: refuse or warn on an unmeasured version.
  - Measure the AppArmor and seccomp profiles again before bubblewrap 0.13 is listed
    (`mount_setattr`). 0.13.1 would allow a search-only sessions root again.
  - Verify what agentgateway writes when `SESSION_KEY` is absent. A spike note
    ([04-mitigations](../spikes/secret-proxies/notes/04-mitigations.md), around line 210) says it
    stores the key inside its config file, not in a separate `config.session.key` file. Then correct
    check 6 part d and the wording of ADR-0020.
  - Measure the remaining `options in` mount rules of the profile for the same over-match that the
    bind rules had. First the three propagation rules without `fstype` (onto `/` and `/oldroot/`),
    which may allow new mounts; tighten them if so. Then the rules with an `fstype`.
  - Run check 8 in pod mode with bubblewrap 0.12.0. Where `example.com` does not answer, set
    `WORKCELL_E2E_CONTROL_URL`.
- Open items from the engine slices:
  - Cancel API and `session/cancel`
    ([ADR-0014](adr/0014-workflow-engine-skeleton.md),
    [ADR-0015](adr/0015-acp-step-executor.md),
    [ADR-0017](adr/0017-harness-environment-contract.md)).
  - Approval API and the `Waiting` outcome
    ([ADR-0014](adr/0014-workflow-engine-skeleton.md),
    [ADR-0015](adr/0015-acp-step-executor.md)). It also turns a loop cap into a pause for a
    human, which fails the run today ([ADR-0028](adr/0028-loops-error-handling-and-waits.md)).
  - The `session` step field: what it means
    ([ADR-0015](adr/0015-acp-step-executor.md)).
  - A time limit for ACP `initialize` ([ADR-0017](adr/0017-harness-environment-contract.md)).
  - Removing a run's session directory (`remove_run_as` in
    `crates/workcell-engine/src/acp/session.rs`) stops at the first entry it cannot delete and can
    leave removable siblings behind. The live checks had the same defect. Not seen live in the
    engine.
  - On Windows, a harness child that is killed after its exit grace is not waited for (the Windows
    stop path in `crates/workcell-engine/src/acp/process.rs`). A real harness whose working
    directory is inside the session directory could then block the clean-up of that directory.
    Found by reading during the flaky-test audit; no test fails.
  - A run start whose log read fails can be shown once as `running` to a status or list read made
    at the same instant. The run registry treats an id that was active when the read began as
    running.
  - A second start of a run id whose failure is held only in memory (the log refused the write)
    clears that failure before the start is refused as a duplicate. The run then reads
    `interrupted` instead of `failed` (the run registry's `reserve`). Found by review; no test
    fails.
  - A clock dependence left in the tests: the gateway-ready limit of `serve` is fixed at 30 s. A
    test that runs the real `workcell serve` with a fake gateway can fail, but never falsely pass,
    if the machine stalls for longer while the gateway starts. Closing it needs a setting for the
    limit. The same holds for the 1 s "something already listens" check in the serve integration
    test of that case (the unit test sets it; a test that runs the real binary cannot).
  - Command-step tests still run under fixed product limits: the 2 s kill grace and the 2 s output
    drain wait of a command (`DRAIN_WAIT` in `crates/workcell-engine/src/command.rs`). On a stalled
    machine an integration test of a command step can then see "could not be stopped" or truncated
    output, and `a_process_that_left_the_group_does_not_hold_up_the_step` needs output that was
    already written to be read before the drain wait ends. Closing it needs a setting for these
    limits, or reading what is already buffered after the drain deadline.
  - A command step fails to start when the run id is long enough that srt's socket path under
    `<sessions_root>/runs/<run id>/_command/tmp` exceeds 108 bytes (seen on 2026-12-23 with a
    33-character id in the live bed; the REST API accepts ids up to 128 characters). Not caused by
    ADR-0037.
  - Clean-up of failed sessions' directories
    ([ADR-0017](adr/0017-harness-environment-contract.md)). The uid split adds a case: a run
    killed by stopping `serve` leaves its directory behind, and nothing was checked on restart.
  - opencode with `auth: subscription` is untested. opencode with provider `anthropic` also
    gets no model settings yet ([ADR-0021](adr/0021-openai-compatible-model-provider.md)).
  - Done: data flow between steps and the expression language, jq through jaq
    ([ADR-0025](adr/0025-run-input-step-results-and-expressions.md), Accepted; deferred by
    [ADR-0014](adr/0014-workflow-engine-skeleton.md)). Follow-ups:
    - `input.schema` validation of the run input with JSON Schema. Today the run input is untyped
      and a bad input fails the first step that reads it.
    - Data flow for container tasks. Done for `do`, `for` and `try`
      ([ADR-0028](adr/0028-loops-error-handling-and-waits.md), Accepted). `set` is done
      ([ADR-0027](adr/0027-conditional-control-flow.md)). `switch` still refuses the keys.
    - A configurable step-result size limit. It is fixed at 1 MiB now.
- One cell, one task ([ADR-0024](adr/0024-a-workcell-runs-one-task.md), Accepted). The gap
  analysis, step by step, is in [`reference-workflow.md`](reference-workflow.md). Of the items
  below, N1, N3, N4 and N6 are done, and N5 and N10 partly.
  - A second reference workflow, [`reference-workflow-monitor.md`](reference-workflow-monitor.md),
    tests the design against a timer-started, mostly-quiet scheduled monitor. Its gap analysis adds
    items for a launcher, run-to-run state and overlapping runs.
  - **Command step (`run: shell`) in a secret-free sandbox** (N1). A deterministic step that runs a
    command, such as git or the test suite, in its own srt sandbox with no harness and no secrets.
    Done: `run: shell` with a time limit, bounded output, and no network unless
    `command_allowed_domains` lists hosts. Clone and push use the `forge-git` profile (N5).
  - **HTTP step (`call: http`) through a gateway route** (N2). A deterministic step where the engine
    makes an HTTP call to the forge through an agentgateway route that injects the token. Today
    the parser rejects any `call` other than `agent-session`.
  - **Control flow: execute `switch`, `for`, `if`, `then: <task>`, `wait`, `try`, with loop
    caps** (N3). Done: the conditions part. `if` (boolean only), `switch` with `when` and `then`,
    forward `then: <task>`, `exit`, `end` and the `set` task run, and tasks that do not run are
    recorded as `skipped`, see [ADR-0027](adr/0027-conditional-control-flow.md) (Accepted). Done:
    loops, error handling and waits. `for` with `while` and a loop cap, `try`/`catch` with
    `retry`, `wait`, and data flow on `do`, `for` and `try` run, and each loop pass and retry
    attempt has its own step path, see
    [ADR-0028](adr/0028-loops-error-handling-and-waits.md) (Accepted). Until the `Waiting`
    state and the approval API exist, a loop that hits its cap fails the run. Then it becomes a
    pause for a human. The engine still refuses `listen`, `fork` and data-flow keys on `switch` at
    run start. The parser refuses catch filters, retry `backoff`, `jitter`, `when` and
    `exceptWhen`, `limit.attempt.duration` and a retry `count` of 0 as outside the subset. Waits
    and retry delays are in-process timers and start again in full after a restart of `serve`,
    until N11. A rerun skips a retry delay when the next attempt already has events.
  - **Run input and structured step results** (N4). Done: parameters at run start read through
    `$workflow.input`, and an agent step result a later step can read (`with.result: json`),
    see [ADR-0025](adr/0025-run-input-step-results-and-expressions.md) (Accepted). Follow-ups are
    listed under "Data flow between steps" above.
  - **Forge routes and per-step network profiles** (N5). The generator and the srt settings give
    each step its own network profile: agent, workspace and forge-git. Relates to
    [ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md) and to edge egress above. Partly
    done, shown live in container mode only
    ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted): the three
    profiles, `metadata.profile` on `run` steps, the `forge.git` config and the git route on
    `127.0.0.1`. Shown live in container mode on 2026-12-23 (ADR-0037, "Live results"). The live
    bed is adapted, and its checks 9 and 10 pass in container mode. Pod mode is not tested with
    this change. Open:
    - first after the move to the build VM: run the sandbox profile and `.git` protection checks
      in pod mode. Repeat these proofs in a pod:
      - clone and push through the git route;
      - the route's limits;
      - the per-profile refusals, with their controls;
      - no listener reachable from outside the pod;
      - no secret in logs or session files;
      - the guard through `setpriv` with the pod's uids;
      - the attacks and the later git run;
      - hard link, symbolic link, planted submodule marker, glob character, dot component;
      - a repository created during a step;
      - behaviour after a kill.

      A pod adds: `hostAliases` for `git-route.workcell.internal`; the AppArmor and seccomp
      profiles of [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md) and
      [ADR-0035](adr/0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) with the start
      directory layout; a volume-mounted workspace with a `lost+found` directory;
    - the API route, with the HTTP step (N2);
    - the residual risks that ADR-0037 accepts (see its "Consequences");
    - a live check that an agent step with a planted link fails before the sandbox starts (today
      check 10 shows the guard's refusal through its helper only);
    - `git_identity` drops same-named pass-through entries ignoring letter case, on Unix too;
    - on Windows a rooted path without a drive letter counts as an absolute command;
    - check 10's cleanup says "could not verify", not "gone", if no workspace was ever created.
  - **Spike: git smart HTTP through agentgateway with injected auth** (N6). Done: see Done,
    `spikes/git-route/` and its accepted ADR
    ([ADR-0026](adr/0026-forge-token-only-in-agentgateway.md)). Clone, fetch and push work
    through a git route that injects the credential.
  - **A2A server on the control plane** (N7). `Waiting` maps to `input-required`, and the human's
    answer is a message with the same task id. Builds on "Approval API and the `Waiting`
    outcome" above. TLS in front of the REST API is required before a launcher on another host
    can reach the cell (ADR-0032).
  - **Event stream on the control plane** (N8). For launchers that do not speak A2A.
  - **One run per cell** (N9). Decide whether the engine enforces it, and what a cell does at the
    end of its life.
  - **Workspace provisioning and git hardening** (N10). Who creates the workspace, and how
    `.git/config` and `.git/hooks` are kept out of reach of agent steps. Partly done: the engine
    creates the configured `workspace`. The `.git` protection of agent steps is built, covered
    by tests and shown live in container mode only
    ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md),
    Accepted): srt starts outside the repository, a git guard runs before it and srt denies writes
    to `config`, `hooks` and the other listed paths. Shown live in container mode, not tested in
    pod mode (ADR-0037, "Live results"). Open: the pod run (see N5), and the
    residual risks it accepts (command steps have no `.git` rule).
  - **Durable waits** (N11). A `wait` or a `Waiting` run must survive a restart of `serve`. Open.
    Until then, a `wait` and a retry delay start again in full after a restart, unless the next
    attempt already has events ([ADR-0028](adr/0028-loops-error-handling-and-waits.md)).
- Visual workflow editor ([ADR-0029](adr/0029-visual-workflow-editor.md), Accepted). The editor
  itself is not built; only stages 0, 1 and 2 are done. The staged plan is in
  [section 7 of the spike README](../spikes/visual-editor/README.md#7-conclusion-and-staged-plan).
  - Stage 0, done: the `workcell-workflow` crate is split out, with no behaviour change
    ([ADR-0030](adr/0030-workcell-workflow-crate.md), Accepted).
  - Stage 1, done: `workcell-workflow` gives parse and static check errors a source span and a
    task address, and has an `edit` module that splices changes into the YAML text and refuses
    what it cannot do safely
    ([ADR-0036](adr/0036-workflow-positions-and-text-edits.md), Accepted).
    Deferred: a static check error at run start shows no line in the API, because the engine
    keeps no text. `check_workflow` already has the position.
  - Stage 2, done on Windows: a GPUI canvas prototype, one `for` container with an agent box and a
    multi-line prompt field, with pan, zoom and free placement. Verdict: go on with GPUI. A window
    on Linux, clipboard, selection and IME are unverified
    ([results](editor-canvas-prototype.md)).
  - Stage 3: a read-only viewer with automatic layout, live checks, reload and the sidecar.
    Depends on stages 1 and 2. Its first task is to restructure the scene storage, which is now
    cloned on every repaint and scanned in full for each child lookup.
  - Stage 4: property edits (prompt, agent, durations, expressions). Depends on stage 3.
  - Stage 5: structural edits (insert, move, remove, wrap, `then` and switch wires, a new
    workflow), keeping sidecar entries in step. Depends on stage 4.
  - Stage 6, later and optional: run status on the diagram. Depends on the control plane's REST
    API.
- Platforms and hardware: work that needs Windows, macOS or particular hardware. The design is in
  [`platforms-and-hardware.md`](platforms-and-hardware.md), with the decision in
  [ADR-0033](adr/0033-linux-cells-and-named-external-environments.md). Nothing is built in the
  product. Stages 1 and 2 are independent of each other.
  - Stage 0, done: the design, ADR-0033 (accepted) and the platform-support statement in the
    README.
  - Stage 1, done: a game was built and run on a Windows machine with a GPU, in two ways. Both
    work, one added loopback entry suffices, and Workcell builds the route to a tool in the
    environment, not the tool. See the [spike](../spikes/remote-tools/README.md) and
    [ADR-0038](adr/0038-remote-tools-workcell-builds-the-route.md).
  - Stage 2, CI over HTTP: an HTTP step starts a run in an existing CI system on a pushed commit,
    records the run id, polls and cancels. Starting a run has its own endpoint credential in the
    gateway, not a wider forge token. For a run that holds secrets, the CI definition is outside
    the agent's control. Depends on N2, N5 and N11. It needs neither spike. It is the first stage
    that delivers a Windows or macOS build.
  - Stage 3, environments in the cell configuration: names, route through the gateway or the SSH
    target for a tool server in the cell, credential reference, trust class (`disposable`,
    `dedicated`, `personal`) and labels, and a check before a run that every name is bound. The
    trust class is shown in run status and recorded per bound name for each run, and with each
    result of a run that the engine started. Depends on stage 1 and on the MCP proxy route for
    agent steps being decided.
  - Stage 4, results tied to a commit: for a run that the engine started, it records the commit id
    asked for and the one the result names, fails the step when they differ, and records artifact
    digests. Depends on stage 3 and N10.
  - Stage 5, spike: one configured environment end to end, a throwaway Windows or macOS VM with a
    real tool server for a build or an editor. Depends on stage 3.
  - Later, each only when a case needs it: a faster inner loop inside one agent step (the leading
    candidate is a transfer of the workspace over SSH by a tool server in the cell; it needs its
    own decision), a signing environment pattern, a device lease through an existing board manager
    (spike), a remote command step, a remote harness, and a device passed into the cell on Linux.
    The last needs its own ADR, because it changes
    [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md).
- Test what ADR-0012 leaves untested: arm64, SELinux hosts, and a comparison against containerd's
  own default profile. (A model round trip in a harness was done in the live run of 2026-12-20,
  and a Docker-only host in the plain-container run of the same day.)
- Run the live checks with the container in its own user namespace (userns-remap or rootless
  Docker). The plain-container run of 2026-12-20 had none: uid 1000 in the container was uid 1000
  on the host. Also untested there: a uid that maps to no host account. With the uid split
  (ADR-0022) this matters more: without a user namespace the start step is real host root with
  SETUID and SETGID until it drops. The pod, with `hostUsers: false`, does not have this problem.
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
- A REST call starts the run, and step state is recorded in SQLite. Both exist now
  ([ADR-0019](adr/0019-control-plane-rest-api.md)).

Built so far: the REST start, the SQLite step state, the engine, the executor, srt launch and the
model proxy path. The live run of 2026-12-20 showed the whole path once, with a real harness and
a real model upstream, and agentgateway started by a script beside `serve`. `serve` now starts
agentgateway itself (built, verified live in the pod; ADR-0023). Still missing for the prototype: the
pod's egress restricted (edge-egress enables the generated egress listener with a network policy),
and a way to approve or cancel a step (ADR-0024, Accepted, decides approval over A2A; not built).

## Later, unscheduled

- A2A and MCP on the control plane, beyond the REST start, status and list calls. For A2A see
  "One cell, one task" in "Next" ([ADR-0024](adr/0024-a-workcell-runs-one-task.md), Accepted).
- Generator follow-ups (see ADR-0016):
  - Instruction files and skills, MCP servers and model choice in the config.
- Live runs beyond the first one: another host, arm64, and opencode with `auth: subscription`.
  The first live check of subscription (OAuth bearer) injection is done (see "Done"), including
  the sandbox's lack of reach to ports 15020 and 15021.
- An outer orchestrator that starts Workcells.
- Dockerfile and Kubernetes manifests, shaped by the spike results.
