# Roadmap

The order of work, not a schedule. There are no dates. Decisions live in [`adr/`](adr/README.md);
the design is in [`architecture.md`](architecture.md). The code base review of 2026-12-23, with
findings and a suggested order of work, is in [`codebase-review.md`](codebase-review.md).

## Done

- ADR-0023, `serve` starts and supervises agentgateway and the generator emits the hardening
  baseline, accepted 2026-12-21. Built and verified live in pod mode, both harness modes. The
  MCP stdio wrapper of ADR-0009's baseline is open; see "Next".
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
- The architecture decision records. The [index](adr/README.md) gives the status of each.
- Run input, structured step results and runtime expressions (jq through jaq), recorded in
  [ADR-0025](adr/0025-run-input-step-results-and-expressions.md) (roadmap N4). Implemented in
  the engine.
- The command step (`run: shell`, roadmap N1) and the creation of the workspace (part of N10),
  recorded in [ADR-0034](adr/0034-command-step.md) (Accepted). See
  [Figure 14](architecture.md#figure-14-a-command-step-next-to-an-agent-step).
- The HTTP step (`call: http`, roadmap N2) in the engine, wired into `serve`
  ([ADR-0040](adr/0040-http-step.md), Accepted). It is tested against a stub server in the engine's
  tests. The live bed's check 11 runs it through the forge API route to a stub forge; it passed in
  container mode and in pod mode on 2026-12-28. It has never run against a real forge. See
  [Figure 15](architecture.md#figure-15-resume-and-rerun-of-an-http-step).
- Control flow in the engine (roadmap N3): `if`, `switch`, forward `then`, `exit`, `end` and `set`
  ([ADR-0027](adr/0027-conditional-control-flow.md), Accepted), and `for`, `try` with `retry`,
  `wait` and their data flow ([ADR-0028](adr/0028-loops-error-handling-and-waits.md), Accepted).
  What is left is under N3 in "Next".
- The model proxy path: one allow-listed loopback port
  ([ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md)), the generated agentgateway config
  for an API key or a subscription token, with the secrets by reference
  ([ADR-0020](adr/0020-agentgateway-management-baseline-and-subscription-auth.md)), and an
  OpenAI-compatible provider ([ADR-0021](adr/0021-openai-compatible-model-provider.md)). All are
  Accepted. Shown live on 2026-12-20 with Claude Code and a subscription token, and with opencode
  and an OpenAI-compatible key (one step, one llama.cpp server over http). What the runs left out
  is in the [live-e2e README](../scripts/live-e2e/README.md).
- Per-step sandbox profiles, the forge git route and the `.git` protection of agent steps (parts of
  N5 and N10; [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted).
  Shown live with live checks 9 and 10, in container mode on 2026-12-23 and in pod mode on
  2026-12-24. The proofs without a permanent check that a pod still needs are under N5 in "Next".
- Visual editor, stages 0 to 2: the `workcell-workflow` crate
  ([ADR-0030](adr/0030-workcell-workflow-crate.md), Accepted), source positions and text edits
  ([ADR-0036](adr/0036-workflow-positions-and-text-edits.md), Accepted), and a GPUI canvas
  prototype, tried on Windows only ([results](editor-canvas-prototype.md)). Verdict: go on with
  GPUI.
- Platforms and hardware, stages 0 and 1: the design,
  [ADR-0033](adr/0033-linux-cells-and-named-external-environments.md) (Accepted), the
  platform-support statement in the README, and spike H below.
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
  - F, `spikes/git-route/` (N6): git clone, fetch and push through agentgateway with the forge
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
- The live bed's drivers moved to the Rust host program `workcell-live-host`
  ([ADR-0039](adr/0039-live-bed-host-program.md), issue 34,
  [live-bed-host-program.md](live-bed-host-program.md)). `run.sh` and `container.sh` only start it
  with cargo, so the host needs a Rust toolchain. `purge` also removes the copy of the AppArmor
  profile text once no mode uses the profile, and the kubelet seccomp profiles directory when the
  program made it and it is empty.
- The live bed's check logic moved from shell and JavaScript to Rust
  (`crates/workcell-live-checks`). Pod mode runs on a Docker host
  with k3s, and the control host of check 8 is configurable. The weak spots listed for the old
  checks are closed. [CHECKS.md](../scripts/live-e2e/CHECKS.md) maps every old assertion and lists
  where the port is looser. Covered by unit tests. The ported checks and drivers are proven live in
  container mode with Claude Code (2026-12-23) and in pod mode on k3s with Claude Code and with
  opencode (2026-12-24, no fixes needed). The Rust host program is proven live in both modes
  (2026-12-27). The weak spots that remain are in the [live-e2e
  README](../scripts/live-e2e/README.md).

## Now

The follow-up of the [code base review](codebase-review.md) of 2026-12-23: file splits,
shared test helpers, the live bed's drivers and the engine's inner structure. Each part is a GitHub
issue (29 to 40). The accepted order is in the review, under "Recommended order of work".
Issue 29 is done, and the change that adds the section below finishes issue 32.

## Proven only by the live bed

No test in the product crates runs the real srt: the engine tests use `fake-srt`, which shows what
srt is told, not that it denies. No CI job runs the live checks; someone starts the
[live bed](../scripts/live-e2e/README.md#the-twelve-checks) by hand. These
are the main properties that it alone proves:

- Token: a request through the model proxy with only the placeholder gets a reply, and the same
  request sent straight to the upstream is refused (check 1). The sent header is not observed.
- Secrets inside srt: the token file, the forge credential file and the API token file cannot be
  read, and the token or key pattern is not found where the probe searches (checks 2, 7 D).
- Agent sandbox network: direct TCP connects are refused, srt's proxy blocks `serve`'s port, the
  gateway's admin ports, the git route and the forge, and the model port answers (check 3).
- A real harness: a run completes and writes its file (check 4). In opencode mode, its requests
  go through agentgateway (check 5).
- `SESSION_KEY` is not in the environment of the real `serve` and in none of the files searched;
  `/stage` is read-only (check 6).
- Uid separation: the harness uid cannot read the token, gateway config, log, database or API
  token, and cannot switch uid (check 7 A to D). In a real run every process has the harness uid
  and no capability outside its own user namespace, and srt holds no open file of `serve`'s
  (check 7 E, H).
- Clean-up and kill across the uids: the session directory, whose files belong to the harness uid,
  is gone after a run, and stopping `serve` ends every process inside the real sandbox (check 7 F,
  G).
- Command step: it runs as uid 1000, cannot reach the control host, `serve` or the gateway, and
  cannot read the API token files (check 8 A, E, F; F shows uid separation only).
- Git route: a `forge-git` step clones and pushes with a credential it never holds, and the gateway
  refuses other repositories and traversal paths (check 9 B, C, D, F). The route and the model
  port listen on 127.0.0.1 only (check 9 A).
- Step profiles: a `forge-git` step reaches only the route, a workspace step cannot use it, and
  srt enforces the allow lists (check 9 G, H, I).
- HTTP step: a `call: http` read and write reach the stub forge through the API route, which adds the
  credential. An unlisted operation is refused, and a command step does not reach the route (check 11
  A to D).
- CI example: the example workflow runs through `serve` and a named endpoint to a stub CI server.
  The gateway adds the start credential, an unlisted operation is refused, a command step does not
  reach the endpoint, and a result for another commit fails the run (check 12 A to G).
- `.git` protection: under real srt, normal git works and the attacks on protected paths are
  refused (check 10 C to F). The attacks run in a probe, not inside an agent step.

The last live runs were on 2026-12-29, with check 12, on commit `e4f60b7`
([result](../scripts/live-e2e/README.md#result-of-the-runs-with-check-12-2026-12-29)):

- Container mode, Claude Code, and pod mode, Claude Code: checks 1 to 4 and 6 to 12 passed. Check 5
  runs in opencode mode only.
- Pod mode, opencode: checks 1 to 12 passed.

[Deliberate breaks](../scripts/live-e2e/README.md#breaks-made-for-check-12-2026-12-29) made check 12
fail, one of them in pod mode. Earlier that day the bed first ran with the stub CI server, without a
check that calls it, on `df1325d`
([result](../scripts/live-e2e/README.md#result-of-the-runs-with-the-stub-ci-server-2026-12-29)).

The pod mode runs before those were on 2026-12-28, on k3s, with check 11
([result](../scripts/live-e2e/README.md#result-of-the-pod-runs-with-check-11-2026-12-28)).
They ran on commit `f595768`:

- Claude mode: checks 1 to 4 and 6 to 11 passed. Check 5 runs in opencode mode only.
- Opencode mode: checks 1 to 11 passed.

With the container run of the same day, this completes slice 5 of
[ADR-0040](adr/0040-http-step.md) and the work of #106.

The pod mode runs before that were on 2026-12-27, with the Rust host program
([result](../scripts/live-e2e/README.md#result-of-pod-mode-from-the-rust-host-program-2026-12-27)).
They ran on bd3b9fa with the change of slice 6b, before it was committed:

- Claude mode: checks 1 to 4 and 6 to 10 passed. Check 5 runs in opencode mode only.
- Opencode mode: checks 1 to 10 passed.

The recorded runs in container mode of 2026-12-23, with Claude Code:

- Checks 1, 2, 3, 4, 6, 7 and 8 passed in the README's
  [final run](../scripts/live-e2e/README.md#the-final-run) of a full cycle.
- Checks 9 and 10 and the new rows of checks 2 and 3 ran later the same day "on the final code of
  this change" and passed, per
  [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md).
- Neither record names the commit that was run: it is not recorded. The ADR-0037 results were
  first written down in commit `1341b20`, which is not a statement of what code was run.

A later container run on 2026-12-24, in claude mode, covered the shorter checks 6 and 10
([result](../scripts/live-e2e/README.md#result-of-the-container-run-without-the-parts-left-to-product-tests-2026-12-24)):
checks 1 to 4 and 6 to 10 passed, check 5 was not run (opencode mode only). It ran on an uncommitted
tree on `57f1bd5`. Checksums show that `c6.rs`, `c10.rs` and `c10-setup.yaml` are those of the commit
that adds this entry. The rebase after the run added the `workcell-config` test change (`e9ed269`)
and docs.

The container run before that was on 2026-12-27, in claude mode, with the Rust host program
([result](../scripts/live-e2e/README.md#result-of-container-mode-from-the-rust-host-program-2026-12-27)):
checks 1 to 4 and 6 to 10 passed. It ran on the branch before its final commits were made. After the
run only docs and one test changed, so the program is that of the commit that adds this entry.

A container run on 2026-12-28, in claude mode, had check 11, the HTTP step
([result](../scripts/live-e2e/README.md#result-of-the-container-run-with-check-11-2026-12-28)):
checks 1 to 4 and 6 to 11 passed. It ran on commit `f595768`. Four deliberate breaks each made
check 11 fail.

An earlier container run the same day had the forge API route in the bed, before check 11 existed
([result](../scripts/live-e2e/README.md#result-of-the-container-run-with-the-forge-api-route-2026-12-28)):
checks 1 to 4 and 6 to 10 passed. It ran on the branch's commit `c73ef7b`, on top of main at
`f49d5c7`. The rebase after the run brought in test code only.

Rule: the next live run records its commit here.

## Next

- What is left of the proxy slice:
  - The MCP proxy: its generated config, its secrets and its route for agent steps. Not built.
  - The MCP stdio wrapper (`clear_env`) from ADR-0009's baseline. Not built.
  - Restrict the pod's egress (the edge egress layer). Not built. In the live run agentgateway
    reached the API directly. This work also enables the generated egress listener (ADR-0023),
    together with a network policy, because the listener cannot bind to loopback in agentgateway
    1.8.1.
  - Check what the model listener forwards for paths that are not model API paths, and whether the
    credential is attached (seen during a live measurement on 2026-12-23, not caused by the change
    of [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md)).
- Control plane follow-ups ([ADR-0019](adr/0019-control-plane-rest-api.md)):
  - REST authentication follow-ups
    ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md)): TLS in front before a launcher
    on another host, logging of failed attempts, and token reload without a restart.
  - Rerun of a failed run ([ADR-0042](adr/0042-rerun-a-failed-run-through-the-rest-api.md)).
  - Mark caught failures in the run status
    ([ADR-0028](adr/0028-loops-error-handling-and-waits.md)).
  - Accepted and recorded, not open: a SIGKILL of `serve` leaves the gateway running, because
    the parent-death signal is lost across the uid change (measured live, ADR-0023 point 10).
    The next start refuses because the readiness port answers. In a deployment `serve` should be
    the container's main process.
  - No live check inspects the headers that reach an OpenAI-compatible upstream. The allowlist
    variant is covered by the real-binary header test, which CI now runs with a pinned
    agentgateway 1.8.1.
  - Left from the uid split ([ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md),
    built, see Done): a container run with its own user namespace (deferred, below). Also missing,
    not decided: a live observation of the `0 1000 1` acceptance in check 7 item E, covered only by
    the rule's decision table. Residual: `serve` keeps SETUID and SETGID for its whole life. Open:
    whether `serve` removes the session directory of a run killed by stopping it (see the clean-up
    item below). A harness-uid process outside srt can still reach the REST API port; the bearer
    token stops it (ADR-0032, Accepted).
  - A harness uid per run, or another way to isolate runs outside srt, so one run's harness cannot
    touch another run's `home` and `tmp` (ADR-0022), or list run ids (ADR-0035). Not decided. Moot
    inside a one-task cell (ADR-0024).
  - Repair or remove harness-owned entries that block a later step (the engine now refuses them
    with `ForeignOwner` and does not repair them; ADR-0022). Not decided.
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
    `crates/workcell-engine/src/launch/remove.rs`) stops at the first entry it cannot delete and
    can leave removable siblings behind. The live checks had the same defect. Not seen live in the
    engine.
  - On Windows, a harness child that is killed after its exit grace is not waited for (the Windows
    stop path in `crates/workcell-engine/src/launch/process.rs`). A real harness whose working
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
  - `just stress` does not run ignored tests, so it leaves out the five tests of `just outside-tests`
    (agentgateway, git, setsid). Give `workcell-stress` an option to include them. Until then they
    are repeated by hand.
  - Two unit tests, one in `crates/workcell-engine/src/launch/access.rs` and one in
    `crates/workcell-engine/src/launch/session/tests.rs`, return early and count as passed when
    `mkfifo` is missing, against the testing rule of [AGENTS.md](../AGENTS.md).
  - A command step fails to start when the run id is long enough that srt's socket path under
    `<sessions_root>/runs/<run id>/_command/tmp` exceeds 108 bytes (seen on 2026-12-23 with a
    33-character id in the live bed; the REST API accepts ids up to 128 characters). Not caused by
    ADR-0037.
  - Clean-up of failed sessions' directories
    ([ADR-0017](adr/0017-harness-environment-contract.md)). The uid split adds a case: a run
    killed by stopping `serve` leaves its directory behind, and nothing was checked on restart.
  - opencode with `auth: subscription` is untested. opencode with provider `anthropic` also
    gets no model settings yet ([ADR-0021](adr/0021-openai-compatible-model-provider.md)).
  - Follow-ups of data flow and expressions
    ([ADR-0025](adr/0025-run-input-step-results-and-expressions.md), built, see Done):
    - `input.schema` validation of the run input with JSON Schema. Today the run input is untyped
      and a bad input fails the first step that reads it.
    - `switch` still refuses the data-flow keys.
    - A configurable step-result size limit. It is fixed at 1 MiB now.
- One cell, one task ([ADR-0024](adr/0024-a-workcell-runs-one-task.md), Accepted). The gap
  analysis, step by step, is in [`reference-workflow.md`](reference-workflow.md). N1, N4
  and N6 are done, and N3, N5 and N10 partly (see Done). What is left:
  - A second reference workflow, [`reference-workflow-monitor.md`](reference-workflow-monitor.md),
    tests the design against a timer-started, mostly-quiet scheduled monitor. Its gap analysis adds
    items for a launcher, run-to-run state and overlapping runs.
  - A third, [`reference-workflow-roster.md`](reference-workflow-roster.md), runs a coding-agent
    roster. Its Stage A uses only what is built and waits for a trial.
  - Read-only working directory for agent steps. An agent step can always write its `cwd`, so only
    the permission ceiling keeps a reviewer read-only.
  - Time limit for agent steps. `timeout` is accepted on `run` and `call: http` steps only, so an
    agent that hangs holds up the run.
  - **HTTP step (`call: http`), what is left** (N2). The API route, its config and the step are
    built (see Done; [ADR-0040](adr/0040-http-step.md), Accepted). The live bed's check 11 passed in
    both modes on 2026-12-28. What remains is the redesign of the reference workflow's mark-ready
    step. No real forge has been tried.
  - **Control flow, what is left** (N3). The engine still refuses `listen`, `fork` and data-flow
    keys on `switch` at run start. The parser refuses catch filters, retry `backoff`, `jitter`,
    `when` and `exceptWhen`, `limit.attempt.duration` and a retry `count` of 0 as outside the
    subset. Until the `Waiting` state and the approval API exist, a loop that hits its cap fails the
    run. Then it becomes a pause for a human.
  - **Forge routes and per-step network profiles, what is left** (N5). The three profiles and the
    git route are built and shown live in container mode and in pod mode
    ([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). Open:
    - proofs that the pod run of 2026-12-24 did not repeat, because no permanent check makes them:
      - no listener reachable from outside the pod (check 9 reads the listen addresses only);
      - no secret in logs or in every session file (check 2 searches what a step can read);
      - a repository created during a step;
      - behaviour after a kill (check 7 stops `serve` in order, it does not kill it);
      - a volume-mounted workspace with a `lost+found` directory;
    - the residual risks that ADR-0037 accepts (see its "Consequences");
    - a live check that an agent step with a planted link fails before the sandbox starts (today
      only product tests show the guard's refusals);
    - `git_identity` drops same-named pass-through entries ignoring letter case, on Unix too;
    - on Windows a rooted path without a drive letter counts as an absolute command;
    - check 10's cleanup says "could not verify", not "gone", if no workspace was ever created.
  - **A2A server on the control plane** (N7). `Waiting` maps to `input-required`, and the human's
    answer is a message with the same task id. Builds on "Approval API and the `Waiting`
    outcome" above. TLS in front of the REST API is required before a launcher on another host
    can reach the cell (ADR-0032).
  - **Event stream on the control plane** (N8). For launchers that do not speak A2A.
  - **One run per cell** (N9). Decide whether the engine enforces it, and what a cell does at the
    end of its life.
  - **Git hardening, what is left** (N10). The engine creates the workspace, and agent steps cannot
    write the protected `.git` paths (ADR-0037, shown live in container mode and in pod mode).
    Open: the proofs left for a pod (see N5), and the residual risks that ADR-0037 accepts
    (command steps have no `.git` rule).
  - **Durable waits** (N11). A `wait` or a `Waiting` run must survive a restart of `serve`. Open.
    Until then, a `wait` and a retry delay start again in full after a restart, unless the next
    attempt already has events ([ADR-0028](adr/0028-loops-error-handling-and-waits.md)).
- Visual workflow editor ([ADR-0029](adr/0029-visual-workflow-editor.md), Accepted). The editor
  itself is not built; only stages 0, 1 and 2 are done (see Done). The staged plan is in
  [section 7 of the spike README](../spikes/visual-editor/README.md#7-conclusion-and-staged-plan).
  - Left from stage 1: a static check error at run start shows no line in the API, because the
    engine keeps no text. `check_workflow` already has the position.
  - Left from stage 2: a window on Linux, clipboard, selection and IME are unverified.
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
  [ADR-0033](adr/0033-linux-cells-and-named-external-environments.md). In the product, only stage 2
  is partly built. Stages 0 and 1 are done (see Done). What can run on such a machine, and what
  stages 2 and 5 should check there, is researched in [`dev-machines.md`](dev-machines.md).
  - Stage 2, CI over HTTP: an HTTP step starts a run in an existing CI system on a pushed commit,
    records the run id, polls and cancels. Starting a run has its own endpoint credential in the
    gateway, not a wider forge token. For a run that holds secrets, the CI definition is outside
    the agent's control. Depends on N2 and N5. It needs neither spike. It is the first stage
    that delivers a Windows or macOS build.
    [ADR-0041](adr/0041-ci-over-http.md) (Accepted) designs it, with named endpoints. Stage 2
    does not wait for N11. Slices 1 to 3 are built: `endpoints:` in the config and the
    generator, `call: http` steps that call a named endpoint, and the endpoint's trust class in
    the event log and run status. Slice 4 is built: an example workflow, tests against a stub CI
    server and the operator page [`ci-over-http.md`](ci-over-http.md). Of slice 5, the live bed has
    a stub CI server and a route to it, and its check 12 runs the example workflow through a named
    endpoint. It passed in container mode and in pod mode on 2026-12-29
    ([result](../scripts/live-e2e/README.md#result-of-the-runs-with-check-12-2026-12-29)), which
    completes [#119](https://github.com/timeloop-vault/workcell/issues/119). A run against a real CI
    system remains.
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
