# CI over HTTP

This page is for the operator. It shows how a workflow builds a pushed commit in a CI system you
already have. The reasons for the design are in [ADR-0041](adr/0041-ci-over-http.md).

**Nothing has run against a real CI system.** The example workflow is proven by engine tests and by
the [live bed](../scripts/live-e2e/README.md#result-of-the-runs-with-check-12-2026-12-29), both
against a stub CI server. The engine tests replace the push script with a stub and shorten the
waits. The bed runs the real push script with 1 second waits.

## What it does

A workflow commits and pushes, asks the forge for the commit, starts a CI run, polls it, and reads
the result. It cancels the run when its own poll budget runs out. The steps are command steps and
`call: http` steps. The HTTP calls go through the gateway, which adds the credentials.

## What you provide

Workcell cannot check any of the items in this list
([ADR-0041](adr/0041-ci-over-http.md), section 1).

- A **CI repository** that is separate from the target repository. None of the cell's credentials
  can write it. The CI definition lives there, on a protected branch.
- A **runner** registered to the CI repository only, never to the target repository.
- A **start credential** of its own, limited to the CI repository. It is not the forge token and
  not wider. It needs the right to start, read and cancel runs.
- **Read access for the runner** to the target repository: at most read-only access to that one
  repository, and never the cell's forge token. The environment holds no other secrets.
- A **forge token** without the right to write CI definition files.
- The **trust class** of the CI endpoint. It is your statement. Workcell records it in run status
  and in the event log.

| Class | Meaning |
|---|---|
| `disposable` | A fresh VM or container per job, destroyed afterwards. Recommended. A one-job runner registration on a reused machine does not count. |
| `dedicated` | A reused machine kept for agent work. You opt in. Its results weigh less: one bad commit can spoil later runs. Use it only where hardware forces it. |
| `none` | The endpoint makes no machine run code. It is wrong for a CI system. |

`personal` is refused.

**A `dedicated` runner** should meet these expectations:

- Job code cannot read or change the runner's own credential or the read key.
- The machine does agent work only, and its network reaches only what the work needs.
- Each job builds from a clean tree.

**The CI definition** should meet these:

- A value from an input cannot change what the job runs.
- It refuses a commit input that is not a full commit id.
- Every job ends by itself after a time limit.
- It holds no secrets. Signing stays in a separate environment.
- The request id can be read in the run list. The example reads it from the run's name.
- The result names the commit that was built and the digest of each artifact, also when the build
  fails. The example reads the commit from the name of a step: `result sha=<commit>
  artifact=<digest>`.

## Configure the endpoint

This is an excerpt of `workcell.yaml`, not a whole file. It also needs a sandbox (the default) and
`model_proxy.gateway`, which serves the routes. Each secret is a different file. The git secret
holds a pre-encoded Basic credential. The other two hold a token, sent as a Bearer token.

```yaml
workspace: /work/app            # a clone that holds the changes
secrets:
  forge-git-basic: { file: /run/secrets/forge-git-basic }
  forge-api-token: { file: /run/secrets/forge-api-token }
  build-start-token: { file: /run/secrets/build-start-token }
forge:
  git:
    port: 4101
    upstream: https://forge.example.com
    repository: acme/app
    secret: forge-git-basic
  api:
    port: 4102
    upstream: https://api.forge.example.com
    base_path: /repos/acme/app
    secret: forge-api-token
    operations:
      - { method: get, path: "/commits/{sha}", params: { sha: hex } }
endpoints:
  build:
    port: 4110
    upstream: https://api.forge.example.com
    base_path: /repos/acme/ci-definitions
    secret: build-start-token
    headers: [x-github-api-version]
    environment: { trust: disposable }
    operations:
      - { method: post, path: "/actions/workflows/build.yml/dispatches" }
      - { method: get,  path: "/actions/runs" }
      - { method: get,  path: "/actions/runs/{run}" }
      - { method: get,  path: "/actions/runs/{run}/jobs" }
      - { method: get,  path: "/actions/runs/{run}/artifacts" }
      - { method: post, path: "/actions/runs/{run}/cancel" }
```

List the start operation with a literal file name. List cancel, but not force-cancel, re-run,
delete, log or artifact download. The name `git-route.workcell.internal` must resolve to
`127.0.0.1` in the container.

## The example

The workflow is
[`ci-over-http.yaml`](../crates/workcell-engine/tests/fixtures/ci-over-http.yaml). Copy it and
change it.

| Step | What it does |
|---|---|
| `push` | Commits all changes and pushes them to `cell/<run id>`. Exports the commit id. |
| `on-forge` | Asks the forge for that commit. The run stops if the call fails. |
| `start` | Starts the CI run once. If that fails, looks for the run by the request id. |
| `watch` | Polls the status every 30 seconds. Cancels when the budget is nearly used up. |
| `jobs` | Reads the commit and the conclusion from the result step. |
| `artifacts` | Reads artifact names and digests. |
| `verdict` | Sets the output: `built`, `commit`, `run` and `artifacts`. |

The workspace must already be a clone that holds the changes. The workflow does not clone or edit.
The output of a run has four keys:

| Key | What it holds |
|---|---|
| `built` | True only for a success that names the pushed commit. |
| `commit` | The id of the pushed commit. |
| `run` | The id of the CI run. |
| `artifacts` | The name and digest of each artifact in the artifact list. It can be empty. |

They are returned only when the run completes. A failed run has no output. The sketch in
[ADR-0041](adr/0041-ci-over-http.md) sets only `built`; the other three keys are an addition of
this example.

Values to change for your system:

- The git route URL (port and repository), as in `forge.git`, and the branch.
- `ref: main`: the protected branch of the CI repository.
- The paths, the version header and the `build.yml` file name, in the workflow and the operation
  list alike.
- The input names `commit` and `request`, and the field names in the answers, such as
  `workflow_run_id`, `workflow_runs`, `display_title`, `status` and `conclusion`.
- The result step's name, and the poll numbers.

The list calls read one page of 20 entries. The digests come from the artifact list. The workflow
does not compare them with the digest in the step name.

## Start, poll, cancel and verdict

```mermaid
sequenceDiagram
    participant W as Workcell
    participant G as Gateway
    participant F as Forge
    participant C as CI system
    W->>G: 1. push the commit
    G->>F: with the git credential
    W->>G: 2. is the commit there?
    G->>F: with the forge API token
    W->>G: 3. start (commit, request id)
    G->>C: with the start credential
    opt start failed
        W->>G: 4. find the run by request id
        G->>C: list runs
    end
    loop 5. every 30 seconds until completed
        W->>G: get status
        G->>C: get status
        opt budget nearly used up
            W->>G: 6. cancel
            G->>C: cancel
        end
    end
    W->>G: 7. read jobs and artifacts
    G->>C: read jobs and artifacts
    Note over W: 8. set the output
```

*Figure: one CI run as the example drives it. Every call leaves Workcell through the gateway, which
adds the credential.*

1. A command step pushes the commit through the git route.
2. An HTTP step asks the forge whether the commit is there.
3. The start is sent once, with the commit and the Workcell run id as the request id.
4. Only if the start step failed, the workflow looks for the run in the run list.
5. The workflow waits, then reads the status, until it is `completed`.
6. On pass 118 of 121 (counted from 0), a run that is not completed gets a cancel.
7. The workflow reads the jobs and the artifacts.
8. A result that names another commit fails the run. Otherwise the output is set.

Renders: [ADR-0041](adr/0041-ci-over-http.md), sections 1, 4 and 5, and the example workflow.
Non-normative: the text is authoritative.

## Failure, time and restart

| Case | What happens |
|---|---|
| The build fails | The run completes with `built: false`. |
| The status gives an early 404 | The status call is retried, 5 times, 10 seconds apart. If all fail, the run fails with no cancel. |
| Start outcome unknown, one run found | The workflow goes on with that run. |
| Start outcome unknown, none or several found | The lookup is retried 5 times. Then the run fails. No second start is sent. Check the CI system. |
| Start answered with a 4xx | The lookup finds no run and the run fails. A new Workcell run is safe. |
| Start answered with a 5xx or a gateway error | The same, but a person checks the CI system first. The CI run may exist. |
| Poll budget used up | The workflow sends a cancel on pass 118, after about an hour (30-second waits plus request time). Two passes remain. |
| Still not completed after the last pass | The loop cap fails the run. Nothing can catch it. |
| The lookup's last list call itself failed | With `serve` the run stays failed. Check the CI system, then start a new Workcell run. |
| `on-forge` fails | The run fails before any CI run starts. |
| `jobs` or `artifacts` fails | With `serve` the run stays failed. Check the CI system, then start a new Workcell run. |
| Result names another commit | The run fails. |
| No result step, for example after a cancel | `built: false`. |
| `serve` stops or crashes while the start call is in flight | On resume the start is recorded as interrupted and not sent again. The lookup runs. |
| `serve` stops or crashes while polling | Nothing cancels the CI run. On resume the start is replayed, not sent. Polling goes on, and a running wait starts again in full. |

Nothing cancels a CI run when `serve` stops or crashes, when a step's own timeout ends the
workflow, or when the Workcell run is cancelled (no cancel API exists). The same holds when an
uncaught failure ends the watch part. The CI job's own time limit ends such a run.

`serve` resumes only interrupted runs, and `POST /v1/runs` with an existing id answers 409
`run_exists`. So a failed run cannot be run again. The engine itself can rerun a failed run without
a second start, but no API offers it. A new Workcell run has a new request id and starts a new CI
run.

The lookup finds CI runs by the run id, and the id is unique only within one event database. Never
reuse a run id against the same CI repository, or leave `run_id` out and get a generated one. The
run id is also part of the branch name, so an id that git refuses in a ref name makes the push fail.

A workflow that starts more than one CI run per Workcell run, such as a fix loop, must add the loop
index to the request id.

## Limits and what is not proven

- Only JSON comes back. Logs and artifact files stay in the CI system. A download answers with a
  redirect, and the HTTP step follows none.
- The 1 MiB response limit also applies to the forge's commit answer in `on-forge`. If a forge
  includes the diff there, a large commit could exceed it and fail the run before CI. This is not
  measured.
- Every value from the CI system is untrusted data and a claim. A stale result is caught. A lying
  environment is not.
- Behaviour of a real CI system is not measured. See
  [the list to measure](adr/0041-ci-over-http.md#to-measure-on-a-real-runner).
- The example ran in the [live bed](../scripts/live-e2e/README.md#the-twelve-checks) on 2026-12-29,
  through `serve`, the real gateway, sandbox, uids and push script, against a stub CI server with
  1 second waits. Not shown there: a real forge and the TLS hop to one, the cancel path, the lookup
  after a failed start and the scope of a real start token. A run against a real CI system is still
  to do ([slice 5](adr/0041-ci-over-http.md#slice-plan)).
