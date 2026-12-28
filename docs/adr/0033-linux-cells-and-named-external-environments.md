# 0033. Linux cells and named external environments

- Status: Accepted
- Date: 2026-12-23
- Amended: 2026-12-28 (ADR-0041, Accepted: differs from decisions 7, 9 and 11 for CI endpoints,
  as its table says; restart handling there does not need durable waits)

Nothing in this ADR is built or tested on a machine. It is a target design. The design document
[Platforms and hardware](../platforms-and-hardware.md) holds the full evidence, sources, option
tables and diagram.

## Context

A cell is the engine, the gateway and the sandboxed harness in one Linux container
([ADR-0001](0001-one-container.md)). Real projects need more: other operating systems, signing,
GPUs, attached devices and editors on a desktop. Two questions must be kept apart:

1. Where can a cell run?
2. Where can the work of a step run, when it needs another system or a device?

Every option is judged against five cases:

| Case | What it needs |
| --- | --- |
| C1 Windows build and test | A Windows machine or VM. One command in, results out. |
| C2 Xcode build with signing | Apple hardware. A signing key that agent-written code must not read. |
| C3 Linux GPU job | A GPU. No other system. |
| C4 Attached device | A phone, board or USB device. It cannot be thrown away after use. |
| C5 Interactive work | Many tool calls over a session, such as driving an editor or simulator. |

The project owner's own projects of these kinds were surveyed for this design. This is not a
published source. It showed that most work that leaves the Linux container is interactive. A
design that only hands off single commands would miss it.

Key findings. **Verified** means checked at a primary source. The design document links the
sources.

- **Verified:** the sandbox runtime (srt) supports Linux, macOS and Windows. Windows support is
  alpha. macOS and Windows have no syscall filter, PID isolation or private loopback.
- **Inference:** a native cell on macOS or Windows would need its own, weaker threat model. The
  protections measured in [ADR-0012](0012-sandbox-runtime-in-the-pod.md) do not carry over.
- **Inference:** there is no container route to Windows or macOS work that is also a security
  boundary. The unit of isolation there is a virtual machine. **Verified:** the macOS licence
  allows macOS only on Apple computers, with up to two additional instances in VMs per Mac.
- **Inference:** a device passed into the sandbox gives agent-written code direct access to a host
  kernel driver, or raw access to the device. Code with write access to a USB device can flash it.
- **Inference:** a machine that runs hostile code can report false results, whatever the
  transport. Only a result that someone else can check carries weight.
- **Verified:** MCP has a remote transport, and tool servers exist for this kind of work. ACP
  defines only the stdio transport today.
- Today an agent step reaches one loopback port, the model listener
  ([ADR-0018](0018-model-proxy-over-one-loopback-port.md)), and no token-injecting forge route
  ([ADR-0024](0024-a-workcell-runs-one-task.md)). ADR-0024 expects an agent-facing MCP proxy, but
  neither ADR decides its route.

## Decision

1. **We will run a cell on Linux only.** On a Windows or macOS host it runs inside a Linux VM
   (WSL 2, or a container machine such as colima or Podman machine). The sandbox guarantees are
   those of the Linux guest. A native Windows build of `workcell` stays for development and tests
   only, with no sandbox, as [ADR-0017](0017-harness-environment-contract.md) decided. We add that
   it carries no security promise, and we give macOS the same status. ADR-0017's stated reason,
   that srt does not run on Windows, is outdated upstream. Its decision stands.

2. **We will run other systems and hardware as named external environments.** Work that needs
   another system or a device runs in an environment outside the cell. With the tool server in
   the environment, the cell reaches it only through the gateway, which injects the credential.
   With the tool server in the cell (decision 14), the SSH connection must leave through the
   cell's controlled egress, and that route is undecided. The sandbox is given neither credential.
   For a Linux GPU or device job the default is the same: a separate job pod or runner, so the
   cell does not hold the device while the agent thinks.

3. **We will have workflows name tools and endpoints, never machines, systems or devices.** The
   operator registers environments in the cell's configuration, each under a name. The entry holds
   how to reach it (a route through the gateway, or for a tool server in the cell the SSH target),
   a credential reference, the trust class and plain labels (system, architecture, devices). The
   operator and the launcher bind names to environments. The engine checks before a run starts
   that every name the workflow uses is bound, and fails early if one is not. The workflow format
   does not change.

4. **We will use remote tools over MCP as the main mechanism.** The harness stays in the Linux
   sandbox. An MCP server offers build, run, editor or device tools (option O6). It sits in one of
   two places (decision 14). A plain build with no agent goes through an existing CI system,
   started by the HTTP step (option O4). A tool result inside an agent step is working feedback
   for the agent. The engine relies only on a run that it started itself, through the gateway, on
   a commit that a push step put on the forge. Such a run goes to a CI system or to an environment.

5. **We will have the agent build only a pushed commit.** The agent never commits or pushes.
   Commit and push are deterministic steps with no agent
   ([ADR-0024](0024-a-workcell-runs-one-task.md)). The push goes through the gateway, which adds
   the forge token ([ADR-0026](0026-forge-token-only-in-agentgateway.md)). A tool call in a later
   agent step names the pushed commit, and the environment fetches it with its own read-only
   access. A run the engine starts names a pushed commit too. In this baseline no file is copied
   from the sandbox (a direct transfer is a candidate, decision 14).
   Small results come back in the tool result or the HTTP response. Large artifacts stay in the
   environment's or CI system's store, named by digest and location.

6. **We will start with a coarse loop: one build per pass of a workflow loop.** A faster inner
   loop, where an uncommitted or unpushed change reaches the environment inside one agent step, is
   undecided. The leading candidate is a direct transfer by a tool server in the cell (decision
   14). Another is a scratch remote that an agent step may push to. Each moves unpushed work out of
   an agent step and needs its own decision.

7. **We will give each environment a trust class.** The operator sets it and run status shows it.
   It is recorded per bound name for each run, and with each result of a run that the engine
   started.

   | Class | What it is | Rule |
   | --- | --- | --- |
   | `disposable` | A fresh VM or container per run, then destroyed | The default |
   | `dedicated` | A long-lived machine used only for agent work, low-privilege account | Only where hardware forces it |
   | `personal` | A person's own working machine | Never used by default |

   - `disposable` is the only class for unattended runs on code the operator does not fully trust.
   - For a `dedicated` environment the run record shows that a reused machine was used. Its
     network reaches only what the work needs. An attached device is always `dedicated`, and is
     re-flashed with a known image before each use where the device allows it.
   - An operator may bind a `personal` environment for their own interactive work. The agent then
     acts with their rights. A cell refuses it for a run that its owner did not start. That check
     needs the control plane to know who started a run. The REST API requires a bearer token
     ([ADR-0032](0032-rest-api-bearer-token-authentication.md)), but one token may do everything
     and there are no user accounts, so the rule cannot be enforced yet.
   - An environment that runs agent code holds none of the cell's secrets; at most its own
     read-only forge access for one repository, and the credential check of the tool server or its
     front process. The operator provisions that forge access, short-lived where the forge allows.
     It is not the cell's forge token. That credential check can be long-lived on a `dedicated`
     environment; it is made per run only for a `disposable` one, where the environment allows. A
     `personal` environment cannot meet this rule, which is why it is opt-in only.

8. **We will keep signing and secret-holding runs out of the agent's reach.**

   - Signing keys, notarisation credentials and store API keys live in a separate environment
     that runs no agent code. It takes an artifact by digest, signs it and returns it.
   - Signing is never an agent-facing tool. Only an engine-run step (an HTTP step) asks for it,
     behind a gate: a human approval or a workflow condition. The agent never sees the key.
   - For a CI run that signs or holds other secrets, the workflow definition it runs and the scope
     of its secrets are outside the agent's control: a protected branch or a separate repository.
   - Starting a CI run uses a separate endpoint credential in the gateway, not a wider forge
     token.

9. **We will treat a result as a claim** until it is tied to something checkable: the commit id
   that was built, a digest of each artifact and, where possible, an attestation verified outside
   the environment. For a run that the engine started, the engine fails the step when the commit
   id it asked for and the one the result names differ. That catches a stale result, not a lying
   environment. Tool results inside an agent step are not checked this way.

10. **We will state what [ADR-0003](0003-no-secrets-in-the-sandbox.md) covers.** Inside the cell,
    ADR-0003 holds as it is. The environment credential is a zone 2 secret. But it arrives in the
    environment, at the tool server or at the front process that checks it, in a place where
    agent-written code runs. That code might read it and return it in a tool result. We therefore
    require:

    - The credential is held and checked by a process that runs apart from the jobs (another
      account or another VM), so job code cannot read its memory or requests. A tool server that
      lives inside an application (an editor's own tool server) cannot be that process, because
      project code runs inside it. There, a separate front process in the environment holds and
      checks the credential and forwards to the application's tool server on loopback. The jobs
      and the application run under another account or in another VM than that front process.
      Where an environment cannot arrange that, this requirement is not met and only the next two
      bound the leak.
    - The credential opens only that one tool server and nothing else. Leaked into the sandbox, it
      gives the agent nothing it cannot already do through the gateway.
    - For a `disposable` environment, the credential is made per run where the environment allows.

    This is a residual risk that we accept. It is not a full guarantee. It arises when the tool
    server is in the environment; a key held by a tool server in the cell stays there.

11. **We will leave reservation of scarce hardware to the environment.** Workcell builds no
    leasing. A board farm manager, a CI queue or Kubernetes holds the device. Every HTTP step has a
    time limit in the engine; when it passes, the engine asks the target to cancel and records the
    step as failed. A tool call is bounded by the agent step's own limit. A long job is started and
    then asked about. The tool server gives each job a lease that expires unless renewed, and
    accepts an explicit cancel. For a run that the engine started, the engine writes the external
    run id to the event log before it waits, and looks the run up after a restart. Tool calls are
    not resumed; the agent step is rerun.

12. **We will not pass devices into the cell's sandbox.** Doing so later needs its own ADR,
    because it changes [ADR-0012](0012-sandbox-runtime-in-the-pod.md).

13. **We will accept the tool route as a bounded confused deputy.** A route that lets an agent
    step use a credential it does not hold is the shape that
    [ADR-0024](0024-a-workcell-runs-one-task.md) closed for the forge. We accept it here within
    bounds that depend on where the tool server sits (decision 14):

    - **In the environment:** the credential opens only the named tool server; an environment that
      runs agent code holds none of the cell's secrets; at most its own read-only forge access for
      one repository, and the credential check of the tool server or its front process; and the
      engine does not rely on what comes back. An agent can make the environment do whatever its
      tools allow, and nothing more.
    - **In the cell:** the SSH key stays in the cell (zone 2) and opens one low-privilege account
      on one named environment. "Run this command" lets the agent do anything that account can do
      there, so the bound is the account and the environment's trust class, not the tool. The key
      should be made per run for a `disposable` environment. It is long-lived on a `dedicated`
      one, where the operator rotates it. The engine does not rely on what comes back.

    A `personal` environment does not meet these bounds, because that machine holds its owner's
    secrets. That is why it is never a default.

    The route itself is not decided here. Both placements need it: a second allowed loopback port
    in the agent network profile, for the gateway's MCP listener. That belongs to the decision
    that defines the MCP proxy route, which is open in
    [ADR-0018](0018-model-proxy-over-one-loopback-port.md) and ADR-0024. This design depends on
    that decision. A tool server in the cell also needs an egress route for the SSH connection out
    of the cell, and a decision on the workspace-transfer flow.

14. **We will allow SSH behind a tool, never from the sandbox.** The sandbox holds no SSH key and
    opens no connection to an environment. The agent sees tools. A tool server sits in one of two
    places:

    - **In the environment**, when the tool lives inside an application (an editor's or Xcode's
      tool server). The gateway forwards calls and injects the credential.
    - **In the cell**, beside the gateway and outside the sandbox, speaking SSH to the
      environment. It holds the SSH key as a zone 2 secret, so that credential does not leave the
      cell. This extends zone 2, which [ADR-0003](0003-no-secrets-in-the-sandbox.md) defines as
      the proxy layer, to one more process, and the decision that defines this server must say
      so. The environment needs an SSH server and a low-privilege account. In the baseline the
      tool runs commands over SSH and the environment fetches the pushed commit from the forge,
      so it also needs git and read access to the forge. Nothing of ours is installed there. The
      connection must leave through the cell's egress ([ADR-0001](0001-one-container.md)). "Run
      this command" is a very wide tool, so the environment's boundary and trust class carry the
      weight.

    A direct transfer of the workspace by the cell-side server (a git push to the environment or
    a file sync) is a **candidate** for the faster inner loop, not a decision. It needs the server
    to read the workspace across the uid split of
    [ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md), which does not say who can
    read the step's working directory, so this must be checked. It must not run the agent's code
    through git while holding the key. A file sync must not follow links out of the workspace: a
    link made by the agent could otherwise send the key or other files the server can read. It
    lets an agent step move its workspace to one named environment, a new flow that the decision
    on the MCP route has to state.

## Alternatives considered

- **O1, native cells on Windows and macOS.** Rejected. It gives a weaker boundary on the systems
  where the agent would touch the most, adds nothing for devices beyond O2 and triples the
  security work.
- **O2, devices passed into the Linux cell.** Not the default. It lowers the ADR-0012 boundary,
  and a device would be held for the life of the pod. It stays possible later for a Linux GPU job,
  with its own ADR.
- **O3, a remote worker that runs a command step** (own worker, SSH or the Remote Execution API).
  Held back until a case shows that O6 and O4 are not enough, such as a deterministic step with no
  agent and no CI system. It handles one command at a time, so it does not cover interactive work.
  SSH behind a tool (decision 14) is part of O6, not this option.
- **SSH from the sandbox.** Rejected. It would put a key in the sandbox and give it a route to an
  environment, against [ADR-0003](0003-no-secrets-in-the-sandbox.md). The sandbox's egress
  allow-list never includes an environment.
- **O5, a second cell or an outer orchestrator that places work.** It does not answer the question
  for Windows or macOS, because a second cell is still a Linux cell. It stays the way to place a
  cell on a Linux node with the right hardware.
- **O7, a remote harness driven over ACP through a tunnel.** Held back until work needs the whole
  native environment around the harness. The whole harness leaves srt, a gateway token sits on the
  environment, and it is not tested.
- **Forwarded ACP file and terminal calls** (shape B: the harness stays in the sandbox, commands
  run remotely). Not viable. No harness tool that we searched uses these calls for shell commands,
  and ACP v2 removes them.
- **A push to the forge by the agent inside its step.** Rejected. ADR-0024 closed that route, and
  the commit and push steps do the job. A scratch remote for a faster inner loop is a different
  thing and is undecided (decision 6).

## Consequences

Good:

- The harness stays inside srt, and inside the cell ADR-0003 holds.
- Interactive work is covered, not only single commands.
- A workflow runs unchanged against a hosted runner, a VM pool or a desk-side machine.
- agentgateway already proxies MCP, and tool servers for this kind of work exist. Plain builds
  need only the planned HTTP step.

Bad or costly:

- Agent code runs outside srt, under a boundary we do not own.
- With the tool server in the environment, its credential can leak back into the sandbox. The
  three requirements of decision 10 bound the harm (only the last two where an environment cannot
  meet the first), and we accept the residual risk. With the tool server in the cell, the key
  stays in the cell.
- Operators must provide the environments, set their trust class and bind them.
- Existing tool servers do not take a commit to build out of the box. The operator sets up the
  tool server of an environment.
- In the baseline, uncommitted work, and sources too large or too private for the forge, cannot
  be built remotely.
- A cell-side tool server is one more process in the container that holds a secret.
- The harness's own file and shell tools still act on the Linux workspace. An agent that edits
  there sees the effect of an edit elsewhere only after the commit and push steps have run. The
  agent definition has to say so.
- The loop is coarse: one build per pass of a workflow loop.
- The engine does not see the tool calls inside an agent step. The tool server owns the job. A
  long build must be a job that the agent starts and then asks about, because a closed MCP stream
  cancels the call.
- The design depends on the MCP proxy route for agent steps, and widens the sandbox's allow-list
  by one loopback port when that route is decided.
- The tool route is a confused deputy, bounded per placement as in decision 13.
- Restart handling for engine-started runs depends on durable waits, which are on the roadmap.
- The owner rule for `personal` cannot be enforced yet: the REST API's bearer token (ADR-0032) does
  not tell callers apart.

Open:

- The MCP proxy route for agent steps is undecided in
  [ADR-0018](0018-model-proxy-over-one-loopback-port.md) and
  [ADR-0024](0024-a-workcell-runs-one-task.md). This design keeps ADR-0024's rule that an agent
  step has no token-injecting forge route.
- With the tool server in the cell, the egress route for the SSH connection and the
  workspace-transfer flow are also undecided.
- A cell-side tool server must not run as the harness, gateway or `serve` uid. It needs a uid of
  its own, which changes [ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md). Git that
  it runs outside srt departs from decision 4 of
  [ADR-0024](0024-a-workcell-runs-one-task.md) ("command steps run under srt as the harness uid").
  The decisions that define the server and the transfer must settle both.
- The first spike is needed before stage 3 of the [roadmap](../roadmap.md): whether agentgateway
  carries a long-running remote MCP session with an injected credential, how a job is started,
  leased and asked about, how a timeout and an explicit cancel behave, whether the coarse loop is
  usable, and how it compares with a direct transfer over SSH.
- Where a cell-side tool server runs, how it reads the workspace and how a result from a
  transferred workspace is tied to what was sent.
- The real-environment spike follows stage 3: whether a tool server for a real editor works from
  inside the sandbox through the gateway, including a job that outlives one call.
- Stage 2, CI over HTTP, needs neither spike.
- How a faster inner loop would send an unpushed change to the environment.
- The configuration keys for an environment are not designed.
- Whether a step with no agent should call an environment's tool directly. That needs a new step
  kind or an HTTP step against the tool server.

This ADR supersedes none of ADR-0001, 0003, 0012, 0017, 0018, 0024 or 0026.
