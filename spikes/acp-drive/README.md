# spikes/acp-drive

Throwaway CLI that drives opencode and Claude Code over stdio ACP as the client. It answers
spike B: can the Rust engine drive both harnesses, can it resume them, and how does an agent
step look in the workflow format. The proposed ADR is in [ADR-proposal.md](ADR-proposal.md).

## Build

```
cargo build
```

This is a standalone Cargo project (empty `[workspace]`), not part of the root workspace.

## Usage

```
# capabilities only, no model call
cargo run -- caps --agent opencode

# new session, one prompt, log every protocol event
cargo run -- run --agent opencode --cwd <scratch> --prompt "list the files" \
  --policy deny --events <scratch>/opencode.jsonl

# cancel after 5 seconds (expect stopReason cancelled)
cargo run -- run --agent claude --cwd <scratch> --prompt "count to 100" --cancel-after 5

# reattach in a new process (--mode resume|load)
cargo run -- resume --agent claude --cwd <scratch> --session-id <ID> \
  --prompt "what did I just ask?" --mode load
```

`--agent-cmd "<command>"` replaces the default agent command. `--policy allow|deny` picks
permission options by kind (never by position). The default policy is `deny`. `--events <file>`
appends one JSON object per protocol event.

## Prerequisites

- opencode 2.5.1, logged in (`opencode auth login`).
- Node 22+ (Claude Code runs through `npx -y @agentclientprotocol/claude-agent-acp@0.118.1`).
- Claude Code 2.1.327 or newer, logged in. Set `CLAUDE_CODE_EXECUTABLE` to your local `claude`
  binary path.
- On Windows the spike spawns `npx.cmd` directly.

## Child shutdown

The SDK's `AcpAgent` closes the agent's stdin when `connect_with` returns, waits one second for
a clean exit, then kills the process (Windows: kill; Unix: SIGTERM then SIGKILL to the process
group). Dropping the connection kills it at once. During the live runs an external PowerShell
script (not the spike) polled the descendant process tree every 0.5 s and found no leftover
process in any run. The trees were:

- opencode: three `opencode.exe` plus `conhost`.
- claude: `cmd` (npx), then `node`, plus `conhost`.

## Findings

Figure: one agent step as seen on the ACP wire. It renders the findings below; the text is
authoritative and the figure is non-normative.

```mermaid
sequenceDiagram
    participant E as Engine (ACP client)
    participant H as Harness (opencode or claude adapter)
    participant L as EventLog (SQLite)
    E->>H: spawn child process, stdio
    E->>H: initialize
    H-->>E: capabilities, agentInfo
    E->>L: log harness kind, version, capabilities
    E->>H: session/new (cwd)
    H-->>E: sessionId
    E->>L: log sessionId
    E->>H: session/prompt
    E->>L: log prompt, state sent
    loop until the prompt result
        H-->>E: session/update (tool_call, tool_call_update, agent_message_chunk)
    end
    H->>E: session/request_permission
    Note over E: policy picks an option by kind
    E-->>H: allow_once or reject_once
    E->>L: log request and decision
    H-->>E: prompt result (stopReason)
    E->>L: log stopReason
    E->>H: session/close
    Note over E,H: connect_with returns, stdin closes, child exits
    alt engine restarted mid-step
        E->>H: respawn and initialize
        E->>H: session/resume (or session/load)
        H-->>E: replayed session/update, load only
        E->>H: session/prompt again (unfinished prompt)
    end
```

In the figure the permission request is drawn after the update loop. On the wire it arrives
between updates, while a tool call is pending.

### Q1. Can Rust drive both harnesses over stdio ACP?

Yes. Evidence:

- The crate is `agent-client-protocol` 5.9.0 (schema 1.25.0, MSRV 1.88, edition 2024). The spike
  uses the `process` feature only and the stable v1 API. Nothing needed an unstable feature:
  `session/resume` and `session/close` are stable. No hand-rolled JSON-RPC client is needed.
- API note: 5.x has no `Client` trait and no `ClientSideConnection`. It uses a builder:
  `Client.v1().on_receive_notification(...).on_receive_request(...).connect_with(AcpAgent,
  |conn| ...)`. `AcpAgent::with_debug` gives the raw lines for the event log.
- The client advertises no fs or terminal capabilities, so the agents use their own tools.
- Launch commands: `opencode acp` (opencode 2.5.1, native). Claude Code needs the adapter
  `npx -y @agentclientprotocol/claude-agent-acp@0.118.1`, with `CLAUDE_CODE_EXECUTABLE` pointing
  at the local `claude` binary (2.1.327 or newer is required). The old
  `@zed-industries/claude-code-acp` is deprecated (renamed).
- Child shutdown is clean, see above.

Live results, Windows, 2026-12-18:

| Step | opencode | claude |
|---|---|---|
| caps | loadSession true. sessionCapabilities: list, delete, additionalDirectories, resume, close. authMethods: `opencode-login`. Cold start 1.2 s | loadSession true. sessionCapabilities: the same plus systemPrompt and title. authMethods: none (its `auth` capability has status and logout). Cold start 9.8 s |
| prompt, allow policy (create hello.txt) | end_turn, file created, 7.5 s. Tool call kind edit | end_turn, file created, 7.3 s. Tool call kind edit |
| cancel after 4 s | stopReason `cancelled`, 16 ms after `session/cancel` | stopReason `cancelled`, 14 ms after `session/cancel` |
| resume, new process | ok, no replay. Answered correctly that hello.txt was asked for | ok, no replay. Answered correctly |
| load, new process | ok. 8 updates replayed before the response. Answered correctly | ok. 6 updates replayed before the response. Answered correctly |
| permission, allow | 2 requests (write, then a shell read-back). end_turn, file created | 1 request. end_turn, file created |
| permission, deny | rejected both. Turn ended with stopReason `cancelled`, no message, no file | rejected. The agent explained the write was denied. stopReason end_turn, no file |

The spike's permission handler answers each request immediately, so none is pending when
`session/cancel` goes out. A request that arrives after the cancel is answered `Cancelled`.
Holding a request open while the user decides is untested.

Method sequence for one step (out is client to agent, in is agent to client):

- opencode: out `initialize`; in `initialize`; out `session/new`; in `session/new`; in
  `session/update` (available_commands_update); out `session/prompt`; in `session/update` x6
  (session_info_update, usage_update, tool_call, tool_call_update x2, agent_message_chunk); in
  `session/prompt` result end_turn; out `session/close`; in `session/close`.
- claude: the same shape. It also sends non-standard notifications `_auth/status_update` and
  `auth/status_update` before the `session/new` result, and `quota/status_update` interleaved
  with the updates.

Trimmed raw lines for a permission request and the engine's reply:

```
in  {"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"toolCall":{"toolCallId":"toolu_...","status":"pending","rawInput":{"file_path":"<scratch>\\hello.txt","content":"hi"},"title":"Write hello.txt","kind":"edit","content":[{"type":"diff","path":"<scratch>\\hello.txt","oldText":null,"newText":"hi"}]},"options":[{"optionId":"allow-once","name":"Yes","kind":"allow_once"},{"optionId":"reject","name":"No","kind":"reject_once"}]}}
out {"jsonrpc":"2.0","id":0,"result":{"outcome":{"outcome":"selected","optionId":"reject"}}}
```

#### Key security finding

With the existing local configs, neither harness ever asked for permission. The write went
through even under the deny policy. Requests only arrived after forcing "ask" in harness config:

- opencode: env `OPENCODE_CONFIG_CONTENT={"permission":{"edit":"ask","bash":"ask"}}`.
- claude: a project file `<cwd>/.claude/settings.json` with
  `{"permissions":{"ask":["Write","Edit","Bash"]}}`.

So if Workcell is to enforce a per-step permission policy, it would need to own the harness
config (written by the generator of ADR-0004, with user or global config kept out). That
policy is deferred to a later ADR; see the ADR proposal's open questions. Config leaking in is
not hypothetical: user-level Claude settings did leak into the session, and the user's own Claude
config injected an extra agent message. The sandbox (srt, ADR-0003) remains the actual
boundary. ACP permission is a policy layer on top of it, not a substitute.

Also note: the default model in the local opencode config was unreachable, so the runs used
`OPENCODE_CONFIG_CONTENT` to pick a hosted opencode model for the child process only.

### Q2. Resume

Both harnesses support `session/resume` (no replay) and `session/load` (replays history as
`session/update` before responding). Both worked from a fresh process, which is what an engine
restart is. The history lives in the harness's own store, not in the engine:

- opencode: `~/.local/share/opencode/opencode.db` (SQLite plus WAL).
- claude: `~/.claude/projects/<encoded-cwd>/<sessionId>.jsonl`.

Consequences:

- Those stores must persist across a container restart, on a persistent volume. Workcell must
  set the per-harness HOME and config dirs.
- A turn that was in flight when the engine died is lost, so the engine re-sends the prompt.
  ADR-0007 already says steps must tolerate re-running.
- The spike's own event log (`--events`) is unredacted. Its `payload_summary` field holds the
  full raw JSON-RPC line, including prompt text and file contents, so it is for local runs
  only. The engine's own event log stores only the fields listed next, and never secret values.
- The engine's event log must store, per agent step:
  - the harness kind and version (agentInfo);
  - the launch spec (command, args, env var names, never secret values);
  - the cwd;
  - the sessionId;
  - the capabilities seen;
  - each prompt sent, with its turn state (sent, or the stopReason);
  - the permission requests and the decisions taken (option kind);
  - the final stopReason and an output summary.

  It does not need the full update stream for resume. Keeping it is optional, for audit.

Resume algorithm:

1. Spawn the harness.
2. `initialize`.
3. If `sessionCapabilities.resume`, call `session/resume`. Else if `loadSession`, call
   `session/load`. Else start a new session and replay the prompt.
4. Re-send the last unfinished prompt.

### Q3. Workflow construct

Proposal: a custom `call` task, `call: agent-session:1.0.0@default`, with its arguments in
`with`. Research facts:

- The latest spec is the Open Workflow Specification v1.1.0 (2026-11-12). The repo moved to
  <https://github.com/open-workflow-specification/specification>. v1.0.3 has the same catalog
  text and the same `CallFunction` shape.
- The `CallFunction` schema accepts any `call` name except the built-ins (asyncapi, grpc, http,
  openapi, a2a, mcp), and its `with` allows additional properties.
- The catalog form is `{name}:{version}@{catalog}`. The `default` catalog is runtime-owned: how
  its resources are stored and resolved is entirely up to the runtime.
- `run` has exactly four variants (container, script, shell, workflow). The schema has
  `unevaluatedProperties: false`, so it allows no custom kind. `run` is also one-shot over
  stdout, with no session or permission round-trip.
- `use.extensions` only wraps existing tasks with before and after hooks. It cannot add a task
  type.
- `call: a2a` is for A2A servers, not ACP over stdio.
- Tasks reject unknown keys. `metadata` and `with` are the open extension points.

Example, not validated against the schema:

```yaml
document: {dsl: '1.1.0', namespace: example, name: agent-demo, version: '0.1.0'}
do:
  - implement:
      call: agent-session:1.0.0@default
      with:
        agent: opencode            # or claude-code
        prompt: "Fix the failing test in ${ .repo }"
        cwd: /workspace/example
        permissions: {default: deny, allow: [read, edit], ask: [bash]}  # reserved; see permission ADR
      timeout: {after: {minutes: 30}}
      output:
        as: '${ {summary: .summary, changed: .files} }'
      export:
        as: '${ $context + {lastAgent: .summary} }'
```

A session lives inside one task. A follow-up step that continues a session passes
`session: ${ $context.lastSession }` in `with`. That is engine behaviour, not spec behaviour.

### Q4. Differences the engine must abstract

| Aspect | opencode | claude |
|---|---|---|
| Launch | native binary | adapter needing Node 22+ (relevant to spike A's Node question) |
| Auth methods | `opencode-login`; `authenticate` collects nothing | none listed; login done outside ACP |
| Model selection | config option or env override | config option or env override |
| Permission options | once / always / reject (allow_once, allow_always, reject_once) | allow-once / reject (allow_once, reject_once), no always |
| Effect of a deny | ends the turn with `cancelled` | turn continues and ends with `end_turn` |
| Parallel permission requests | yes | one at a time in our run |
| Request content | bare title | rawInput plus a diff content block |
| Extra notifications | `agent_thought_chunk`; `session/new` returns configOptions with a model list | non-standard `auth/status_update`, `quota/status_update` |
| Cold start | 1.2 s | 9.8 s |
| Concurrent prompts per session | not allowed (docs) | not tested |

Rules for the engine:

- Choose permission options by kind, never by id or position.
- Ignore unknown update and notification kinds.

## Reproduce

1. Build: `cargo build` in this directory.
2. Prerequisites: log in to opencode and Claude Code, install Node 22+, and set
   `CLAUDE_CODE_EXECUTABLE` to the local `claude` binary.
3. Make an empty scratch dir, for example `<scratch>`. Use it as `--cwd`.
4. To force permission requests (otherwise local config may allow everything):
   - opencode: set the env var for the child only, for example
     `OPENCODE_CONFIG_CONTENT='{"permission":{"edit":"ask","bash":"ask"}}'`. If your default
     model is unreachable, add a `model` key for a hosted one in the same JSON.
   - claude: write `<scratch>/.claude/settings.json` containing
     `{"permissions":{"ask":["Write","Edit","Bash"]}}`.
5. Run, in order, once per `--agent opencode|claude`:

```
cargo run -- caps   --agent <agent>
cargo run -- run    --agent <agent> --cwd <scratch> --policy allow \
  --prompt "create hello.txt containing hi" --events <scratch>/allow.jsonl
cargo run -- run    --agent <agent> --cwd <scratch> --policy deny \
  --prompt "create hello.txt containing hi" --events <scratch>/deny.jsonl
cargo run -- resume --agent <agent> --cwd <scratch> --session-id <ID> --mode resume \
  --prompt "what file did I ask for?"
cargo run -- resume --agent <agent> --cwd <scratch> --session-id <ID> --mode load \
  --prompt "what file did I ask for?"
cargo run -- run    --agent <agent> --cwd <scratch> --cancel-after 4 \
  --prompt "count slowly to 100"
```

Take `<ID>` from the output of a `run`. Delete hello.txt between the allow and deny runs.

6. Optional, Windows: check that no child process survives. After a run, list the spike's
   recorded descendant PIDs with
   `Get-CimInstance Win32_Process | Where-Object ParentProcessId -eq <spike pid>`, repeated
   recursively for each child found, and check that none is still alive.

## Known spike limitations

- The update printer shows "?" for a tool_call with no status field (the spec default is
  pending).
- Non-ASCII titles may print garbled on the Windows console.
- Tested on Windows only.
- Live permission tests used forced-ask configs.
