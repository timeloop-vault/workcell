# Reference workflow: plan to pull request

> **Status: target, partly built.** The workflow as a whole does not run today: the engine
> refuses the sketch below. Its data-flow parts (run input, expressions, step results) are built
> and described in [ADR-0025](adr/0025-run-input-step-results-and-expressions.md) (Accepted). The
> design behind the workflow is
> [ADR-0024](adr/0024-a-workcell-runs-one-task.md) (Accepted) and
> [Figure 11 in architecture.md](architecture.md#figure-11-one-cell-one-task-target).

## What this is

One cell runs one task. This file describes the reference task: take a short ask, plan it, get
the plan approved, implement it, test it, review it, and open a pull request that a human
merges. The launcher that starts the cell is generic (an IDE, a scheduler, a script). The
workflow file holds all the forge knowledge, so the engine stays generic. The file also lists
what the engine lacks today, step by step. A second reference workflow, the scheduled monitor, is
in [reference-workflow-monitor.md](reference-workflow-monitor.md).

## The pipeline

Steps marked `[added]` were not in the project owner's description of the flow. They were added
in this design. Unmarked steps were in the description.

| # | Step | Kind | Network profile | What it does |
|---|---|---|---|---|
| 0 | input | run input | none | Repository, base branch, the ask, test command `[added]`, `require_plan_approval` `[added]`, caps `max_test_loops`, `max_work_rounds`, `max_watch_rounds` `[added]`. |
| 1 | clone | command | forge-git | Clones the repository and creates branch `cell/<run id>`. |
| 2 | plan | agent `planner` | agent | Refines the ask and drafts the issue. May ask the human. |
| 3 | approve-plan `[added]` | human gate | none | Optional, switched by the run input `require_plan_approval` (on by default). The run waits (`input-required`) until the plan is approved. |
| 4 | create-issue `[added as its own step]` | HTTP | API route | The engine posts the drafted issue. |
| 5 | implement | agent `coder` | agent | Loops until done or needs input. One session is kept across loops. |
| 6 | commit | command | workspace | Hardened git, no network. |
| 7 | test | command | workspace | On failure the build loop runs implement again with the output. Capped `[cap added]`. |
| 8 | review | agent `reviewer` | agent | Read-only permissions, new session. Findings start the next work round. Capped. |
| 9 | push | command | forge-git | Pushes the cell branch. |
| 10 | open-pr | HTTP | API route | Opens the pull request as a draft `[draft added]`. |
| 11 | intent-check | agent `intent-checker` | agent | Read-only, new session. Compares the result with the original ask and writes comment text. |
| 12 | post-intent-comment `[split out]` | HTTP | API route | The agent has no token, so the engine posts the text. |
| 13 | watch `[added]` | loop of wait and HTTP | API route | Polls checks (`poll-checks`) and reviews (`poll-reviews`) and sets a `verdict`. Failure or comments start the next work round. Capped and bounded by a time limit. |
| 14 | mark-ready `[added]` | HTTP | API route | Draft becomes ready. The run completes. The result is the PR URL. |

When a cap is hit, the run pauses for a human instead of failing `[added]`. This is the target.
Today the engine fails the run with a "loop cap reached" error, because the `Waiting` state and
the approval API do not exist yet. The cell never merges the pull request.

```mermaid
flowchart TD
    clone["clone"] --> plan(["plan"])
    plan -->|needs input| ask((ask human))
    ask --> plan
    plan --> approve((approve plan, optional))
    approve --> issue{{"create issue"}}
    issue --> impl(["implement"])
    impl --> commit["commit"]
    commit --> test["test"]
    test -->|fail| impl
    test -->|fail and cap hit| tcap((tests cap, human decides))
    tcap -->|go ahead| impl
    test -->|pass| review(["review"])
    review -->|findings| impl
    review -->|clean| push["push"]
    push --> pr{{"open PR as draft"}}
    pr --> intent(["intent check"])
    intent --> comment{{"post intent comment"}}
    comment --> watch{{"watch checks"}}
    watch -->|failure or comments| impl
    watch -->|green| ready{{"mark ready"}}
    watch -->|rounds ran out or pending| cap((cap pause, human decides))
    cap -->|go ahead| ready
    ready --> done(["done"])

    classDef agent fill:#dbeafe,stroke:#1d4ed8,color:#111;
    classDef cmd fill:#f3f4f6,stroke:#4b5563,color:#111;
    classDef http fill:#dcfce7,stroke:#15803d,color:#111;
    classDef human fill:#fef3c7,stroke:#b45309,color:#111;
    class plan,impl,review,intent agent;
    class clone,commit,test,push cmd;
    class issue,pr,comment,watch,ready http;
    class ask,approve,cap,tcap human;
```

Figure: the step loop. Rounded boxes are agent steps (blue), plain boxes are command steps
(grey), hexagons are HTTP steps (green), circles are human pauses (amber). Renders the pipeline
table above, which is authoritative. Every loop has a cap; when a cap is hit the run pauses
for a human (target; today the run fails, see below).

## The workflow sketch

The sketch uses Serverless Workflow DSL 1.0 syntax and its data model exactly, as decided in
[ADR-0025](adr/0025-run-input-step-results-and-expressions.md). Only part of it runs today. The
parser accepts `document`, `do`, `call: agent-session`, `with` and `then: exit` or `then: end`,
and the engine runs them. It also accepts, and the engine evaluates, `${ }` jq expressions in
`with.prompt` and `with.cwd`, and `input.from`, `output.as` and `export.as` at workflow level
and on agent steps. An agent step takes `result: json`. A string is an expression only when the
whole string is `${ ... }`; text with values uses jq interpolation. The parser also accepts
`switch`, `for`, `wait`, `listen`, `try` and a task-level `if`, `set` and the `session` field. The
engine now also runs the task `if` (boolean only), `switch` with `when` and `then`, the `set`
task and a `then` that names a later task, and it records tasks that do not run as `skipped`
([ADR-0027](adr/0027-conditional-control-flow.md), Accepted). A `then` to an earlier task is
refused. It also runs `for` with `while`, `try` with `catch` and `retry`, `wait`, and data-flow
keys on `do`, `for` and `try`
([ADR-0028](adr/0028-loops-error-handling-and-waits.md), Accepted). It also runs command steps,
`run: shell`, with an optional `timeout` and `metadata` (`nonZeroExit`); see
[Figure 14 in architecture.md](architecture.md#figure-14-a-command-step-next-to-an-agent-step).
`while` is a sibling key of
`for` on the task. Each loop pass and each retry attempt has its own step path. The list in
`for.in` is the loop cap: when it runs out while `while` is still true, the run fails with a
"loop cap reached" error, and no `try` catches it. The engine still refuses `listen`, `fork` and
the `session` field at run start, and data-flow keys on `switch` tasks. The parser refuses the
catch filters (`errors`, `as`, `when`, `exceptWhen`), retry `backoff`, `jitter`, `when` and
`exceptWhen`, `limit.attempt.duration` and a retry `count` of 0. A `wait` and a retry delay
restart in full after a restart of `serve`, until durable waits (N11). A rerun skips a retry
delay when the next attempt already has events. The parser rejects top-level
`input.schema` and `timeout`, `call: http`, and `timeout` and `metadata` on any task but `run`. The
spelling of everything that does not run today is illustrative. The `profile` field on command
steps is a proposal for N5; it would sit in `metadata`, and the parser refuses it today. The human
pauses are shown as `listen`; the final form depends on the A2A work.

The sketch assumes `workspace: /work` in the engine config. The repository is in `/work/repo`, a
subdirectory that the clone step creates, so agent steps use `cwd: /work/repo`. A command step
starts in the workspace and changes into `repo` itself. Its `command` is a literal script, so
`command: ${ $workflow.input.test_command }` is refused. Run values go in `environment` or
`arguments`. The `test` step passes the value in `environment` and runs it with an explicit
`eval`. It sets `nonZeroExit: result`, because the loop reads the exit code.

The run input is read as `$workflow.input.<field>` and the run id is `$workflow.id`. There are
no results by step name. A step whose result is read later puts it into `$context` with
`export.as`, and later steps read `$context.<name>`. JSON Schema validation does not apply
`default` values, and `input.schema` is refused today, so the sketch keeps the schema as the
target but reads optional inputs with a jq default, such as `$workflow.input.max_work_rounds // 5`.
For a boolean the default is written `!= false`, because jq's `//` treats `false` as missing.

The flow has one outer loop, `work-loop`, with two inner loops. `build-loop` runs implement,
commit and test. `watch-loop` polls checks and reviews. Each loop stops early through its `while`
condition: `build-loop` when the tests pass, `watch-loop` when the verdict is no longer
`pending`, `work-loop` when the verdict is `green` or `pending`. `then: exit` ends the current
round: inside a `for`, it ends the task list for this item and the loop goes on to its next item.
No task jumps to a named task, so the counters are never restarted and the caps bite.

The value `$context.verdict` is `green`, `needs-work` or `pending`. `start-watch` sets it to
`pending` before each watch. The `judge` task sets it after each poll: `green` when checks pass
and no review comment is open, `needs-work` on a failed check or an open comment, else
`pending`. `judge` also sets `$context.feedback`, which the coder's prompt carries. A review
finding, a failed test cap or a `needs-work` verdict sends the flow to the next round of
`work-loop`. A `pending` verdict means the watch ran out of polls.

Two pauses guard the caps. This is the target design. Today a loop whose list runs out while
its `while` is still true fails the run, so `tests-cap` and `cap-pause` are never reached in that
case. The pauses need the `Waiting` state and the approval API. `tests-cap` runs when the last
test still failed. `cap-pause` runs when `work-loop` ended without a `green` verdict: the rounds
ran out, or checks were still pending when the watch ran out. A human decides at each. The answer
`abort` ends the run, and `mark-ready` is not reached. Any other answer is a go-ahead: after
`tests-cap` the next round starts and the coder's prompt carries the answer, and after
`cap-pause` the pull request is marked ready. If no pull request exists at `cap-pause`, because
the tests or the review never came clean, the run ends there whatever the answer is. Each round
begins with `start-round`, which clears the last round's test and review results so that
`build-loop` runs again. The pause `approve-plan` is optional: the run input
`require_plan_approval` switches it, on by default.

`push` runs every round, but `open-pr`, `intent-check` and `post-intent-comment` carry an `if`
guard that is true only the first time, so the run opens one pull request and posts one comment.
`timeout` at the top bounds the whole cell. The review step replies `FINDINGS` or `CLEAN`; the
`after-review` switch tests the reply text with `contains`, because the expression subset has no
regex functions. The run result is the pull request URL, set by the workflow `output.as`.

The step-result names (`plan`, `review`, `intent`) follow the decided data model (N4, done; see
[ADR-0025](adr/0025-run-input-step-results-and-expressions.md)). A command step's result is
`code`, `stdout`, `stderr`, `stdoutTruncated` and `stderrTruncated` (N1, done). Everything that
depends on the HTTP step (N2) stays illustrative, such as response bodies like `pr.number`.

```yaml
# Target sketch. The engine refuses this file today. The loops, `wait` and `then: exit` run;
# command steps run too, but with no network, so `clone` and `push` cannot work yet (N5).
# The human pauses (`listen`), the HTTP steps, `session` and `metadata.profile` do not run.
document:
  dsl: 1.0.0
  namespace: example
  name: plan-to-pull-request
  version: 0.1.0
timeout:
  after: PT24H                      # bounds the whole cell, not one step
input:
  schema:                           # target; refused today. Defaults are read in expressions below
    document:
      type: object
      required: [repository, base, ask, test_command]
      properties:
        repository: { type: string }   # example-org/example-repo
        base: { type: string }         # main
        ask: { type: string }
        test_command: { type: string } # for example: cargo test
        require_plan_approval: { type: boolean, default: true }
        max_test_loops: { type: integer, default: 5 }
        max_work_rounds: { type: integer, default: 5 }
        max_watch_rounds: { type: integer, default: 6 }
do:
  - clone:                        # not possible yet: no network for a command step (N5)
      run:
        shell:
          command: git clone "$URL" repo && git -C repo checkout -b "$BRANCH"
          environment:
            URL: '${ "http://127.0.0.1:4101/\($workflow.input.repository)" }'
            BRANCH: '${ "cell/\($workflow.id)" }'
      metadata:
        profile: forge-git        # proposed field (N5), refused today
  - plan:
      call: agent-session:1.0.0@default
      with:
        agent: planner
        prompt: '${ "Refine this ask and draft an issue title and body: \($workflow.input.ask)" }'
        cwd: /work/repo
        session: planner
        permissions: { edit: deny }
        result: json              # adds the parsed reply as `json` to the step result
      export:
        as: '${ $context + { plan: .json } }'   # later steps read $context.plan
  - approve-plan:
      if: '${ $workflow.input.require_plan_approval != false }'   # optional gate, on by default
      listen:                     # run waits (Waiting / input-required)
        to:
          one:
            with:
              type: example.com.plan-approved
  # No token appears anywhere below. The engine calls the API route on loopback;
  # the gateway injects the credential. No sandbox can reach this port.
  - create-issue:
      call: http
      with:
        method: post
        endpoint: '${ "http://127.0.0.1:4100/repos/\($workflow.input.repository)/issues" }'
        body: '${ $context.plan.issue }'
  - work-loop:
      for:
        each: round
        in: '${ [range($workflow.input.max_work_rounds // 5)] }'
      while: '${ $context.verdict == null or $context.verdict == "needs-work" }'
      do:
        - start-round:
            set:                          # forget the last round's results
              test: null
              review: null
            export:
              as: '${ $context + . }'
        - build-loop:
            for:
              each: attempt
              in: '${ [range($workflow.input.max_test_loops // 5)] }'
            # stops when tests pass
            while: '${ $context.test == null or $context.test.code != 0 }'
            do:
              - implement:
                  call: agent-session:1.0.0@default
                  with:
                    agent: coder
                    # The prompt carries the last test output, review findings and
                    # CI or review feedback from earlier rounds.
                    prompt: >-
                      ${ "Implement the approved plan. Last test output: \($context.test_output // "none").
                      Review findings: \($context.review.text // "none").
                      CI and review feedback: \($context.feedback // "none").
                      Human answer: \($context.decision // "none")" }
                    cwd: /work/repo
                    session: coder      # kept across loops
              - commit:
                  run:
                    shell:
                      # prints the new commit id; the export keeps it as `head`
                      command: cd repo && git commit -q -a -m "cell change" && git rev-parse HEAD
                      environment:      # no user or system git config, so name the author here
                        GIT_AUTHOR_NAME: cell
                        GIT_AUTHOR_EMAIL: cell@example.com
                        GIT_COMMITTER_NAME: cell
                        GIT_COMMITTER_EMAIL: cell@example.com
                  export:
                    as: '${ $context + { head: (.stdout | rtrimstr("\n")) } }'
              - test:
                  run:
                    shell:
                      command: cd repo && eval "$TEST_COMMAND"
                      environment:
                        TEST_COMMAND: '${ $workflow.input.test_command }'
                  metadata: { nonZeroExit: result }   # the loop reads the exit code
                  export:
                    as: '${ $context + { test: ., test_output: .stdout } }'
        - tests-cap:
            # target: reached with a failing test, the cap ran out. Today the run fails at the loop
            if: '${ $context.test.code != 0 }'
            listen:                       # a human decides
              to:
                one:
                  with:
                    type: example.com.cap-decision
            export:
              as: '${ $context + { decision: .answer } }'
        - after-tests-cap:
            if: '${ $context.test.code != 0 }'  # only after the pause above
            switch:
              - abort:
                  when: '${ $context.decision == "abort" }'
                  then: end
              - default:
                  then: exit              # next work round; the coder gets the human's answer
        - review:
            call: agent-session:1.0.0@default
            with:
              agent: reviewer
              prompt: "Review the diff against the plan. Reply FINDINGS or CLEAN."
              cwd: /work/repo
              permissions: { edit: deny, execute: deny }
            export:
              as: '${ $context + { review: . } }'   # $context.review.text is the reply
        - after-review:
            switch:
              - findings:
                  when: '${ $context.review.text | contains("CLEAN") | not }'
                  then: exit              # ends this round; next work round
        - push:                                     # not possible yet: no network (N5)
            run:
              shell:
                command: git -C repo push "$URL" "HEAD:$BRANCH"
                environment:
                  URL: '${ "http://127.0.0.1:4101/\($workflow.input.repository)" }'
                  BRANCH: '${ "cell/\($workflow.id)" }'
            metadata: { profile: forge-git }        # proposed field (N5), refused today
        - open-pr:
            if: '${ $context.pr == null }'          # only the first time
            call: http
            with:
              method: post
              endpoint: '${ "http://127.0.0.1:4100/repos/\($workflow.input.repository)/pulls" }'
              body:
                title: '${ $context.plan.title }'
                head: '${ "cell/\($workflow.id)" }'
                base: '${ $workflow.input.base }'
                draft: true
            export:
              as: '${ $context + { pr: . } }'       # the response body
        - intent-check:
            if: '${ $context.intent == null }'      # first publication only
            call: agent-session:1.0.0@default
            with:
              agent: intent-checker
              prompt: '${ "Compare the change with the original ask and write a short comment: \($workflow.input.ask)" }'
              cwd: /work/repo
              permissions: { edit: deny, execute: deny }
            export:
              as: '${ $context + { intent: . } }'   # $context.intent.text is the comment text
        - post-intent-comment:
            if: '${ $context.intent_comment == null }'   # first publication only
            call: http
            with:
              method: post
              endpoint: '${ "http://127.0.0.1:4100/repos/\($workflow.input.repository)/issues/\($context.pr.number)/comments" }'
              body:
                body: '${ $context.intent.text }'
            export:
              as: '${ $context + { intent_comment: . } }'
        - start-watch:
            set:
              verdict: pending
            export:
              as: '${ $context + . }'
        - watch-loop:
            for:
              each: poll
              in: '${ [range($workflow.input.max_watch_rounds // 6)] }'
            while: '${ $context.verdict == "pending" }'   # stops on green or needs-work
            do:
              - pause:
                  wait: PT5M
              - poll-checks:
                  call: http
                  with:
                    method: get
                    endpoint: '${ "http://127.0.0.1:4100/repos/\($workflow.input.repository)/commits/\($context.head)/check-runs" }'
                  export:
                    as: '${ $context + { checks: . } }'
              - poll-reviews:
                  call: http
                  with:
                    method: get
                    endpoint: '${ "http://127.0.0.1:4100/repos/\($workflow.input.repository)/pulls/\($context.pr.number)/reviews" }'
                  export:
                    as: '${ $context + { reviews: . } }'
              - judge:
                  set:
                    verdict: '${ if $context.checks.allPassed and $context.reviews.open == 0 then "green" elif $context.checks.anyFailed or $context.reviews.open > 0 then "needs-work" else "pending" end }'
                    # what the coder reads next round as CI and review feedback
                    feedback: '${ [$context.checks, $context.reviews] | tojson }'
                  export:
                    as: '${ $context + . }'
  - cap-pause:
      # target: work rounds ran out, or checks were still pending when the watch ran out: a human
      # decides. Today the run fails at the loop, so this task is not reached in that case.
      if: '${ $context.verdict != "green" }'
      listen:
        to:
          one:
            with:
              type: example.com.cap-decision
      export:
        as: '${ $context + { decision: .answer } }'
  - after-cap-pause:
      if: '${ $context.verdict != "green" }'  # only after the pause above
      switch:
        - abort:
            when: '${ $context.decision == "abort" }'
            then: end
        - no-pull-request:          # nothing was pushed, so there is nothing to mark ready
            when: '${ $context.pr == null }'
            then: end
  - mark-ready:
      call: http
      with:
        method: patch
        endpoint: '${ "http://127.0.0.1:4100/repos/\($workflow.input.repository)/pulls/\($context.pr.number)" }'
        body:
          draft: false
output:
  as: '${ $context.pr.html_url }'   # the run result is the pull request URL
```

## Network profiles

Three profiles are set per step kind through the srt allow-list. This is the target (N5). Today
all command steps share one list, `command_allowed_domains`, empty by default. Loopback is not
reachable, and `metadata.profile` is refused.

| Profile | Used by | Reaches |
|---|---|---|
| agent | every agent step | the model listener; controlled egress when built |
| workspace | commit, test | no forge route; controlled egress for dependencies when built |
| forge-git | clone, push | the git route only |

The API route is on no sandbox's allow-list. Only the engine process calls it. That closes the
confused deputy for sandboxed steps: an agent step cannot reach a route that injects the forge
token. Two residual risks remain. First, the push step runs git over a `.git` that an agent could
influence; the bound is the token's scope and branch protection on the forge. Second, the forge
routes are unauthenticated loopback listeners, so any process in the container that runs outside
srt can reach them. The design relies on every agent step and every command step running under
srt. The result "every other loopback port is refused" was measured for the model-listener setup
in [ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md) only. The per-profile allow-lists
are not measured yet; that belongs to the roadmap item "Forge routes and per-step network
profiles". See [ADR-0003](adr/0003-no-secrets-in-the-sandbox.md).

## Gap analysis

"Today" is what the code does now. The last column names the roadmap items by a short name and
a tag, N1 to N11. The full titles are in the table after this one. The tags are used only here
and in ADR-0024; the roadmap shows each tag beside its title.

| Step | What the engine can do today | What is missing | Roadmap item |
|---|---|---|---|
| input | `POST /v1/runs` takes `input` (any JSON). Steps read it as `$workflow.input`, through `input.from` and expressions. | `input.schema` validation and early rejection of a bad input; today a bad input fails the first step that reads it. | run input and step results (N4, done), data flow and the expression language (done); JSON Schema validation |
| clone | Not possible through the forge git route: a command step cannot reach loopback. A public repository could be cloned over HTTPS from a host in `command_allowed_domains` (not run live). The workspace is created by the engine. | A git route that a command step can reach, the forge-git profile; `.git` protection against agent steps. | forge routes and profiles (N5); command step (N1, done), git-route spike (N6, done), workspace and git hardening (N10, partly done) |
| plan | Runs as an agent step with `agent`, `prompt`, `cwd`, `permissions`. `result: json` gives a structured result, and `export.as` puts it into `$context`. The `session` field is refused (`SessionUnsupported`). | Session meaning, a way to ask the human. | The `session` step field, A2A server (N7); run input and step results (N4, done) |
| approve-plan | `listen` parses but is refused (`NotExecutableYet`). Outcomes are `Completed` and `Failed` only. | The `Waiting` outcome, an approval path, a restart-safe wait. | Approval API and the `Waiting` outcome, control flow (N3), A2A server (N7), durable waits (N11) |
| create-issue | `call` other than agent-session is rejected. | An HTTP step, an API route with injected Bearer auth. | HTTP step (N2), forge routes and profiles (N5) |
| implement | Runs as an agent step. Data from earlier steps reaches the prompt through `$context` and `$workflow.input`. `if` gates it, and `for` with `while` loops it; each pass has its own step path. | A kept session, "needs input" versus "done", a pause for a human at the cap (today the run fails). | the `session` step field, approval API and the `Waiting` outcome; control flow (N3, done); run input and step results (N4, done) |
| commit | Runs as a command step, hooks off. A commit with nothing to commit, such as after an agent committed itself, exits non-zero and fails the step. | `.git/config` and `.git/hooks` unwritable for agent steps. | command step (N1, done), workspace and git hardening (N10, partly done) |
| test | Runs as a command step with `nonZeroExit: result`; `if` and the `for` loop read `code`. No network unless `command_allowed_domains` lists the hosts, such as a package registry. | A pause for a human at the cap; a network list per step. | forge routes and profiles (N5), approval API and the `Waiting` outcome; command step (N1, done), control flow (N3, done), run input and step results (N4, done) |
| review | Read-only `permissions` work (they may only narrow). Sessions are not reused. The reply text is the step result; `export.as` keeps it in `$context`. A `switch` can branch on the result, and `then: exit` ends a loop pass (N3, done). | Nothing for the control flow. | control flow (N3, done); run input and step results (N4, done) |
| push | Not possible: a command step cannot reach the git route on loopback, and has no credential of its own. | A network on the forge-git profile and a git route. The git-route spike showed the route works; config generation is N5. | forge routes and profiles (N5); command step (N1, done), git-route spike (N6, done) |
| open-pr | Nothing. The result path exists (`output`, `export`, `$context`), but no HTTP step produces a result. | An HTTP step, an API route. | HTTP step (N2), forge routes and profiles (N5); run input and step results (N4, done) |
| intent-check | Runs as an agent step with read-only permissions. The ask is passed in as `$workflow.input.ask`, and the comment text is the step result (`.text`). | Nothing for the data flow. | run input and step results (N4, done) |
| post-intent-comment | Nothing. An earlier step's text can be read from `$context`, but there is no HTTP step to send it. | An HTTP step. | HTTP step (N2); run input and step results (N4, done) |
| watch | `wait`, `for` with `while`, `try`, `switch`, `if`, `set` and `then: exit/end` run. A loop that hits its cap fails the run. | A top-level `timeout`, a wait that survives a restart of serve (a wait restarts in full today), a pause for a human at the cap. | control flow (N3, done), durable waits (N11) |
| mark-ready | Nothing. The run result can be set with the workflow `output.as`, but there is no HTTP step. | An HTTP step. | HTTP step (N2); run input and step results (N4, done) |
| run as a whole | Many concurrent runs per serve. No cancel, no event stream. One bearer token (ADR-0032, Accepted), plain HTTP, loopback by default. | Cell end-of-life, a stream for launchers, a cancel path, TLS beyond loopback. | event stream (N8), one run per cell (N9), cancel API and `session/cancel`, TLS in front |

### New roadmap items

| Tag | Title (as in the roadmap) |
|---|---|
| N1 | Command step (`run: shell`) in a secret-free sandbox (done; no network by default) |
| N2 | HTTP step (`call: http`) through a gateway route |
| N3 | Control flow: execute `switch`, `for`, `if`, `then: <task>`, `wait`, `try`, with loop caps (done: `if`, `switch`, `then`, `set`, `for` with `while`, `try` with `retry`, `wait`, container data flow; see ADR-0028, Accepted) |
| N4 | Run input and structured step results (done) |
| N5 | Forge routes and per-step network profiles |
| N6 | Spike: git smart HTTP through agentgateway with injected auth (done: spikes/git-route/) |
| N7 | A2A server on the control plane |
| N8 | Event stream on the control plane |
| N9 | One run per cell |
| N10 | Workspace provisioning and git hardening (partly done: the workspace) |
| N11 | Durable waits |

### Existing roadmap items this workflow depends on

- Approval API and the `Waiting` outcome.
- The `session` step field: what it means.
- Data flow between steps and the expression language (done,
  [ADR-0025](adr/0025-run-input-step-results-and-expressions.md)).
- Cancel API and `session/cancel`.
- A time limit for ACP `initialize`.
- Clean-up of failed sessions' directories.
- TLS in front of the REST API, before a launcher on another host can use it. The bearer token
  exists ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted).
- Restrict the pod's egress (edge-egress), for the workspace and agent profiles.

### Suggested order

This is a suggestion, not a decision. Run input and structured step results (N4) are done.
The command step (N1), the workspace (part of N10) and control flow (N3) are done too, and give
commit and test loops with no forge. The git-route spike (N6) is done. Forge routes and per-step network
profiles (N5) then give clone and push, and the HTTP step (N2) the pull request. Then the
`Waiting` outcome and
the A2A server (N7) put the human in the
loop. The event stream (N8), one run per cell (N9) and durable waits (N11) follow.

## Not verified

- The A2A task state after a human reply (presumed `WORKING`; the spec text was not checked).
- The agentgateway default request timeout (none) and the 2 MiB `maxBufferSize` (buffering paths
  only). Both come from the v1.8.1 schema and source, not from a measurement. The git-route spike
  measured the rest: GitHub rejects `Bearer` with 401 on git endpoints and accepts Basic, and
  request bodies stream (`spikes/git-route/`).
- The fine-grained token permission name for reading checks (written from memory).
