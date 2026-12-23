# ADR proposal: Remote tools: Workcell builds the route, not the tool server

- Status: Proposed
- Date: 2026-12-23
- Unnumbered until the project owner accepts it.
- Evidence: the [spike README](README.md). Overview:
  [explainer](../../docs/explainers/remote-tools-spike.html).

## Context

Stage 1 of "Platforms and hardware" in the [roadmap](../../docs/roadmap.md) asked whether a cell
can have a game built and run on a Windows machine with a GPU, and get a log and a screenshot
back. It asked this for two placements from
[platforms-and-hardware.md](../../docs/platforms-and-hardware.md):

- (a): a pushed commit, and a tool server in the environment.
- (b): SSH from the cell, with a direct transfer of the workspace.

Both ran end to end (**Measured**, README "What was run"). The game was SpellClimb, a Godot game.
There were two targets (trust classes from
[ADR-0033](../../docs/adr/0033-linux-cells-and-named-external-environments.md)):

- a personal Windows 11 PC with an NVIDIA GPU, trust class `personal`;
- a Windows 11 VM with an NVIDIA GPU passed through, trust class `dedicated` (a shared VM that is
  not destroyed after the run), a standard-user account and no Git or Godot preinstalled.

The calls went through agentgateway. The sandbox side was run in the live container bed with a
dummy job (README "Sandbox allow-list").

On the first target, the cell side was on the same physical machine, so every network time there
is a best case. On the second, it was a Debian 13 VM across a relayed overlay-network link (about
2.7 MB/s on a full send, **Measured**). No game run used a container or a sandbox, so the game runs
show nothing about isolation on the cell side.

## Decision

### 1. Workcell does not build the tool server

Workcell does not build or ship the program that runs in an environment. That program belongs to
whoever operates the environment: an existing tool server (an editor's own, a build tool's, a
generic one), an existing CI runner, or something the operator writes. As ADR-0033 notes,
existing tool servers do not take a commit to build out of the box. The spike's `rt-server` and
`rt-bridge` are throwaway code, written to have something to measure. They are not the start of a
product.

### 2. Workcell builds the route

Workcell's part has three items. The first two are roadmap stage 3 and the route decision that
[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md) and
[ADR-0024](../../docs/adr/0024-a-workcell-runs-one-task.md) leave open:

- the gateway route from an agent step to a named outside tool, with the credential injected by
  the gateway;
- the named environments, each with a trust class.

The third is separate roadmap work:

- the planned commit and push steps that put the work on the forge. They are not built yet. The
  push waits for the forge routes (N5 in the roadmap). The spike did both by hand.

Of the two placements, Workcell supports placement (a) first: the tool runs in the environment and
is reached through the gateway. It works on a commit that the engine's push step put on the forge.
Only the change travels on any link, a result is tied to a commit, and the tool can end its own
jobs. The evidence, with the spike's server standing in for the tool:

- **Measured** (README "Way (a)"): the commit built equalled the commit asked for in every job
  that built one. An older commit could be built again after a newer one. An unknown commit
  failed cleanly.
- **Measured** (README "Jobs"): the server in the environment owns its jobs. It ended them on
  cancel and on lease expiry.
- **Measured** (README "The two ways side by side", "Way (a)", "Way (b)"): the loop is close to
  the direct transfer. Warm, edit to result took 77.6 s against 75.6 s (median of 3). With a 1 s
  capture it took 33.8 s against 42.5 s (one sample each).
- **Measured** (README "Second target"): across the relayed link, (a) took 82.0 s against 159.4 s
  for (b) as built (warm, median of 3), and 26.0 s against 102.3 s with a 1 s capture (one sample
  each). A pushed commit moves only the change. The bridge resends the whole workspace.

The single added loopback allow-list entry (decision 4) is input to the route decision.

Remote tools are for the interactive case. Some work is plain: build and run this commit, then
give back the log and artifacts. An existing CI runner on the machine is expected to cover the
"build and run this commit" part: fetch a commit, run and cancel. It should be tried first for
that case (**Inferred**: not run in this spike). Roadmap stage 2 (CI over HTTP) starts a run,
records its id, polls and cancels it. That a log and a screenshot come back through it is not
verified.

### 3. What Workcell expects of a tool in an environment

These are expectations, not code that Workcell writes. Workcell documents them and, where it can,
checks or records them. Where a tool cannot meet one, the environment's trust class and the run
record carry that.

The job contract, as the spike used it:

- start, ask, cancel and result;
- one job at a time;
- asking renews a lease, and the lease ends the job when the caller goes away;
- a limit per step and a limit for the whole job;
- the result names the commit built and gives a digest of each returned artifact.

The spike returned one artifact, the screenshot, with a sha256 (**Measured**, README "What was
run"). A step timeout was run with a dummy job only. In (a) the job ended as `timed_out` and the
child process was gone, over loopback (**Measured**, README "Jobs"). The whole-job timeout was not
run.

The other expectations come from what failed, and from a review of the spike.

- It ends its own process tree. On Windows that means a job object. `taskkill` of the tree was
  refused when the server ran as a low-privilege account started from an SSH session
  (**Measured**, README "Jobs"). The job object is not built.
- Its credential check and any forge read key are kept apart from the account that runs jobs. In
  the spike, job code could read both (**Measured**, README "Way (a)"). Requirement 1 under
  "ADR-0003 and the environment credential" in the design was not met. A front process or a
  second account must meet it before this is used for more than development on a `personal`
  machine.
- Each job builds from a clean tree: a fresh clone or worktree per job, or a full clean that
  includes hooks and config. A `disposable` environment gets this by destruction. The spike
  reused one checkout, so one job could change a later job's build while `commit_built` still
  named the clean commit (**Inferred** from the code, README "Way (a)"; not exploited).
- On a real network, the hop from the gateway is protected by TLS, an SSH forward or an
  equivalent channel. On the first target the spike used plain HTTP (README "Way (a)").
- Where an administrator will not open a port, the tool route can ride an SSH local forward that
  the administrator allows for one account and port. The second target did this, with the tool
  server on loopback only. A `job_status` round trip had a median of 56 ms (**Measured**, README
  "Second target").

### 4. One more loopback entry for the MCP route

The agent profile needs exactly one more allow-listed loopback entry: the gateway's MCP
listener. The listener has a port of its own. The client addresses it by the gateway's
allow-listed host name, through srt's proxy.

**Measured** (README "Sandbox allow-list"; srt 0.0.83, bubblewrap 0.12.0, dummy job):

- With today's allow-list the sandboxed client is blocked, with a 403 from the srt proxy.
- One added entry makes both ways work. Nothing else was needed.
- A literal `127.0.0.1` URL bypasses srt's proxy through `NO_PROXY` and fails. Emptying
  `NO_PROXY` for that process also works, but we do not propose it.
- The tool server's own port and the gateway's admin ports stay blocked. The token and key files
  cannot be read, by file ownership. Other processes are not visible.
- Any sandboxed process can call the tool route without a credential, because the gateway adds
  it.

[ADR-0018](../../docs/adr/0018-model-proxy-over-one-loopback-port.md) and
[ADR-0024](../../docs/adr/0024-a-workcell-runs-one-task.md) leave the MCP route open. This is
input to that decision. This ADR proposes the shape and does not amend them.

### 5. Placement (b) is not adopted now

SSH from the cell with a direct transfer stays a candidate for one need only: work that is not
committed. It is also the one variant where the tool would be Workcell-side software, which is one
more reason it needs its own decision. It is not a faster loop at this project size. On the first
target, sending the workspace took 3.0 s against 3.4 s for push and fetch, and the run dominates
both (**Measured**, README "One build per loop pass"). Across a real link the transfer as built was
about twice as slow per pass: 159.4 s against 82.0 s, with 79.3 s of it sending the workspace
(**Measured**, README "Second target").

Before it can be adopted it needs:

- A way to end remote processes. Closing the SSH connection does not (**Measured**, README
  "Jobs"). So something must run on the target after all, which removes most of the "nothing
  installed" advantage (**Inferred**).
- A transfer that removes deleted files and survives files held open (**Measured**, README "Way
  (b)" and "Jobs").
- A stated symlink rule. Links are not followed, and Windows tar cannot create them
  (**Measured**, README "Way (b)").
- A uid of its own in the cell, which changes
  [ADR-0022](../../docs/adr/0022-separate-uids-for-gateway-serve-and-harness.md). The key holder
  must also run no git over the workspace. The spike kept that by using tar.
- A tie between result and input. A digest of what was sent takes the place of a commit.
- A changes-only transfer. A one-file send cost about 1.1 s on the second link, so this would close
  most of the gap (**Inferred**; not built).

### 6. No desktop helper for this kind of run

On Windows, a process started over SSH runs in session 0. It can use the GPU and write frames
without touching the logged-in desktop (**Measured**, README "The desktop question"). We
**infer** that the same holds for a server started as a service, which was not run. So a tool
server needs no helper in the interactive session for this kind of run. The design's "not
verified" note can be closed for OpenGL on this driver. It stays open for other APIs and drivers.

### 7. The coarse loop is usable for this kind of project

One build per loop pass is good enough here. Commit, push and fetch cost about 3.4 s on the first
target and 3.6 s on the second, warm (**Measured**, README "One build per loop pass" and "Second
target"). The run and the capture limit the loop. So an
environment's tools should offer a cheap screenshot, not only a frame sequence. This is
**inferred** from 230 ms to encode a frame against 0.22 ms to render one (README "Way (b)"). It
rests on one project on two machines.

### 8. The forge token and workflow files

A push of a history that contains CI workflow files was refused until the forge token had the
right to write workflows (**Measured**, README "Way (a)", forge finding). The token rights in
[ADR-0024](../../docs/adr/0024-a-workcell-runs-one-task.md) should be looked at again for that
case. The other choice is to push such repositories without their workflow files. This ADR
records the finding and does not decide it.

## Alternatives considered

- **Workcell ships its own environment tool server.** Rejected. It is a different product, with
  its own platforms and release cycle. The spike shows the contract is small enough to state
  instead.
- **Support placement (b) first.** It installs no spike software on the target and gives job code no
  credential. But a cancel does not stop the remote process, and it needs the changes listed in
  decision 5.
- **Support both placements from the start.** Two paths to secure and keep. The loop time was
  about the same on one machine, and worse for (b) as built across a real link.
- **Run the tool server and the jobs as one account and accept the leak.** Rejected for anything
  above development use.
- **A helper in the interactive desktop session.** Not needed for this run (decision 6).
- **CI over HTTP only.** This is stage 2. It is independent and it gives no interactive loop.

## Consequences

### Trust cost

In both ways, agent-written code runs on the environment with the rights of the account there. On
a `personal` machine that machine is the owner's own. In (a), job code could read the tool
server's bearer token, which opens only that server, and a read-only key to one repository. In
(b), no credential was found on the target. In both, any process in the sandbox can use the tool
route, and so can make the environment do whatever its tools allow.

On the first target, the hop from the gateway to the tool server was plain HTTP, so the bearer
token and the results crossed that network unencrypted (a virtual network inside one PC). On the
second, that hop went through an SSH forward. A reused checkout also lets one job change a later
job's build (**Inferred**, decision 3).

The second target was `dedicated`: shared, and not destroyed after the run. So whatever
agent-written code leaves there stays for later jobs and other users of that account. In (a), job
code there could read the bearer token file and the deploy key file too (**Measured**). The spike
needed no administrator rights itself; an administrator allowed one forwarded port.

agentgateway 1.8.1 notes (**Measured**, README "agentgateway carrying the MCP session"):

- It refuses the newest MCP protocol version header. The client asked for `2025-11-25`.
- It adds about 3 ms per request.
- The injected credential was not visible to the client.

### What stage 3 can assume

- the gateway carries a long-running MCP session with an injected credential;
- one loopback entry opens the route from the sandbox;
- a job that is started, leased, asked about and cancelled works for the server in the
  environment;
- the coarse loop is usable for a project like this one;
- a Windows target whose SSH login shell is PowerShell cannot take the bridge's cmd.exe lines as
  sent. A small wrapper script fixed this in the spike (**Measured**, README "Second target").

Still not verified (README "Not tested / unexplained"):

- whether an existing tool server or CI runner offers the whole job contract (fetch a commit,
  run as a job, ask, cancel, log and screenshot back), which this spike did not check;
- why git on the second target hung over Windows' own `ssh.exe`, while MinGit's ssh worked
  (unexplained);
- a changes-only transfer;
- a disposable VM as the target;
- an MCP client inside a real harness;
- the front process that holds the credential apart from the jobs;
- Windows job objects;
- a real idle session expiry through the gateway;
- the unexplained items in the README, among them one failed import and a drift in run time.

Follow-up, as a separate change: the [git-route spike README](../git-route/README.md) says that
agentgateway has no bind-address field for the data-plane port. The `gateways:` form has
`bindAddress`, so that statement needs a correction.
