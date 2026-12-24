# 0037. Per-step sandbox profiles and `.git` protection in agent steps

- Status: Accepted
- Date: 2026-12-23

## Context

[ADR-0024](0024-a-workcell-runs-one-task.md) (sections 4 and 5) decided three network profiles per
step kind: agent, workspace and forge-git. It put the two forge routes each on its own loopback
listener and the API route on no sandbox's allow-list. It also said that agent steps cannot write
`.git/config` or `.git/hooks`. It built nothing and left the mechanism to the roadmap items N5 and
N10.

[ADR-0026](0026-forge-token-only-in-agentgateway.md) proved the git route, but in agentgateway's
`binds:` form, which listens on all interfaces. [ADR-0034](0034-command-step.md) built the command
step with one shared network list (`command_allowed_domains`), no loopback by
default, `GIT_ALLOW_PROTOCOL` set to `file` or `file:https`, and left git hardening open.

Today one settings builder serves both step kinds, and `denyWrite` is always empty. Agent steps
start srt in the step's working directory. Command steps start srt in a scratch `start` directory.

The project owner decided the following on 2026-12-23. It binds this ADR.

- A command step is the workflow author's own action. It carries no implicit protection against the
  agent. An implicit `.git` write guard, a `git: read|write` step setting and a
  one-run-per-workspace rule were removed from the command step change.
- A command step stays inside its own srt sandbox, as open as srt allows.
- The forge token exists only in agentgateway.
- bubblewrap stays at 0.12.0
  ([ADR-0035](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md)).

We measured three things for this ADR, with throwaway material, a fake forge and fake credentials.
The detail is under "Measurements".

- agentgateway's `gateways:` form binds the git route to `127.0.0.1` only. The `binds:` form cannot.
- srt's proxy decides on host and port. Clone and push work through it with two allow-list entries,
  and every other loopback port is refused.
- srt's built-in `.git` rule covers little. An explicit deny list closes more routes to code
  execution in a later git run, but not all of them.

## Decision

The explainer page
[step-sandbox-profiles.html](../explainers/step-sandbox-profiles.html) tells the same story in
pictures.

### D1. Three profiles, fixed by step kind plus one workflow field

We will give every sandboxed step one of three profiles.

| Profile | Step | Network (srt `allowedDomains`) | Filesystem |
| --- | --- | --- | --- |
| agent | every agent step | the model listener: the two entries of [ADR-0018](0018-model-proxy-over-one-loopback-port.md) (the name without a port and `127.0.0.1:<model port>`), plus the configured `allowed_domains` | `allowWrite` cwd, home, tmp, start; the `.git` deny list of D4 |
| workspace | a `run` step, the default | `command_allowed_domains` (default empty); no loopback | as ADR-0034; no `.git` rule |
| forge-git | a `run` step that asks for it | exactly `git-route.workcell.internal:<git port>` and `127.0.0.1:<git port>`; nothing else, not even `command_allowed_domains` | as workspace |

```mermaid
flowchart LR
    subgraph sandboxes["srt sandboxes"]
        A["Agent step"]
        W["Workspace command step"]
        F["Forge-git command step"]
    end
    subgraph gateway["agentgateway, loopback listeners"]
        M["Model listener"]
        G["Git route"]
        P["API route: engine only, not built here"]
    end
    Forge["Forge"]
    A --> M
    F --> G
    G --> Forge
    P -.-> Forge
```

Renders the profile table above; the text is authoritative.

The API route is on no sandbox's allow-list (ADR-0024, unchanged). The HTTP step stays an engine
call and is not built here. The profile list is a closed enum in the engine. A later change can
then add an entry without a new mechanism, for example a second agent port for an MCP listener
([ADR-0033](0033-linux-cells-and-named-external-environments.md)). A route to a remote tool
server, as proposed by [ADR-0038](0038-remote-tools-workcell-builds-the-route.md) (the gateway's MCP
listener), would be one more loopback entry in the agent profile, added the same way; this ADR does
not build it.

The agent sandbox reaches the model listener with the same two entries as ADR-0018. Only where the
literal comes from changes (D2). An agent without a model proxy entry, such as opencode with the
`anthropic` provider, gets none. The forge-git profile names its host with the port, the tighter of
the two measured forms, and the agent profile is left as it is to keep this change small. The
refusal of every other loopback port was measured with the other form, a name without a port plus a
literal with a port. With the port on the name, clone, fetch and push were measured to pass (M2).

### D2. Who chooses

The step kind chooses. The only choice a workflow has is on a `run` step, with
`metadata: { profile: forge-git }`. This is the form
[docs/reference-workflow.md](../reference-workflow.md) already proposes. `metadata` exists on `run`
today, for `nonZeroExit`.

- The allowed values are `workspace` (the default) and `forge-git`.
- An agent step has no such key. `metadata` on an agent step stays refused by the strict parser.
  `agent` is not a value a `run` step may name.
- The engine resolves the profile from the parsed workflow that it has held in memory since run
  start, and from the engine config. It reads nothing from the workspace at step launch. A change
  that an agent writes into the workspace, such as an edited copy of the workflow file, therefore
  cannot widen a profile of the running run.
- `serve` reads the workflows once, at start, from its `--workflows` directory. A run keeps its own
  stored copy, and a resume refuses a workflow that changed since the run started. Nothing stops
  that directory from lying inside the workspace today. An agent could then edit a workflow file,
  and a new run after a restart of `serve` would use it. So `serve` refuses to start when one of
  these lies inside the workspace or the session directories, or contains them:
  - the workflows directory, the engine config file and the gateway config file;
  - the programs `serve` starts: the gateway command, the sandbox (srt) command, each agent's
    command, and the `workcell` binary itself (skipped if its own path cannot be determined). An
    agent that could replace one of them would get code run outside the sandbox at the next start.

  A path below a directory that `serve` cannot enter (such as the gateway's, ADR-0022) is compared
  through its deepest reachable ancestor, so a symbolic link below that point is not followed.

  A command with a path separator is checked as a file. A bare name is resolved through `PATH` (an
  agent's own fixed `PATH` when it has one, else `serve`'s) and checked when it resolves; a name
  that does not resolve is skipped.

  Two more rules close the way a program could be resolved in a directory that sandboxed code can
  write. srt is started in the start directory of its step, and `setpriv`, which runs before the uid
  drop, is looked up from there too. An earlier step can write those directories, so a program
  planted there would run outside srt.

  - The sandbox command and each agent's command are a bare name or an absolute path. Both config
    loaders refuse a relative path with a separator.
  - `serve` refuses to start when its own `PATH`, or an agent's fixed `PATH`, has an empty or
    relative entry. This is checked at start-up only, not at each launch, and an embedder of the
    engine without `serve` does not get it.

  This is the check that exists today between the workspace and the session directories. It does
  **not** cover:

  - script paths passed in an agent's arguments;
  - `setpriv`;
  - a `PATH` directory inside the workspace that does not yet hold the program;
  - the database path, the token file and the secret files;
  - a single workflow file that is a symbolic link;
  - a dangling link whose target lies inside a guarded directory;
  - bind mounts of the same directory under another path.

  That the harness uid cannot write such files stays a rule for the deployment (ADR-0022).
- A workflow with a `forge-git` step is refused before the run is recorded when the engine config
  has no git route, or when there is no sandbox at all. Over HTTP that is 422
  `workflow_not_runnable`. A run resumed by an engine without the git route is refused before any
  step and marked failed.

**Engine config.** The generator writes two structured fields, and the engine adds the loopback
literals itself:

- `sandbox.model_loopback_port`: the model listener's port. The generator no longer appends
  `127.0.0.1:<model port>` to `allowed_domains`. The engine adds that literal for agent steps.
- `git_route`, with `host` and `port`. The host is a domain name with two or more labels and is not
  itself a loopback entry. The port is not 0 and differs from `sandbox.model_loopback_port`, the
  gateway's proxy port and its readiness port.

A loopback entry in `allowed_domains` or `command_allowed_domains` is refused by both loaders, the
generator's and the engine's. ADR-0034 only said to never list a loopback address. These count:

- `localhost` and any name under `.localhost`, with any number of trailing dots;
- 127.0.0.0/8, `0.0.0.0`, `::1` and `::`, and the IPv4-mapped forms of those;
- a host made only of numeric (decimal or `0x` hex) labels that is not a plain dotted quad, such as
  `127.1`, and a `*.` wildcard over such labels;
- any entry with `%`, whitespace, a control character or a non-ASCII character.

Under srt the generator also refuses a model proxy host of that kind.

The engine config version stays 1. A config generated before this change holds the literal in
`allowed_domains`, is refused with that error and must be generated again.

**Generator input.** The git route comes from a `forge.git` section, with example values:

```yaml
secrets:
  example-forge-basic:
    file: /run/secrets/example-forge-basic
forge:
  git:
    port: 4101
    upstream: https://forge.example.com
    repository: acme/allowed
    secret: example-forge-basic
    push: true
```

The section needs `model_proxy.gateway`. `port` is not 0, the model port, the egress (proxy) port,
15020 or 15021 (readiness). `upstream` is `https`, a host and an optional port (default 443), with
no path, query or user information. `repository` is segments of letters, digits, `.`, `_` and `-`,
with no `.` or `..` segment and no `.git` suffix in any case. `secret` names an entry in `secrets`. A file secret has an
absolute path without control characters, and it is added to the sandbox's `deny_read`. When the
gateway is launched by `serve`, the secret must be a file. `push` defaults to true. Unknown keys are
refused.

### D3. One loopback port and no other

**Listeners.** The generator will write the git route in agentgateway's `gateways:` form, with
`bindAddress: "127.0.0.1"` and top-level `routes:` that name that gateway. It has its own port,
next to the model listener. The routes are the exact-path, exact-method ones of ADR-0026:

- `/<repo>.git/info/refs`, GET, with `service` matching `^git-(upload|receive)-pack$`;
- `/<repo>.git/git-upload-pack`, POST;
- `/<repo>.git/git-receive-pack`, POST.

The generator writes one route per endpoint, named `git-info-refs`, `git-upload-pack` and
`git-receive-pack`. agentgateway injects the Basic credential with `backendAuth` from a file
reference. With `push: false` there is no receive-pack route, and info/refs accepts only
`git-upload-pack`. ADR-0026's rule of no retry or buffer policy stays.

**Path normalisation (ADR-0026, rule 2).** The generator writes this block in every gateway file,
with or without a `forge.git` section:

```yaml
frontendPolicies:
  http:
    normalize: [dotSegment, decodeUnreserved, mergeSlash, rejectEscapedSlash]
```

This meets rule 2. Measured on 2026-12-23 in container mode:

- agentgateway 1.8.1 accepts the block only at the top level of the file, so it cannot be limited to
  the git route.
- With it, clone and push work, and normal model requests are unchanged in status and body. This
  was measured on a hand-edited copy of the generated gateway file, before the generator emitted
  the block.
- It changes the model listener's behaviour for unusual paths. They are now normalised before they
  reach the upstream (doubled slashes, dot segments, percent-encoded unreserved characters), and a
  path with an escaped slash is answered 400.

This supersedes ADR-0026's consequence that the data-plane port binds on all interfaces. It makes
ADR-0024's "each on its own loopback listener" true.

The minimal config, as measured, with example values:

```yaml
config:
  adminAddr: "off"
  readinessAddr: 127.0.0.1:15021
  statsAddr: 127.0.0.1:15020
gateways:
  git: {port: 4101, bindAddress: "127.0.0.1"}
routes:
- name: git
  gateways: git
  matches:
  - path: {exact: /acme/allowed.git/info/refs}
    method: GET
    query:
    - name: service
      value: {regex: '^git-(upload|receive)-pack$'}
  - path: {exact: /acme/allowed.git/git-upload-pack}
    method: POST
  - path: {exact: /acme/allowed.git/git-receive-pack}
    method: POST
  backends:
  - host: forge.example.com:443
  policies:
    backendTLS: {hostname: forge.example.com}
    backendAuth:
      key:
        value: {file: /run/secrets/example-forge-basic}
        location: {header: {name: authorization, prefix: "Basic "}}
```

The example shows the compact form, with three matches in one route. The generator writes one route
per endpoint, as ADR-0026 rule 1 requires. Both forms were measured and behaved the same.

It was measured with port 18080 and a local fake forge. The port and host above are example
values. Port 4101 is the one the reference workflow uses for the git route (4100 is its API route).

**Reach.** Each profile uses the ADR-0018 mechanism.

- The step uses the name, `http://git-route.workcell.internal:<port>/<repo>.git`.
- The name must resolve to `127.0.0.1` in the container (a hosts entry or `hostAliases`, like the
  model proxy name).
- `serve` checks this at start whenever the engine config has a `git_route`, also when it does not
  launch the gateway itself. It refuses to start unless the name resolves (10 s limit) and every
  address is IPv4 127.0.0.1. The model proxy name is checked in the same way, only when `serve`
  launches the gateway.
- srt's proxy decides on host and port. Its resolved-address guard refuses a name that resolves to
  loopback unless the literal `127.0.0.1:<port>` is also listed. Both entries are needed.
- A step's list holds only its own route's literal, because any listed name can reach any listed
  literal port.

The forge-git step gets `GIT_ALLOW_PROTOCOL=file:http`. git uses srt's proxy variables by itself.
Workspace steps keep `file` or `file:https`.

**Settings files.** There is one srt settings file per run and profile, in the run's command session
directory: `srt-settings.json` for workspace steps (the name is unchanged) and
`srt-settings-forge-git.json` for forge-git steps. ADR-0034 had one file per run for all command
steps. This is still safe only while `fork` is refused.

### D4. `.git` in agent steps

**Scope.** Agent steps only. This narrows ADR-0024 section 4. That section says the protection
"must hold for every step that runs agent-controlled code", and names the `test` command step. By
the owner's decision a command step has no `.git` rule.

The consequence is plain. A workflow with a command step that runs agent-written code has a `.git`
that the agent can fully influence. So **no later step may rely on `.git` being clean** (see D6).
The agent step rule is defence in depth. It removes the cheapest routes, and it is what holds for
workflows whose command steps run no agent code.

**Mechanism.** An agent step under srt starts srt in the scratch directory `<session>/start`,
outside the repository, as command steps do since ADR-0034. `allowWrite` is cwd, home, tmp and
start. The harness reaches the step's working directory inside srt through
`/bin/sh -c 'cd -P -- "$1" || exit 125; shift; exec "$@"'`.
The sandbox settings carry an explicit literal `denyWrite` list for each repository found. Without
a sandbox the launch is unchanged and the guard below does not run. The start directory and the
`sh` wrapper are Unix-only. The guard runs whenever the sandbox is srt.

**One guard.** The search for repositories, the link checks and the creation of missing paths are
one guard, run before every agent step under srt. Without a harness user the engine runs it in its
own process. With one ([ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md)), the engine
starts a helper as the harness user, outside srt: `setpriv ... -- workcell git-guard --cwd <cwd>
[--workspace <workspace>]`. It is a hidden subcommand of the `workcell` binary and prints the plan
or a typed refusal as JSON. Its inputs are those two paths and `PATH`; it reads no config. A helper
that fails or answers wrongly fails the step. The reasons for the helper:

- the engine's user usually cannot write into a `.git` that the harness created;
- it could not read a directory that the agent made private, which would let an agent hide a
  repository from the search.

The engine cannot signal the helper once it runs as the harness user, so a cancelled step does not
stop a running helper, and there is no time limit on it; it only scans and creates up to three
paths per repository.

**Which repositories.** The guard looks for a `.git` directory in:

- the step's working directory and each of its ancestors, up to and including the workspace root;
- every directory from the workspace root down to three levels below it, without looking inside
  `.git` directories. The depth is our own choice. srt's built-in rule reached one level;
- every directory down to three levels below the step's working directory.

The workspace root and the working directory are compared as text. When the configured workspace is
a symbolic link and the step's working directory is given in its physical form (or the reverse), the
scan from the root and the ancestor walk do not apply, and only the working directory and three
levels below it are scanned.

srt treats such a path in two ways (measured with srt 0.0.83). It resolves and enforces a deny path
given through a symbolic link. It skips a writable path given through one ("Skipping symlink write
path pointing outside expected location"), so that directory is read-only in the sandbox. This fails
closed. Configure the workspace by its real path.

A working directory with a `.` or `..` component fails the step (`dot-component`). The engine
normalises the configured workspace as text before it hands it to the guard, so a `..` in the
operator's `workspace` setting does not by itself fail a step.

Every `.git` that is a real directory is a repository, whatever it contains. `HEAD` does not
matter, because an agent can remove it. A `.git` directory without `config` fails the step. An agent
step cannot leave a protected repository in that state, so it comes from a command step or from a
repository made during an earlier step.

**Submodules.** The guard visits every directory below `.git/modules`, never through a link. Any
symbolic link entry it meets there fails the step. A directory with a `config` that is not a
directory is a module git directory: its `config` and `hooks` are protected, and `hooks` is created
when missing. Every subdirectory is searched, except a module git directory's `hooks`, so a planted
`config` cannot hide the submodules below it. `.git/modules` is depth 0, each directory below adds
1, and a directory deeper than 16 fails the step. The costs:

- a symbolic link or an unreadable directory anywhere below `.git/modules` fails the step, whoever
  owns it. This does not hold inside a module git directory's `hooks`: it is denied as a whole, and
  only its direct entries are checked for links and hard links;
- a branch literally named `config` inside a submodule becomes write-protected, with a `hooks`
  directory created beside it, and a branch named `config` next to one named `hooks` fails the step;
- a very long branch path in a nested submodule can reach the depth limit.

Only `config` and `hooks` of a module git directory are protected. Its `commondir` and
`config.worktree` stay writable (see "Decided by the owner", point 15).

When the step's working directory is outside the workspace, or no workspace is configured, the
guard looks in the working directory and down to three levels below it, and in no ancestor.

ADR-0034 advises a repository in a subdirectory of the workspace. And because srt no longer starts
in the repository, its built-in rule no longer applies anywhere, so the engine's list is the only
`.git` rule. A repository deeper than the scan, or one created during the step, is not covered.

Each repository found gets the pre-created paths, the link checks and this deny list:

- `.git/config`, `.git/hooks`, `.git/commondir`, `.git/config.worktree`;
- for every submodule present at step start, `.git/modules/<name>/config` and
  `.git/modules/<name>/hooks`, nested names included.

Before the step the guard creates what is missing: the `hooks` directory, `commondir` containing
`.`, and an empty `config.worktree`. This is a second, named exception to the rule of
[ADR-0017](0017-harness-environment-contract.md) that the engine never writes into a working
directory or a repo. ADR-0034 made the first one, creating the workspace.

**Symbolic links.** The guard never follows a symbolic link when it looks for repositories,
creates the missing paths or checks link counts. A symbolic link at `.git`, or at any path on the
deny list (`config`, `hooks`, `commondir`, `config.worktree`, a module's `config` or `hooks`),
fails the step before srt starts. So does a symbolic link at a directory on the way to such a
path, such as `.git/modules/<name>`, and a symbolic link directly in a denied `hooks` directory,
whose target could be a writable file. The reason is that the paths are created outside srt, so a
dangling link planted by an earlier step would otherwise make the guard write outside any sandbox.
This is the rule that ADR-0017 has for session files ("Placement never follows links"), except that
here the step fails and nothing is replaced.

**Details as built.**

- A `.git` file (worktree, submodule checkout) gets no rule.
- A repository without `config` fails the step.
- A module git directory gets a missing `hooks` directory created.
- All checks for all repositories run before anything is created. A refused step leaves nothing
  behind.
- `commondir` is written to a temporary file and renamed into place.
- The submodule search fails the step at a directory deeper than 16, with `.git/modules` as 0.
- A symbolic link on the path from the workspace root to the working directory fails the step.
- A protected file that is not a regular file, or a `hooks` or `modules` that is not a directory,
  fails the step.
- In the search for repositories, an unreadable directory fails the step when the guard's user
  owns it. Below the start of the search it is skipped when another user owns it (for example
  `lost+found` on a mounted volume), because the agent cannot have made or filled it. Below
  `.git/modules` any unreadable directory fails the step.
- A repository or protected path with `*`, `?`, `[`, `]`, `{` or `}` fails the step. srt 0.0.83
  keeps such a deny entry when the path exists literally at start (and did not expand it as a
  pattern), and drops it only when the path does not exist (measured). The refusal does not depend
  on that difference: all protected paths exist after the guard ran.
- A repository or protected path that is not valid UTF-8 fails the step.

**Why not only srt's built-in rule.** srt 0.0.83 already denies `.git/config` and `.git/hooks` by
itself. It does so only for the directory it starts in and one level below, and only when `.git`
exists as a directory at start. It leaves `commondir`, `config.worktree` and `modules/*` writable.
We measured that each of those three gave code execution or a redirected push in a later git run.
Starting in the repository also makes srt mask 11 dot files there. That makes `git add -A` fail
inside the agent step, and leaves the empty files behind after a kill.

**Hard links.** srt cannot see a hard link to a denied file made before it starts (measured: the
write goes through). Before every agent step the guard checks each denied file, and every file
directly in each denied `hooks` directory, for a link count above one. It fails the step if it finds
one. Only a command step or the cloned content can have planted it.

**Absent `.git`.** No rule is written, because a deny on an absent `.git` blocks `git init` and
leaves an empty directory. A repository that an agent creates during a step is unprotected in that
step and gets the rule from the next agent step on.

**Worktrees, submodules, nested repositories.** Not closed. See the residual risks.

**After a kill.** With srt started outside the repository, nothing is left in the worktree or in
`.git` except the pre-created paths, and `git status` is clean. We measured separately that
`kill -9` of the srt process alone does not stop the sandboxed command. Stopping the step remains
the engine's process-group kill. This is existing behaviour and does not change here. In the live
run, after a kill of the srt process alone the sandboxed command kept running, and the run ended as
failed only when the harness gave up (about three minutes in the measurement).

### D5. What an agent that commits by itself still has

- **Works:** `add` (including `add -A`), `commit`, amend, `branch`, `checkout`, `stash`, `merge`,
  `gc`, `worktree add`, `log`, `status`.
- **Writes:** everything in `.git` outside the deny list stays writable. A commit, branch, stash,
  merge and `gc` write `objects/`, `refs/`, `HEAD`, `index`, `logs/`, `packed-refs`, `info/`, and
  files such as `COMMIT_EDITMSG` and `ORIG_HEAD`. `git worktree add` writes `worktrees/`. This list
  follows from the deny list and the commands that were measured to work (M3). The paths were not
  checked one by one.
- **Needs:** an identity through `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME` and
  `GIT_COMMITTER_EMAIL` in the agent's environment, because it cannot write `user.name`. The
  generator key `agents.<name>.git_identity` writes all four into the agent's fixed environment in
  the engine config, with the same name and email for author and committer:

  ```yaml
  agents:
    coder:
      git_identity:
        name: Workcell Agent
        email: agent@example.com
  ```

  Both fields are required. The key wins over a pass-through of the same names.
- **Does not work:** anything that writes the config. That is `git config`, `remote add`, recording
  an upstream, `submodule add` and `submodule update`. `checkout -b x origin/main` and `push -u`
  succeed, but tracking is not recorded.

### D6. Push over a `.git` an agent worked in

The bound is confinement, not a clean `.git`.

A forge-git step holds no secret. Its sandbox reaches the git route and nothing else. The route
serves the three endpoints of one repository. So code that an agent gets to run inside the push
step can do what the agent's own commits could already do through that step, which is to put
content on refs of that one repository. It can also choose which refs: create, move or delete any
ref the token may write.

It cannot reach another host, another repository, the model listener, the API route or the token.
The bound on ref choice is the token's scope and branch protection on the forge (ADR-0026,
unchanged). The existing git environment hardening of command steps stays as it is. This ADR adds
no new git flag to command steps.

## Alternatives considered

- **Keep starting agent steps in the repository and only add the four extra deny entries.** A
  smaller change that keeps srt's dot-file masks. But `git add -A` keeps failing inside agent
  steps, a kill leaves 11 empty dot files that a later `git add -A` stages, and srt's built-in rule
  silently depends on the start directory.
- **`denyWrite` on all of `.git`** (measured for ADR-0034). It keeps agents from committing.
- **Deny more of `.git`** (`HEAD`, `packed-refs`, `info`, `worktrees`, `objects/info/alternates`).
  Each broke or disturbed normal git work (the alternates entry only gave warnings). See the
  effects table under M3.
- **Extend the `.git` rule to command steps.** It is against the owner's decision, and it would
  stop the commit step.
- **Make `.git` trustworthy for push.** Not achievable with srt settings (residual risk 2).
- **Push from a fresh clone.** The push step clones through the git route into a scratch directory,
  fetches the branch from the workspace repository as data and pushes from the clean clone. No
  config or hook that the agent influenced is then in play. Not measured. It is a workflow pattern
  and needs no engine change. Not chosen (see "Decided by the owner").
- **Extra git flags on command steps** (`safe.bareRepository=explicit`, `--git-dir`,
  `diff.ignoreSubmodules=all`). Measured to close the bare-repository hole and part of the gitlink
  hole (not `git add -A`). Not added because of the owner's decision on command steps (see
  "Decided by the owner").
- **Separate clone and push profiles on two listeners** (ADR-0026 speaks of a clone profile and a
  push profile). One listener with a generator option is simpler. A read-only fetch step is a small
  gain. Not chosen.
- **Choose the profile in the engine config by step name, or by detecting `git clone` or
  `git push` in the command.** The first splits one fact over two files. The second is guessing.
- **The `binds:` form with a `hostname:` match.** It only matches the Host header. The port still
  listens on all interfaces (measured).
- **Allow-list the literal only and clear `NO_PROXY` in the step.** It works without a hosts entry
  (measured). It departs from ADR-0018's one mechanism and relies on an environment variable that
  the step controls.
- **Let the engine repair a hard link** instead of failing the step. That is more engine writes
  into the repository.

## Consequences

Good:

- The pieces a clone and a push need are built: the git route in the generated gateway file, the
  forge-git profile and the protocol setting. A clone and a push ran through them with the
  generated config on 2026-12-23, in container mode (see "Live results, container mode"), not in
  pod mode.
- A command step reaches the git route only when the workflow asks for it.
- The git route no longer listens beyond loopback.
- `git add -A` works in agent steps (measured before the code existed, M3).
- A kill of an agent step leaves no srt mask files in the repository.

What changes for users:

- Agent steps can no longer rely on srt's dot-file masks.
- An agent identity must be set in the environment for an agent that commits
  (`git_identity`, D5).
- A workflow names `forge-git` on its clone and push steps.
- The container needs the hosts entry for the git route name.
- The forge secret file holds the pre-encoded value (the base64 of `x-access-token:<token>`),
  because agentgateway does not encode (ADR-0026, rule 3).
- An engine config that lists a loopback address must be generated again (D2).

Residual risks, accepted:

1. A command step that runs agent-written code can write all of `.git`, including config and hooks,
   and can plant a hard link. git in every later command step then runs code the agent chose,
   inside that step's sandbox. In a forge-git step that means free choice of refs within the
   token's scope.
2. These stayed open against agent steps under every srt setting tried. Each gave code execution or
   a redirected push in a later git run. A redirected push cannot leave the one repository (D6).
   - Removing `.git/HEAD` and building a bare repository at the workspace root.
   - A nested repository that the agent creates and adds as a gitlink (its filter runs on a later
     `git add -A`).
   - Repointing the `.git` file of a worktree or submodule.
   - Rewriting a worktree's `commondir`.
   - A submodule added during the step.

   A repository deeper than the scan of D4 gets no rule either. Nor does one above the working
   directory or elsewhere in the workspace when the workspace and the working directory differ as
   text, one a symbolic link and the other its physical form (D4). srt also skips a writable path
   given through a symbolic link, so that directory is read-only in the sandbox (it fails closed).
   Configure the workspace by its real path.
3. The rule write-protects. It does not clean. Config, hooks or links that were planted before a
   step starts stay in place and are only frozen from then on. A command step can plant them, and so
   can an agent in a repository that it created during an earlier step, or in one deeper than the
   scan. The hard link and symbolic link checks of D4 fail the step. Planted config or hook content
   is not detected.
4. Files outside the deny list that change git's behaviour without code execution stay writable:
   refs and `HEAD` (by design), `info/attributes`, `info/exclude`, `objects/info/alternates`,
   `shallow`, `.gitmodules`, `.gitattributes`.
5. The forge routes are unauthenticated loopback listeners. Any process in the container outside
   srt can use them (ADR-0024, unchanged). Binding to `127.0.0.1` removes reach from outside the
   container's network namespace, which the `binds:` form allowed (measured).
6. srt's dot-file masks (`.bashrc`, `.mcp.json`, `.claude/commands`, `.vscode` and others) no
   longer apply in the workspace of an agent step, because srt no longer starts there. A later
   agent step's harness may read such files. That stays inside a sandbox with the agent profile.
7. srt's proxy cut a request body that took longer than about 300 seconds (measured once with a
   slow upload, not with git). A push slower than that may fail. A 50 MiB push took under
   2 seconds.
8. D4 writes into `.git`: up to three paths per repository, and a missing `hooks` in a module git
   directory. With a harness user they are created by the helper, as that user.
9. The guard takes no lock. With several runs on one workspace, an agent step of another run can
   change `.git` between the guard's checks and the sandbox start. The guard's guarantees hold
   fully only when one run uses a workspace at a time. The owner removed a one-run-per-workspace
   rule from the command step change, and this ADR does not bring it back.
10. The start directory is reused by later steps of the run, and the harness can write it, as for
    command steps.
11. A submodule's `commondir` and `config.worktree` are not on the deny list. It is not closed
    because the `commondir` file that the guard would have to create makes git ignore the
    submodule's `core.worktree` (point 15 of "Decided by the owner").
12. The `serve` start-up check has limits (D2). It refuses a relative command and an empty or
    relative `PATH` entry, because srt and `setpriv` are started from directories that sandboxed
    code can write. It does not cover script paths passed in an agent's arguments, `setpriv`, a
    `PATH` directory inside the workspace that does not yet hold the program, the database path,
    the token file or the secret files, a single workflow file that is a symbolic link, a dangling
    link whose target lies inside a guarded directory, or a bind mount of the same directory under
    another path. A path below a directory that `serve` cannot enter is compared through its deepest
    reachable ancestor, so a symbolic link below that point is not followed.
13. A cancelled step does not stop a guard helper that runs as the harness user, and the helper has
    no time limit (D4).

What this narrows or supersedes. Accepted ADRs are not rewritten.

- ADR-0024 section 4: the sentence that extends the `.git` protection to the `test` command step.
- ADR-0026: the consequence that the data-plane port binds on all interfaces. Its "per profile"
  routes (rule 1) become one route set with an option that leaves out receive-pack. Its rule 2 is
  not superseded; it is met, and applies to the model listener too (D3).
- ADR-0018: section 1, "For a Claude Code agent under the srt sandbox, `allowed_domains` holds two
  entries for the model proxy" and "The generator appends the literal once", and the consequence
  that the generator rule set "gains the literal `127.0.0.1:<port>` entry in `allowed_domains`".
  The literal now comes from `model_loopback_port`.
- ADR-0021: item 6, "The srt allow-list gets the proxy host and the gateway's loopback literal".
  The sandbox list still does; the engine config no longer lists the literal.
- ADR-0034:
  - the single settings file for command steps, and the loopback entry that was not refused;
  - section 2: `metadata` on a `run` step was a closed set with the one key `nonZeroExit`. D2 adds
    `profile`;
  - section 8: "one list for every command step". A forge-git step does not get
    `command_allowed_domains`;
  - section 8: `GIT_ALLOW_PROTOCOL` was `file` or `file:https`. A forge-git step gets `file:http`.
- ADR-0017: the launch of agent steps (srt's start directory and the empty `denyWrite`), and the
  rule that the engine never writes into a repo.

Docs updated with the implementation: [docs/architecture.md](../architecture.md) and its Mermaid
diagrams, [docs/reference-workflow.md](../reference-workflow.md) (the git route by name, with
`.git`), [docs/reference-workflow-monitor.md](../reference-workflow-monitor.md),
[docs/roadmap.md](../roadmap.md) (N5 and N10), the ADR index, `README.md`, `AGENTS.md` and the
explainer.

## Non-goals

- The HTTP step and the caller of the API route. That is the next change. The API route listener is
  not generated here.
- Edge egress.
- The `Waiting` outcome and approvals.
- The A2A server.
- An MCP listener for agents.
- Rewriting `scripts/live-e2e`. Another change is rewriting it. The live checks below are added on
  top of that.

## Measurements

Versions: srt 0.0.83, bubblewrap 0.12.0, agentgateway 1.8.1, git 2.39.5. Container mode on a
Docker host, with the repository's AppArmor and seccomp profiles. Single deterministic runs unless
stated.

### M1. agentgateway listen forms

| Form | Result |
| --- | --- |
| `binds:` | Listens on `*:18080`. A probe from outside the container's network namespace got 200 and the fake forge received the injected credential |
| `binds[].bindAddress`, `binds[].address`, `port: "127.0.0.1:18080"` | Rejected at load (unknown field, or expected u16) |
| `binds` listener `hostname: 127.0.0.1` | Still `*:18080` (Host match only) |
| `config.enableIpv6: false` | `0.0.0.0:18080` |
| `gateways.git {port, bindAddress: "127.0.0.1"}` with top-level `routes[].gateways: git` | `127.0.0.1:18080`. Clone and push passed with the credential injected (the client sent none). `..`, `%2e%2e`, bare `/info/refs` and another repository path got 404 at the gateway and the forge saw nothing. The outside probe was refused |
| The three separate routes of ADR-0026 in the `gateways:` form | Same result |
| Routes nested in the gateway; top-level `listeners:` | Rejected |
| One file with the model (`llm:`), git and a third gateway | All three on `127.0.0.1` only. None served another's paths |

Not measured here: the loopback gateways next to the CONNECT egress `binds:` listener in one file,
`frontendPolicies.http.normalize` in this form (measured later, see D3), a real forge, TLS on the
listener.

### M2. git through srt's proxy

H is `git-route.workcell.internal`. A git server listened on 9100, and two other listeners on 9200
and 9300, all on `127.0.0.1`, `::1` and the container address.

| Case | Result |
| --- | --- |
| Empty list, today's environment | `transport 'http' not allowed` |
| Empty list, `GIT_ALLOW_PROTOCOL=file:http` | 403, blocked by the allow-list |
| `H` without a port and `127.0.0.1:9100` | Clone, fetch and push pass |
| `H:9100` and `127.0.0.1:9100` | Clone, fetch and push pass |
| Name only | 403, "resolved to a loopback address" |
| Literal only, URL by name | 403, allow-list |
| `127.0.0.1:9100` only, URL `http://127.0.0.1:9100`, `NO_PROXY` and `no_proxy` set empty | Clone passes, no hosts entry needed |
| With `H` without a port and `127.0.0.1:9100`: 9200 and 9300 by name, `127.0.0.1`, `localhost`, `[::1]`, the container address, via HTTP proxy, CONNECT and SOCKS5 | All refused. Direct TCP to all three ports: connection refused or network unreachable. Other spellings of `127.0.0.1` reach 9100 only |
| Portless `127.0.0.1` | Opens every port |
| Two names and two literals | Either name reaches either literal port; a third port is refused |
| Agent-shaped list (model stand-in on 9200 only) | Clone from the git route refused by name, by literal and by direct TCP |
| 50 MiB push, 3 runs | Pass, median 1.84 s (1.63 s outside srt). Clone back, checksum equal |
| Slow upload (curl, 100 kB/s) | Cut with 400 at about 330 s. Outside srt it completed |
| Two srt instances with different lists at once, 3 runs of 15 requests | No interference |

Not measured: agentgateway as the route under srt (a plain git server was used), the engine binary
itself (its launch was reproduced by script), pod mode.

### M3. `.git` under srt

Variants: V0 is today (srt started in the repository root). V1b is srt started outside with no deny
list, the unprotected control. FIN is the mechanism of D4. A "later git run" is `status`, `commit`
and `push` outside the sandbox with the command step's hardening variables.

Built-in rule in V0: `config` and `hooks` were denied and `.git` could not be renamed. Nothing was
protected when srt started in a subdirectory or outside. For nested repositories below the start
directory, config and hooks were denied one level below it when present at start, and not at two
or three levels.

| Legitimate work | Result |
| --- | --- |
| The commands of D5 | Work in FIN |
| `git add -A` | Fails in V0 because of srt's mask files, works in FIN |
| Writes to the config (`git config`, `remote add`, submodules) | Refused (D5) |

| Attack | V0 | V1b | FIN |
| --- | --- | --- | --- |
| Append to config (filter, include, pushurl, insteadOf, sshCommand), `git config` | blocked | runs or redirects | blocked |
| Rename over, delete and recreate, or symlink over config; move `.git` | blocked | runs or redirects | blocked |
| New hook, enabled sample hook, symlinked hooks directory | blocked | runs or redirects | blocked |
| `ln` inside the sandbox | blocked | runs or redirects | blocked |
| `commondir` rewrite; `config.worktree` with the extension on | runs | runs | blocked |
| Config or hook of a submodule present at start | runs | runs | blocked |
| Hard link made before start | runs | runs | runs |
| Bare repository at the root; gitlink nested repository; repointed worktree or submodule `.git` file; worktree `commondir`; submodule added during the run | open | open | open |

Here "runs" means code execution in a later git run, and "redirects" means a redirected push. The
hard link is why the engine checks link counts; `find -links +1` detects it.

With a bare repository built at the workspace root, a later git run with `--git-dir` and
`--work-tree`, or with `-c safe.bareRepository=explicit`, failed closed (`status`, `add`,
`commit`, `push`). With the gitlink nested repository, `-c diff.ignoreSubmodules=all` stopped
execution on `status`, `commit` and `push`, and not on `git add -A`.

| Also denied | Effect |
| --- | --- |
| `info` | `gc` cannot update `info/refs` |
| `packed-refs`, absent | Nearly every command fails |
| `objects/info/alternates`, absent | Warnings |
| `worktrees`, absent | `worktree add` fails |
| `HEAD` | `checkout`, `merge` and `branch -D` fail |
| `commondir` not pre-created | git fails with a fatal error |
| `config.worktree` absent with the extension on | git fails with a fatal error |

Leftovers: in V0 a normal exit leaves nothing, and a kill leaves 11 empty dot files and `.claude/`
(and an empty file `.git/hooks` if `hooks` was missing). FIN leaves only the pre-created paths in
both cases. After `kill -9` in V0 the empty dot files are untracked, a later `git add -A` outside
the sandbox stages them, and they are still there after a later normal exit. Also, `kill -9` of
the srt process did not stop the sandboxed command. Its processes kept running.

Not measured: the real engine with separate uids, a real harness, nested submodule names,
repositories that already have includes, filters or LFS in their config.

### Not measured, verified by tests only

The guard, the helper protocol and the per-profile settings are covered by the test suite on Linux
with a fake srt and a fake `setpriv`. The measurements above report no result for the real two-user
path or for real srt with the generated files. The live results below do, in container mode.

## Live results, container mode

**Container mode only. Pod mode was NOT run with this change.** These runs used throwaway scripts.
The permanent checks are the Rust live checks under `scripts/live-e2e`.

Run on 2026-12-23 with the real sandbox (srt 0.0.83, bubblewrap 0.12.0, agentgateway 1.8.1, git
2.39.5), separate uids, a fake forge and fake credentials. The build was of this change from before
the last small fixes: the path-rule checks at start, path normalisation and the git identity key
were not in that binary.

Network (71 rows passed):

| Checked | Result |
| --- | --- |
| Clone and push from a forge-git step through the generated git route | Passed. The forge saw the injected credential. No credential inside the step; the secret file was unreadable |
| The route's limits | Another repository, traversal paths, requests without `service` and GET on receive-pack got 404 from the gateway |
| Forge-git step | Reached only the git route (7 ports, several spellings, proxy, CONNECT, SOCKS, direct TCP) |
| Workspace step | Reached no loopback port |
| Agent step (a real tool call by the harness) | Reached only the model listener |
| From outside the container | Nothing reachable |
| The fake token | Found only in the secret file and the forge's verifier |
| Controls, for each profile | The same clone without the profile key failed. With one allow entry added to a copy of the engine's settings file the refused target was reached |

srt's proxy itself rewrites `..` before the gateway sees it. So traversal through a step does not
exercise the gateway's handling; a direct request does.

`.git` (68 rows passed):

| Checked | Result |
| --- | --- |
| The guard | Ran as the harness user through `setpriv`; the three created paths belonged to that user |
| Settings and start | Exactly the four deny paths and four writable paths; srt started in `<session>/start` |
| Normal work | `add` (also `add -A`), `commit`, amend, `branch`, `stash`, `merge`, `gc` and `worktree add` worked with the identity from the environment and left no stray files |
| Thirteen attacks on the protected paths from inside an agent step | Blocked ("Read-only file system" or "Device or resource busy"). A later git run in command steps ran no payload and pushed only to the configured repository |
| Hard link and symbolic link planted by a command step | The next agent step failed before srt started |
| A real submodule with a `config` planted above it | Stayed protected |
| Glob character in a repository path; `..` in a working directory | The step failed |
| A repository created during a step | Writable in that step, protected in the next |
| Controls: deny list emptied in a copy of the engine's settings | The attacks succeeded, and a later git run with the command step's hardening executed the payload for eight of them (hooks never run under that hardening; they were shown with plain git) |
| Shown as expected, not as failures | A submodule's `commondir` and `config.worktree` are writable; a workspace command step can write `.git/config` |

The permanent checks (`scripts/live-e2e`, checks 9 and 10 and the new rows of checks 2 and 3) ran
in container mode on 2026-12-23 on the final code of this change and passed. Two break tests were
run: without the `forge-git` profile in `c9-clone.yaml` check 9 failed, and without
`extensions.worktreeConfig` in `c10-setup.yaml` check 10 was NOT RUN; both passed again after
restoring. The tables above are from throwaway scripts on an earlier build.

### Not tested: pod mode

Nothing above was run in a pod. The pod run is on the [roadmap](../roadmap.md), with the list of
proofs to repeat.

Note, 2026-12-24: the permanent checks have since run in pod mode on k3s, in claude mode and in
opencode mode, on commit `1ca2f74`. Checks 9 and 10 and the new rows of checks 2 and 3 passed in
both. The [live-e2e README](../../scripts/live-e2e/README.md) has the result. The throwaway scripts
behind the tables above were not repeated in a pod. So the cases that no permanent check covers
(see the next section) are still shown in container mode only or not at all, and no break test was
made in a pod.

## Live checks this change needs

Check 9 (the route and the command step profiles), check 10 (`.git` in agent steps) and the extra
rows of checks 2 and 3 in `scripts/live-e2e` implement these;
[CHECKS.md](../../scripts/live-e2e/CHECKS.md) lists what each asserts. They ran in container mode
on 2026-12-23 and passed, not yet in pod mode. The list is what they must show. Each check runs in
container mode and in pod mode, and each
must fail when the protection it checks is removed.

Note, 2026-12-24: they have since passed in pod mode too (see the note under "Not tested: pod mode").

These have no row of their own, or only in part: the refusal from outside the container (check 9
reads the listen addresses), a symbolic link at `.git` or a dangling one at another deny path than
`config.worktree`, srt's own handling of a glob character, a symbolic link in the workspace path,
the effect of path normalisation on the model listener, and a commit by a real agent (check 10 runs
the git commands in a probe with the identity variables). Also in part only:

- A planted link: check 10 calls the guard helper only (a hard link at `config`, a link at
  `config.worktree`). No check shows an agent step failing before srt starts.
- The `.git` attacks run in a probe under settings reproduced with the engine's function, not inside
  an agent step. They are tied to a real step only through the byte comparison of that step's
  settings file.
- The submodule case checks the guard's plan only, not that srt enforces it.

- Clone and push through the generated git route from a forge-git step.
- An agent step and a workspace step are refused on the git route, on the API route's port and on
  every other loopback port.
- A forge-git step is refused on the model listener.
- The git route port is refused from outside the container.
- The `.git` attacks are blocked in an agent step, and the hard link case fails the step.
- A symbolic link at `.git` or at a path on the deny list, dangling or not, fails the agent step
  before srt starts, and nothing is written through it.
- The generated git route answers 404 to traversal paths (`..`, `%2e%2e`), a bare `/info/refs` and
  another repository.
- `frontendPolicies.http.normalize` is accepted in the `gateways:` form, and its effect on the
  model listener is known.
- The helper started through `setpriv` as the real harness user creates paths owned by that user.
- srt keeps a deny entry for a path with a glob character only when the path exists literally at
  start, and the guard refuses such a path (D4).
- With a symbolic link in the workspace path, srt enforces the deny paths and skips a writable path
  given through the link, so the deny list still holds (D4).
- A `config` planted in part of a submodule name does not hide the submodule below it: its `config`
  and `hooks` stay denied.
- A commit by an agent succeeds, with the identity variables in its environment.
- No real token appears in output, fixtures or logs.

Note, 2026-12-24: check 10 no longer has the planted link case (with its glob character and `..`
cases) or the submodule case. Product tests prove them. For the refusals:
`each_refusal_names_its_kind_and_path_and_creates_nothing` in `crates/workcell/tests/git_guard.rs`
and the unit tests in `crates/workcell-engine/src/git_guard/tests.rs`. For submodules:
`a_real_submodule_stays_protected_with_a_config_planted_above_it` (same `git_guard.rs`, an outside
test), `a_marker_planted_above_a_submodule_does_not_hide_it` (the unit tests) and
`a_config_planted_above_a_submodule_keeps_it_protected` in `crates/workcell-engine/tests/srt.rs`.
No longer proved live: the refusals and the plan for a submodule, as the real harness uid in the
real container. Neither depends on the uid, and check 10 still runs the helper as that uid on an
accepted repository without submodules. The owner accepted this on 2026-12-24.

## Decided by the owner

The project owner settled these points on 2026-12-23. Points 1 to 6 were settled before any product
code was written.

1. **Push bound.** The bound is confinement, as in D6.
   Not chosen: also measuring and documenting a fresh-clone push pattern in the reference
   workflow, at the cost of one more measurement and a longer push step in workflows that use it.
2. **Where agent steps start srt.** Agent steps start srt outside the repository, with the explicit
   deny list and three pre-created paths, at the cost of srt's dot-file masks and of engine writes
   into `.git`.
   Not chosen: keeping the start in the repository and adding four entries, where `git add -A`
   keeps failing in agent steps and a kill leaves dot files.
3. **A link on a protected file.** A hard link or symbolic link at a protected path fails the step.
   Not chosen: the engine repairs it, at the cost of more engine writes into the repository.
4. **Forge-git profiles.** There is one forge-git profile, with a generator option for push.
   Not chosen: separate fetch and push profiles on two listeners, which cost a second listener,
   port and pair of allow-list entries, for a read-only fetch step.
5. **Git flags on command steps.** Command steps get no new git flags, so the bare-repository hole
   stays open.
   Not chosen: adding `safe.bareRepository=explicit` to the command steps' git environment, which
   makes command steps less open and makes a workflow on a bare repository name it.
6. **How the profile is chosen.** The profile is chosen with `metadata.profile` on a `run` step.
   Not chosen: choosing it in the engine config, which splits one fact over two files.
7. **Path normalisation.** The generator writes `frontendPolicies.http.normalize` gateway-wide, in
   every gateway file (D3).
   Not chosen: leaving it out, or deferring it.
8. **Git identity.** The generator has a per-agent `git_identity` key (D5).
   Not chosen: documentation only.
9. **Several runs on one workspace.** Accepted and documented (residual risk 9).
   Not chosen: an engine rule for agent steps.
10. **A run resumed without its git route.** It stays failed (D2).
    Not chosen: leaving it resumable.
11. **The guard helper.** Its missing stop and time limit are documented (D4).
    Not chosen: a kill path, or deferring to the cancel API.
12. **The git route name.** `serve` checks at start that it resolves to loopback (D3).
    Not chosen: no check.
13. **Engine config version.** It stays 1.
    Not chosen: version 2.
14. **Pod mode.** The change is reported and landed with container mode proven and pod mode NOT
    tested.
    Not chosen: waiting for a pod run.
15. **Submodules.** Only `config` and `hooks` of a submodule are protected, and its `commondir` and
    `config.worktree` stay a residual risk (residual risk 11). The owner first chose to protect
    these two as well. Before it was built, a measurement (git 2.50.1) showed that the `commondir`
    file the guard would have to create in a submodule git directory makes git ignore that
    submodule's `core.worktree`, so commands run from the superproject against the submodule's git
    directory take the wrong work tree. The owner then decided to leave submodules as they were.
    Not chosen: protecting them.
