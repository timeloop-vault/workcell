# Platforms and hardware

How Workcell handles work that needs Windows, macOS or particular hardware. This is a design
with its decision. The decision itself is recorded in
[ADR-0033](adr/0033-linux-cells-and-named-external-environments.md) (Accepted). Nothing here is
built.

Research date: 2026-12-23. Every source below was read on that date. Facts checked at a primary
source are marked **Verified**. Everything else is marked **Inference** or **Not verified**.
Nothing in this document was tested on a machine. Where only a run can settle a point, the
[roadmap](roadmap.md) proposes a spike. Later research on the program that runs in an environment
is in [dev-machines.md](dev-machines.md).

## The question

Workcell runs in a Linux container. Real projects need more than that:

- a desktop app is bundled and tested on Windows and macOS;
- a mobile app is archived and signed with Xcode, and checked on a phone or simulator;
- a game is exported for several systems, and played in a window with a GPU;
- a game editor runs on a desktop and exposes a tool server that an agent talks to;
- a model is served from a GPU;
- firmware is flashed to a board on a USB cable.

Two questions must be kept apart:

1. **Where can a cell run?** The cell is the engine, the gateway and the sandboxed harness.
2. **Where can the work of a step run**, when it needs another system or a device?

The short answer of this design:

1. A cell runs on Linux only. On a Windows or macOS host it runs inside a Linux virtual machine.
2. Work that needs something else runs in a **named external environment** outside the cell.
   With the tool server in the environment, the cell reaches it only through the gateway. With
   the tool server in the cell, the SSH connection must leave through the cell's controlled
   egress, and that route is undecided. The agent stays inside the Linux sandbox and uses tools
   that act on the environment.

## Cases

Every option is judged against the same five cases.

| Case | What it needs |
| --- | --- |
| C1 Windows build and test | A Windows machine or VM. One command in, results out. |
| C2 Xcode build with signing | Apple hardware. A signing key that agent-written code must not read. |
| C3 Linux GPU job | A GPU. No other system. |
| C4 Attached device | A phone, a board or a USB device. It cannot be thrown away after use. |
| C5 Interactive work | Many tool calls over a session: debug on Windows, drive an editor, a simulator or a running game. |

C5 is not an edge case. The project owner's own projects of the kinds listed above were surveyed
for this design. This is not a published source. It showed that most work that leaves the Linux
container is interactive: an editor with a tool server on a local port, a game window, a
simulator. A design that only hands off single commands would miss it.

## Criteria

| Criterion | Question |
| --- | --- |
| K1 Boundary | Does agent-written code stay inside a boundary we can state? Is [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md) left intact? |
| K2 Secrets | Does [ADR-0003](adr/0003-no-secrets-in-the-sandbox.md) hold? Where do signing keys live? |
| K3 Fidelity | Does the work really run on the target system or device? |
| K4 Reuse | How much exists already, and how much would we build and maintain? |
| K5 Operations | Reservation, timeout, lost connection, restart of `serve`, rerun. |
| K6 Feasibility | Licences, host limits, maturity of the parts. |

## What the research found

### The sandbox runtime outside Linux

**Verified** (srt README and source, release 0.0.84 of 2026-12-18,
<https://github.com/anthropics/sandbox-runtime>):

- srt supports Linux, macOS and Windows. The README calls the project a "Beta Research
  Preview" and says "Windows support is **alpha**". WSL 2 counts as Linux. WSL 1 is refused.
- Linux: bubblewrap, a removed network namespace with proxies on Unix sockets, and seccomp
  filters that block Unix sockets, `io_uring` and new user and mount namespaces.
- macOS: a generated Seatbelt profile run through `sandbox-exec`. There is no syscall filter, no
  PID or `/proc` isolation and no private loopback. Several open issues report gaps, for example
  process arguments and environment of other same-user processes being readable (issue 919).
  These reports were not reproduced here.
- `sandbox-exec` is marked deprecated in its manual page, and an Apple engineer wrote that the
  profile language "is not documented for third-party use" and that "it would be unwise to build
  a product based on it" (<https://developer.apple.com/forums/thread/661939>).
- Windows: a separate local user, a restricted token, file ACLs and Windows Filtering Platform
  rules. The README's known limits include: a thread with an anonymous or derived token "is not
  fenced", DNS through the system resolver is not fenced, and SMB traffic escapes the allow-list.
- The Claude Code documentation says of its own use of this sandbox: "Bash sandboxing isn't a
  security boundary", and that it is not supported on native Windows
  (<https://code.claude.com/docs/en/sandboxing>).

| Protection we rely on | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Write allow-list, read deny | yes | yes | yes, with gaps |
| Network only through the proxy | namespace removed | profile rule | filter rules, documented bypasses |
| Syscall filter (ADR-0012 seccomp) | yes | none | none |
| PID and `/proc` isolation | yes | none | none |
| Private loopback | yes | none | none |
| AppArmor profile (ADR-0012) | yes | not applicable | not applicable |
| Separate uids (ADR-0022) | yes | not designed | not designed |

**Inference:** a native cell on macOS or Windows would need its own, weaker threat model and its
own ADR. The protections that [ADR-0012](adr/0012-sandbox-runtime-in-the-pod.md) measured do not
carry over.

### Licences and host limits

**Verified:**

- macOS may run only on Apple-branded computers. Up to two additional macOS instances may run in
  virtual machines on each Mac, for development and testing (macOS licence, sections 2B and 2J,
  <https://www.apple.com/legal/sla/>). Leased Macs need a minimum lease of 24 consecutive hours
  (section 3A).
- Apple's Virtualization framework runs macOS and Linux guests
  (<https://developer.apple.com/documentation/virtualization>). Apple's `container` tool runs
  Linux containers, not macOS ones (**Not verified**).
- Windows process-isolated containers share the host kernel. Microsoft's servicing criteria say
  Windows Server containers are "not intended to be used in hostile multitenancy scenarios";
  Hyper-V isolation counts as a virtual machine boundary
  (<https://www.microsoft.com/en-us/msrc/windows-security-servicing-criteria>).
- Kubernetes Windows nodes support no seccomp, AppArmor or capabilities, and Kubernetes "does not
  support running Windows containers with Hyper-V isolation"
  (<https://kubernetes.io/docs/concepts/windows/intro/>).
- Windows 11 in a VM needs a licence with virtualisation rights
  (<https://www.microsoft.com/licensing/guidance/Windows-11-Licensing-for-Virtual-Desktops>).
- A Linux container on a Windows or macOS host always runs in a Linux VM: WSL 2 uses "a
  lightweight utility virtual machine" (<https://learn.microsoft.com/en-us/windows/wsl/about>),
  and "Podman on MacOS and Windows requires a virtual machine"
  (<https://docs.podman.io/en/latest/markdown/podman-machine.1.html>).
- Tools for throwaway macOS VMs exist. Tart (<https://github.com/openai/tart>) uses the Fair
  Source licence FSL-1.1-ALv2, which is not an open-source licence. Orchard uses the same licence
  (**Not verified**). Lume (<https://github.com/trycua/cua>) is MIT. Anka is commercial
  (<https://docs.veertu.com/anka/licensing/>).

**Inference:** there is no container route to Windows or macOS work that is also a security
boundary. The unit of isolation on those systems is a virtual machine, and on macOS a Mac hosts
at most two of them. How Windows client licences apply to unattended build VMs was not settled
by what we read. This is not legal advice.

### Devices in a Linux container

**Verified:**

- Kubernetes device plugins and Dynamic Resource Allocation ("Stable since Kubernetes v1.35")
  place a pod on a node with the device and hand it device nodes, mounts and environment
  variables (<https://kubernetes.io/docs/concepts/scheduling-eviction/dynamic-resource-allocation/>).
  The workload container does not need to be privileged.
- Docker: "The `--device` option cannot be safely used with ephemeral devices"
  (<https://docs.docker.com/reference/cli/docker/container/run/>). A phone or board that
  re-enumerates gets a new device node.
- bubblewrap's `--dev` exposes only a few standard nodes, and plain binds are mounted `nodev`.
  A device reaches the sandbox only through an explicit `--dev-bind`
  (<https://github.com/containers/bubblewrap>).
- Seccomp filters "may not dereference pointers"
  (<https://docs.kernel.org/userspace-api/seccomp_filter.html>). A filter can match an ioctl
  number, not the data behind it.
- The NVIDIA container toolkit had container escapes
  (<https://nvd.nist.gov/vuln/detail/CVE-2024-0132>,
  <https://nvd.nist.gov/vuln/detail/CVE-2025-23266>), and the NVIDIA Linux driver had ioctl flaws
  reachable by an unprivileged caller (<https://nvd.nist.gov/vuln/detail/CVE-2026-47561>).
- GPU time-slicing gives "no memory or fault-isolation between replicas"
  (<https://docs.nvidia.com/datacenter/cloud-native/gpu-operator/latest/gpu-sharing.html>).
- Docker Desktop: "does not support direct USB device passthrough"
  (<https://docs.docker.com/desktop/troubleshoot-and-support/faqs/general/>), and GPU support is
  "only available on Windows with the WSL 2 backend"
  (<https://docs.docker.com/desktop/features/gpu/>).

**Inference:** passing a device into the sandbox gives agent-written code direct access to a
host kernel driver, or raw access to the device. The seccomp profile of ADR-0012 can narrow that
only a little. Code with write access to a USB device can flash it, so a change can survive into
the next job. A plugin-allocated device is held for the life of the pod, so a long-lived cell
would hold a scarce GPU while it waits for a model.

### Running one step somewhere else

**Verified:**

- No system we read cleans a long-lived Windows or macOS machine between jobs. GitHub says
  self-hosted runners "should almost never be used for public repositories", and of one-job
  runners that "Re-using hardware to host JIT runners can risk exposing information"
  (<https://docs.github.com/en/actions/reference/security/secure-use>). GitLab's shell and SSH
  executors give no clean environment (<https://docs.gitlab.com/runner/executors/>). Woodpecker's
  local backend runs "without any isolation"
  (<https://woodpecker-ci.org/docs/administration/configuration/backends/local>).
- CI systems can be started over HTTP. GitHub's `workflow_dispatch` returns the run id, and runs
  can be polled and cancelled (<https://docs.github.com/en/rest/actions/workflows>). Hosted
  runners give a fresh Windows or macOS VM per job
  (<https://docs.github.com/en/actions/reference/runners/github-hosted-runners>).
- The Remote Execution API takes an arbitrary command with content-addressed inputs and outputs
  and matches `OSFamily` and `ISA` platform properties
  (<https://github.com/bazelbuild/remote-apis>). It defines no isolation and no reservation.
  Buildbarn (Apache-2.0) implements it with Windows and macOS runner code
  (<https://github.com/buildbarn/bb-remote-execution>). NativeLink uses a Fair Source licence
  (<https://github.com/TraceMachina/nativelink>).
- Board farms exist. labgrid has places that are acquired and reservations that queue
  (<https://labgrid.readthedocs.io/>). Jumpstarter (Apache-2.0) has label-selected, time-limited
  exclusive leases (<https://jumpstarter.dev/>).
- OpenSSH `ForceCommand` and certificates limit what can be started, not what the started code
  does (<https://man.openbsd.org/sshd_config>).
- A2A 1.0 delegates a whole task to another agent (<https://a2a-protocol.org/latest/specification/>).
  It has no hardware matching and no command contract.

**Inference:** a machine that runs hostile code can report false results, whatever the
transport. Only a result that someone else can check (a commit, a digest, an attestation that is
verified) carries weight. Almost every option needs the engine to record an external run id
before it waits, and to reconcile after a restart.

### Interactive work on another system

**Verified:**

- ACP defines only the stdio transport today; a remote transport "is being specified"
  (<https://agentclientprotocol.com/protocol/transports>).
- ACP v1 lets the client offer file and terminal methods. ACP v2, in preview since 2026-11-20,
  removes them because "this hasn't been widely adopted"
  (<https://agentclientprotocol.com/rfds/v2/client-filesystem-terminal-capabilities>). A search of
  the code of claude-agent-acp 0.119.2 (<https://github.com/agentclientprotocol/claude-agent-acp>)
  and opencode 2.6.7 (<https://github.com/anomalyco/opencode>) found no tool that uses them for
  shell commands.
- MCP has a remote transport (Streamable HTTP) with an optional OAuth-based authorisation
  (<https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http>).
  Closing a response stream "MUST be treated by the server as cancellation".
- Tool servers for exactly this work exist: Xcode ships one (`xcrun mcpbridge`,
  <https://developer.apple.com/documentation/xcode/giving-external-agents-access-to-xcode>), and
  there are maintained servers for mobile builds
  (<https://github.com/getsentry/MobileBuildMCP>), Appium
  (<https://github.com/appium/appium-mcp>), Windows desktop control
  (<https://github.com/CursorTouch/Windows-MCP>), SSH shells
  (<https://github.com/tufantunc/ssh-mcp>) and browsers
  (<https://github.com/microsoft/playwright-mcp>). Their own READMEs say they are "not a sandbox"
  or "not a security boundary".
- Claude Code runs natively on macOS and Windows (<https://code.claude.com/docs/en/setup>), and its
  sandbox is not supported on native Windows. A harness can be pointed at a model gateway with
  `ANTHROPIC_BASE_URL`, so it need not hold a provider key
  (<https://code.claude.com/docs/en/llm-gateway-connect>).
- Computer-use tools need a helper on the target, and both Anthropic
  (<https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool>) and OpenAI
  (<https://developers.openai.com/api/docs/guides/tools-computer-use>) advise a dedicated VM, an
  allow-list and treating screen content as untrusted.

**Inference:** three shapes are possible.

| Shape | Where the harness runs | Where commands run | Status |
| --- | --- | --- | --- |
| A Remote tools | In the Linux sandbox | On the environment, through MCP tools | Works with today's parts |
| B Forwarded ACP file and terminal calls | In the Linux sandbox | Meant to be remote | Not viable: unused by harnesses, removed in ACP v2 |
| C Remote harness | On the environment | On the environment | Possible over an SSH stdio pipe; not tested |

## Options

O1. **Native cells per system.** Engine, gateway and sandboxed harness run on Windows or macOS.

O2. **Devices passed into the Linux cell.** Node selection and device plugins or Docker device
flags bring a GPU or USB device into the cell, and into the sandbox with a device bind.

O3. **A remote worker that runs a command step.** A `run: shell` step executes on another
machine: an own small worker, SSH, or the Remote Execution API.

O4. **An existing CI system, started through the HTTP step.** The cell pushes a commit, starts a
run, waits and reads the result.

O5. **A second cell or an outer orchestrator that places work.** The launcher of
[ADR-0024](adr/0024-a-workcell-runs-one-task.md) starts cells on suitable hosts.

O6. **Remote tools over MCP.** The harness stays in the Linux sandbox. An MCP server, in the
environment or in the cell in front of it, offers build, run, editor or device tools. The gateway
is the agent's only route to it.

O7. **A remote harness.** The harness runs on the environment and the engine drives it over ACP
through a tunnel.

### Options against the cases

"Fits" means the case can be done. "Partly" and "no" carry the reason.

| | C1 Windows build | C2 Xcode and signing | C3 Linux GPU | C4 Attached device | C5 Interactive |
| --- | --- | --- | --- | --- | --- |
| O1 Native cells | fits: runs on Windows, weak sandbox | fits: runs on a Mac, weak sandbox | fits, but adds nothing over a Linux cell | fits, weak sandbox; the device is as raw as in O2 | fits: tools are local, weak sandbox |
| O2 Devices in the cell | no: Linux only | no: Linux only | fits: device passed in, boundary weakened | fits: on Linux hosts, boundary weakened | partly: Linux work only |
| O3 Remote command step | fits: a command on a Windows worker | fits: a command on a Mac, signing kept apart | fits: a command on a GPU worker | fits: with a lease | no: one command at a time |
| O4 CI over HTTP | fits: hosted runners | fits: hosted runners, protected signing job | fits: on paid or own runners | partly: device farms only | no: one run at a time, no session |
| O5 Second cell, orchestrator | no: cells are Linux | no: cells are Linux | fits: a cell on a GPU node, as O2 | fits: on Linux hosts, as O2 | no: cells are Linux |
| O6 Remote tools over MCP | fits: tools on a Windows VM | fits: tools on a Mac, signing kept apart | fits: tools on a GPU node | fits: with a lease | fits: one build per loop pass until a faster loop is decided |
| O7 Remote harness | fits: harness on Windows | fits: harness on a Mac, signing kept apart | fits, but adds nothing over a Linux cell | fits: harness next to the device | fits: full fidelity |

### Options against the criteria

| | K1 Boundary | K2 Secrets | K3 Fidelity | K4 Reuse | K5 Operations | K6 Feasibility |
| --- | --- | --- | --- | --- | --- | --- |
| O1 | weak: a second and third threat model; no syscall filter or PID isolation | weaker: zones 2 and 3 share a machine with a weaker zone 1 | full: runs on the target system itself | little: uid split, seccomp, AppArmor all redone | same as today: steps still run inside the cell | doubtful: srt on Windows is alpha; `sandbox-exec` is deprecated |
| O2 | weakened: driver ioctls or raw device inside the sandbox (ADR-0012) | holds: the secret zones do not change | full on Linux: the work runs on the real device | high: Kubernetes does the placing | costly: device held for the pod's life | limited: no USB on Docker Desktop; GPU only on WSL 2 there |
| O3 | outside srt: the boundary is the environment's | holds, on a condition: the worker has none of the cell's secrets | full: runs on the target system or device | mixed: own worker is new code; REAPI is a service to run | depends on the transport: all ours with SSH; partial with REAPI | good: SSH exists, and Buildbarn has Windows and macOS runner code |
| O4 | not ours: the boundary is the CI system's | holds inside the cell: a separate credential starts runs; signing can sit in a protected CI job | full for builds: runners of the target system; devices only partly, through farms | highest: nothing to build beyond the HTTP step | good: the CI system queues and cancels | good: CI systems start, poll and cancel runs over HTTP; needs a forge |
| O5 | unchanged: each cell keeps the same sandbox | unchanged: each cell has the same zones | none for other systems: a second cell is still Linux | high: the launcher is planned anyway | good: the launcher starts ordinary cells | no: does not answer the question for Windows or macOS |
| O6 | partly: harness stays in srt; tool calls run code outside it | holds inside the cell: in placement (a) the credential can leak back, bounded; in placement (b) the key stays in the cell; see Trust | full, with a limit: only what the tools expose | high: agentgateway already proxies MCP; servers exist | split: the engine does not see tool calls; the server owns the job | good: the parts exist; the MCP route is still undecided |
| O7 | weak: the whole harness leaves srt | weaker: model traffic needs a route back to the gateway; a gateway token is on the environment | full: the harness runs on the target itself | low: tunnel, clean stdio, process clean-up are untested | fragile: a lost tunnel ends the session | doubtful: not tested; no sandbox on native Windows |

### What the comparison says

- **O1 is rejected.** It gives a weaker boundary on exactly the systems where the agent would
  touch the most, it adds nothing for devices beyond O2, and it triples the security work.
- **O5 does not answer the question** for Windows or macOS, because a second cell is still a
  Linux cell. It stays the way to place a cell on a Linux node with the right hardware.
- **O2 is not the default.** It is a stated lowering of the ADR-0012 boundary. It stays possible
  later for a Linux GPU job, with its own ADR.
- **O6 is the main mechanism.** O1 and O7 also fit all five cases. O6 is the only option that
  fits all five while the harness stays inside the Linux sandbox and model traffic stays inside
  the cell. It keeps ADR-0003 holding inside the cell and is made of parts that exist.
- **O4 is the smallest thing for plain builds.** It needs the HTTP step, which is built and has
  run live against a stub forge only, and a credential that may start runs.
- **O3 and O7 are held back** until a case shows that O6 and O4 are not enough. O3 would serve a
  deterministic step with no agent and no CI system. O7 would serve work that needs the whole
  native environment around the harness.

The starting hypothesis of this work was: the cell stays Linux only, and only the steps that need
something else run on a remote worker. The first half holds. The second half is too narrow in
one way: a worker that runs single command steps does not cover interactive work, which is the
most common need. The unit that fits is an *environment the agent can reach with tools*, not a
*worker that runs a step*.

## The design

### Where a cell runs

A cell is one Linux container, as [ADR-0001](adr/0001-one-container.md) says.

- On a Linux host it runs as today.
- On a Windows or macOS host it runs in a Linux VM (WSL 2, or a container machine such as
  colima or Podman machine). The sandbox guarantees are those of the Linux guest.
  **Inference** (only Docker Desktop was checked): the Linux VM on such a host has no USB devices
  by default and, on macOS, no real GPU.
- A native Windows build of `workcell` stays for development and tests only, with no sandbox,
  as [ADR-0017](adr/0017-harness-environment-contract.md) decided. This design adds that it
  carries no security promise, and gives macOS the same status. Neither is a supported way to
  run agent work.
- ADR-0017 gave as its reason that srt does not run on Windows. Upstream has since added alpha
  Windows support. The decision stands for the reasons in the table above, not for that one.

### Named external environments

An **environment** is a place outside the cell where work can run: a throwaway Windows VM, a Mac
with Xcode, a GPU node, a desktop with a game editor, a rack with a board.

- The **operator** registers environments in the cell's configuration, each under a name. The
  entry holds how to reach it (a route through the gateway, or for a tool server in the cell the
  SSH target), a reference to the credential, its trust class and what it offers (system,
  architecture, devices) as plain labels.
- A **workflow never names a machine**, a system or a device. An agent definition lists the tool
  servers it may use, by name, as it does for any MCP server. A step that needs a CI run uses the
  HTTP step with a named endpoint. This is the same rule as secrets by reference in
  [ADR-0003](adr/0003-no-secrets-in-the-sandbox.md): the workflow holds a name, and the
  configuration resolves it.
- **Matching is the operator's and the launcher's job**, not the engine's. Whoever starts the
  cell binds each name to a real environment. A workflow that needs "the Windows build tools"
  runs unchanged against a hosted CI runner, a VM pool or a desk-side machine.
- The engine checks before a run starts that every name the workflow uses is bound, and fails
  early if one is not.

This keeps the workflow format inside the Serverless Workflow subset. The strict parser accepts
no `metadata` or extension field today, and this design asks for none.

### How an agent uses an environment

Figure 1 shows the path, with the tool server in the environment. The numbers match the steps
under it.

```mermaid
flowchart LR
    subgraph cell["Cell: one Linux container"]
        subgraph z1["Zone 1: sandboxes (srt), one per step"]
            harness["Harness, agent step"]
            cpsteps["Commit and push steps, no agent"]
        end
        subgraph z2["Zone 2: gateway"]
            gw["agentgateway"]
        end
        subgraph z3["Zone 3: engine"]
            engine["Engine and control plane"]
        end
    end
    subgraph env["Environment: outside the cell, own trust class"]
        tools["Tool server"]
        work["Build, run, editor, device"]
    end
    forge["Forge"]
    ci["CI system, or a run in an environment"]

    engine -- "1 starts agent step" --> harness
    engine -- "2 starts commit and push" --> cpsteps
    cpsteps -- "2 git push" --> gw
    gw -- "2 push with forge token" --> forge
    engine -- "3 starts next agent step" --> harness
    harness -- "3 tool call naming the commit" --> gw
    gw -- "4 call with injected credential" --> tools
    tools -- "5 fetches the commit, read-only" --> forge
    tools -- "6 builds or runs" --> work
    tools -- "7 result and commit id" --> gw
    gw -- "7 result" --> harness
    engine -- "8 HTTP step" --> gw
    gw -- "9 starts run on the commit" --> ci
    engine -- "10 records run id, polls" --> gw
```

*Figure 1. Where the work of a step runs, and the trust boundaries. Renders the sections "Named
external environments" and "How an agent uses an environment" of this document. The text is
authoritative; the figure is not normative.*

See also the [illustrated explainer](explainers/platforms-and-hardware.html).

The working loop of an agent, steps 1 to 7:

1. The engine starts an agent step. The harness runs inside the sandbox, as today, and the agent
   edits the workspace there.
2. The engine runs the commit and push steps. They have no agent. The push goes through the
   gateway, which adds the forge token
   ([ADR-0026](adr/0026-forge-token-only-in-agentgateway.md)), to the forge.
3. The engine starts the next agent step. The agent calls a tool of the environment, for example
   "build this" or "run the test scene", and names the pushed commit. The call goes to the
   gateway's MCP route.
4. The gateway adds the environment's credential and forwards the call to the tool server. The
   sandbox is not given that credential, and it cannot reach the environment any other way.
5. The tool server fetches that commit from the forge with its own read-only access.
6. It builds or runs on the real system, editor or device.
7. The result, with the commit id it built, returns through the gateway to the harness. The agent
   reads it and edits again. A workflow loop returns to step 2.

The result that counts, steps 8 to 10:

8. For the result that counts, the engine runs an HTTP step.
9. Through the gateway, which injects the target's credential, the engine starts a run on the
   pushed commit in a CI system or in an environment.
10. The engine records the run id and polls through the gateway until the run ends.

This loop is coarse: one build per pass of a workflow loop. It uses only parts that
[ADR-0024](adr/0024-a-workcell-runs-one-task.md) already defines, plus the MCP route. A faster
inner loop, where an uncommitted or unpushed change reaches the environment inside one agent step,
is undecided. The leading candidate is a direct transfer by a tool server in the cell (variant (b)
under "Where the tool server sits, and SSH"). Another is a scratch remote that an agent step may
push to. Each moves unpushed work out of an agent step and needs its own decision. The first spike
measures whether the coarse loop is usable, and compares it with the direct transfer.

In this figure, with the tool server in the environment, the gateway is the only door out of
the cell. A tool server in the cell would also need an SSH connection through the cell's
controlled egress, a route that is undecided. The two halves differ on purpose. A tool result
in steps 3 to 7 is working feedback for the agent, and the engine does not rely on it. The
engine relies only on a run that it started itself, on a commit that a push step put on the
forge.

### Where the tool server sits, and SSH

The agent always sees tools. What is behind a tool can be SSH. What this design rules out is the
sandbox holding an SSH key or opening the connection itself: the sandbox has no route to an
environment (its egress allow-list never includes one) and holds no secrets
([ADR-0003](adr/0003-no-secrets-in-the-sandbox.md)).

A tool server can sit in one of two places.

**(a) In the environment.** This is needed when the tool lives inside an application, such as an
editor's own tool server or Xcode's. The operator installs and runs it there. The gateway
forwards the calls and injects the credential. Figure 1 shows this variant.

**(b) In the cell**, beside the gateway, outside the sandbox, speaking SSH to the environment. It
holds the SSH key as a zone 2 secret. The environment then needs an SSH server and a
low-privilege account; nothing of ours is installed there.

- The agent sees a few tools, for example "run this command" and "fetch this file", and in the
  candidate below "send my workspace". The agent's calls still go through the gateway's MCP route.
- In the baseline the tool runs commands over SSH, and the environment fetches the pushed commit
  from the forge. So the environment also needs git and read access to the forge.
- **Verified** (its README): an existing SSH tool server shows the shape, with a command policy,
  approvals and an audit log (<https://github.com/tufantunc/ssh-mcp>, read 2026-12-23).
- The environment credential never leaves the cell, so the leak described under Trust does not
  arise.
- The cost: "run this command" is the widest possible tool, so the environment's own boundary and
  trust class carry all the weight. It is also one more process in the container
  ([ADR-0001](adr/0001-one-container.md) still holds: one container).
- The SSH connection leaves the cell, so it must pass the cell's egress
  ([ADR-0001](adr/0001-one-container.md)). Whether agentgateway can carry it is **not verified**.
- **Not verified:** on Windows, a process started over SSH may not reach the logged-in desktop. A
  game window and a screenshot may then need a small helper on the target.

**How the code could get there in variant (b).** In the candidate, the cell-side tool server
sends the workspace itself, over the same SSH connection, as a git push to a repository on the
environment or as a file sync. No forge is involved, large assets do not pass through the forge,
and work that is not committed or not pushed can be sent (a git push carries only what is
committed; a file sync carries the rest). The agent asks for the transfer with a tool call; it
does not hold the key and does not open the connection. This is the leading candidate for the
faster inner loop that the coarse loop lacks. It is not decided and not verified, and it depends
on these points:

- The tool server must read the workspace across the uid split of
  [ADR-0022](adr/0022-separate-uids-for-gateway-serve-and-harness.md). It holds a key, so it must
  not run as the harness uid. It must also not run as the gateway uid, which holds the model and
  forge tokens, or as the `serve` uid. So it needs a uid of its own. That is a change to
  ADR-0022, to be made in the decision that defines this server. ADR-0022 says who can read the
  session directories, not the step's working directory, where the workspace is. Files the
  harness creates belong to the harness uid and may be owner-only. Who creates the workspace is
  open (roadmap item N10). So this **must be checked**.
- The workspace is untrusted. Git run over it by a process that holds a key can run the agent's
  code ([ADR-0024](adr/0024-a-workcell-runs-one-task.md)), so the transfer must rule that out.
  Decision 4 of ADR-0024 says "command steps run under srt as the harness uid, never in the
  engine's process or uid", because git would run agent-controlled code. Git run outside srt by
  a process that holds a key departs from that rule. So the candidate needs that decision too.
- A file sync that follows a link made by the agent could send the key, or other files the
  server can read. The sync must not follow links out of the workspace.
- It needs the MCP route for agent steps, like every tool.
- It lets an agent step move its workspace out of the cell to one named environment. That is a new
  flow, and the decision that defines the MCP route has to state it.
- A result from a transferred workspace names no pushed commit. How it is tied to what was sent,
  for example by a digest, is undecided.

A step with no agent can use the same server: the engine, not the agent, asks for "send the
workspace, run this command". Whether that is a new step kind or an HTTP step against the tool
server is undecided.

The coarse loop, with a pushed commit, stays the proposed baseline. The first spike measures
both.

### How this fits the accepted network rules

What this design needs that is not decided today depends on where the tool server sits. Both
placements need the MCP route for agent steps. Placement (b) also needs an egress route for the
SSH connection out of the cell, and a decision on the workspace-transfer flow.

- [ADR-0024](adr/0024-a-workcell-runs-one-task.md) gives each step kind a network profile. An
  agent step reaches the model listener only, and controlled egress when that is built. It
  "cannot reach a token-injecting forge route". This design keeps the forge half: the agent never
  reaches a token-injecting forge route, and it never pushes to the forge. It changes the agent
  profile by one allowed port, for the MCP route (next point). Step 2 uses the commit and push
  steps, and the `forge-git` profile for the push, as ADR-0024 describes them.
- [ADR-0018](adr/0018-model-proxy-over-one-loopback-port.md) allows a harness "exactly one
  allow-listed loopback" port and leaves the MCP proxy undecided. ADR-0024 expects an
  agent-facing MCP proxy but does not define its route. Steps 3 and 7 need that route: a second
  allowed loopback port in the agent profile, for the gateway's MCP listener. That is a change
  to the sandbox's allow-list. It belongs to the decision that defines the MCP proxy route, and
  this design depends on that decision.
- A route that lets an agent step use a credential it does not hold is the confused-deputy shape
  that ADR-0024 closed for the forge. Here it is accepted within bounds that depend on where the
  tool server sits.
  - **Placement (a), in the environment.** The credential opens only the named tool server. An
    environment that runs agent code holds none of the cell's secrets; at most its own read-only
    forge access for one repository, and the credential check of the tool server or its front
    process. And the engine does not rely on what comes back. An agent can make the environment
    do whatever its tools allow, and nothing more.
  - **Placement (b), in the cell.** The SSH key stays in the cell (zone 2). This extends zone 2,
    which ADR-0003 defines as the proxy layer, to one more process, and the decision that defines
    this server must say so. The key opens one
    low-privilege account on one named environment. "Run this command" lets the agent do anything
    that account can do there. So the bound is the account and the environment's trust class, not
    the tool. The key should be made per run for a `disposable` environment. It is long-lived on a
    `dedicated` one, where the operator rotates it. The engine does not rely on what comes back,
    as in (a).

  A `personal` environment does not meet these bounds, because that machine holds its owner's
  secrets. That is why it is never a default.

### Trust

Agent-written code runs in the environment, outside our sandbox. The design says so plainly and
gives each environment a **trust class**. The class is set by the operator and shown in run
status. It is recorded per bound name for each run, and with each result of a run that the engine
started.

| Class | What it is | Cleaning | Use for |
| --- | --- | --- | --- |
| `disposable` | A fresh VM or container per run, destroyed afterwards | By destruction | The default. C1, C2 in a macOS VM, C3 as a job pod, most of C5 |
| `dedicated` | A long-lived machine used only for agent work, with a low-privilege account | Best effort; a run can leave things behind | Hardware that cannot be thrown away: C4, a GPU host, a Mac beyond its two VMs |
| `personal` | A person's own working machine | None | Development convenience only. Agent code has that account's rights |

Recommendation, from the evidence above:

- **`disposable` is the default and the only class for unattended runs on code the operator does
  not fully trust.** No system we read cleans a reused Windows or macOS machine, and the
  projects that run such machines warn against it.
- **`dedicated` is accepted where hardware forces it.** The run record shows that a reused
  machine was used. It holds none of the cell's secrets; at most its own read-only forge access
  for one repository, and the credential check of the tool server or its front process. It sits
  on a network that reaches only what the work needs.
- **`personal` is never used by default.** An operator may bind it for their own interactive
  work, knowing that the agent then acts with their rights on that machine. A cell refuses to
  use a `personal` environment for a run that was not started by its owner. That check needs
  the control plane to know who started a run. The REST API requires a bearer token
  ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md)), but one token may do
  everything and there are no user accounts, so the rule cannot be enforced yet.

The rule for environments that run agent code. A `personal` environment cannot meet it, which is
why it is opt-in only:

- **No cell secrets, and as little long-lived secret as possible.** It holds none of the cell's
  secrets; at most its own read-only forge access for one repository, and the credential check of
  the tool server or its front process. That check can be long-lived on a `dedicated`
  environment. It is made per run only for a `disposable` one, where the environment allows. The
  operator provisions the forge access, short-lived where the forge allows. It is not the cell's
  forge token, which stays only in the gateway, as
  [ADR-0024](adr/0024-a-workcell-runs-one-task.md) and
  [ADR-0026](adr/0026-forge-token-only-in-agentgateway.md) say. A public repository needs none,
  and nor does a workspace sent directly (variant (b)).

Rules for signing, for runs that hold secrets and for results:

- **Signing is a separate environment.** A signing key, a notarisation credential or a store API
  key lives in an environment that runs no agent code: a protected CI job or a signing service.
  It takes an artifact by digest, signs it and returns it. Signing is never an agent-facing tool.
  Only an engine-run step (an HTTP step) asks for it, behind a gate: a human approval or a
  workflow condition. The agent never sees the key. Whether Apple's cloud-managed signing can
  replace a local key for all distribution kinds is **not verified**; reports differ.
- **A CI run with secrets is defined outside the agent's reach.** When a CI system does the
  signing, or any run that holds secrets, the workflow definition it runs and the scope of its
  secrets must be outside the agent's control: a protected branch or a separate repository.
  Otherwise the CI run executes a definition from the branch the agent wrote.
- **Starting a CI run has its own credential.** It needs a right to start runs.
  [ADR-0024](adr/0024-a-workcell-runs-one-task.md) lists less for the forge token: "Actions
  read". So this is a separate endpoint credential in the gateway, not a wider forge token.
- **The environment is not trusted to tell the truth.** A result is a claim until it is tied to
  something checkable: the commit id that was built, a digest of each artifact, and, where the
  environment can give one, an attestation that is verified outside it. For a run that the
  engine started, the engine records the commit id it asked for and the one the result names,
  and fails the step when they differ. That catches a stale result. It does not catch a lying
  environment; only rebuilding on a `disposable` environment or a verified attestation does.
  Tool results inside an agent step are not checked this way. They are feedback for the agent.

**[ADR-0003](adr/0003-no-secrets-in-the-sandbox.md) and the environment credential.** Inside the
cell, ADR-0003 holds as it is. The environment credential is a zone 2 secret. But it arrives in
the environment, at the tool server or at the front process that checks it, in a place where
agent-written code runs. That code might read it and return it in a tool result. The design
therefore requires:

1. The credential is held and checked by a process that runs apart from the jobs (another
   account or another VM), so job code cannot read its memory or requests. A tool server that
   lives inside an application (an editor's own tool server) cannot be that process, because
   project code runs inside it. There, a separate front process in the environment holds and
   checks the credential and forwards to the application's tool server on loopback. The jobs and
   the application run under another account or in another VM than that front process. Where an
   environment cannot arrange that, this requirement is not met and only requirements 2 and 3
   bound the leak.
2. The credential opens only that one tool server and nothing else. Leaked into the sandbox, it
   gives the agent nothing it cannot already do through the gateway.
3. For a `disposable` environment, the credential is made per run where the environment allows.

This is a residual risk that the design accepts. It is not a full guarantee. It arises with the
tool server in the environment. With the tool server in the cell (variant (b)), the SSH key stays
in the cell.

An environment is a new, fourth kind of place: outside the cell, under its own boundary, and
running untrusted code.

### Workspace and results

- **In, for a run the engine starts:** the work reaches the environment or the CI system as a
  commit that a push step put on the forge. The commit id names exactly what was built.
- **In, inside an agent step:** the agent does not commit or push. A tool call names a commit
  that the engine's commit and push steps put on the forge, and the environment fetches it
  itself. A later change reaches the environment only on the next pass of the workflow loop.
- **In, by direct transfer (a candidate, not decided):** a tool server in the cell sends the
  workspace to the environment over SSH, with no forge. See "Where the tool server sits, and
  SSH".
- **Out:** small results (exit status, test summary, log tail, a screenshot) come back in the
  tool result or the HTTP response. Large artifacts stay in the environment's or the CI system's
  store, and the result names them by digest and location.
- **Not covered by the baseline:** uncommitted work, and sources too large or too private for the
  forge. The direct transfer would cover them. The first spike tries it; it is not decided.
- **Limit:** the harness's own file and shell tools still act on the Linux workspace. An agent
  that edits there and builds elsewhere sees the effect of an edit only after the commit and push
  steps have run. The agent definition has to say so.

### Scarce hardware, failures and reruns

- **Reservation is the environment's job.** Workcell builds no leasing. A board farm manager
  (Jumpstarter or labgrid), a CI system's queue or Kubernetes holds the device. A tool call or
  an HTTP step that cannot get the device waits or fails there.
- **Timeout:** every HTTP step has a limit in the engine. When it passes, the engine records the
  step as failed. It does not cancel a CI run: the workflow sends the cancel when its own poll
  budget runs out, and otherwise the CI job's own time limit ends the run
  ([ADR-0041](adr/0041-ci-over-http.md), section 4). A tool call inside an agent step is
  not seen by the engine. It is bounded by the agent step's own limit. A long job is started and
  then asked about. The tool server gives each job a lease that expires unless renewed, and
  accepts an explicit cancel.
- **Lost connection:** for MCP, a closed stream is a cancellation by the protocol's own rule, so
  a long build must be a job that the agent starts and then asks about, not one held-open call.
  The CI path already works that way.
- **Restart of `serve`:** for a run that the engine started, it writes the external run id to
  the event log before it waits. After a restart it looks the run up and either continues to wait
  or records the outcome.
  CI over HTTP needs no durable waits for this: the completed start is not sent again, and a
  running `wait` starts again in full ([ADR-0041](adr/0041-ci-over-http.md), section 4).
  Tool calls made by the harness are not resumed; the agent step is rerun under the engine's
  existing rules.
- **Rerun:** over HTTP, a rerun of a failed run does not send the CI start again, so it never
  starts a second CI run silently. The workflow sends the Workcell run id with the start and finds
  the CI run by it. A new Workcell run has a new id and starts a new CI run
  ([ADR-0041](adr/0041-ci-over-http.md), section 4).

### Devices on Linux

- The default for a GPU or device job on Linux is the same as for other systems: it runs in an
  environment, here a separate job pod or runner on a node with the device, reached by a tool or
  an HTTP step. The cell does not hold the device while the agent thinks.
- Passing a device into the cell's sandbox is not part of this design. It may be proposed later
  for a Linux GPU job, with an ADR that states what it does to ADR-0012.
- An attached device is always `dedicated`. Code with raw access can change its firmware. The
  environment should re-flash a known image before each use where the device allows it.

## The cases, walked through

| Case | How it runs under this design |
| --- | --- |
| C1 Windows build and test | With an agent: a tool server in a `disposable` Windows VM. Without one: an HTTP step that starts a CI run on a hosted Windows runner. |
| C2 Xcode build with signing | Build and test in a `disposable` macOS VM on a Mac (at most two per Mac). Signing and notarisation in a separate environment that runs no agent code, asked for by a gated HTTP step. |
| C3 Linux GPU job | A job pod or runner on a GPU node, started by a tool or an HTTP step. The cell itself holds no GPU. |
| C4 Attached device | A `dedicated` environment in front of a board manager that leases the device. Re-flash before use. The run record shows a reused machine. |
| C5 Interactive work | A tool server next to the editor, simulator or game. The agent stays in the Linux sandbox and works through tool calls, one build per loop pass. `disposable` where the system can be virtualised; `personal` only for the owner's own session. A game that needs a GPU: develop in the cell, commit and push, then a GPU environment builds and runs that commit and returns logs and a screenshot. A direct transfer of the workspace is a candidate, not decided. |

## What this design does not settle

These wait on a measurement or a later stage, and are listed here; the spikes are in the
[roadmap](roadmap.md).

- The MCP proxy route for agent steps: the second allowed loopback port in the agent profile.
  It is undecided in ADR-0018 and ADR-0024, and this design depends on it.
- Whether agentgateway carries a long-running remote MCP session with an injected credential the
  way this design needs. Spike.
- Whether the coarse loop (one build per loop pass) is usable. The first spike measures it.
- How a faster inner loop would send an unpushed change to the environment. The direct transfer
  over SSH from the cell is the leading candidate. It needs its own decision.
- Where a cell-side tool server runs: its uid, how it reads the workspace and how its SSH
  connection leaves the cell.
- Whether a tool server for a real editor works from inside the sandbox through the gateway,
  including a job that outlives one call. Spike.
- The exact configuration keys for an environment. They are designed when the first stage is
  built.
- Whether a step with no agent should call an environment's tool directly, instead of going
  through a CI system, for example "send the workspace, run this command". That would need a new
  step kind in the workflow format, or an HTTP step against the tool server.
- A remote command step (O3) and a remote harness (O7). Both wait for a case that the first
  stages cannot serve.

**The first spike.** A game project is developed in the cell and must run on a Windows machine
with a GPU. The spike sends the work there, runs the game for a short scripted session, and brings
back the log and a screenshot. Which machine is the target, a throwaway VM or a dedicated one,
is decided when the spike is set up. The spike does this in two ways:

1. A pushed commit, with a tool server in the environment.
2. SSH from the cell, with a direct transfer of the workspace.

For each way it reports:

- what had to be installed on the target;
- the time a change takes to arrive, as a thing to measure;
- whether job code can read a credential;
- what the sandbox allow-list needed.

The spike also looks at:

- whether agentgateway carries the session with an injected credential;
- a job that is started, leased and asked about;
- a timeout and an explicit cancel;
- whether the one-build-per-loop-pass cycle is usable.

## Sources

All read on 2026-12-23. Links are given next to the sourced facts above, and facts without one are
marked. The survey of the project owner's projects is not a published source. The main ones:

- srt: <https://github.com/anthropics/sandbox-runtime> (README, source, issues; release 0.0.84).
- Apple: macOS licence at <https://www.apple.com/legal/sla/>; Virtualization framework and Xcode
  documentation at <https://developer.apple.com/documentation/>.
- Microsoft: container isolation, servicing criteria, WSL and licensing pages at
  <https://learn.microsoft.com/> and <https://www.microsoft.com/>.
- Kubernetes: device plugins, Dynamic Resource Allocation and Windows pages at
  <https://kubernetes.io/docs/>.
- Docker and NVIDIA: <https://docs.docker.com/> and <https://docs.nvidia.com/>; CVE records at
  <https://nvd.nist.gov/>.
- CI systems: <https://docs.github.com/en/actions>, <https://docs.gitlab.com/runner/>,
  <https://woodpecker-ci.org/docs/>.
- Remote Execution API: <https://github.com/bazelbuild/remote-apis> and
  <https://github.com/buildbarn/bb-remote-execution>.
- Board farms: <https://labgrid.readthedocs.io/> and <https://jumpstarter.dev/>.
- Protocols: <https://agentclientprotocol.com/>, <https://modelcontextprotocol.io/> and
  <https://a2a-protocol.org/>.
