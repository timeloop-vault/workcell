# 0034. The command step: `run: shell`

- Status: Accepted
- Date: 2026-12-23
- Amended: 2026-12-23 (ADR-0037, Accepted: the `profile` key, the forge-git network list and git
  protocol, one settings file per run and profile)
- Amended: 2026-12-27 (ADR-0040, Accepted: `metadata` and `timeout` also apply to `call: http`;
  its writes whose outcome is unknown are not run again)

## Context

[ADR-0024](0024-a-workcell-runs-one-task.md) (points 3 and 4) already decided that a command step
runs a command, such as git or the test suite, in its own srt sandbox. It has no harness and no
secrets, it runs as the harness uid, and git gets a hardening environment. On 2026-12-21 the
project owner also decided that deterministic steps are two generic kinds, the command step and
the HTTP step, and that the engine holds no forge-specific code.

What was not decided is the shape in the workflow file and the semantics: what a result is, when a
step fails, how much output is kept, how long a command may run, what the sandbox lets it do and
who creates the workspace it runs in. Run values come partly from agents, so they must never become
script text. That is roadmap item N1, with the workspace part of N10.

The project owner decided on 2026-12-23 that this change covers the command step only. Agent steps
do not change. A command is the workflow author's own action, so its sandbox is as open as srt
allows.

## Decision

### 1. YAML shape

We will use the Serverless Workflow form
`run: { shell: { command, arguments, environment } }`.

- `command` is a literal script, run by `/bin/sh -c`. The shell is named by its path, so a
  step-set `PATH` cannot choose it. It may never be an expression: a command that is
  one whole `${ ... }` expression is refused. A shell `${VAR}` inside a longer script is plain
  text. The embedded `${` rule of [ADR-0025](0025-run-input-step-results-and-expressions.md) does
  not apply to it.
- `arguments` (a list) and `environment` (a map) take literals or whole-string expressions. They
  reach the script as positional parameters and variables, never as script text. An expression
  must yield a string, a number or a boolean. Variable names are a letter or underscore, then
  letters, digits or underscores.
- The other `run` kinds (`container`, `script`, `workflow`), `await` and `return` are outside the
  subset.

```yaml
- test:
    run:
      shell:
        command: 'cd repo && cargo test -p "$1"'
        arguments: ['${ $context.plan.package }']
        environment:
          ROUND: '${ $round }'
    timeout: { after: PT20M }
    metadata:
      nonZeroExit: result
    export:
      as: '${ $context + { test: . } }'
```

### 2. Workcell settings go under `metadata`

`metadata` is a closed set, parsed strictly. It has one key, `nonZeroExit: fail|result` (default
`fail`). `metadata` and `timeout` are accepted on `run` tasks only.

### 3. Result and failure

The result is `{ code, stdout, stderr, stdoutTruncated, stderrTruncated }`. `code` follows the
Serverless Workflow name.

- A non-zero exit fails the step, and `try` can catch it. The error carries the end of stderr
  (the last 2 KiB).
- With `nonZeroExit: result` a non-zero exit is a normal result, which a later `if` can read.
- A death by signal that the engine sees always fails. That is the case without a sandbox. Under
  srt a command killed by a signal is not visible as such: it arrives as an ordinary exit code of
  128 plus the signal number. The owner decided on 2026-12-23 that such codes are ordinary codes.
  They fail the step by default and are a normal result with `nonZeroExit: result`.

The wrapper that changes into the workspace is fixed text. It prints a start marker to stderr
right before it runs the script, and the engine takes the marker out of the stored stderr. A
command whose sandbox never started, or whose `setpriv` or change of directory failed, has no
marker. It fails as "did not start", whatever `nonZeroExit` says.

### 4. Output is cut to its tail

Each stream keeps only its tail and flags the cut. The tail is at most 256 KiB measured as text
serialized to JSON, not as raw bytes, so the result always fits the 1 MiB limit of
[ADR-0025](0025-run-input-step-results-and-expressions.md). The pipes are always drained, so a
command never blocks on a full pipe.

### 5. Time limit

A step may set `timeout: { after: <duration> }`, with the duration forms of `wait`. Without it,
the limit is `command_timeout_seconds` from `workcell.yaml` (default 600). Zero is refused.

On expiry the process group gets TERM, then KILL, and the step fails with a timeout error
(`$error.type` ends in `timeout`). TERM first matters for srt: an immediate KILL leaves its mask
files behind. Under srt the script itself gets no TERM, only KILL.

When a command exits in time, the engine also kills what it left running in its process group.

### 6. Rerun

A command that started but has no recorded result runs again, as
[ADR-0014](0014-workflow-engine-skeleton.md) and
[ADR-0027](0027-conditional-control-flow.md) state for every step. Commands must tolerate a second
run.

### 7. The sandbox is srt, as open as srt allows

The command runs under srt as the harness uid
([ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md), ADR-0024 point 4).

The reason to keep srt is the network. The gateway's routes are unauthenticated loopback listeners
that add real credentials. A test command runs code an agent wrote. A separate uid does not block
loopback. srt does (measured). Beyond that, a command is the workflow author's own action, so
nothing is restricted beyond what srt and the harness uid impose.

- The working directory is the workspace.
- srt itself is started in a scratch directory, `start`, inside the command session directory, and
  the command then changes into the workspace. srt masks files such as `.bashrc`, `.mcp.json` and
  `.claude` in the directory it starts in. They do not land in the workspace, so `git add -A`
  works.
- Writable: the workspace, and the `home`, `tmp` and `start` directories that the command steps of
  one run share. An agent may not be named `_command`, which is the name of that session directory.
- Unreadable: `deny_read`, the list agent steps get. Under `serve` it holds the API token file
  ([ADR-0032](0032-rest-api-bearer-token-authentication.md)).
- The environment is cleared. It holds `PATH` and `LANG` (copied from the engine), an
  engine-owned `HOME` and `TMPDIR`, the git hardening variables and the step's own variables.
  Nothing else from the engine's environment passes through.
- The git variables also set `safe.directory=<workspace>`, for command steps only. With separate
  uids the engine uid owns the workspace while git runs as the harness uid.
- Reserved names (those the engine owns, the hardening variables and `GIT_CONFIG*`) are refused
  before the run starts.
- The step's variables are set by an inner `env` inside the sandbox. A step-chosen `PATH` or
  `LD_PRELOAD` therefore cannot steer srt or `setpriv` outside it.
- Under srt, a script, arguments and step variables of more than 100,000 bytes together fail the
  step before it starts, with a clear message. The count includes the workspace path and the short
  script that changes into it. The kernel limits one argument to 131,072 bytes, and
  srt passes the whole command line as one. The count is of raw bytes. srt's quoting can expand
  quote-heavy text, so the kernel limit can still be hit below 100,000.

```mermaid
flowchart LR
    E["Engine: evaluates arguments and variables"] --> S["setpriv, when a harness user is set"]
    S --> R["srt, started in a scratch directory"]
    subgraph box["Inside the sandbox"]
        N["env NAME=VALUE"] --> H["/bin/sh -c script, in the workspace"]
    end
    R --> N
    H --> O["code and output tails"]
```

Non-normative: renders sections 7 and 3. The text is authoritative.

### 8. No network unless hosts are listed

A `command_allowed_domains` key in `workcell.yaml` lists the hosts that command steps may reach.
It is one list for every command step. The default is empty, which means no network. The agents'
`allowed_domains` does not apply to command steps.

The hardening environment sets `GIT_ALLOW_PROTOCOL` to `file`, or to `file:https` when the list is
non-empty. A step cannot set it. With the default list, loopback is unreachable under srt. So
clone and push through the forge git route still wait for network profiles (roadmap N5).

The list is only checked for empty entries. A loopback entry such as `127.0.0.1:<port>` is not
refused, and srt's proxy is expected to open that port, as it does for an agent's model route. That
would undo the reason for srt. Never list a loopback address.

### 9. The workspace

A `workspace` key in `workcell.yaml` names one absolute path.

- The engine creates it, and its missing parents, before the first step of a run. It gets the
  ownership and mode of a session home directory.
- An existing directory is left untouched. A symlink or a file at the path is refused.
- Config load refuses a `workspace` that equals, contains or lies inside `sessions_root`.
- The engine never deletes it. It lives and dies with the container (ADR-0024).
- A workflow with a `run` step is refused when no workspace is configured.

This is a stated exception to the rule of
[ADR-0017](0017-harness-environment-contract.md) that the engine never writes into a working
directory. It is limited to creating the directory. This is the part of roadmap item N10 that is
built.

Put the repository in a subdirectory of the workspace that a command step creates, for example
`git clone <url> repo` or `git init repo`. The workspace directory is owned by the engine uid. A
subdirectory made by a command step is owned by the harness uid, so git accepts it in agent steps
too, without any extra setting.

### 10. The event log

The event log records the evaluated arguments and variables of a command step, as it records an
agent step's resolved prompt.

## Alternatives considered

**How the command is written**

- A program plus an argument list, with no shell. No quoting mistakes, but it is not the format's
  `run: shell`, and pipes or `&&` would need a shell anyway.
- The whole command as an expression, as in the reference workflow sketch. Short, but run values,
  some of them from agents, would become script text.
- Chosen: a literal script, with values as parameters and variables.

**Non-zero exit**

- Always fail. A workflow could not read a failed test run as data.
- Never fail. Every workflow would have to check the code, and a missed check passes silently.
- Chosen: fail by default, `nonZeroExit: result` per step.

**Exit codes above 128**

- Fail every code above 128, as a likely death by signal. That is a guess about what the code
  means, and a program may exit with such a code on its own.
- Chosen: treat them as ordinary codes.

**Large output**

- Fail the step. A chatty build would fail a run that succeeded.
- Spill the full output to a file. It adds a store beside the event log, and resume must find it.
- Chosen: keep the tail and flag the cut. The end of a log is what usually explains a failure.

**Time limit**

- A required `timeout` on every step. Noise in every workflow.
- An engine-wide limit only. A long test suite and a quick `git` call need different limits.
- Chosen: an optional per-step limit over a configured default.

**An interrupted command**

- Fail it instead of running it again. A restart of `serve` would end runs that a second run
  would have finished.
- Let each step choose. A second rule to learn, with no case that needs it yet.
- Chosen: run it again, like every other step.

**Where the Workcell keys go**

- Extension keys inside `run.shell`. That mixes our keys into the format's object.
- Chosen: `metadata`, which the format provides for this.

**Where the step's variables are set**

- On the outer process, with a deny list of dangerous names or a required name prefix. A deny list
  is never complete, and a prefix changes the names tools expect.
- Chosen: inside the sandbox, by `env`.

**The sandbox**

- No sandbox, running as the engine. A test command would run agent-written code with the
  engine's files and loopback ports. ADR-0024 rules it out.
- No sandbox, but as the harness uid. It protects files, not loopback ports, and the gateway's
  routes add real credentials.
- Chosen: srt, as open as srt allows.

**Network**

- Reuse the agent allow list. It was chosen for what a harness needs, not for what commands need.
- A list per step. That is the network profiles of N5.
- No network at all. A command could not fetch a public dependency or repository.
- Chosen: one list for command steps, empty by default.

**Guarding `.git` against agent steps**

- Tried in this change and removed as out of scope. An srt `denyWrite` on `.git` held against
  writes, renames, deletes and symlinks. It also needed clean-up after a killed srt, did not stop a
  hard link made beforehand, and kept agents from committing.

## Consequences

Good:

- Commit and test can be steps the engine runs, so a gate is enforced and not requested.
- A later step reads the exit code and output with the same data flow as an agent result.
- Run values cannot become script text, unless the script itself evaluates them (`eval`,
  `sh -c "$1"`).
- Who creates the workspace is settled, with the ownership the harness uid needs.
- Agent steps are unchanged. An agent may run any git command on a repository in the workspace.

Bad:

- ADR-0024 point 4 also requires that agent steps cannot write `.git/config` or `.git/hooks`. This
  change does not do that. The git hardening part of N10 stays open. A command step that runs git
  therefore runs it over a repository that agent code can have changed.
- A host on `command_allowed_domains` can be reached by every command step, including a test step
  that runs agent-written code.
- A loopback entry on that list is not refused.
- With `sandbox: none` there is no network limit.
- Commands must tolerate a second run.
- Variable values show in the process list, and they share one argument length limit with the
  script.
- Only the tail of long output is kept, and output that JSON escapes heavily keeps less than
  256 KiB of raw bytes.
- With `nonZeroExit: result` under srt, a command killed by a signal, such as for lack of memory,
  is a normal result with a code above 128.
- Clone and push through the forge git route fail until N5.
- All command steps of a run share one srt settings file. This is safe only while `fork` is
  refused.
- Windows is not a target for command steps. Their integration tests are Unix only.

What is verified, and how:

- Unit and integration tests run against a fake srt and without a sandbox.
- Measured with real srt 0.0.83 in a plain Linux environment, without the pod's seccomp and
  AppArmor profiles: an empty allow list gives no network, loopback included.
- Measured live on 2026-12-23 on the final code, with live check 8, "command step (run: shell)"
  (`scripts/live-e2e/in-pod/c8_command.js`), in the project's colima/k3s pod bed: real srt 0.0.83,
  AppArmor `workcell-srt` and seccomp enforcing, three uids.
- On an image with bubblewrap 0.8.0 (the existing bed image plus git) all nine assertions passed:
  - The step ran as the harness uid.
  - Hostile argument and variable values arrived unchanged.
  - No engine environment name leaked.
  - The engine created the workspace. `git init`, `git add -A`, a commit and a clean
    `git status --porcelain` worked in a `repo` subdirectory, with nothing else in the workspace.
  - An outside host and the engine's and the gateway's loopback ports were refused.
  - The REST token file and the header file were unreadable in the step.
  - A 5 s timeout failed the step and left no process.
  - `nonZeroExit` behaved as specified.
  - 3,000,000 bytes of output were truncated to the cap, with the flag set.
- Also observed by hand in the same bed session, not by check 8: srt and bubblewrap printed
  nothing before the command started, and the stored stderr carried no start marker. A step
  interrupted by stopping `serve` ran again on resume. After such a stop, srt's empty mask files
  remained in the session's `start` directory, not in the workspace.
- From an earlier run of the first version in the same bed, and not repeated by check 8: after
  `kill -9` the code was 137, and at the time limit the script received no TERM, only KILL.
- On a freshly built image, which gets bubblewrap 0.12.0, srt does not start under the current
  AppArmor profile (`bwrap: mounting proc: Permission denied`). So no command step and no agent
  step runs there. The engine reported every command step as "did not start". This is the known
  mismatch between bubblewrap and the profile. It is tracked as separate work and is not a property
  of the command step.

Update 2026-12-23 (bubblewrap 0.12.0): with the profile change of
[ADR-0035](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) (Accepted), check 8 passed
in container mode with bubblewrap 0.12.0. In pod mode it was not run, because the control outside
the sandbox for item E could not reach `example.com` from that network.

One more consequence, with bubblewrap 0.12.0:

- Every parent directory of a path that srt binds must be readable by the sandboxed uid, not only
  searchable. Upstream fixed this in bubblewrap 0.13.1. It applies to the parents of the configured
  `workspace` path as well as to those of the session directories. The engine creates missing
  workspace parents with default permissions.

Known limits:

- Four tests added with this change still depend on timing. To meet the project's testing rule they
  need small production seams: a time limit that a test can trigger and a settable drain wait. This
  is follow-up work.

## Non-goals

- The HTTP step (N2).
- The other `run` kinds.
- Network profiles per step (N5).
- Protection of `.git` against agent steps (N10).
