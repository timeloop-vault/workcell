# Spike: permission policy

Throwaway. Evidence for the permission policy ADR. It drives an ACP harness (opencode or Claude
Code) and answers every `session/request_permission` from a small generic policy file written in
Workcell's own vocabulary. For each request it logs what the request carried and how the policy
resolved it. It starts as a copy of the parts of [`../acp-drive`](../acp-drive/README.md) it needs
(spawn, initialize, `session/new`, prompt, update printing, event log, cancel).

## Build

```
cargo build
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

This is a standalone Cargo project (empty `[workspace]`), not a member of the repo workspace.

## Usage

```
cargo run -- run --agent opencode|claude --cwd <scratch>/work --prompt "<text>" \
  --policy-file <scratch>/policy.json --events <scratch>/events.jsonl \
  [--agent-cmd "<command line>"] [--cancel-after <secs>] \
  [--ask-hold-secs <N>] [--ask-answer allow|deny] \
  [--mcp-server "demo=node <repo>/spikes/permission-policy/mcp-echo/server.mjs"]
```

- `--agent-cmd` replaces the default agent command line.
- `--cancel-after` sends `session/cancel` after N seconds, even if a request is still held.
- `--ask-hold-secs` (default 0): an `ask` request is held open this long, as a stand-in for a
  human. Other requests and updates are processed meanwhile.
- `--ask-answer` (default `deny`): what the simulated human answers after the hold.
- `--mcp-server` (repeatable): `<name>=<command line>`. Passed as a stdio server in
  `session/new`. A bare command name is resolved through `PATH` to an absolute path, because ACP
  requires one. Arguments are split on whitespace (no quoting).

The test MCP server `mcp-echo/server.mjs` needs only Node. It has one tool, `echo`, that returns
its `text` argument.

## Policy file

```json
{
  "default": "deny",
  "kinds": { "read": "allow", "edit": "ask", "execute": "deny", "fetch": "deny" },
  "mcp": { "demo/echo": "allow" }
}
```

- Actions: `allow`, `deny`, `ask`.
- `kinds` keys are ACP tool-call kinds (`read`, `edit`, `delete`, `move`, `search`, `execute`,
  `think`, `fetch`, `other`, ...), taken from the `kind` of the request's `toolCall`.
- `mcp` keys are `<server>/<tool>`. The identity is matched best-effort, in this order: the
  `name` field, strings under `_meta`, the `title`, strings under `rawInput`, and a
  `rawInput` server plus tool pair. Accepted spellings are `mcp__s__t`, `s_t`, `s/t`, `s:t`,
  `s.t` and `s__t`. The title is matched as a substring, other fields exactly. The log says
  which field matched, or that no identity was found.
- Resolution order: matching `mcp` rule, then `kinds` entry, then `default`.

Answers are chosen by option kind, never by id or position: `allow` selects `allow_once`, `deny`
selects `reject_once`. If the needed kind is not offered, the spike logs it and answers with the
closest reject, or `Cancelled` when there is none.

## Event log

`--events` writes JSON Lines. The raw JSON-RPC lines are logged as in acp-drive. In addition:

- `permission_decision`: one per request, with timestamp, `toolCallId`, `kind`, `title`,
  which optional fields were present (presence only, plus `rawInput` top-level key names, never
  values), option kinds offered, matched rule, MCP identity source, decision, `hold_ms`,
  `answer_ms` (request received to answer sent) and whether `session/cancel` had been sent before
  the answer.
- `cancel_sent`: when `--cancel-after` fired, with the count of pending permission requests.
- `run_summary`: final `stopReason` and the peak count of concurrent pending requests.

The raw lines still contain full payloads, so keep event logs out of the repo.

## Findings

Live runs on Windows, 2026-12-19. opencode 2.5.1, Claude Code 2.1.353, adapter
`@agentclientprotocol/claude-agent-acp` 0.118.1, Node 22. The resulting ADR is
[ADR-0013](../../docs/adr/0013-harness-permission-policy.md).

### Config under test ("ask for everything")

- opencode, env for the child: `OPENCODE_CONFIG_CONTENT` set to
  `{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}`, plus a `model` key for a
  reachable hosted model.
- Claude Code: `<cwd>/.claude/settings.json` set to
  `{"permissions":{"ask":["*"],"defaultMode":"default"}}`.

Note: the opencode form with the `permissions` rule list is exactly what was run live on opencode
2.5.1, and it produced the requests. The older `permission` object form used in `spikes/acp-drive/`
was not re-tested here.

### Run 1: coverage (policy allow-all)

Every ordinary tool produced a request on both harnesses, with a usable ACP `kind`.

| Tool (opencode) | Asked | Kind | rawInput keys |
| --- | --- | --- | --- |
| read | yes | read | path |
| grep | yes | search | pattern |
| write | yes | edit | path, content (diff block) |
| edit | yes | edit | path, oldString, newString |
| shell | yes | execute | command, cwd |
| webfetch | yes | fetch | url |

| Tool (Claude Code) | Asked | Kind | rawInput keys |
| --- | --- | --- | --- |
| Read | yes | read | file_path |
| Grep | yes | search | pattern |
| Write | yes | edit | file_path, content |
| Edit | yes | edit | file_path, old_string, new_string, replace_all |
| Bash | yes | execute | command, description |
| WebFetch | yes | fetch | url, prompt |
| ToolSearch | yes | other | (the model's own step to load an MCP tool) |

- Option kinds offered: opencode `allow_once`, `allow_always`, `reject_once`. Claude Code
  `allow_once`, `reject_once` (ToolSearch also offered `allow_always`).
- MCP on Claude Code: kind `other`, title `<server>: <tool>`, `_meta.claudeCode.toolName` =
  `mcp__<server>__<tool>` and `_meta.claudeCode.mcpServer.name`. The tool can be identified.
- MCP on opencode: there is no per-tool MCP call. All MCP goes through one code-execution tool
  named `execute`, kind `other`, `rawInput` `{code}` only, no `_meta`. The server and tool appear
  only inside the code string, as `tools.<server>.<tool>(...)`. The call itself asked (same three
  options). Its discovery call, `search("<query>")` through the same tool, ran with no request.

### Run 2: policy

Policy: default deny; read and search allow; edit deny; execute ask (answered allow); MCP
`demo/echo` allow.

- opencode: the first request (write, kind `edit`) was denied. The turn ended at once with
  `stopReason` `cancelled`. Nothing else was attempted. No file.
- Claude Code: the write was denied, Bash asked and was allowed, ToolSearch (kind `other`) hit the
  default deny, and the model gave up on MCP. `stopReason` `end_turn`. No file. A rerun with
  `other: allow` let ToolSearch through, and the MCP call matched and was allowed.

### Runs 3 to 6

| Run | What | Result |
| --- | --- | --- |
| 3. Hold | One request held 20 s, then allowed | Turn completed normally, file created, both harnesses |
| 4. Cancel while held | Hold 30 s, cancel at 5 s | Turn ended `cancelled` 47 ms (opencode) and 54 ms (Claude Code) after `session/cancel`. No file. |
| 5. Parallel | Several tool calls wanted at once | Requests arrived one at a time on both (peak pending 1, also with a 4 s hold; next request 4 to 13 ms after the previous answer). Denying one did not reject the others. opencode ended `cancelled`, Claude Code `end_turn`. |
| 6. Config leak (opencode) | `OPENCODE_CONFIG_DIR` pointed at an allow-everything config, ask-everything content kept | Requests still arrived: the content config won. Login still worked with the relocated config dir. |

The spike exited at the cancel in run 4, so a late answer after cancel is untested.

### From docs and source, not run live

- Claude Code evaluates deny, then ask, then allow. An ask rule from any settings level beats an
  allow, also in bypass mode. A bare-name deny removes the tool from the model's context.
- opencode: "allow always" saves a standing project allow. System-managed config cannot be
  excluded by env.

### Limitations

Windows only. Not run under srt. Holds longer than 30 s untested. A late answer after cancel
untested. Subagent tools not exercised. Claude Code user-config override not tested live. Event
logs are not committed.
