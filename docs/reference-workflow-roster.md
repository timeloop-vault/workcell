# Reference workflow: a coding-agent roster

> **Status: proposal, never run live.** Stage A below uses only what is built today. Its YAML is
> parsed and statically checked by a test in this repository. The engine's start checks accept it
> with the config shown here, and a dry run with stub agents took every main path (see
> [How Stage A was checked](#how-stage-a-was-checked)). No real agent, sandbox or forge has run
> it. Stages B and C are targets. This file decides nothing; the decisions are in the ADRs it
> links.

## What this is

A variant of [plan to pull request](reference-workflow.md): the same kind of task, done by an
existing set of agent roles.

Such a roster often runs as one long-lived orchestrator agent. It starts subagents and follows a
procedure that is written in its prompt. Here the engine owns that procedure, and agents only do
the work that needs judgment. The scenario tests two things:

- Can a workflow replace the orchestrator's procedure: the order, the retries and the limits?
- Can a run work for a long time alone? The human gives input at the start and reads the result
  at the end.

## From roster to workflow

| In the roster | In Workcell | Today |
|---|---|---|
| Planning agent above several tasks | Outside the cell. An open question in [ADR-0024](adr/0024-a-workcell-runs-one-task.md) | target |
| Design settled with the human | The run input. Later a `plan` step with approval | run input built; approval is a target |
| The orchestrator's procedure | The workflow: `for` with a cap, `if`, `try` ([ADR-0027](adr/0027-conditional-control-flow.md), [ADR-0028](adr/0028-loops-error-handling-and-waits.md)) | built |
| Coder | Agent step `coder` | built |
| Reviewer | Agent step `reviewer`, always a new session | built |
| Checker: "asked versus done" | Agent step, in the place of `intent-check` | can run today; left for Stage B |
| Agents that run git or the tests | Command steps ([ADR-0034](adr/0034-command-step.md)) | built |
| A hook that blocks commands per role | The sandbox, step profiles and the permission ceiling ([ADR-0013](adr/0013-harness-permission-policy.md), [ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md)) | built |
| A question to the human | `Waiting`, shown as `input-required` | target; Stage A ends the run instead |

The roster supplies a cell version of each role: the role's instructions without mail, memory,
commit or orchestration duties, ending with the result contract.

## The result contract

Each agent turn ends with one fenced JSON block, and the step sets `result: json`
([ADR-0025](adr/0025-run-input-step-results-and-expressions.md)). The workflow branches on it. The
agent never decides what runs next.

The `coder` returns:

| Field | Content |
|---|---|
| `status` | `done`, `needs_input`, `out_of_scope` or `failed` |
| `summary` | What changed, in a few lines |
| `decisions` | List of `{choice, alternative, undo}` |
| `questions` | List of `{question, options, recommended}` |
| `proposed_issues` | List of `{title, why}` |

- Small choices go in `decisions`. They are already made; they are not open questions.
- `needs_input` is only for a security boundary, a change of scope or design, missing access, or
  an action that cannot be undone. The agent first finishes all work that does not depend on it.
- A problem outside the scope goes in `proposed_issues`, never in the code.

The `reviewer` returns `verdict` (`clean` or `findings`) and `findings`, a list of
`{where, problem}`.

**A reply that breaks the contract.** There are two cases. A reply that is not JSON fails the agent
step, so no later branch ever sees it. A reply that is JSON with an unknown `status` or a wrong
shape passes, because the engine checks no schema. Stage A handles both in one place: a `set` step
after the agent raises an error for a bad shape, and a `try` around both steps catches either
failure. For the coder, the next pass gets the reason, on top of the earlier feedback, and the file
changes are kept. The bad reply itself is lost, because `$error` holds only the reason. So the
feedback asks for its decisions again. The `try` also catches a coder step that fails for another
reason, such as an unreachable model. If that lasts, the run ends with the outcome `error`.

## Stage A: a small trial

```mermaid
flowchart TD
    input["1. run input"] --> clone["2. clone the start branch"]
    clone --> coder(["3. coder"])
    coder --> commit["4. commit"]
    commit -->|done| test["5. test"]
    test -->|pass| diff["6. diff"]
    diff --> review(["7. reviewer"])
    commit --> decide{"8. end of pass"}
    test -->|fail| decide
    review --> decide
    decide -->|"work left, passes left"| coder
    decide -->|"done, stopped or cap reached"| push["9. push the cell branch"]
    push --> human(("10. human reads the result"))
    human -.->|"new run with answers and start branch"| input

    classDef agent fill:#dbeafe,stroke:#1d4ed8,color:#111;
    classDef cmd fill:#f3f4f6,stroke:#4b5563,color:#111;
    classDef human fill:#fef3c7,stroke:#b45309,color:#111;
    class coder,review agent;
    class input,clone,commit,test,diff,decide,push cmd;
    class human human;
```

Figure: one Stage A run. Rounded boxes are agent steps (blue). Grey boxes are steps without an
agent. The circle is the human (amber). It renders the steps below and the YAML after them. The
text and the YAML are authoritative.

1. The run input names the repository, the base branch, the ask with its settled design and scope,
   and the test command. All are required. `max_passes` is optional (default 5).
2. `clone` checks out a new branch `cell/<run id>` from `start_branch`, or from the base.
3. `coder` gets the ask, the decisions so far and the feedback on the last pass. It does not
   commit.
4. `commit` runs on every pass, whatever the status. It includes new files, and accepts a pass
   that changed nothing.
5. `test` runs only for `done`. A failing or hanging test is feedback, not a failed run.
6. `diff` compares the branch with the base.
7. `reviewer` runs only when the tests pass, on the whole change, in a new session.
8. `end-pass` sets `outcome`. It is the only place that decides whether the loop goes on.
9. `push` runs for every outcome, so unfinished work is kept.
10. The human reads the result and opens the pull request, or starts a new run.

The `outcome` in the run result is one of:

| `outcome` | Meaning | What the human does |
|---|---|---|
| `done` | Tests pass and the review is clean | Reviews the branch, opens the pull request |
| `needs_input` | The coder stopped with questions | Starts a new run with `answers` |
| `out_of_scope`, `failed` | The coder stopped for another reason | Reads `summary`, changes the ask |
| `cap_reached` | The passes ran out with work left | Reads `feedback`, continues or stops |
| `error` | A step failed for good, such as two unusable reviews, or an unusable coder reply in the last pass | Reads `detail` |

There is no `outcome` when the run itself fails: a missing input field, a failed `clone` (such as a
wrong base branch) or a push that failed three times.

To continue, the new run takes the pushed branch as `start_branch`, the old result's `decisions` and
`feedback`, and the `answers`. It pushes to a branch of its own.

```json
{ "repository": "example-org/example-repo", "base": "main",
  "ask": "Add a --quiet flag. Settled design: ... Scope: only the CLI.",
  "test_command": "cargo test", "max_passes": 5,
  "start_branch": "cell/run-1", "feedback": "none", "answers": "Use a flag, no environment variable.",
  "decisions": [{ "choice": "...", "alternative": "...", "undo": "..." }] }
```

### The config

The parts of `workcell.yaml` that matter here. `workspace: /work` fits the `cwd` in the workflow.

```yaml
agents:
  coder:
    permissions:
      { read: allow, search: allow, think: allow, edit: allow, delete: allow, move: allow,
        execute: allow, fetch: deny }
  reviewer:
    permissions:
      { read: allow, search: allow, think: allow, edit: deny, delete: deny, move: deny,
        execute: deny, fetch: deny }
workspace: /work
forge:
  git:
    port: 4101
    upstream: https://forge.example.com
    repository: example-org/example-repo    # must be the run input `repository`
    secret: forge-basic
```

The reviewer is denied `execute` as well as `edit`, because an allowed shell command can write
files (ADR-0013). So it cannot run `git diff`, and a command step makes the diff for it.

### The workflow

```yaml
document:
  dsl: 1.0.0
  namespace: example
  name: roster-stage-a
  version: 0.1.0
do:
  - start:
      set:
        outcome: working
        max_passes: '${ [$workflow.input.max_passes // 5, 1] | max }'
        ask: '${ $workflow.input.ask // error("ask is required") }'
        base: '${ $workflow.input.base // error("base is required") }'
        test_command: '${ $workflow.input.test_command // error("test_command is required") }'
        decisions: '${ $workflow.input.decisions // [] }'   # from an earlier run
        proposed_issues: []
        feedback: '${ $workflow.input.feedback // "none" }'
        # Role instructions live here until the config has instruction files.
        coder_rules: |
          You are the coder. Implement the ask in this repository, within its scope.
          Do not commit; a later step does. Do not run git commands that change the repository.
          A small choice is yours to make: make it and list it in `decisions`.
          Use `needs_input` only for a security boundary, a change of scope or design, missing
          access, or an action that cannot be undone. First finish all work that does not depend
          on the answer.
          Never fix a problem outside the scope: list it in `proposed_issues`.
          End with one fenced json block and nothing after it. List only new entries:
          {"status": "done | needs_input | out_of_scope | failed", "summary": "...",
           "decisions": [{"choice": "...", "alternative": "...", "undo": "..."}],
           "questions": [{"question": "...", "options": ["..."], "recommended": "..."}],
           "proposed_issues": [{"title": "...", "why": "..."}]}
        reviewer_rules: |
          You are the reviewer. Compare the change with the ask. Look for bugs, missed cases and
          work outside the scope. You can read files, but not edit them or run commands.
          End with one fenced json block and nothing after it:
          {"verdict": "clean | findings", "findings": [{"where": "path:line", "problem": "..."}]}
      export:
        as: '${ $context + . }'
  - clone:                              # safe to run twice, as every command step must be
      run:
        shell:
          command: |
            rm -rf repo && git clone -q "$URL" repo &&
            git -C repo checkout -q -b "$BRANCH" "origin/$START"
          environment:
            URL: '${ "http://git-route.workcell.internal:4101/\($workflow.input.repository).git" }'
            BRANCH: '${ "cell/\($workflow.id)" }'
            START: '${ $workflow.input.start_branch // $context.base }'
      metadata: { profile: forge-git }
  - work:
      try:
        - passes:
            for:
              each: pass
              in: '${ [range($context.max_passes)] }'
            while: '${ $context.outcome == "working" }'
            do:
              - start-pass:
                  set: { reply: null, test: null, diff: null, review: null }
                  export:
                    as: '${ $context + . }'
              - code:
                  try:
                    - coder:
                        call: agent-session:1.0.0@default
                        with:
                          agent: coder
                          cwd: /work/repo
                          result: json
                          prompt: >-
                            ${ "\($context.coder_rules)\n# Ask\n\($context.ask)
                            \n\n# Answers to earlier questions\n\($workflow.input.answers // "none")
                            \n\n# Decisions already made\n\($context.decisions | tojson)
                            \n\n# Issues already proposed\n\($context.proposed_issues | tojson)
                            \n\n# Feedback on the last pass\n\($context.feedback)" }
                    - read-reply:       # the engine checks no schema, so this step does
                        set:
                          reply: >-
                            ${ .json
                            | if type != "object" then error("the reply is not a JSON object") else . end
                            | .status as $s
                            | if any("done", "needs_input", "out_of_scope", "failed"; . == $s)
                              then . else error("the reply has an unknown status") end
                            | if all(.decisions, .questions, .proposed_issues; . == null or type == "array")
                              then . else error("a list in the reply is not a list") end }
                        export:
                          as: >-
                            ${ $context + . + {
                              decisions: ($context.decisions + (.reply.decisions // [])),
                              proposed_issues: ($context.proposed_issues + (.reply.proposed_issues // [])) } }
                  catch:
                    do:
                      - bad-reply:      # the next pass gets the reason as feedback
                          set:
                            reply: { status: unusable, detail: '${ $error.detail }' }
                          export:
                            as: '${ $context + . }'
              - commit:                 # every pass, whatever the status
                  run:
                    shell:
                      command: |
                        cd repo && git add -A &&
                        { git diff --cached --quiet || git commit -q -m "$MESSAGE"; } &&
                        git rev-parse HEAD
                      environment:
                        MESSAGE: '${ "Cell pass \($pass + 1)" }'
                        GIT_AUTHOR_NAME: cell
                        GIT_AUTHOR_EMAIL: cell@example.com
                        GIT_COMMITTER_NAME: cell
                        GIT_COMMITTER_EMAIL: cell@example.com
                  export:
                    as: '${ $context + { head: (.stdout | rtrimstr("\n")) } }'
              - check:
                  if: '${ $context.reply.status == "done" }'
                  try:
                    - test:
                        run:
                          shell:
                            command: cd repo && eval "$TEST_COMMAND"
                            environment:
                              TEST_COMMAND: '${ $context.test_command }'
                        timeout: { after: PT20M }
                        metadata: { nonZeroExit: result }
                  catch:
                    do:
                      - test-stopped:   # a hanging test is feedback too
                          set: { code: -1, stdout: '', stderr: '${ $error.detail }' }
                  export:
                    as: '${ $context + { test: . } }'
              - diff:                   # the file list comes last, so a cut keeps it
                  if: '${ $context.test.code == 0 }'
                  run:
                    shell:
                      command: |
                        cd repo && git diff --no-ext-diff --no-textconv "origin/$BASE...HEAD" &&
                        echo "Changed files:" &&
                        git diff --no-ext-diff --name-status "origin/$BASE...HEAD"
                      environment:
                        BASE: '${ $context.base }'
                  export:
                    as: '${ $context + { diff: . } }'
              - judge:
                  if: '${ $context.test.code == 0 }'
                  try:
                    - reviewer:
                        call: agent-session:1.0.0@default
                        with:
                          agent: reviewer
                          cwd: /work/repo
                          permissions: { edit: deny, execute: deny, delete: deny, move: deny }
                          result: json
                          prompt: >-
                            ${ "\($context.reviewer_rules)\n# Ask\n\($context.ask)
                            \n\n# Decisions the coder made\n\($context.decisions | tojson)
                            \n\n# Change\n\(if $context.diff.stdoutTruncated
                            then "The start of this diff is cut off. Read the changed files listed at the end.\n"
                            else "" end)\($context.diff.stdout)" }
                    - read-verdict:
                        set:
                          review: >-
                            ${ .json
                            | if type == "object" and (.verdict == "clean" or .verdict == "findings")
                              then . else error("the review has no known verdict") end }
                        export:
                          as: '${ $context + . }'
                  catch:
                    retry:              # once; after that `work` catches the failure
                      limit: { attempt: { count: 1 } }
              - end-pass:               # the only place that decides whether the loop goes on
                  set:
                    outcome: >-
                      ${ $context.reply.status as $s
                      | ($pass + 1 >= $context.max_passes) as $last
                      | if $s == "unusable" then (if $last then "error" else "working" end)
                        elif $s != "done" then $s
                        elif $context.review.verdict == "clean" then "done"
                        elif $last then "cap_reached"
                        else "working" end }
                    detail: '${ $context.reply.detail }'    # null unless the reply was unusable
                    feedback: >-
                      ${ if $context.reply.status == "unusable" then
                        "The last reply could not be used: \($context.reply.detail). Your file changes are kept. Check them, finish the work, and list every decision and proposed issue behind them.\n\nFeedback from before that:\n\($context.feedback)"
                      elif $context.review.verdict == "findings" then
                        "Tests pass. Review findings: \($context.review.findings | tojson)"
                      elif $context.test.code != 0 and $context.test != null then
                        "Tests fail with code \($context.test.code).\n\($context.test.stdout[-20000:])\n\($context.test.stderr[-20000:])"
                      else "none" end }
                  export:
                    as: '${ $context + . }'
      catch:
        do:
          - stopped:                    # a step failed; keep what is committed and report it
              set:
                outcome: error
                detail: '${ "\($error.instance): \($error.detail)" }'
              export:
                as: '${ $context + . }'
  - save:
      try:
        - push:
            run:
              shell:
                command: git -C repo push -q "$URL" "HEAD:refs/heads/$BRANCH"
                environment:
                  URL: '${ "http://git-route.workcell.internal:4101/\($workflow.input.repository).git" }'
                  BRANCH: '${ "cell/\($workflow.id)" }'
            metadata: { profile: forge-git }
      catch:
        retry:
          limit: { attempt: { count: 2 } }
          delay: { seconds: 30 }
output:
  as: >-
    ${ $context | {
      outcome, detail, head, decisions, proposed_issues, feedback,
      branch: "cell/\($workflow.id)",
      summary: .reply.summary, questions: (.reply.questions // []),
      test_code: .test.code, findings: (.review.findings // []),
      review_saw_cut_diff: (.diff.stdoutTruncated // false) } }
```

### Notes on the workflow

- **The cap does not fail the run.** When the list of a `for` runs out, the engine evaluates
  `while` once more, and only a true value fails the run (ADR-0028). In the last pass `end-pass`
  sets `cap_reached`, so `while` is false and the run goes on to push. One cap covers failed tests
  and review findings together.
- **A failed step does not lose the work.** The `try` named `work` turns a failure inside the loop
  into the outcome `error`. The push then still runs. Two holes are left. If `commit` itself
  fails, the changes of that pass are not in the push. If all three push attempts fail, the run
  fails, and the work exists only in the container.
- **A large diff.** A command step keeps only the last 256 KiB of its output and sets
  `stdoutTruncated`. The script prints the list of changed files last, so a cut loses the start of
  the diff and never the end of the list. The prompt then tells the reviewer to read the files.
  The run result says so in `review_saw_cut_diff`.
- **What reaches a prompt.** Test output is cut to its last 20,000 characters per stream. The
  engine sets no limit on a prompt, so a diff near the cut may still be too much for a small model.
- **`git add -A` takes everything.** Build output that the repository does not ignore ends up in
  the next pass's commit.
- **What the test command changes.** Edits it makes to tracked files, such as formatting, are not
  in the commit that is reviewed and pushed. It also runs agent-written code that can write all of
  `.git` (ADR-0037), so the reviewed diff is not proof. The human reviews the pushed branch.

### How Stage A was checked

- The test `crates/workcell-workflow/tests/reference_docs.rs` parses the YAML in this file and runs
  the static checks.
- By hand on 2026-12-27: the engine's start checks accepted the workflow, with an engine config
  that `workcell generate` made from the config above plus example values. As a control, an unknown
  agent and a missing git route were refused.
- By hand on 2026-12-27: a dry run through the real engine, with stub agents, real git on a local
  repository, and no sandbox. The git route was replaced by a file path. It covered a bad reply, a
  coder step that keeps failing, an unknown status, a failing test, a hanging test, review findings
  up to the cap, `needs_input`, two bad reviews, a cut diff, a missing input field, and a second
  run from a start branch.

### Before the trial

- The image holds the project's toolchain.
- Dependencies are available. An agent step reaches only the model port and the configured hosts. A
  command step in the default profile can download through `command_allowed_domains`.
- The git route works against a real forge. So far it was shown against the live bed's own forge.
- The run id is short and simple, such as `run-1`. A long id can stop command steps from starting
  (see the [roadmap](roadmap.md)). It is also part of the branch name.
- The harness is chosen with the reviewer in mind. On opencode a denied tool call ends the turn, so
  a reviewer that tries a command fails its step (ADR-0013). Claude Code carries on.

Start with a small change, in a repository with fast tests and a settled design.

## Stage B: the full flow (target)

| Need | Roadmap item | What Stage A does instead |
|---|---|---|
| A pause for a human, also at a cap | Approval API and `Waiting`; `listen` (N3); A2A server (N7) | Ends the run; a new run continues |
| A pause that survives a restart | Durable waits (N11) | Has no pause |
| Open and update the pull request, read checks | HTTP step (N2) and the API route (N5) are built; see the [roadmap](roadmap.md) for what is left | The human opens it |
| Keep the coder's session between passes | The `session` step field | Each pass gets the ask, the decisions and the feedback again |
| Instructions, skills and a model per agent | Instruction files and skills, MCP servers and model choice | Rules sit in the first `set` step; one model setup for all roles |

A model per agent matters, because a roster uses cheaper models for simple roles. The checker joins
here. It needs no engine change, only one more agent step with the reviewer's permissions.

## Stage C: a comparison (optional, target)

Run the whole orchestrator, with its own subagents, as one agent step. Compare it with Stage A on
the same task. Subagent tools were not exercised (ADR-0013). So first check that their tool calls
stay under the permission ceiling.

## What success looks like

Compare with the same kind of task done outside a cell: how often a human was needed between start
and result, how many runs finished without reaching the cap, how many decisions the human
overturned, and how much rework came after the human's review.

## New gaps found

- **An agent step can always write its working directory.** Only the permission ceiling keeps the
  reviewer read-only. A file it did write is not in that pass's commit, but the next pass would
  commit it. Roadmap: "Read-only working directory for agent steps".
- **An agent step has no time limit.** `timeout` is accepted on `run` and `call: http`
  steps only. An agent that hangs holds up an unattended run, and no cap helps. Roadmap: "Time
  limit for agent steps".
- **No schema check of a step's JSON.** A `set` step checks the parts the workflow reads. See the
  first open question.

## Open questions for after the trial

- Should the engine check a step's JSON against a schema?
- Does the decision log belong in the pull request, the run result, or both?
- After `needs_input`, does the coder continue its session, or start again with the answers?
- Do agents need long-term memory, or should the launcher put what matters in the run input?
