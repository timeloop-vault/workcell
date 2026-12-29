# 0041. CI over HTTP: named endpoints and a watched run

- Status: Accepted
- Date: 2026-12-28
- Amended: 2026-12-29, by two owner decisions: run status lists every trust class recorded for an
  endpoint, and `forge` has no class.

## Context

Roadmap "Platforms and hardware", stage 2: a workflow starts a run in an existing CI system on a
pushed commit, follows it, cancels it and gets the result.
[ADR-0033](0033-linux-cells-and-named-external-environments.md) decided that plain builds go
through an existing CI system started by the HTTP step (decision 4), trust classes (7), a separate
start credential and a CI definition outside the agent's control (8), results that are claims tied
to a commit (9), and the external run id in the event log (11).
[ADR-0038](0038-remote-tools-workcell-builds-the-route.md) expects a CI runner to cover "build and
run this commit". [ADR-0040](0040-http-step.md) designed the HTTP step with one endpoint name,
`forge`, and left CI start out. [`dev-machines.md`](../dev-machines.md) compared runners: none has
a lease, and several start calls take a branch, not a commit.

State on `main` at 3593cac:

- ADR-0040 slices 1 to 3 are landed (parser, API route, client and run-start checks).
- Slice 4 (running the step) and slice 5 (live check) are not built, so `call: http` is still
  refused at run start. Slice 4 landed afterwards, as 14c49f2, and `call: http` now runs.
- There is no run cancel API, no run-level time limit and no recorded trust class.
- The endpoint name `forge` is one constant with one config slot.
- Pushing is a command step under the `forge-git` profile. Its result carries standard output
  ([ADR-0034](0034-command-step.md) section 3), so it can hand on the commit id. No workflow does
  so yet.

### Reported measurements

These were reported to this ADR on 2026-12-28 from a separate measurement on a self-hosted GitHub
Actions runner on a Windows machine. The author of this ADR did not check them.

1. A start with `return_run_details: true` returns the run id. A `GET` right after the start gave
   404 once.
2. Run status, jobs, annotations and the artifact list with digests are plain JSON.
3. Job logs and artifact ZIPs answer 302 to storage hosts that differ per run.
4. The CI definition puts the commit and the artifact digest in the name of its last step. The
   jobs call returns them.
5. A run that hit its time limit had the conclusion `cancelled`, not `timed_out`.
6. After a force-cancel the job ran on for about 27 s after the API said `completed`.
7. A job can read and change the runner's own credential.

### From public documentation

All of this is from GitHub's public documentation, checked 2026-12-28. The pages:
[workflows](https://docs.github.com/en/rest/actions/workflows),
[workflow runs](https://docs.github.com/en/rest/actions/workflow-runs),
[workflow jobs](https://docs.github.com/en/rest/actions/workflow-jobs),
[artifacts](https://docs.github.com/en/rest/actions/artifacts) and
[events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows).

- The start call takes a branch or tag as `ref`, and runs the definition found at that ref.
- With API version 2022-11-28 (the default without a version header) the run id comes back only
  with `return_run_details: true`. With version 2026-03-10 it always does.
- Start and cancel need the repository permission "Actions: write". A token can be limited to one
  repository.
- Cancel and force-cancel exist. Force-cancel is for a run that does not respond to cancel. The
  cancel call lists 202 and 409. What 409 means is not documented.
- `timed_out` is a documented job conclusion. The run object documents no closed list of
  conclusions.
- The artifact list has a `digest`. Log and artifact downloads answer 302 with a link that expires
  after one minute.
- A `push` of a branch runs the definition files on that branch. Adding or changing such files
  needs a separate "Workflows" right.
- A one-job runner registration (ephemeral or just-in-time) removes the registration after one job
  and does not clean the machine.

## Decision

### 1. Trust: the runner, the CI definition and the start credential

The project owner chose both main options here on 2026-12-28: `disposable` as the recommended
class with `dedicated` as an opt-in, and a separate CI repository.

**Trust class.** A CI endpoint is an environment in the sense of ADR-0033. The operator states its
class in config (section 3), and nothing is assumed when it is missing. The docs recommend
`disposable`. `dedicated` is the operator's opt-in. `personal` is refused for an endpoint.

- `disposable` means a fresh VM or container per job, destroyed afterwards: a hosted runner that
  is a new VM per job, or a self-hosted runner whose machine is rebuilt per job. A one-job runner
  registration on a reused machine is not `disposable`.

**What Workcell expects of a `dedicated` runner.** These are expectations, as in ADR-0038.
Workcell documents them and records the trust class. It cannot check them.

- The code a job runs cannot read or change the runner's own credential, or the read key for the
  target repository. How is the operator's choice: a separate account, a container, a small VM per
  job, or whatever the system offers.
- The machine does agent work only, and its network reaches only what the work needs.
- Each job builds from a clean tree.

ADR-0033's rule that `dedicated` is used only where hardware forces it stays in force.

The measured runner does not meet the first expectation yet: a job could read and change the
runner's credential.

It is a reused machine, so `dedicated` at best. Every result from a `dedicated` endpoint is
recorded as coming from a reused machine and weighs less: one bad commit can spoil later runs on
that machine. That a runner serves only public repositories does not make agent-written code
trusted.

This departs from ADR-0033 decision 7, which says `disposable` is "the only class for unattended
runs on code the operator does not fully trust". A `dedicated` CI endpoint runs agent-written
commits unattended, by the operator's written opt-in and with the expectations above.

**CI definition.** It lives in a separate CI repository that none of the cell's credentials can
write. The runner is registered to that repository only, never to the target repository. The start
call names a fixed protected branch of the CI repository as a literal in the workflow. The commit
to build is an input. The definition fetches the target repository at that commit with read-only
access that the operator provides to the environment (ADR-0033 decision 7: at most read-only forge
access for one repository; never the cell's forge token). The environment holds no secrets beyond
the runner's own credential and its read access to the target repository.

A runner registered to the target repository could run a definition the agent wrote. ADR-0038
measured that a push of a history that contains CI definition files was refused until the forge
token had the right to write them, and left the token's rights open. For stage 2 we decide that
the cell's forge token does not get that right. It is not needed when the same file, with the same
path and content, already exists on another branch (from GitHub's public documentation, checked
2026-12-28). So a target repository may keep its own CI definition files, and only a commit that
adds or changes one is refused.

**Start credential.** It is its own secret, limited to the CI repository. It is not the forge token
and not wider (ADR-0033 decision 8). The forge's right is broader than start, read and cancel (the
documented right is "Actions: write"), so the operation list is what bounds the calls.

**What Workcell expects of the CI definition.** These too are documented, not checked.

- A value from an input cannot change what the job runs.
- A commit input that is not a full commit id is refused.
- Every job ends by itself after a time limit. No runner has a lease.
- It holds no secrets. Signing stays in a separate environment (ADR-0033 decision 8).
- The request id it was given can be read in the run list. The example reads it from the run's
  name.
- The result names the commit that was built and the digest of each artifact, also when the build
  fails. The example reads it from the name of the last step.

| Workcell | What |
|---|---|
| States | The expectations above, in the docs. |
| Checks | In config: `environment` is stated with a known value, a secret that differs from every other secret name, an own port, not with `sandbox: none`, the operation list. At run start: the endpoint is bound and the operation is listed. |
| Records | The trust class per endpoint name the workflow uses, in run status, and in `step_started` of every call to that endpoint (ADR-0033 decision 7: "recorded per bound name for each run, and with each result of a run that the engine started"). |

### 2. Results in the first version: JSON only

- What comes back: run status and conclusion, jobs and their steps with conclusions, the commit
  named by the result step, and artifact names and digests. Annotations come back only where the
  operator lists such an operation and the credential can read it. The example lists none. Logs
  and artifact files stay in the CI system's store, named by digest and location (ADR-0033
  decision 5).
- The HTTP step follows no redirect (ADR-0040), and this ADR does not change that. A log or
  artifact download therefore fails as a 3xx.
- Every value that comes back is untrusted data (ADR-0040 section 5) and a claim (ADR-0033
  decision 9). The 1 MiB response limit applies, so list calls ask for small pages.
- The cost: an agent sees which job and step failed, and annotations if a workflow reads them,
  not the full log. Whether that is enough for a fix loop is not measured.

If redirects must be followed later, `call: http` will not do it. This is an outline, not a
decision: a later ADR would add a separate download, made by the engine through the
credential-free edge egress. The location would come only from the answer to a listed operation,
and its host would have to match patterns the operator lists. No credential and no workflow header
would be sent. The size would be capped, the bytes checked against the digest from the JSON list,
and the file never read as an expression value.

### 3. Named endpoints

We will add a top-level `endpoints:` map to `workcell.yaml`. Each entry has the shape of
`forge.api` in ADR-0040 section 4 (port, upstream, base_path, secret, headers, operations) plus a
required `environment`.

```yaml
endpoints:
  build:
    port: 4110
    upstream: https://api.forge.example.com
    base_path: /repos/acme/ci-definitions
    secret: build-start-token
    headers: [x-github-api-version]
    environment:
      trust: disposable
    operations:
      - { method: post, path: "/actions/workflows/build.yml/dispatches" }
      - { method: get,  path: "/actions/runs" }
      - { method: get,  path: "/actions/runs/{run}" }
      - { method: get,  path: "/actions/runs/{run}/jobs" }
      - { method: get,  path: "/actions/runs/{run}/artifacts" }
      - { method: post, path: "/actions/runs/{run}/cancel" }
```

A workflow writes `endpoint: build:/actions/runs/{run}`. The name is the URI scheme, as ADR-0040
section 1 foresaw ("A later ADR can add names without changing the syntax").

- A name matches `[a-z][a-z0-9-]{0,31}` and is not `forge`, `http` or `https`. `forge.api` stays
  as it is, with no migration.
- Each endpoint gets its own loopback listener, its own port (different from every other port),
  its own secret and one route per operation, generated as ADR-0040 section 4 describes. The
  secret is a file source, with a name different from that of the git route, `forge.api`, the
  model gateway and every other endpoint.
- All ADR-0040 rules apply unchanged per endpoint: on no srt allow-list, the secret file in
  `deny_read`, refused with `sandbox: none`, the header rules, the placeholder kinds, no redirect,
  and the write and resume rule of section 6.
- Every entry states `environment`; the project owner chose this on 2026-12-28. It is either
  `environment: none` (the endpoint makes no machine run code) or `environment: { trust: ... }`
  with `disposable` or `dedicated`. A missing `environment`, a map without `trust`, `personal` or
  an unknown value is a config error. Workcell cannot tell whether `none` is true.
- `engine.json` gets, per endpoint, the name, port, base path, operations, header list and trust
  class or `none`. It never gets the upstream or the secret.
- Workcell holds no knowledge of any CI product. The paths, the version header and the field names
  live in the operator's config and the workflow file
  ([ADR-0024](0024-a-workcell-runs-one-task.md): "The engine stays generic").
- This ADR decides only the HTTP form of an endpoint. Tool environments, labels and the other keys
  of roadmap stage 3 stay open. They can extend the same map.
- The operator lists the start operation with a literal definition file name in the path, with no
  placeholder. The operator lists cancel, but not force-cancel, re-run, delete, log or artifact
  download operations.

### 4. Failure, time and restart

**A start whose outcome is unknown.** The start is a write, so ADR-0040 section 6 applies: the
engine never sends it again unprompted, on resume or on rerun. To find the run again, the workflow
sends a request id as an input with the start: `$workflow.id`, the Workcell run id. It is the same
on resume and when a failed run is run again.

- A `catch` around the start lists recent runs and takes the one with that name. The lookup sits
  in its own `try` with `retry`, so a run that is not listed yet is looked up again.
- Exactly one run: the workflow goes on with its id. None or several after the retries: the run
  fails, and no second start is sent.
- Such a run stays failed, unless the last list call itself failed: that call runs again on a
  rerun and can then find the run. Otherwise, on a rerun the caught start and the earlier lookup
  attempts replay as caught failures ([ADR-0028](0028-loops-error-handling-and-waits.md)). The
  last `find` step is completed and only its `export.as` failed, so the rerun repeats that error
  ([ADR-0025](0025-run-input-step-results-and-expressions.md) section 9). A person has to look at
  the CI system. A new Workcell run has a new request id and starts a new CI run. The project
  owner accepted this cost on 2026-12-28, with no engine code: it is the price of never starting
  a second run silently.
- A start that the CI system answered with an error status is caught like any other failure inside
  this `try`. The lookup finds no run and the run fails; the status is in the recorded error. A new
  run is safe only when the answer says the request was refused (a 4xx). ADR-0040 says "a 5xx can
  lie", so after a 5xx or a gateway error a person checks the CI system first. ADR-0040's rerun
  rule for error-status writes applies only to an uncaught start.
- A workflow that starts more than one CI run per Workcell run (a fix loop) adds the loop index to
  the request id.

| Case | What the workflow does |
|---|---|
| The external run id | ADR-0033 decision 11 says the engine writes it to the event log before it waits. Here that is the `step_completed` of the start step (or of the lookup), which holds the id before the first `wait`. |
| The early 404 | The status call sits in a `try` with `retry` and a delay. A `get` is safe to repeat. |
| A time limit reported as `cancelled` | It relies on no conclusion value except `success`. Every other value, known or new, is a failure. Only the workflow knows whether it sent a cancel itself. |

**Cancel.** The workflow sends the normal cancel, never force-cancel (measurement 6), when its own
poll budget runs out. It then polls for the passes that are left. If the run is still not
`completed`, the loop cap fails the run. The cancel takes any status as a normal result (`output:
response`, `nonSuccess: result`), because the run may finish between the last poll and the cancel.
It has `onResume: rerun`, because a cancel is safe to repeat.

- A `try` around the watch part can do the same in `catch.do` for a failure inside it, and then
  fail again with `error(...)`.
- A loop cap reached cannot be caught ([ADR-0028](0028-loops-error-handling-and-waits.md)). So the
  poll budget is an `if` inside the loop, before the list ends. The example leaves two passes.
- Nothing cancels a CI run when `serve` stops or crashes, when a step's own timeout ends the
  workflow, or when the Workcell run is cancelled, since no cancel API exists. The CI job's own
  time limit ends such a run. A cleanup construct belongs to the cancel API work.

**A restart of `serve` while polling.** On resume the start step replays from the log and is not
sent again. Completed loop passes replay, the status `get` runs again, and a running `wait` starts
again in full (ADR-0028), which costs at most one poll interval. So this design does not need
durable waits (N11), although the roadmap listed N11 as a dependency of stage 2 until this ADR was
accepted.

### 5. The commit

- A command step makes the commit and pushes it under the `forge-git` profile
  ([ADR-0037](0037-per-step-sandbox-profiles-and-git-protection.md)). It sends other output to
  standard error, ends in `git rev-parse HEAD`, and exports the id from its standard output
  ([ADR-0034](0034-command-step.md) section 3). Slice 4's fixture shows this with a stub, and
  slice 5 confirms it live.
- A `get` on the forge endpoint for that commit (an operation with a `hex` placeholder) must then
  answer 200 before the start is sent. So the id is tied to the forge, not only to the workspace
  an agent wrote in.
- The result is tied to the commit by the result step's name (measurement 4) and that step's own
  conclusion. The workflow compares the named commit with the one it asked for. A difference fails
  the run with `error(...)`. A result that names no commit is never a success.
- ADR-0033 decision 9 says the engine fails the step when the two commit ids differ. Until roadmap
  stage 4 moves the check into the engine, the workflow makes it. This is a departure.

```mermaid
flowchart LR
    E["Workflow steps: engine and command step, no token"]
    subgraph G["Gateway holds both credentials"]
        F["Forge routes, git and API: forge token"]
        L["Endpoint listener build: start credential"]
    end
    T["Target repository"]
    C["CI repository: definition on a protected branch"]
    R["Runner outside the cell: disposable recommended"]
    D[("Event log")]
    E -->|"(1) push the commit"| F
    F -->|"(1)"| T
    E -->|"(2) ask for the commit"| F
    F -->|"(2)"| T
    E -->|"(3) start: commit and request id"| L
    L -->|"(3)"| C
    E -->|"(4) record the run id"| D
    C -->|"(5) runner takes the job"| R
    R -->|"(6) fetch the commit, read-only"| T
    E -->|"(7) poll status"| L
    E -->|"(8) cancel if the budget runs out"| L
    E -->|"(9) read jobs and digests"| L
```

Figure: the path of one CI run. Renders sections 1, 4 and 5 of this ADR; the text is
authoritative.

1. A command step pushes the commit to the target repository, through the gateway's git route.
2. The engine asks the forge, through the forge API route, whether that commit is there.
3. The engine sends the start through the `build` listener, with the commit and the request id.
4. The run id from the answer is recorded in the event log.
5. The runner takes the job that the CI repository's definition describes.
6. The runner fetches the target repository at that commit, with its own read-only access.
7. The workflow waits and polls the run status.
8. If the poll budget runs out, the workflow asks to cancel and polls the passes left.
9. The workflow reads the jobs and the artifact digests and compares the named commit.

### 6. A plain workflow, and what needs the engine

| Plain workflow | Engine support |
|---|---|
| Existing step kinds, with `call: http` run by ADR-0040 slice 4: the push step's commit id from its standard output, start, find again, poll with `for`, `while` and `wait`, the early 404 with `try` and `retry`, the poll budget with `if`, cancel, reading jobs and artifacts (not annotations), and the commit comparison with `error()` in a `set` step. | (a) Named endpoints (section 3) in the generator, `engine.json`, the loader and the run-start check. (b) The trust class, recorded in run status and `step_started`. |

No `raise` is needed: the parser refuses it, and `error()` is enough.

Assumed, to be confirmed by tests in the slices, not measured for this ADR: an uncaught `error()`
in a `set` step fails the run; `$workflow.id` holds the run id at every expression site used
below; and `and`, `last` and `ltrimstr` behave as in jq. The expression language is jaq. Regular
expressions are not loaded ([ADR-0025](0025-run-input-step-results-and-expressions.md)), so the
example uses `startswith`, `ltrimstr`, `rtrimstr` and `split`.

This design needs a caught failure of a `call: http` step to replay on a rerun, as caught failures
of other kinds do. Otherwise a caught start would be sent again. ADR-0040 slice 4 does this
(14c49f2).

A sketch, not run; named endpoints such as `build` are not built yet:

```yaml
do:
  - push: ...            # command step (forge-git): commits, pushes, ends in `git rev-parse HEAD`
                         # export: $context + { commit: (.stdout | rtrimstr("\n")) }
  - on-forge:
      call: http
      with: { method: get, endpoint: "forge:/commits/{sha}" }
      metadata: { path: { sha: "${ $context.commit }" } }
  - start:
      try:
        - dispatch:
            call: http
            with:
              method: post
              endpoint: build:/actions/workflows/build.yml/dispatches
              headers: { x-github-api-version: "2022-11-28" }
              body:
                ref: main
                return_run_details: true
                inputs:
                  commit: "${ $context.commit }"
                  request: "${ $workflow.id }"
            export: { as: "${ $context + { run: .workflow_run_id } }" }
      catch:
        do:
          - lookup:
              try:
                - find:
                    call: http
                    with:
                      method: get
                      endpoint: build:/actions/runs
                      query: { event: workflow_dispatch, per_page: 20 }
                    export:
                      as: >-
                        ${ $context + { run:
                        ([.workflow_runs[] | select(.display_title == $workflow.id) | .id]
                        | if length == 1 then .[0]
                        else error("start outcome unknown: \(length) runs found") end) } }
              catch:
                retry: { limit: { attempt: { count: 5 } }, delay: { seconds: 10 } }
  - watch:
      for: { each: tick, in: "${ [range(121)] }", at: n }
      while: '${ $context.ci.status != "completed" }'
      do:
        - pause: { wait: PT30S }
        - status:
            try:
              - read:
                  call: http
                  with: { method: get, endpoint: "build:/actions/runs/{run}" }
                  metadata: { path: { run: "${ $context.run }" } }
                  export:
                    as: "${ $context + { ci: { status: .status, conclusion: .conclusion } } }"
            catch:
              retry: { limit: { attempt: { count: 5 } }, delay: { seconds: 10 } }
        - give-up:
            if: '${ $n == 118 and $context.ci.status != "completed" }'
            call: http
            with: { method: post, endpoint: "build:/actions/runs/{run}/cancel", output: response }
            metadata: { path: { run: "${ $context.run }" }, nonSuccess: result, onResume: rerun }
  - jobs:
      call: http
      with: { method: get, endpoint: "build:/actions/runs/{run}/jobs", query: { per_page: 20 } }
      metadata: { path: { run: "${ $context.run }" } }
      export:
        as: >-
          ${ $context + { result:
          ([.jobs[].steps[] | select(.name | startswith("result sha="))] | last
          | if . == null then { conclusion: null, sha: null }
          else { conclusion: .conclusion,
          sha: (.name | ltrimstr("result sha=") | split(" artifact=") | .[0]) } end) } }
  - artifacts:
      call: http
      with:
        method: get
        endpoint: build:/actions/runs/{run}/artifacts
        query: { per_page: 20 }
      metadata: { path: { run: "${ $context.run }" } }
      export:
        as: "${ $context + { artifacts: [.artifacts[] | { name, digest }] } }"
  - verdict:
      set:
        built: >-
          ${ if $context.result.sha == null then false
          elif $context.result.sha != $context.commit
          then error("the CI result names another commit")
          else ($context.ci.conclusion == "success" and $context.result.conclusion == "success")
          end }
```

Notes on the sketch:

- Body keys are literal and only values are expressions (ADR-0040). `ref: main` is a literal.
- The lookup depends on the CI definition showing the request id as the run name. The field name,
  `display_title`, is the product's. The lookup is not measured.
- `built` is false for a failed build, or when no result step exists (a run cancelled before it).
  The workflow can feed that back to an agent.

## Alternatives considered

| Section | Option | Why not chosen |
|---|---|---|
| 1 | `disposable` only | A reused machine, such as the measured Windows runner, could then never serve stage 2. The owner chose the opt-in. |
| 1 | A long-lived runner only after human review | It needs the approval API and `Waiting`, which are not built. |
| 1 | The CI definition on a protected branch of the target repository | Safety rests on forge settings that Workcell cannot see, and the runner stays registered where the agent pushes. |
| 1 | A wider forge token that can also start runs | Refused by ADR-0033 decision 8. |
| 2 | Follow redirects in the HTTP step | Storage hosts differ per run, so data would choose the host. Against ADR-0040. |
| 2 | The gateway follows redirects | Not measured, and the credential could travel to a storage host. |
| 3 | One fixed second name, `ci` | Only one CI repository per cell, and a product role inside Workcell. |
| 3 | `forge.ci` under the forge section | A CI system need not be the forge. |
| 3 | Built-in CI operations or a CI step kind | Product knowledge in Workcell, against ADR-0024. |
| 3 | Move `forge.api` into the map now | A migration with no gain yet. |
| 3 | An optional `environment` block with `disposable` as the default | With a default, a forgotten block would silently record `disposable` without the operator having stated it. |
| 4 | Start again when the lookup finds nothing | A silent second run. |
| 4 | Find the run by time or by commit, without a request id | The run's own commit is the CI repository's, and time is ambiguous. |
| 4 | A polling helper or durable wait in the engine first | More engine code, and N11 is not needed. |
| 5 | Trust the run's own commit field | It is the CI repository's commit, not the target's. |
| 5 | The engine checks the commit now | That is stage 4, and the engine would need to know where a result names its commit. |
| 5 | Pass a branch instead of a commit | A branch moves. |
| 6 | A watch or CI step kind, or a polling helper, in the engine | Product knowledge and more engine code; the existing kinds are enough. |

## Consequences

Good:

- A first route to a Windows or macOS build with no new step kind.
- The agent controls neither the CI definition nor the branch it runs from.
- The start credential is separate, and the operation list bounds its calls.
- A restart of `serve` while polling is survived without N11 and sends no second start.

Bad or costly:

- The operator keeps a second repository, a start credential, read access for the runner and a
  correct CI definition. Workcell can check none of them.
- The trust class is a statement, not a check.
- A `dedicated` runner's results weigh less.
- No logs or artifact files reach the cell.
- Nothing cancels a CI run when `serve` dies or the Workcell run is cancelled.
- A failure in the watch part that the workflow does not catch fails the run without a cancel.
- An agent cannot change the target repository's own CI definition files.
- The lookup rests on a run name, which is not measured.
- A lookup that finds no single run leaves the run failed; a person has to look at the CI system.
- A result is a claim (ADR-0033 decision 9): a stale one is caught, a lying environment is not.
- The example is long, and every workflow repeats it, since there is no reuse construct.

Which accepted ADRs this extends or departs from. None is superseded.

| ADR | Extension or departure |
|---|---|
| ADR-0033, decision 7 | Departs: the `dedicated` opt-in for unattended agent-written commits on a CI endpoint. `disposable` is recommended, not a silent default. Where it says "low-privilege account", this ADR also states the outcome: job code cannot reach the runner's credential or the read key. |
| ADR-0033, decision 9 | Departs until roadmap stage 4: the workflow compares the commit ids with `error()`, not the engine. |
| ADR-0033, decision 11 | Narrower: it says the engine asks the target to cancel; here the workflow asks. The run id is in `step_completed`. |
| ADR-0033, Consequences | "Restart handling for engine-started runs depends on durable waits". Here replay and short waits are enough; N11 is not needed. |
| ADR-0033, decision 3 | The first config keys for a named endpoint, in its HTTP form only. |
| ADR-0040, section 1 and non-goals | "The only name in this ADR is `forge`": there are now more. The non-goal "Endpoints other than the forge, CI start" is designed here. |
| ADR-0038, section 8, "The forge token and workflow files" | Decides the point it left open: the cell's forge token gets no right to write them. |
| ADR-0024, section 5 | The rule "on no sandbox's allow-list" is extended to every endpoint listener. |

ADR-0033 and ADR-0040 each carry a dated `Amended:` line that names this ADR, as the
[ADR index](README.md) describes. The roadmap's stage 2 no longer lists N11 as a dependency.

## To measure on a real runner

A list for the project owner. None of it was tried for this ADR.

1. The lookup: a run started with a request id is found by its name in the run list, and how soon
   after the start it is listed.
2. Normal cancel: how long the job runs on after the API says `completed`, and whether the whole
   process tree ends.
3. The conclusion of a run and of a job that hit a time limit (`cancelled` or `timed_out`).
4. Whether annotations carry enough of a build error for a fix loop, and which kind of credential
   can read them.
5. The start answer with the version header, in both API versions.
6. A runner on Windows whose machine is rebuilt per job, so that it counts as `disposable`.
7. The sizes of the run list and jobs answers against the 1 MiB limit.
8. That a push that adds or changes a CI definition file is refused for the cell's forge token.

## Slice plan

Each slice stays within the "Change size" limits of [AGENTS.md](../../AGENTS.md).

| # | Slice | Crates | Needs | Verified by |
|---|---|---|---|---|
| 1 | `endpoints` in the config model and generator: the checks of section 3, one listener and route set per endpoint, a fixture, and a real-agentgateway test that two API listeners do not serve each other's paths or credentials | workcell-config | ADR-0040 slice 2 (landed) | `just check`, `just outside-tests` |
| 2 | The `engine.json` endpoint map and trust class, the loader checks, the run-start check and the client by endpoint name | workcell-engine | Slice 1's `engine.json` shape, and ADR-0040 slice 4 (landed; it wires the run-start checks in `serve`) | `just check` |
| 3 | The trust class in `step_started` and run status | workcell-engine, workcell | Slice 2 | `just check` |
| 4 | The example workflow as a fixture, run against a stub CI server in engine integration tests: start, early 404, poll, poll budget and cancel, unknown start with lookup (one, none, two), resume in mid-poll, commit mismatch, the commit id from a stubbed push step. An operator page `docs/ci-over-http.md` with the expectations of section 1 | workcell-engine (tests), docs | Slice 3 | `just check`, `just stress` |
| 5 | A stub CI server in the live bed, then one real run by the operator on a pushed commit, with the commit id from the push step | workcell-live-checks | ADR-0040 slice 5 | the live bed |

Slice 1 can start now. Slice 4 confirms the assumptions of section 6.
`gateway.rs` and `parse.rs` are on the file size allowlist, so slices add new modules.
ADR-0040 slice 4, landed as 14c49f2, makes a caught failure of a `call: http` step replay on a
rerun, which this design needs.
