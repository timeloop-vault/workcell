# Spike: run a cell's work on a remote machine through a tool server

This spike sent a game project from a Linux cell side to a Windows machine with a GPU. It ran the
game for a short scripted session and brought back the log and a screenshot. It did this in two
ways. It is stage 1 of "Platforms and hardware" in the [roadmap](../../docs/roadmap.md), and the
first spike of [platforms-and-hardware.md](../../docs/platforms-and-hardware.md).

**Verdict: both ways work end to end.** Way (a), a pushed commit with a tool server on the target,
took 77.6 s from edit to result (warm, median of 3). Way (b), SSH from the cell with a direct
transfer of the workspace, took 75.6 s. Way (b) installs no spike software on the target and gives
job code no credential, but a cancel there does not stop the remote process. Way (a) stops the
game on cancel and lease expiry, but job code can read the server's credential files. The run and
frame capture dominate both. In a separate sandbox test with a dummy job, either way needed one
added loopback entry in the sandbox allow-list.

See also: [ADR-proposal.md](ADR-proposal.md) and the
[illustrated explainer](../../docs/explainers/remote-tools-spike.html).

Each result is marked **Measured** (run in this spike), **Read** (in documentation) or
**Inferred**. All measurements are from 2026-12-23.

## What was run

The game is SpellClimb, a Godot 4.7.2 game in a private repository of the project owner.

- **Target:** a personal Windows 11 PC with an NVIDIA GPU (trust class `personal`, opt-in). The
  spike account is `wcspike`, the work root `C:\spike-work`.
- **Cell side:** WSL 2 Debian 12 on the same PC. There was no container and no sandbox.
- **Caveat:** cell and target are one physical machine, so every network time is a best case.
- **Sandbox runs:** these alone used a second machine, a Debian 13 VM with rootful Docker and
  AppArmor, with a dummy job instead of the game.
- **Workspace:** 1,093 tracked files, 212 MB as a tar stream (155 MB of it documentation
  assets), 438 commits, a 236 MiB pack.

| Part | Version |
| --- | --- |
| agentgateway | 1.8.1 (rev b22a72a) |
| rmcp (MCP SDK) | 3.17 |
| Godot | 4.7.2.stable, OpenGL compatibility renderer, NVIDIA driver 621.24 |
| SSH | OpenSSH client 9.2p1 (Debian), OpenSSH_for_Windows_9.5 |
| git | 2.39.5 (cell), 2.50.1 (target) |
| tar on the target | bsdtar 3.8.9 |
| rustc | 1.100.1 (Windows), 1.95.0 (WSL) |

**The scripted session.** The game runs with `--write-movie` (Godot Movie Maker), at a fixed
60 fps, with `--quit-after 300` and autostart flags. The screenshot is frame 299. Each pass changes
one marker line that the game prints at start-up. A pass counts only if the returned log shows the
new marker and the PNG's sha256 matches on both sides.

The spike code is three Rust programs in `src/`:

- `rt-server`: an MCP tool server on the target (way a).
- `rt-bridge`: an MCP tool server on the cell side that drives the target over ssh and tar
  (way b).
- `rt-cell`: the client that starts a job, polls it and records the timings.

Per-job records are in [results/way-a.jsonl](results/way-a.jsonl) and
[results/way-b.jsonl](results/way-b.jsonl). Commit ids of the private game are replaced by
placeholders such as `<commit-1>`. Logs and screenshots are not in this repository.

## The two ways side by side

| Report item | (a) pushed commit, server on target | (b) SSH from the cell, direct transfer |
| --- | --- | --- |
| Installed on the target for this way (**Measured**) | `rt-server.exe`, config, bearer token file, read-only deploy key, `known_hosts` (git and Godot were already there) | nothing more than the SSH setup (Godot was already there) |
| Time for a change to arrive (**Measured**, warm, median of 3) | 3.4 s: commit and push 1.3 s, fetch 2.1 s | 3.0 s: send of the whole workspace |
| Can job code read a credential? (**Measured**) | yes: the bearer token file and the deploy key | none found: the SSH key never reached the target |
| Sandbox allow-list (**Measured**, dummy job) | one added loopback entry for the gateway's MCP listener; nothing else | one added loopback entry for the gateway's MCP listener; nothing else |

Both ways used `target-setup/setup.ps1`, which creates the account, adds the Windows OpenSSH
Server capability, allows key-only login for that account, adds two firewall rules limited to the
cell's subnet and creates the work root. **Inferred:** way (a) alone needs only an account and one
firewall port. Export templates are not needed for either way, because the spike imports and runs
the project and does not export a build.

## Way (a): pushed commit and a tool server on the target

The cell side commits and pushes. The push goes through agentgateway, which injects the forge
token. The MCP calls go through agentgateway too, which injects the bearer token. `rt-server`
fetches the commit with a read-only deploy key, imports the project, runs the game and returns the
log tail and the screenshot.

**Measured** times, in seconds:

| Pass | commit and push | fetch | import | run | edit to result |
| --- | --- | --- | --- | --- | --- |
| Cold (full clone, n=1) | 4.5 | 23.7 | 15.3 | 82.3 | 126.0 |
| Warm (median of 3) | 1.3 | 2.1 | 3.6 | 70.5 | 77.6 (74.7 to 82.8) |
| 60 frames (n=1) | 1.5 | 7.2 | 5.9 | 18.2 | 33.8 |

The warm job total on the server was 76.3 s (median).

Git through the gateway (**Measured**):

| Operation | Time |
| --- | --- |
| First push of the full history, 235.87 MiB (n=1) | 70.5 s |
| One-line commit and push (median of 3) | 1.2 s |
| Push of a 5 MiB file | 2.4 s |

Other results (**Measured**):

- `commit_built` equalled the commit asked for in every job that built one.
- A commit that does not exist ended as `failed`, exit 128, in 1.8 s.
- Asking for an older commit after a newer one had been built built exactly the older one.
- A direct call to the tool server without the bearer token got 401.
- The bearer token, the forge token and key material had 0 matches in the client output, the
  gateway logs and the workspace `.git`.
- Job code **can** read the bearer token file and the read-only deploy key, because it runs as
  the same account as the server. Its environment held nothing credential-like.
- Run time drifted from 66 to 75 s up to 93 s in later jobs. This was not investigated.

**Forge finding (Measured).** The first push was refused. A fine-grained token without the
workflow right cannot push a history that contains CI workflow files. The owner widened the token
and disabled Actions on the scratch repository.

**Reused checkout (Inferred** from the code, `src/job.rs`; not exploited in the spike).
`rt-server` reuses one checkout. `git checkout --force` keeps untracked files, `.git/config` and
hooks. So one job can change a later job's build while `commit_built` still names the clean
commit. A tool server needs a clean tree for each job.

**Plain HTTP hop.** The hop from the gateway to the tool server on the target was plain HTTP. The
bearer token and the results cross that network unencrypted. Here it was a virtual network inside
one PC.

## Way (b): SSH from the cell and a direct transfer

`rt-bridge` runs on the cell side behind agentgateway and holds the SSH key. It sends the workspace
as a tar stream, runs the steps on the target and fetches the screenshot. No forge is involved.

The raw steps, run by hand (**Measured**, median of 3):

| Step | Time |
| --- | --- |
| Send the full tar | 1.1 s (with `ssh -C`: 6.1 s) |
| Send one small file | 0.4 s |
| Send all again over an existing copy | 4.4 s |
| First import | 12.1 s |
| Warm import | 6.6 s |
| Headless smoke run | 4.6 s |
| Run of 300 frames | 72 s |
| Fetch one 0.9 MB frame | 0.24 s |

Godot's own output for the 300-frame run: PNG encoding took 230 ms per frame, GPU rendering
0.22 ms per frame.

**Inferred:** frame writing is most of the run step (about 230 ms of PNG encoding per frame as
Godot reports it, times 300 frames, against a run of about 72 s).

The full loop through the gateway (**Measured**, seconds):

| Pass | send | import | run | fetch | edit to result |
| --- | --- | --- | --- | --- | --- |
| Cold (n=1) | 36.8 | 5.2 | 68.1 | 0.24 | 110.7 |
| Warm (median of 3) | 3.0 | 4.3 | 67.6 | 0.24 | 75.6 |
| 60 frames (n=1) | 9.3 | 5.6 | 23.6 | 3.4 | 42.5 |

The 36.8 s send in the cold pass is an unexplained outlier. The three warm sends took 2.6 to
3.2 s. Over all later jobs a send took 1.2 to 9.3 s.

What holds and what does not (**Measured** unless marked):

- A result is tied to a sha256 of the tar stream that was sent, not to a commit.
- The cell's private SSH key never reached the target: 0 key-like files in six transferred trees.
  The account cannot read the sshd authorized-keys file.
- A symlink in the workspace that points outside it is sent as a link and not followed, so nothing
  outside leaks. Windows tar cannot create the link and the job fails. The game workspace has no
  symlinks.
- With `reuse_remote_dir`, a file deleted locally stays on the target.
- One of three imports into a fresh directory failed with ssh exit 5 and no error line. The rerun
  passed. This is unexplained.

## The desktop question

The design marked it "not verified": can a process started over SSH on Windows render a game and
take a screenshot? **Measured:** yes, for this game.

- The process runs in session 0 and sees one virtual screen.
- It gets a hardware OpenGL context on the NVIDIA GPU, renders and writes frames.
- Nothing appears on the logged-in desktop.
- No helper in the interactive session was needed.
- Screen selection flags do not apply there.

## agentgateway carrying the MCP session

These checks used a dummy job over loopback with both ends on Linux (**Measured**). The game runs
above went through the gateway as well.

- The client holds no credential. The gateway injects it from a file
  (`backendAuth.key.value.file`). A wrong `Authorization` from the client is replaced.
- The token was not visible to the client in headers or bodies, nor in the gateway log or the
  config dump.
- A 3 MB image arrived byte-equal. Cancel and lease expiry pass.
- A 400 s job with 81 polls held.
- A gap of 330 s with no POSTs held without a new initialize. The client's SSE GET stream stayed
  open.
- After a backend restart, the gateway passed the upstream 404 through and the client initialized
  again.
- Overhead is about 3 ms per request: 30 polls took a median of 3264 ms through the gateway and
  3173 ms direct.
- Gateway 1.8.1 answers `400 invalid MCP protocol version header` to the SDK's default version
  `2026-07-28`. The client must ask for `2025-11-25`.
- The `gateways:` config form can bind loopback (`bindAddress`). The older `binds:` form listened
  on all interfaces.
- **Not triggered:** a real idle session expiry through the gateway. **Read:** its `sessionTtl`
  default is 30 min.

The route is [gateway/mcp-route.yaml](gateway/mcp-route.yaml).

## Jobs: start, lease, ask, timeout, cancel

A tool call starts a job and returns an id. The client polls its status, which also renews the
lease. All rows are **Measured** unless marked.

| Case | (a) `rt-server` | (b) `rt-bridge` |
| --- | --- | --- |
| Start and ask | works | works |
| Cancel | `cancelled` in the run step; call returned in 6.2 s; game processes gone 5 s later; next job fine | `cancelled`; call returned in 5 ms; remote process keeps running |
| Lease of 30 s not renewed | `lease_expired` at 35.1 s; processes gone | state reported at once; remote process keeps running |
| Step timeout, dummy job only | `timed_out`; child process gone (loopback, 5 s limit) | `timed_out` on the cell side; remote process kept running |

The step timeout was not run with the game in either way. The whole-job timeout was not run in
either server.

In way (b) the cell side reports the state, but the process on the target runs to its own end.
For cancel, this was measured with a dummy `ping` and with the game: 2 game processes were still
alive 5 s after the cancel and 0 after 90 s, and all 301 frames had been written. A job started
right after a cancel **failed** in the send, because Windows tar could not replace two DLLs that
the old game held open. The reused directory was left half updated.

In way (a), `taskkill /T /F` of the process tree failed with access denied when the server had been
started from an SSH session as the low-privilege account. The game died anyway. **Inferred:** the
console wrapper takes the engine with it. In a side test, a grandchild `ping` survived the kill of
its parent. A Windows job object would fix this. It is not built.

## One build per loop pass

**Measured:** a warm pass took about 76 to 78 s with a 5 s captured session (300 frames) and about
34 to 43 s with a 1 s capture (60 frames, one sample per way). The project has no compile step.
The run and frame capture dominate the pass, not commit, push and fetch (3.4 s) or the transfer
(3.0 s).

This suggests that for this project a faster loop would have to shorten the run or the capture
first, but that rests on one project on one machine.

## Sandbox allow-list

**Measured** on 2026-12-23 in the project's live container bed
(`scripts/live-e2e/container.sh up`, container mode, repository at commit 32c8313). The Docker host
was a Debian 13 VM with rootful Docker and AppArmor. Versions: srt 0.0.83, bubblewrap 0.12.0,
agentgateway 1.8.1, kernel 6.12, Docker 29.10.2.

The setup:

- The job was a dummy: a 3 s step and a 3 MB image.
- The tool server and the gateway ran outside the sandbox as the bed's gateway user (uid 1001).
- The client `rt-cell` ran as uid 1000 under srt, launched the way the bed launches a sandboxed
  process.
- The settings file came from the bed's own generator. Only `network.allowedDomains` was edited.

**What the list needs** (**Measured**):

- With the default list, `["model-proxy.workcell.internal","127.0.0.1:4000"]`, the client is
  blocked. Through the proxy by IP it got `403 Connection blocked by network allowlist`. By the
  bed host name on port 4200 it got `403 ... blocked: resolved to a loopback address`.
- With **one** added entry, `127.0.0.1:4200` (the gateway's MCP listener), it works.
- Client wall time was a median of 3193 to 3196 ms, against 3164 ms with no sandbox (n=3 each).
  So the proxy costs about 30 ms on a 3 s job.
- SSE replies (`text/event-stream`) pass. The 3,000,008-byte image passes, sha256 equal.
- A 150 s job with a 20 s lease and a poll every 5 s held (31 polls, one run). Cancel returned
  `cancelled` in 18 ms (one run).

**The client must go through srt's proxy** (**Measured**). srt sets `HTTP_PROXY` and also a
`NO_PROXY` that contains `127.0.0.1`. A URL with the literal `127.0.0.1` therefore bypasses the
proxy and fails to connect. Two things worked without code changes:

- use the already listed host name in the URL (`http://model-proxy.workcell.internal:4200/mcp`);
- or empty `NO_PROXY` and `no_proxy` for that process.

**Way (b)** (**Measured**). `rt-bridge` behind the same gateway route needed the same single entry
and nothing more. The bridge opens the SSH connection, outside the sandbox. In this bed `ssh` was a
local stand-in script with no real target, so this shows the sandbox side only.

**What stays closed** with the added entry, from inside the sandbox (**Measured**):

- The tool server's own port (47100) is blocked.
- The gateway's admin, readiness and stats ports are blocked. They were reachable outside srt.
- The token file and a stand-in SSH key file are not readable. This is file ownership (uid 1001,
  mode 600). No srt `denyRead` rule was tested for them.
- Other processes are not visible in `/proc`, only the sandbox's own. There were 0 token matches.

**What stays open:** any process in the sandbox can call the tool route with no credential, because
the gateway adds it. This is the bounded confused-deputy shape that the design accepts. The tool
route should have its own listener and port, so that the allow-list entry admits nothing else.

**Not tested** here:

- a tool route under a host name of its own;
- an MCP client inside a real harness (Claude Code or opencode) rather than the spike client;
- the real Windows target from this bed;
- the bed's eight checks, which were not run as part of this.

[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md)
gives a harness exactly one allow-listed loopback port and leaves the MCP proxy route undecided.
This measurement says what a second port costs and that it is sufficient. It does not decide it.

## Done by hand

The engine cannot do these yet, so they were done by hand or as spike code:

- the commit and the push (git by hand through the gateway route);
- the MCP route;
- the cell-side tool server;
- running `target-setup/setup.ps1` (by the owner, elevated);
- building `rt-server` and placing the exe, its config, the bearer token file and a `known_hosts`
  on the target;
- creating the read-only deploy key on the target and registering it on the forge (owner);
- starting the tool server on the target (from a held-open SSH session);
- creating the scratch repository and tokens (owner);
- the SSH key, created by the owner.

## Not tested / unexplained

Cell-side isolation is shown in the sandbox bed with a dummy job (file ownership and srt), not in
the game runs. There, client, gateway and bridge shared one WSL user, so the client could have read
the token and key files. For the game runs only "no leak through protocol or logs" is shown.

Unexplained:

- the 36.8 s send in the cold pass of way (b);
- the import that failed with ssh exit 5 and no error line;
- the drift of the run time up to 93 s in way (a);
- why `taskkill /T /F` is denied, and why the game still dies (the explanation is inferred).

Single samples: the cold passes of both ways, the 60-frame passes and the first full push.

Not tested:

- a real network between cell and target;
- a disposable VM as the target;
- a front process that holds the credential apart from the jobs;
- Windows job objects;
- delta sync;
- export builds;
- a real idle session expiry through the gateway;
- a step timeout with the game, in either way;
- the whole-job timeout, in either server;
- TLS on the hop from the gateway to the tool server in the environment;
- way (a) on a target without the SSH setup.

Limits of the spike code (**Inferred** from the code):

- The bridge excludes only the top-level `./.git` and `./.godot`. Nested `.git` folders, `.env`
  files and ignored local content would be sent.
- SSH error output goes into the log tail returned to the client. So a connection error can show
  the target's user and address to the agent.
- After a cancel in way (b), "one job at a time" holds only on the cell side.

## Reproduce

Addresses, repository and paths are placeholders. Start from
[example-config.toml](example-config.toml) (way a) and
[example-bridge-config.toml](example-bridge-config.toml) (way b). Keep real configs, keys and
tokens outside the repository or under `local/`, which is ignored.

1. Prepare the target as described in [target-setup/README.md](target-setup/README.md). Install git
   and Godot there.
2. Build in `spikes/remote-tools/`, on the target for `rt-server` and on the cell side for
   `rt-bridge` and `rt-cell`:

   ```sh
   cargo build --release
   ```

3. Start a tool server. Way (a), on the target; way (b), on the cell side:

   ```sh
   rt-server --config <server.toml>
   rt-bridge --config <bridge.toml>
   ```

4. Start the gateway on the cell side. It listens on `127.0.0.1:4200`. The backend is
   `192.0.2.10:8700` for way (a) and `127.0.0.1:8701` for way (b) in the examples. The token file
   holds the bearer token that the server expects.

   ```sh
   gateway/run-gateway.sh <backend-host:port> <token-file>
   ```

5. Run a job. For way (a), push the commit first. A git route through the gateway is described in
   [the git-route spike](../git-route/README.md).

   ```sh
   rt-cell --url http://127.0.0.1:4200/mcp --protocol-version 2025-11-25 \
     --out-dir <dir> run --commit <sha>
   ```

   For way (b), add `--no-commit-check` and leave out `--commit`. The other subcommands are
   `cancel`, `abandon` and `hold`.

`gateway/run-gateway.sh` is shell and `target-setup/*.ps1` are PowerShell. They are thin glue: the
first fills in a config and starts a binary, the others call Windows' own management cmdlets.

New dependencies and why:

- `rmcp`: the MCP SDK, for both servers and the client; it brings `reqwest` for the client.
- `axum` and `tokio`: the HTTP server and the async runtime under `rmcp`.
- `toml`: the config files.
- `schemars`: the input schemas of the tools.
- `sha2` and `base64`: digests of the screenshot and the workspace, and the image in the reply.
- `glob`: finding the newest screenshot.
- `humantime`: timestamps in the result records.

## Clean-up

TODO(cleanup)
