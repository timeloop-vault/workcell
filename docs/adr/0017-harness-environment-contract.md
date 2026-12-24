# 0017. Harness environment contract: session directory, settings placement, srt launch, environment rules

- Status: Accepted
- Date: 2026-12-19
- Amended: 2026-12-19 (ADR-0018, Accepted, answers the same-container model proxy blocker in
  item 5)
- Amended: 2026-12-20 (ADR-0021, Accepted: opencode gets model settings with an OpenAI-compatible
  provider)
- Amended: 2026-12-23 (ADR-0034, Accepted: the engine may create the configured workspace directory)
- Amended: 2026-12-23 (ADR-0037, Accepted: the launch directory and write denials of agent steps;
  the engine may create protected `.git` paths in a repo)

## Context

Two accepted ADRs left the harness's environment open.

- [ADR-0015](0015-acp-step-executor.md) spawns the harness child with a cleared environment and an
  allow-list. Its base list copies `HOME`, `TMPDIR` and the Windows profile and temp names from the
  engine. Its open questions (lines 339-341) ask for an ADR in the srt slice: who owns the base
  list, the harness home and config directories, how secret references are passed, and what srt
  adds or overrides.
- [ADR-0016](0016-workcell-config-and-generator.md) generates the Claude Code settings file but
  nothing places it where Claude Code reads it. It notes that Claude Code asks for every tool
  call only with that file, and that the generator's output files are reference copies.

These ADRs set the constraints:

- [ADR-0003](0003-no-secrets-in-the-sandbox.md): no secret value may be inside the sandbox. The
  engine may hold secrets. The harness may not.
- [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md): the harness's network path ends
  at agentgateway, as MCP proxy, model proxy and CONNECT egress.
- [ADR-0011](0011-claude-subscription-auth.md): the harness gets a clearly fake placeholder token.
  The model proxy holds the real credential and injects it.
- [ADR-0012](0012-sandbox-runtime-in-the-pod.md): srt runs in the pod with custom seccomp and
  AppArmor profiles. This ADR does not change those profiles.
- [ADR-0013](0013-harness-permission-policy.md): every tool call asks the engine. Workcell owns
  the harness config directories, so no user or global config may reach a session. It names
  `<cwd>/.claude/settings.json` as the place for the Claude Code settings.

The spikes found three facts that drive this ADR:

- srt passes its caller's environment through to the wrapped command, and it overrides `TMPDIR`
  with `/tmp/claude`. It also sets its own proxy variables.
- User-level Claude Code settings leak into a session unless the home directory is isolated.
- opencode asks for every tool call only through the `OPENCODE_CONFIG_CONTENT` environment
  variable.

Harness session history lives under `HOME` (Claude Code in `.claude/projects`, opencode in a
SQLite store). Session resume needs that history to outlive one step.

The project owner made the choices below on 2026-12-19. "Sandbox" means the srt instance that
wraps a harness. srt is `@anthropic-ai/sandbox-runtime`, CLI `srt`, and runs on Linux only.

This ADR refines ADR-0013, ADR-0015 and ADR-0016. Accepted ADRs are not rewritten, so their text
stays. Where this ADR differs, it says so in item 8.

## Decision

The engine owns a session directory for each harness session, builds the child's environment from
it, places the settings inside it, and launches the harness under srt with a settings file it
writes itself.

### 1. One session directory per run and agent

The engine creates `<sessions_root>/<run_id>/<agent>/` with this content:

- `home/`: the harness's `HOME`. Harness config and session history live here.
- `tmp/`: the harness's scratch space.
- `srt-settings.json`: the srt settings for this session. Only written when the sandbox kind is
  srt.

The run directory `<sessions_root>/<run_id>/` also holds an empty marker file, `.workcell-run`.
The engine creates it with the directory.

Rules:

- `sessions_root` is an absolute path from the engine config (`engine.json`, top-level
  `sessions_root`).
- `run_id` and the agent name become path components. A name is refused with a typed error when it
  is empty, `.` or `..`, ends with `.`, or holds anything other than ASCII letters, digits, `.`,
  `_` and `-`. A session file path also refuses `:` on every platform. Nothing is rewritten or
  encoded. On a case-insensitive filesystem (Windows and macOS, development only) two names that
  differ only in case share a directory.
- The step's working directory stays what the workflow step gives (`call.cwd`). It must be
  absolute and must exist. If not, the launch fails before anything is created. It is the child's
  process working directory and the ACP session cwd. The session directory is not the working
  directory.
- The directory is created on the first step of that run and agent. Later steps and retries reuse
  it, because session resume needs the history under `home/`.
- Placement never follows links. This covers every file the engine writes in the session
  directory, including the Claude Code settings file and `srt-settings.json`. A harness can write
  inside its `home/`, and later steps reuse the directory, so a harness could plant a symlink for
  the engine to write through. When the engine places a file, it checks each path component below `home` without following links. A
  symlink, or a non-directory where a directory is needed, is removed and recreated. The file
  itself is removed and created fresh. A `home`, `tmp`, session root or run directory that is a
  symlink or not a directory is refused.
- The engine deletes `<sessions_root>/<run_id>/` when the run completes (item 7). It deletes the
  directory only when the `.workcell-run` marker is there. An absent directory counts as success.
  A directory without the marker, or a symlink, is refused and nothing is deleted.
- A failed run keeps its directory. Running again with the same run id retries it and may reattach
  to the stored session. Nothing deletes the directory of a failed run that is never retried.
  Removing abandoned directories is a later control-plane job and a known gap.

### 2. Files the harness gets

| | Claude Code | opencode (2.x only) |
| --- | --- | --- |
| Files | `<home>/.claude/settings.json`, written by the engine at every session start, overwriting | none |
| Environment variables | `CLAUDE_CONFIG_DIR=<home>/.claude`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, `CLAUDE_CODE_EXECUTABLE` (pass-through), with a model proxy URL also `ANTHROPIC_BASE_URL` and `CLAUDE_CODE_OAUTH_TOKEN` (placeholder) | `OPENCODE_CONFIG_CONTENT` (ask-everything JSON only) |
| Model base URL and placeholder | from generated config, when a model proxy URL is set | none yet: not emitted until tested with opencode 2.x |
| Allowed domains | engine config list plus the model proxy host | engine config list only, unchanged |
| Network path | srt's proxy, then agentgateway (item 5) | srt's proxy, then agentgateway (item 5) |
| Never present | `.credentials.json`, any token, API key or other secret value, any user or global config | any token, API key or other secret value, any user or global config |

The Claude Code settings file holds exactly this, pretty-printed as the generator writes it today:

```json
{
  "permissions": {
    "ask": [
      "*"
    ],
    "defaultMode": "default"
  }
}
```

- `<home>/.claude` is the Claude config directory, set through `CLAUDE_CONFIG_DIR`.
- The engine never writes into the step's working directory or into a repo.
- The generator's `claude-code/.claude/settings.json` and `opencode/opencode.json` output files
  stay as reference copies. Nothing reads them.
- No user or global harness config exists. `HOME` is the fresh session home.
- A repo's own `.claude/settings.json` may add `allow` rules. The live run shows that `ask` still
  wins: a repo rule `{"permissions":{"allow":["Write"]}}` did not override the engine's settings.
  Claude Code still asked the engine.

### 3. The child environment

The child starts from a cleared environment (ADR-0015). The engine builds it in four groups. A
later group wins. After that, srt adds its own variables inside the sandbox (listed below).

1. Base names copied from the engine's environment when set: `PATH`; on Unix `LANG`; on Windows
   `SystemRoot`, `SystemDrive`, `windir`, `ComSpec`, `PATHEXT`, `ProgramFiles`, `ProgramData`.
2. The harness's pass-through names from config (for Claude Code always `CLAUDE_CODE_EXECUTABLE`).
3. The harness's fixed pairs from config.
4. Engine-owned variables, set to session paths. They are never taken from the engine's
   environment and config cannot override them:
   - Unix: `HOME=<home>`, `TMPDIR=<tmp>`.
   - Windows (development only): `USERPROFILE=<home>`, `APPDATA=<home>\AppData\Roaming`,
     `LOCALAPPDATA=<home>\AppData\Local`, `TEMP=<tmp>`, `TMP=<tmp>`.
   - Claude Code: `CLAUDE_CONFIG_DIR=<home>/.claude`.

Rules checked when the engine config is loaded. Each failure is a typed error, and the value is
never printed.

- A pass-through name must not be a credential name. The names, compared without regard to case:
  `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`,
  `ANTHROPIC_CUSTOM_HEADERS`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY`,
  `GOOGLE_API_KEY`, `GITHUB_TOKEN`, `GH_TOKEN`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`,
  `AWS_SESSION_TOKEN`, and any name ending in `_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`,
  `_PASSWD`, `_PAT`, `_AUTH` or `_CREDENTIALS`. The suffix `_KEY` covers `_API_KEY`.
- A fixed pair whose name is a credential name must have exactly the placeholder value
  `workcell-placeholder-not-a-secret`. The harness gets a clearly fake token and the proxy holds
  the real one (ADR-0011).
- Neither a pass-through name nor a fixed pair may use an engine-owned name (the names of group 4,
  the names of every platform checked on every platform) or a proxy variable that srt sets
  (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, in any case).

Fixed pairs the generator emits:

- Claude Code: `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` always. When a model proxy URL is
  configured: `ANTHROPIC_BASE_URL=<url>` and `CLAUDE_CODE_OAUTH_TOKEN=<placeholder>`.
- opencode: `OPENCODE_CONFIG_CONTENT=<ask-everything JSON>` only. No model base URL and no
  placeholder key are emitted for opencode (item 8).

What srt adds inside the sandbox, as seen with srt 0.0.83. The list belongs to srt and may change
with its version.

- Proxy variables: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` and their lower-case forms,
  `FTP_PROXY`, `GRPC_PROXY`, `RSYNC_PROXY`, `DOCKER_HTTP_PROXY`, `DOCKER_HTTPS_PROXY`,
  `CLOUDSDK_PROXY_ADDRESS`, `CLOUDSDK_PROXY_PORT`, `CLOUDSDK_PROXY_TYPE`,
  `CLOUDSDK_PROXY_USERNAME`, `CLOUDSDK_PROXY_PASSWORD`, `CLAUDE_CODE_HOST_HTTP_PROXY_PORT` and
  `CLAUDE_CODE_HOST_SOCKS_PROXY_PORT`.
- Others: `GIT_CONFIG_PARAMETERS`, `GIT_SSH_COMMAND`, `JAVA_TOOL_OPTIONS`, `SANDBOX_RUNTIME`, and
  the shell's own `PWD`, `SHLVL` and `_`.
- `NO_PROXY` is `localhost,127.0.0.1,::1,169.254.0.0/16,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16`.
- The proxy URL carries srt's own per-session proxy login. It is not a model or service secret.
- `TMPDIR=/tmp/claude`, which is not writable in the sandbox.

srt passes its caller's environment through, so the engine gives srt the same cleared environment.
Because srt overrides `TMPDIR`, the wrapped command re-asserts it (item 4). The live run confirms
that this works.

The deny-list can miss a credential name it does not know. The sandbox and the proxies remain the
boundary (ADR-0003).

### 4. How srt is launched

The engine config has a required top-level `sandbox` setting and a `sessions_root`. Both are
generated from `workcell.yaml`. Each of the three sections is optional:

- `sessions_root`: absolute path. Default `/var/lib/workcell/sessions`.
- `sandbox`: `kind` (`srt` or `none`, required inside the section), `command`, `weaker_nested`,
  `allowed_domains`, `deny_read`. Without the section the default is srt with command `srt`,
  strict (`weaker_nested` false) and empty lists. With `kind: none` no other key is allowed.
- `model_proxy`: `url` (required inside the section) is the model proxy's base URL (item 5).

```json
{
  "sessions_root": "/var/lib/workcell/sessions",
  "sandbox": {
    "kind": "srt",
    "command": "srt",
    "weaker_nested": false,
    "allowed_domains": ["models.example.com"],
    "deny_read": []
  }
}
```

The other `kind` form is `{"kind":"none"}`: no sandbox. It is an explicit opt-out for Windows
development and tests only.

At session start the engine writes `<session>/srt-settings.json`. Each session has its own file,
so the writable paths are only that session's:

```json
{
  "enableWeakerNestedSandbox": false,
  "network": { "allowedDomains": ["..."], "deniedDomains": [] },
  "filesystem": {
    "denyRead": ["<deny_read entries>"],
    "allowWrite": ["<step cwd>", "<home>", "<tmp>"],
    "denyWrite": []
  }
}
```

It then runs this command, with the cleared environment of item 3, the step's working directory
as the process working directory, and stdio piped for ACP:

```
<srt command> --settings <session>/srt-settings.json -- env TMPDIR=<tmp> <harness command> <args...>
```

With kind `none` the engine runs `<harness command> <args...>` directly with the same
environment.

Limits, recorded here: srt's filesystem model allows reads everywhere except `denyRead`. A harness
can therefore read other sessions' directories and the generated config. None of those may hold a
secret. `deny_read` exists so a deployment can list the paths where the proxy's secret files are
mounted. The AppArmor and seccomp profiles are unchanged (ADR-0012).

### 5. Network path

- The sandbox has no network interface. Everything leaves through srt's HTTP and SOCKS proxies,
  which enforce `allowed_domains`. From there the harness's own HTTPS goes to agentgateway's
  CONNECT egress (ADR-0009).
- For model calls, Claude Code is given the model proxy's base URL from config and a placeholder
  token. opencode is given neither yet (item 8). The generator adds the model proxy's host to
  `allowed_domains` for Claude Code. The model proxy (agentgateway llm route) is meant to inject
  the real credential (ADR-0011).
- Rules for `model_proxy.url` in `workcell.yaml`: the scheme is lowercase `http` or `https`. No
  user info, query or fragment. A port, if given, is numeric and not empty. Bracketed IPv6 hosts
  are refused. The host is lowercased for the allowed-domain entry. Each host label holds letters,
  digits and `-`, does not start or end with `-`, and has at most 63 characters. No trailing dot.
- With the srt sandbox two more rules apply. The host must have at least two labels, and it must
  not be an IPv4 address: a host whose labels are all numeric is refused, which covers IPv4
  addresses. With sandbox `none` these two rules do not apply. The reasons come from the live run:
  - srt's allow-list rejects single-label names such as `localhost`.
  - A base URL with an IP address inside the `NO_PROXY` ranges makes the harness bypass srt's
    proxy. With no network interface the step then hangs without an error.
- The form that worked is a model endpoint in a separate pod behind a Service name, such as
  `http://<service>.<namespace>.svc.cluster.local:<port>`, with that name in the allowed domains.
- srt's proxy refuses a target that resolves to a loopback address, and one that resolves to one
  of the host's own addresses. A model proxy in the same container as the sandbox, as ADR-0001 and
  ADR-0009 plan, therefore cannot be reached through srt's proxy as measured. Solving it is the
  first job of the proxy slice. It touches ADR-0001 and ADR-0009. This slice records the finding
  and does not solve it.

### 6. Process lifetime

- Unix: srt, or the harness when there is no sandbox, leads its own process group. The engine
  watches for the leader's exit without reaping it. On a normal finish it closes stdin and waits
  `EXIT_GRACE` (1 s). If the leader still runs, it sends SIGTERM to the group and waits
  `TERM_GRACE` (2 s). Then, on every path, including a leader that exited by itself, it sends
  SIGKILL to the whole group while the leader is still unreaped, so the group id cannot belong to
  anything else. Only then does it reap the leader. Helpers in the group never outlive the
  harness. A dropped step future sends SIGKILL to the group at once, because drop cannot wait. An
  exit caused by the engine's own SIGTERM or SIGKILL is not reported as abnormal.
- Windows: unchanged. Only the direct child is killed, and a grandchild can outlive it. Windows is
  a development platform only, because srt does not run there. This is a known gap and it stays.
- There is no `session/cancel` and no cancel API. That gap from ADR-0015 is unchanged.
- There is no start-up time limit for ACP `initialize`. If a harness prints something other than
  ACP on start, the engine waits until the caller gives up. A later slice adds the limit.

### 7. Run-end clean-up

`StepExecutor` gets a method `run_finished(run_id)` with a default that does nothing. The engine
calls it after it has logged `RunCompleted`, and when it finds a run already completed. The ACP
executor removes `<sessions_root>/<run_id>/` under the marker rule of item 1. A clean-up failure
does not fail the run.

### 8. What this changes in earlier wording

- ADR-0013 names `<cwd>/.claude/settings.json`. This ADR places the same settings in the
  engine-owned Claude config directory, `<home>/.claude/settings.json`. ADR-0016 already rejected
  writing into the working directory, because it can overwrite a repo's own file. ADR-0016 also
  listed "the engine writes the Claude Code settings into each session directory" as a rejected
  alternative, because it could overwrite a repo's own file and belonged to a later slice. This
  ADR adopts that alternative in a changed form: the engine writes into its own session home,
  never the working directory, so the first objection does not apply, and this is the later
  slice.
- ADR-0015's base list loses `HOME` and `TMPDIR` (Unix) and `USERPROFILE`, `APPDATA`,
  `LOCALAPPDATA`, `TEMP` and `TMP` (Windows) as pass-through names. The engine now sets them to
  session paths. `PATH`, `LANG` and the other Windows names stay.
- ADR-0015 and ADR-0016 said the generated Claude Code settings are not placed. The engine now
  places them.
- Only opencode 2.x is supported. This is the owner's decision. The generator emits model settings
  (base URL and placeholder token) for Claude Code only. For opencode it emits the ask-everything
  `OPENCODE_CONFIG_CONTENT` and nothing else. The opencode provider block that ADR-0016 allows
  stays out until it is tested with opencode 2.x. With opencode selected, the model proxy host is
  not added to the allowed domains. The rule-list `permissions` form of ADR-0013 and ADR-0016
  stays as it is.

### Testing

Unit and integration tests cover the contract:

- the environment allow-list and the engine-owned variables;
- the name rules and the config load rules;
- settings placement, including symlink handling;
- the srt settings content and command line, through a stand-in srt;
- run-end clean-up and the marker rule;
- that no secret value appears in any written file or environment.

The workspace builds and all tests pass on Windows and on Linux (WSL Debian, rustc 1.95). The Unix
process-group tests ran on Linux, in three full runs without a failure. A live run under srt is
described below.

## Alternatives considered

- A session directory per step, deleted when the harness exits. It is simple, but it removes the
  history that session resume needs, so a retry could not reattach.
- A session directory kept on disk with no clean-up. Resume works, but completed runs would leave
  directories forever. We delete at run end instead and keep only failed runs.
- Claude Code settings in the step's working directory, as ADR-0013 names. This is the placement
  the spikes tested. A repo may already have a `.claude/settings.json`, and the engine would
  overwrite it. ADR-0016 rejected it.
- Managed settings baked into the image. They would be the same for all sessions, need image work
  and are untested. The per-session config directory needs none of that.
- One static srt settings file from the generator. All sessions would share one writable area, so
  one session could write into another's directories. A file per session names only its own paths.
- No pass-through names at all under srt. A harness needs a few inherited, non-secret values, such
  as the path of the Claude Code executable. Writing every one out as a fixed value makes config
  brittle, and the name rules already stop credential names. We keep pass-through.
- Leave pass-through unchecked, as ADR-0015 did. A name that carries a secret value would put it
  in the sandbox and break ADR-0003. The load-time check costs little.
- Close the Windows process-tree gap with a job object. It needs a new dependency or `unsafe`,
  which the workspace forbids, for a platform that is development only. We document the gap.
- Leave model settings to the proxy slice. Then the contract would not say how a harness reaches a
  model at all. The contract carries a base URL from config now. Only the address form is left to
  the proxy slice.
- Support opencode 1.x with its older `permission` object form. The owner rejected it: only
  opencode 2.x is supported.

## Consequences

Good:

- A session has one place for everything the harness writes. Harness config, history and scratch
  files no longer land in the user's home, the repo or a shared temp directory.
- No user or global config reaches a session. `ask` for every tool call no longer depends on a
  file in a repo. The one repo `allow` rule that was tested did not override it, and Claude Code's
  documentation says `ask` takes precedence over `allow`.
- The engine never writes into a repo's working directory, and never writes through a link a
  harness planted.
- srt gets a settings file that names only that session's writable paths.
- The environment is checked at config load. A credential name cannot be passed through, and a
  credential-named fixed pair can only be the placeholder.
- On Linux the whole process group ends, not only the direct child.

Bad:

- A failed run keeps its session directory until someone removes it.
- The engine must create and delete directories, and must write two files per session.
- The sandbox can still read outside `deny_read`, including other sessions' directories.
- The credential deny-list is a list of known names and can miss one.
- On Windows a grandchild of the harness can outlive it.

### Not tested / known gaps

These are recorded decisions and known gaps.

- The model proxy cannot be reached through srt's proxy when it runs in the same container. This
  is measured. It is the first job of the proxy slice and touches ADR-0001 and ADR-0009.
- opencode 2.x under srt is untested, and no opencode model settings are emitted until it is.
- opencode 1.x is unsupported.
- A real model round trip and the agentgateway side are untested. agentgateway is not built or
  configured here. Since run on 2026-12-20: see "Live run through `serve`, 2026-12-20".
- Failed runs keep their session directory. Removing abandoned ones is a later control-plane job.
- Sessions can read each other's directories, because srt allows reads outside `deny_read`.
  - Update 2026-12-23: in the bed, with the `deny_read` entry of
    [ADR-0035](0035-bubblewrap-0-12-sandbox-boundary-and-version-policy.md) (Accepted), a harness
    inside srt no longer sees other runs' directories.
- There is no start-up time limit for ACP `initialize`. A later slice adds it.
- On Windows, grandchildren of the harness can outlive it. Windows is development only.
- There is no `session/cancel` and no cancel API.
- The credential deny-list can miss a name it does not know.
- Windows reserved device names (such as `CON` and `NUL`) are not refused as run ids or agent
  names. Windows is a development platform only.
- arm64 is untested.

## Live run

Test bed: k3s v1.35.0 in a colima VM (Ubuntu 24.04, x86_64). The pod used the sandbox spike's
probe image with the strict settings of ADR-0012: uid 1000, no capabilities, a Localhost seccomp
profile, AppArmor `workcell-srt`, `hostUsers: false` and `procMount: Unmasked`. Versions: srt
0.0.83, Claude Code 2.1.353, claude-agent-acp 0.118.1, opencode 1.19.6. A throwaway driver ran one
agent step through the engine. The model was a local stub that returned a canned tool call (write
a file). No real credentials were used. The only token-like value was the placeholder
`workcell-placeholder-not-a-secret`.

Headline results:

- Real Claude Code under real srt asks the engine before a tool call.
- It does so only because of the settings the engine places in the engine-owned config directory.
  With the file removed it wrote without asking.
- A repo's own `allow` rule did not override it.
- The placeholder was the only credential the model endpoint saw.

Claude Code, launched by the engine under srt:

| Check | Result |
| --- | --- |
| Spawn, ACP initialize, session creation | Work through srt |
| `<home>/.claude/settings.json` | Present, with the exact ask-everything content |
| Environment from the engine | `PATH`, `HOME`, `TMPDIR`, `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_EXECUTABLE`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, plus the model pairs when configured; `LANG` only when the engine has it; no credential names |
| Variables srt added | The list in item 3 |
| `TMPDIR` | srt sets `/tmp/claude`, not writable; the `env TMPDIR=<tmp>` re-assertion works |
| Writes | Allowed in the step working directory, `HOME` and `TMPDIR`; denied in the sessions root outside the own session, another session's directory, `/tmp` and the pod user's home |
| Reads | Another session's file was readable (the recorded limit) |
| Ask before the write, approver allows | `PermissionDecided` (kind `edit`, action `ask`); file written; turn ended normally |
| Ask before the write, approver denies | No file; the turn still completed, with the denied call listed in the step output |
| Control: settings file removed | Claude Code did not ask and wrote the file, so the placed settings make it ask |
| Repo `<cwd>/.claude/settings.json` with `{"permissions":{"allow":["Write"]}}` | Did not override; Claude Code still asked the engine (`"allow":["*"]` is rejected by Claude Code as an invalid rule) |
| Credentials seen by the stub | Only `POST /v1/messages`, each with `Authorization: Bearer` and exactly the placeholder; `srt --debug` showed no other host contacted |
| Processes after each step under srt | None left |
| Sandbox `none`, before the process-group fix | Claude Code child processes survived when the adapter exited by itself; after the fix none survive (re-measured) |
| Files the harness wrote | Its own state under the session home (`.claude.json`, `projects/` and so on); nothing outside the working directory and the session directory |

Model proxy address through srt:

| Check | Result |
| --- | --- |
| Target resolves to a loopback address | srt's proxy refuses it ("resolved to a loopback address") |
| Target resolves to one of the host's own addresses | srt's proxy refuses it |
| Single-label name such as `localhost` | srt's allow-list rejects it |
| Base URL with an IP inside the `NO_PROXY` ranges | The harness bypasses the proxy; with no network interface the step hangs without an error |
| Model endpoint in a separate pod behind a Service name, name in the allowed domains | Works |

The consequence is in item 5: a model proxy in the same container cannot be reached as measured.

opencode 1.19.6, the only opencode in the test image. It is unsupported by decision (item 8).

| Check | Result |
| --- | --- |
| Start with the rule-list `permissions` config the generator emits | Refused ("V2 permissions are not supported by OpenCode V1"); through the engine this shows as the harness exiting at initialize, and the real cause is only in its stderr |
| Older `permission` object form | Starts under srt, asks the engine before the write, and a deny blocks the write |
| No permission config | Does not ask |
| State location | Under the session home (`.local/share/opencode`, `.local/state/opencode`, `.config/opencode`) |
| Calls to a model-list host and a package registry | Blocked by srt; it started anyway |
| Event order | Sends an in-progress tool update before the permission request, so the engine also logs `ToolCallUnasked` for a call that is then asked; on a deny it ends the turn normally, so the step completes with the denial listed rather than ending as permission-denied |

Not tested: opencode 2.x under srt (nothing here confirms or refutes the rule-list form under srt),
a real model round trip, the agentgateway model proxy and egress, and arm64.

## Live run through `serve`, 2026-12-20

Added after acceptance. The decision above is unchanged. This run covers the model round trip and
the agentgateway side that the live run above left untested. The script, the bed and the full
result table are in [`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md).

- Bed: a colima VM (Ubuntu 24.04, kernel 6.8.0-117-generic, k3s v1.35.0+k3s1) and one strict
  ADR-0012 pod. srt 0.0.83, Claude Code 2.1.353, claude-agent-acp 0.118.1, agentgateway 1.8.1,
  the `workcell` binary from this branch. `workcell serve` ran in the pod on 127.0.0.1:8080.
  agentgateway was started by the script.
- A one-step `hello` workflow was submitted with `POST /v1/runs`. It completed in about 3 s. A real
  Claude Code session under srt, with a real subscription token held by agentgateway, wrote
  `/work/hello.txt`. The event log held, in order: run_started, step_started, session_started,
  prompt_sent, permission_decided, turn_ended, step_completed, run_completed. The agent
  permissions (edit allowed, execute denied) needed no change.
- The engine removes the session directory when a run ends. The script copied `srt-settings.json`
  during the run and confirmed it equals what it reproduces from `engine.json`.
- Inside srt, with that settings file, the secret file could not be read and no token-shaped value
  was found in the places searched. The details are in
  [ADR-0020](0020-agentgateway-management-baseline-and-subscription-auth.md).
- Still untested: opencode 2.x under srt, arm64, SELinux hosts, a Docker-only host. One pod, one
  run, amd64.

## Live run in a plain container, 2026-12-20

Added after acceptance. The decision above is unchanged. The same live run was repeated in one
plain Docker container, with no Kubernetes (container mode of
[`scripts/live-e2e/README.md`](../../scripts/live-e2e/README.md)). The sandbox findings are in
[ADR-0012](0012-sandbox-runtime-in-the-pod.md).

- Bed: a Docker host with Docker 29.9.2 and kernel 6.12.118 (recorded in the script's saved
  output). The host's owner reported Debian 13 and rootful Docker, not measured by this run. srt
  0.0.83, Claude Code 2.1.353, agentgateway 1.8.1, the `workcell` binary built from this branch.
- The harness environment contract held unchanged in a container. The session directories, the
  `srt --settings` launch, the settings file the engine writes, `/work`, `/stage` (read-only) and
  `/run/secrets/wce2e` were the same paths as in the pod, on tmpfs and bind mounts instead of
  `emptyDir` and Secret volumes. The same in-container scripts ran without change.
- The `hello` workflow completed within 3 s (the run state was polled at 3 s). Claude Code under srt
  wrote `/work/hello.txt` (20 bytes), and the event log held the same eight events in the same
  order. The srt settings file captured during the run equalled what the script reproduces from
  `engine.json`.
- Inside srt the secret file could not be read, and no token-shaped value was found in the places
  searched.
- srt starts only when the container is run with `--security-opt systempaths=unconfined` (the
  pod's `procMount: Unmasked`). With Docker's default masked paths bubblewrap cannot mount a fresh
  `/proc`.
- Of the items the earlier "Still untested" lines name, this run covers a Docker-only host. Still
  untested: opencode 2.x under srt, arm64, SELinux hosts, a container in its own user namespace.
  One container, one run, amd64.

## Non-goals

- The model proxy and agentgateway configuration.
- Changes to the AppArmor or seccomp profiles (ADR-0012).
- Cancelling a step.
- Deleting the session directories of failed runs.
