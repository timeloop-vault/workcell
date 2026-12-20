# 0016. Workcell config and generator: root YAML, output tree, engine config, named secret references

- Status: Accepted
- Date: 2026-12-19
- Amended: 2026-12-19 (ADR-0018, Accepted, lets a secret reference, a path or a variable name,
  never a value, appear in the generated agentgateway file)
- Amended: 2026-12-20 (ADR-0020, Accepted, adds `model_proxy.gateway.auth` and a fixed management
  block to the generated agentgateway file)

## Context

[ADR-0004](0004-generic-config-and-generator.md) decided that there is one generic config and a
generator that turns it into harness files and the engine's config. It left four things open: the
file format and shape of the generic config, where the generator writes, what the engine config
looks like, and how a secret reference is written.

Other ADRs now need the answers:

- [ADR-0013](0013-harness-permission-policy.md) says the generator writes every harness's config
  so that every tool call asks the ACP client, and that the agent definition carries the
  permission ceiling.
- [ADR-0015](0015-acp-step-executor.md) built the agent table (name to harness and ceiling) in
  engine code, because no config crate existed. It also hardcoded the opencode ask-everything
  value in the engine as a constant.
- Nothing writes the Claude Code settings file. Claude Code asks for every tool call only with a
  `.claude/settings.json` in the session's working directory. opencode asks only through the
  `OPENCODE_CONFIG_CONTENT` environment variable.
- [ADR-0003](0003-no-secrets-in-the-sandbox.md) and
  [ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md) want secrets passed by reference.
  The only reference syntax in the repo is agentgateway's `{file: ...}` form. Nothing says how a
  Workcell config names a secret.

ADR-0004 also asks for config written once, in a generic form. An agent definition that names a
harness breaks that. An environment that allows only one harness would have to edit every agent to
use it. So an agent must not name a harness, and the harness-specific settings must sit somewhere
else in the same file.

The project owner made these choices on 2026-12-19. This ADR records them. It implements ADR-0004
and ADR-0013 and does not restate them.

## Decision

The generator is built as `crates/workcell-config`. It reads one config directory and writes a
fixed output tree. A `workcell generate [--harness <name>] <config-dir> <out-dir>` subcommand in
the binary crate runs it. It prints the harness it used, then one path per written file. An unknown
harness name is a usage error.

### 1. The config is a directory with a small root `workcell.yaml`

The root file is an index: harness-neutral agents, a `harnesses` section, the selected harness and
named secrets. Long content will live as files beside it and be referenced by path. That means
each agent's instruction `.md` files and the skills folder. This slice reads only `workcell.yaml`.

Reason: the owner wants the Agent Skills folder to stay a folder, because it is the one open
standard here. A single file would grow with every instruction text. The root-index form keeps
prose out of the YAML and still gives one place to read the whole shape.

This is the test fixture `crates/workcell-config/tests/fixtures/sample/workcell.yaml`. Its golden
output is shown under "The engine config" below.

```yaml
version: 1
harness: claude-code            # required: claude-code | opencode
harnesses:                      # optional; keys are harness names
  claude-code:
    command: claude-agent-acp   # optional; default per harness
    args: []                    # optional; default per harness
    env: [EXAMPLE_FLAG]         # optional; names passed through from the engine's environment
  opencode:
    command: opencode
    args: [acp]
agents:
  coder:
    permissions:                # ceiling, ADR-0013: ACP tool kind -> allow | ask | deny
      read: allow
      search: allow
      edit: ask
      execute: ask
  reviewer:
    permissions:
      read: allow
      search: allow
secrets:
  example-model-key:
    file: /run/secrets/example-model-key
  example-git-token:
    env: EXAMPLE_GIT_TOKEN
```

Agents are harness-neutral. An agent holds only content that means the same on every harness: the
permission ceiling now, instructions and skills later. It has exactly one field, `permissions`.
Everything tied to a harness lives in the top-level `harnesses` section, one entry per harness,
side by side in the same file. Each entry holds launch settings now: `command`, `args` and `env`.
Later it can hold things tied to a harness or a provider.

The top-level `harness` selects the one in use. `workcell generate --harness <name>` overrides it
for one run. One harness per config for now: every agent runs on the selected harness, and there
is no per-agent pin. The engine config still has a harness per agent, so mixing harnesses can come
later without an engine change.

The input is YAML, parsed with `serde-saphyr`. The workflow file is YAML and the crate is already a
workspace dependency. The parse is strict: an unknown field is rejected at every level. `version`,
`harness` and `agents` are required. `harnesses`, `secrets` and an agent's `permissions` are
optional. A `harness`, `command`, `args` or `env` field on an agent is an unknown-field error.

The `harnesses` keys are the engine's harness names, `claude-code` and `opencode`. An unknown key
is a parse error. The selected harness does not need an entry. Its defaults apply. In an entry,
`command`, `args` and `env` are optional. `env` lists names passed through from the engine's
environment. An agent's `permissions` is the ceiling of ADR-0013: ACP tool kind to `allow`, `ask`
or `deny`.

Harness defaults:

- `claude-code`: command `claude-agent-acp`, args `[]`. `CLAUDE_CODE_EXECUTABLE` is always passed
  through.
- `opencode`: command `opencode`, args `["acp"]`.

The permission kinds and actions are the engine's `PermissionKind` and `PermissionAction`. A kind
that is not listed is denied by the engine, as ADR-0013 says.

Validation gives a typed `ConfigError`, one variant per case, each naming the agent, harness or
secret where one applies:

- A YAML or shape error. This includes an unknown field (an agent's `harness` among them), an
  unknown harness, kind or action, and a secret with no source or two sources.
- A `version` other than 1.
- An agent or secret name that is empty or does not match `[A-Za-z0-9_-]+`.
- A duplicate agent or secret name. A repeated YAML key fails and never means last one wins.
- The per-harness checks below run for every `harnesses` entry, selected or not, so that
  switching the selection cannot surface a new error. Each error names the harness:
  - An empty `command`.
  - An `env` name that does not match `[A-Za-z_][A-Za-z0-9_]*`. A secret `env:` name must match
    it too.
  - An `env` list that contains `OPENCODE_CONFIG_CONTENT`. The name is reserved because the
    generator sets it.
  - An `env` list that contains the `env:` source of any secret. That would carry a secret into
    the sandbox, which ADR-0003 forbids.
- An empty secret `file:` path.
- A secret entry must be a map with exactly one source, `file` or `env`. Any other shape fails
  with a fixed message that echoes nothing from the input, so a secret value written inline by
  mistake never reaches an error message.
- For mistakes outside `secrets`, the YAML parser's message is kept and can quote the offending
  text, for example an unknown harness name. Those fields are not where secrets belong, and the
  wording helps find the mistake. A secret pasted into such a field would be quoted in the error.
- The reserved-name check and the check that a pass-through name equals a secret's `env` source
  compare environment variable names without regard to case.

### 2. The engine owns the shared types

`workcell-engine` defines the permission types and the engine config type, with its loader. The
generator writes that exact type, so the file it writes and the file the engine reads cannot
drift. `workcell-config` depends on `workcell-engine`.

Reason: the engine already owns `PermissionKind` and `PermissionAction`. It would otherwise import
its own policy vocabulary from another crate. A third types crate would hold a handful of types.

This changes one detail of ADR-0015. The opencode ask-everything value now comes from the engine
config, not from an engine constant. The constant `OPENCODE_ASK_ALL` goes away, and the canonical
text lives in the generator. Also, `Opencode::new()` and `with_command` no longer set the
ask-everything config. A harness built in code, instead of from a loaded engine config, therefore
gets an opencode that does not ask. The engine's refusal covers only `EngineConfig::from_json`, and
the constructors carry a doc warning. ADR-0015 is Accepted. It keeps its text and gains only a
pointer note to this ADR; this ADR records the change.

### 3. The generator writes permissions and launch only

For the selected harness it writes the ask-everything permission config of ADR-0013, and it writes
the launch data into the engine config. It binds every agent to the selected harness: each agent
in `engine.json` gets that harness, its command, args and pass-through names, and its own
permission ceiling. It writes no instructions, skills, MCP servers or model choice in this slice.

Reason: permissions and launch are what ADR-0013 and ADR-0015 are waiting for. The rest has no
consumer yet and several open mapping questions.

### 4. No agentgateway config in this slice

The generator does not write proxy config. The seam is left open and Figure 2 shows it as later.

Reason: the proxy config belongs to the slice that builds the proxies. It needs the named secrets
to be consumed, which nothing does yet.

### 5. Secrets are named, each with exactly one source

A top-level `secrets:` map gives each secret a name. Each secret has exactly one source: `file:
<path>` or `env: <NAME>`. The schema has no field that can hold a secret value. In this slice
secrets are parsed and validated, and they appear in no generated file.

Reason: one list of named secrets is the one place to audit. Inline `{file: ...}` sources, written
wherever a secret is used, would scatter the sources. The two source kinds match what agentgateway
accepts (ADR-0009), so the later proxy slice can map them without a translation layer.

### 6. The generator writes a fixed output tree only

It does not place the Claude Code settings file in a session's working directory. The session
directory is chosen per workflow step, so the generator cannot know it. ADR-0015 says a harness
writes no config files. The harness environment contract (home and config directories) is a later
slice.

The output tree has relative paths with forward slashes, LF line endings and a trailing newline:

- `engine.json`: always. The engine config, as pretty-printed JSON.
- `claude-code/.claude/settings.json`: only when `claude-code` is the selected harness. Content:
  `{"permissions":{"ask":["*"],"defaultMode":"default"}}`.
- `opencode/opencode.json`: only when `opencode` is the selected harness. Content:
  `{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}`. This file is a reference copy
  for review. opencode receives the same text through the `OPENCODE_CONFIG_CONTENT` pair in
  `engine.json`, and nothing reads the file.

Both documents come from ADR-0013. They are the same for every agent, workflow and step. The
output is deterministic: maps are ordered, files are returned sorted by path, and there are no
timestamps or absolute paths. The same config with the other harness selected gives a different,
equally deterministic tree.

Until the later slice places the Claude Code file, a real Claude Code session still does not ask.
opencode works, because the engine passes its config through the environment (next section).

### The engine config

The engine config is JSON, because `serde_json` is already a dependency and gives stable output.
It lives in a new engine module, with a loader (`EngineConfig::from_json` and `agent_table()`)
that can replace the agent table built in code. The loader is built and tested but not yet wired
into a running engine. No new external crate enters the workspace. `workcell-config` now depends
on `workcell-engine` and on the existing workspace crates `serde`, `serde_json`, `serde-saphyr`
and `thiserror` (to parse the input, write the engine config and give typed errors). `workcell`
depends on `workcell-config`.

The `permissions` keys follow the engine's enum order (read, search, edit, delete, move, execute,
fetch, think, other), not alphabetical order.

The sample below is the output for the sample `workcell.yaml` with `harness: claude-code`. Both
agents are bound to `claude-code` and each keeps its own permissions. It is the golden output at
`crates/workcell-config/tests/fixtures/sample/expected/engine.json`. A second golden tree,
`crates/workcell-config/tests/fixtures/sample/expected-opencode/`, is the output for the opencode
selection. In it both agents run on opencode with command `opencode`, args `["acp"]` and the
`OPENCODE_CONFIG_CONTENT` pair, and only `opencode/opencode.json` is written beside `engine.json`.

```json
{
  "version": 1,
  "agents": {
    "coder": {
      "harness": "claude-code",
      "command": "claude-agent-acp",
      "args": [],
      "env_passthrough": [
        "CLAUDE_CODE_EXECUTABLE",
        "EXAMPLE_FLAG"
      ],
      "env_fixed": {},
      "permissions": {
        "read": "allow",
        "search": "allow",
        "edit": "ask",
        "execute": "ask"
      }
    },
    "reviewer": {
      "harness": "claude-code",
      "command": "claude-agent-acp",
      "args": [],
      "env_passthrough": [
        "CLAUDE_CODE_EXECUTABLE",
        "EXAMPLE_FLAG"
      ],
      "env_fixed": {},
      "permissions": {
        "read": "allow",
        "search": "allow"
      }
    }
  }
}
```

- The generator sorts and de-duplicates `env_passthrough`.
- For an opencode agent, `env_fixed` carries `OPENCODE_CONFIG_CONTENT` with the ask-everything
  text. This is how the opencode config reaches opencode: the engine passes the fixed pair to the
  child, as ADR-0015 already does for fixed pairs.
- Safety net: at load (`EngineConfig::from_json`), the engine refuses an engine config in which an
  opencode agent has no `OPENCODE_CONFIG_CONTENT` in `env_fixed`, or in which the value does not
  parse as a JSON object. That opencode would not ask, and ADR-0013 depends on every harness
  asking.
- Secrets never appear in `engine.json`.

## Alternatives considered

- **One TOML file.** It would add a dependency and a second config language next to the workflow
  YAML. Nothing in the content needs TOML.
- **One file per agent.** More loading code and cross-file validation now. The root-index form
  keeps prose out of the YAML anyway, so the size worry does not apply.
- **Everything inline in one YAML.** The file grows with every instruction text and skill. The
  owner wants skills to stay a folder.
- **Shared types in the config crate.** The engine would import its own policy vocabulary from
  another crate, and the engine would depend on the generator.
- **Shared types in a third types crate.** A new crate for a handful of types.
- **Inline `{file: ...}` secret sources where a secret is used.** There would be no single list to
  audit, and the same secret could be written two ways.
- **The engine writes the Claude Code settings into each session directory.** It writes into the
  workspace and could overwrite a repo's own `.claude/settings.json`. It also belongs to the
  harness environment contract, which is a later slice.
- **Generate agentgateway config now.** It belongs to the proxy slice, and no consumer for the
  named secrets exists yet.
- **A harness named on each agent, as first built.** Switching harness means editing every
  agent. It contradicts ADR-0004, which asks for config written once in a generic form.
- **Selection only on the command.** The file alone would no longer say what runs, and every
  caller would have to pass the flag.
- **Selection only in the file.** Switching would mean editing the config, which is the edit this
  design tries to avoid.
- **An optional per-agent harness pin now.** It works against switching everything at once, and
  the override would need a rule for pinned agents. No workflow needs mixing yet.

## Consequences

Easier:

- The agent table and its permission ceilings can come from a file, not from engine code. A config
  change then needs no Rust change.
- The two ask-everything documents have one canonical home in the generator. The engine no longer
  carries a copy.
- The generator is a pure function of the config directory, so its output can be compared in
  tests and checked in review.
- The secret schema has no field for a value, so a value cannot be committed by mistake through
  the config.
- Switching harness is one word in the file or one flag. No agent is edited.

Still missing or harder:

- Agent definitions are portable in definition, not identical in behaviour. The ceiling by tool
  kind carries over, but harnesses differ. opencode sends all MCP calls through one tool and ends
  the turn on a deny. Claude Code continues. See ADR-0013.
- A mixed-harness workflow is not expressible yet. The engine config could hold it, but the input
  has no per-agent pin.
- Generating for another harness into the same output directory leaves the previous harness's
  file behind, because `write_tree` does not remove files.
- A real Claude Code session still does not ask. The settings file is generated but nobody places
  it in the session directory until the harness-environment slice.
- Secrets have no consumer until the proxy slice. They are validated and then dropped.
- `engine.json` carries the opencode config text as an escaped string, so the engine config holds
  a copy of harness-specific content.
- Adding a harness means a generator change and a new engine `HarnessKind` variant.
- `workcell-config` depends on `workcell-engine`, so the generator cannot be built without the
  engine.
- Only `workcell.yaml` is read. Instruction files and skills are not.
- The engine can load `engine.json`, but nothing runs that path yet. The loader is built and
  tested, and no running engine builds its executor from the file. The control plane will wire it.
  The `workcell` binary has only `generate`.
- A harness built in code gets an opencode that does not ask (see Decision, section 2). Only the
  load path enforces the safety net.
- A secret pasted into a field outside `secrets` is quoted in the YAML parser's error message.
- `write_tree` does not remove files from an earlier run, and it can leave a partial tree if a
  write fails.

## Non-goals

- Agent instructions, skills, MCP servers and model choice. The root file will reference them by
  path later.
- agentgateway config for the MCP proxy, the model proxy and the egress.
- Placing any generated file inside a session's working directory.

## Open questions

These wait on a later slice.

- Who places the Claude Code settings file in the session directory, and where harness home and
  config directories live. This is the harness-environment slice.
- How the proxy slice consumes the named secrets, and how the egress allowlist is configured.
- How referenced instruction files and skills are mapped per harness.
- Whether and how an agent may be pinned to a harness. This waits on a real need for
  mixed-harness workflows in a later slice.
