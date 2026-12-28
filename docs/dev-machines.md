# Dev machines

What exists, and what would have to be built outside Workcell, so that agents can build, run, test
and visually check software and games on Windows and macOS machines. This is desk research. Nothing
here was run, installed or connected to. It starts from
[ADR-0038](adr/0038-remote-tools-workcell-builds-the-route.md),
[ADR-0033](adr/0033-linux-cells-and-named-external-environments.md),
[platforms-and-hardware.md](platforms-and-hardware.md) and the
[remote-tools spike](../spikes/remote-tools/README.md), and does not redo them.

Research date: 2026-12-28. Every link was read on that date. Each claim carries a label:

- **V**, verified: read at the primary documentation, licence text or source file.
- **C**, vendor claim: the vendor, a partner or a forum says so, or only a search excerpt was seen.
- **I**, inference: our own conclusion from the above.
- **H**, hypothesis: plausible, and only a run can settle it.

Most pages were read through a fetch tool that summarises long pages, so wording may differ from
the source. A second pass reopened every link behind a **V** claim and corrected what did not
hold. The project owner's own projects were also surveyed. That survey is not a published
source; its lessons are given in general terms.

## The short answer

1. No existing program offers the whole job contract of ADR-0038. CI runners come closest. Tool
   servers of editors and engines, UI drivers and remote execution systems each cover one part.
2. **Use** an existing CI runner for "build and test this commit". This is roadmap stage 2.
3. **Use** existing tool servers and UI drivers as the tools of an interactive job. None of them
   owns a job, so none can stand alone behind the gateway.
4. **Build** one small thing for the interactive case: a job owner that sits in front of those
   tools. It is a separate project, not part of Workcell. It is sketched below.
5. The hard part is not compiling. It is the logged-in desktop session, one-time consent and
   elevation, and state left on a machine that is not thrown away.

## The picture

Figure 1. The parts on a dev machine for an interactive job. It renders "The smallest thing to
build" below; the text is authoritative.

```mermaid
flowchart LR
  subgraph cell["Linux cell"]
    A["Agent in sandbox"] --> G["Gateway adds credential"]
    E["Engine push step"]
  end
  F["Forge"]
  subgraph dm["Dev machine"]
    J["Job owner, service account"]
    subgraph job["Job account, one job"]
      W["Fresh checkout"]
      R["Build and run"]
      T["Tool servers"]
      H["Helper in desktop session"]
    end
  end
  E -- "1 push" --> F
  G -- "2 start, ask, cancel" --> J
  F -- "3 fetch commit" --> J
  J -- "4 start in job group" --> R
  J -- "5 window work" --> H
  J -- "6 tool calls" --> T
  J -- "7 result and digests" --> G
  W --- R
```

1. The engine's push step puts the commit on the forge.
2. A tool call goes through the gateway, which adds the credential, and starts a job on a commit.
3. The job owner fetches that commit into a fresh checkout.
4. It starts the build and the run under a second account, inside a job object or process group.
5. Work that needs a window goes to a helper in the logged-in desktop session. In the simplest
   form that session belongs to the job account.
6. During the job, calls to an editor's or a UI driver's tool server pass through the job owner.
7. The result names the commit built and gives a digest of each artifact.

## The contract, as a checklist

From ADR-0038 decision 3, numbered here for the comparison:

| Id | Expectation |
| --- | --- |
| J1 | Start, ask, cancel and result, on a named commit |
| J2 | One job at a time |
| J3 | A lease: asking renews it, and the job ends when the caller goes away |
| J4 | A limit per step and for the whole job |
| J5 | The result names the commit built and gives a digest per artifact |
| J6 | It ends its own process tree (on Windows, a job object) |
| J7 | Its credential check and any forge read key are kept from the account that runs jobs |
| J8 | A clean tree per job, hooks and config included |
| J9 | On a real network, a protected channel from the gateway |

Where a tool cannot meet one, the environment's trust class and the run record carry that.

This research adds one need the ADR does not list: **S, the session**. A job states whether it
needs a logged-in desktop, and the machine states whether it has one.

## 1. How agents write code for other systems today

**Where agent products run.**

- Local agents run on all three systems. Claude Code has no command sandbox on native Windows, and
  its docs say the sandbox "isn't a security boundary" (**V**,
  [sandboxing](https://code.claude.com/docs/en/sandboxing)). Codex has a native Windows sandbox
  (**V**, [docs](https://learn.chatgpt.com/docs/windows/windows-sandbox.md)).
- Hosted agents are mostly Linux. Claude Code cloud sessions run on Ubuntu (**V**,
  [docs](https://code.claude.com/docs/en/cloud-environments)), and so does Jules (**V**,
  [docs](https://jules.google/docs/environment/)). The Copilot cloud agent takes Ubuntu and Windows
  runners, not macOS (**V**,
  [docs](https://docs.github.com/en/copilot/how-tos/copilot-on-github/customize-copilot/customize-cloud-agent/customize-the-agent-environment)).
- Two vendors go further. Cursor's cloud agents document Windows and macOS machines in beta
  (**V**, [docs](https://docs.grok.com/build/agents-window/cloud-agent/setup.md)). Devin runs
  macOS VMs on rented Macs
  (**C**, [partner post](https://aws.amazon.com/blogs/architecture/ai-coding-agents-on-amazon-ec2-mac-how-cognition-scales-devin-for-macos/)).
- Xcode 27 lets outside agents drive an open project through `xcrun mcpbridge`, and previews a
  service that needs no open workspace (**V**,
  [docs](https://developer.apple.com/documentation/xcode/giving-external-agents-access-to-xcode),
  [release notes](https://developer.apple.com/documentation/xcode-release-notes/xcode-27-release-notes)).

**Five patterns**, all in use: the agent on the target machine; the agent elsewhere with commands
sent over SSH; the agent in a VM; cross-compiling from Linux; and pushing to CI, then reading the
result with the forge's CLI or tool server (**V** for that tooling:
[`gh run view`](https://cli.github.com/manual/gh_run_view),
[GitHub MCP server](https://github.com/github/github-mcp-server); the list itself is **I**).
Workcell's design is the second and the fifth: the agent stays in the Linux cell.

**Cross-compiling from Linux.**

- Windows with MinGW-w64 is free of licence questions (**V**,
  [rustc docs](https://doc.rust-lang.org/rustc/platform-support/windows-gnu.html)). The MSVC
  target works with `cargo-xwin`, which downloads Microsoft's CRT and SDK and runs tests under
  Wine (**V**, [README](https://github.com/rust-cross/cargo-xwin)). Whether those licence terms
  allow building on Linux was not found. A pass under Wine does not prove behaviour on Windows
  (**I**).
- macOS and iOS: the Xcode and SDK agreement authorises the software "only for execution on an
  Apple-branded product running macOS" (**V**,
  [agreement](https://www.apple.com/legal/sla/docs/xcode.pdf), preamble; 2.7 forbids use on a
  non-Apple-branded computer). So any build that uses Apple SDK files on Linux conflicts with it
  (**I**). Xcode builds, simulators and asset catalogs need a Mac.
- Games: Godot exports macOS builds from Linux, and iOS needs a Mac (**V**,
  [macOS](https://docs.godotengine.org/en/stable/tutorials/export/exporting_for_macos.html),
  [iOS](https://docs.godotengine.org/en/stable/tutorials/export/exporting_for_ios.html)). Windows
  builds export from Linux too (**C**). Unity's IL2CPP builds on an editor of the target system,
  Linux players excepted (**V**,
  [manual](https://docs.unity3d.com/Manual/il2cpp-introduction.html)).

**Mac licence and VMs.** macOS runs only on Apple hardware, with at most two more macOS instances
in VMs per Mac, for development and testing (**V**,
[licence](https://www.apple.com/legal/sla/docs/macOS27.pdf), section 2B(iii); unchanged since
platforms-and-hardware.md). A leased Mac is leased for at least 24 hours (**V**, same licence,
section 3).

**Signing.** Since June 2023 a publicly trusted Windows signing key must live in a hardware module
(**V**, [baseline requirements](https://github.com/cabforum/code-signing/blob/main/docs/CSBR.md)).
`jsign` and `osslsigncode` sign from Linux against such a module or a cloud signing service (**V**,
[jsign](https://github.com/ebourg/jsign), [osslsigncode](https://github.com/mtrojnar/osslsigncode)).
A signature does not remove the SmartScreen warning;
reputation builds per file and publisher (**V**,
[docs](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)).
macOS notarisation has a REST API, so it needs no Mac (**V**,
[Notary API](https://developer.apple.com/documentation/notaryapi)). So signing is a service call,
not a dev machine job. A token that can ask for a signature is nearly as strong as the key (**I**).
This agrees with the signing environment in platforms-and-hardware.md.

## 2. Tests, and checks of what is on screen

**The session decides what works.**

- Windows services run in session 0 and cannot show UI to a user (**V**,
  [docs](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services)). Most
  Direct3D calls work there, but not swap chains or presenting (**V**,
  [docs](https://learn.microsoft.com/en-us/windows/win32/direct3d11/direct3d-11-1-features)). This
  fits ADR-0038 decision 6: offscreen frames worked from an SSH session.
- CI vendors say the same. Azure Pipelines: an agent run as a service does headless tests only;
  desktop UI tests need "an interactive process with autologon" (**V**,
  [docs](https://learn.microsoft.com/en-us/azure/devops/pipelines/test/ui-testing-considerations)).
  GitLab: "Windows services do not provide interactive desktop sessions" (**V**,
  [docs](https://docs.gitlab.com/runner/install/windows/)). Disconnecting a remote desktop locks
  the machine and breaks such tests (**V**, same Azure page).
- The bridge from a service to the desktop is a helper in the user's session. A scheduled task
  with an interactive token runs "only in an existing interactive session" (**V**,
  [docs](https://learn.microsoft.com/en-us/windows/win32/taskschd/principal-logontype)).
- macOS: a daemon may not connect to the window server, and an SSH session is not a GUI session
  (**V**, [TN2083](https://developer.apple.com/library/archive/technotes/tn2083/_index.html), old
  but confirmed in 2024 by [Apple DTS](https://developer.apple.com/forums/thread/765060)). The
  supported way is an agent loaded into the user's GUI session. UI tests do not run on a locked
  session (**V**, [Apple DTS](https://developer.apple.com/forums/thread/840965)).
- macOS consent: a management profile can deny screen capture but "can't grant access" to it
  (**V**, [docs](https://developer.apple.com/documentation/devicemanagement/privacypreferencespolicycontrol/services-data.dictionary)).
  So a person clicks once per machine or image (**I**). Automatic login is off while FileVault is
  on (**V**, [Apple](https://support.apple.com/en-us/102316)).
- Capture of one window without taking focus exists on both systems. On macOS an occluded window
  is captured in full and a minimised one pauses (**V**,
  [WWDC 2022](https://developer.apple.com/videos/play/wwdc2022/10155/)). On Windows,
  `Windows.Graphics.Capture` targets one window (**V**,
  [docs](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture));
  its behaviour for minimised windows and locked sessions was not found (**H**: it fails).

**Ways to judge a picture.**

- Pixel comparison against a stored image. It holds only on the machine that made the image.
  Playwright says rendering varies by system and hardware (**V**,
  [docs](https://playwright.dev/docs/test-snapshots)). The owner's projects agree: one pins its
  Mac runner to one system version and notes which renderer made each stored image.
- Assertions on the accessibility tree or on program state, with no pixels. The owner's game
  projects check state and text this way. A driver that sends real mouse events found a bug that
  signal-level tests had missed.
- A model that looks at the picture. A published game QA benchmark reports, for the best model
  on each task, about 53% on visual unit tests, 45% on visual regression and 83% on glitch
  detection (**V**,
  [VideoGameQA-Bench](https://arxiv.org/html/2505.15952v2); older models). So a model is a triage
  aid, not a gate (**I**). None of the owner's projects uses one; pictures are judged by eye.
- Video. Recording is easy (`ffmpeg`, `screencapture -v`, a simulator's recorder; **I**). Models
  mostly take sampled frames (**V** for Gemini, [docs](https://ai.google.dev/gemini-api/docs/video-understanding);
  **I** for the rest).

## 3. Game testing

- All three large engines run logic tests with no GPU: Godot `--headless` (**V**,
  [docs](https://docs.godotengine.org/en/stable/tutorials/editor/command_line_tutorial.html)),
  Unity `-batchmode -nographics` (**V**,
  [docs](https://docs.unity.com/en-us/engine/6000.0/manual/unity-editor/command-line-arguments/editor)),
  Unreal `-nullrhi` (**V**,
  [docs](https://dev.epicgames.com/documentation/en-us/unreal-engine/unreal-engine-command-line-arguments-reference)).
- Headless renders no pixels. GdUnit4 says tests on rendered output "will not work" in headless
  mode (**V**, [source](https://github.com/godot-gdunit-labs/gdUnit4/blob/master/addons/gdUnit4/src/core/runners/GdUnitTestCIRunner.gd)).
  Unity says simulated input needs "a window in focus" (**V**,
  [docs](https://docs.unity.com/en-us/engine/6000.0/manual/unity-editor/command-line-arguments/editor)).
  So pictures and input tests need a window, which means a session.
- Determinism comes from a fixed time step, a seeded generator and scripted input. Godot has
  `--fixed-fps`; Unreal has `-Deterministic` (**V**, links above). An owner's game project gets
  exact repeats this way, many times faster than real time; real-time runs with the same seed are
  only statistically alike. Reads of the wall clock are the known trap there.
- Bots and replays: an autopilot with skill profiles over a seed matrix, per-run telemetry files,
  and a replay tool that re-checks stored run logs (owner's projects). Unreal's replays record
  replicated network data (**V**,
  [docs](https://dev.epicgames.com/documentation/en-us/unreal-engine/using-the-replay-system-in-unreal-engine)),
  so not input (**I**).
- Unreal compares screenshots with tolerances, and with stored images per platform and graphics
  API (**V**, [Unreal](https://dev.epicgames.com/documentation/en-us/unreal-engine/screenshot-comparison-tool-in-unreal-engine)).
- Performance: PresentMon writes frame times on Windows (**V**,
  [repo](https://github.com/GameTechDev/PresentMon)); `xctrace` records on macOS (**V**,
  [man page](https://keith.github.io/xcode-man-pages/xctrace.1.html)). A software
  renderer such as WARP is fine for a smoke test and useless for performance numbers (**I**).
- GPU and session: Epic says a build agent run as a Windows service cannot reach the GPU and must
  run as a normal user in an interactive session (**V**,
  [docs](https://dev.epicgames.com/documentation/en-us/unreal-engine/horde-agent-deployment-for-unreal-engine)).
  ADR-0038 measured OpenGL frames from session 0. Both can hold: offscreen yes, a window no (**H**).
  Whether offscreen Metal works with nobody logged in was not found.
- Shared machine, from the owner's projects: an editor that holds a project open blocks a headless
  import of it. One owner's project puts agent windows on a set test screen, without keyboard focus
  and muted.

## 4. Further scenarios, ranked

Value is for the kinds of project the owner has. Difficulty is for unattended use. Ranked by value,
then by lower difficulty. The verdict says use, adapt, build or defer.

| Rank | Scenario | Value | Difficulty | Why | Verdict |
| --- | --- | --- | --- | --- | --- |
| 1 | Reboots, warm caches, cleaning between jobs | High | Medium | Every job meets it. Keep caches outside the tree; `git clean -fdx` removes caches inside it (**V**, [git](https://git-scm.com/docs/git-clean)). Auto-logon stores a password on Windows (**V**, [docs](https://learn.microsoft.com/en-us/troubleshoot/windows-server/user-profiles-and-logon/turn-on-automatic-logon)). | Use: the runner's or job owner's checkout rules, and operator policy |
| 2 | One machine shared by a person and agents | High | High | Injected input goes into the system input stream (**V**, [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)), so it lands where the focus is (**I**). Client Windows is licensed for one person at a time (**C**). So desktop, GPU and ports are exclusive, named resources (**I**). | Build: exclusive resources in the job owner |
| 3 | iOS and Android simulators | High | Low to medium | The Android emulator uses KVM on Linux x86_64 (**V**, [docs](https://developer.android.com/studio/run/emulator-acceleration)), so builds and emulator tests fit a Linux cell with no dev machine (**I**). iOS simulators need a Mac and, by our reading, a logged-in user (**I**). | Use |
| 4 | Crash dumps, debugging, profiling | High | Medium, high on macOS | Windows local dumps need an administrator once (**V**, [docs](https://learn.microsoft.com/en-us/windows/win32/wer/collecting-user-mode-dumps)). On macOS, debugger authorisation blocks attach over SSH until `DevToolsSecurity` is enabled (**C**). LLDB ships a tool server (**V**, [docs](https://lldb.llvm.org/use/mcp.html)). | Use: as job steps, after one-time setup by an administrator |
| 5 | Installers, upgrades, signing | Medium | High | Elevation and trust prompts, and state left behind. Needs a snapshot or a disposable machine (**I**). | Use, on a disposable machine only |
| 6 | Real phones and tablets | Medium | Medium | Use a hosted farm through an HTTP step. AWS Device Farm has start, stop and artifact calls (**V**, [AWS](https://docs.aws.amazon.com/devicefarm/latest/APIReference/API_Operations.html)); Firebase Test Lab has create and cancel (**V**, [Firebase](https://firebase.google.com/docs/test-lab/reference/testing/rest)), with results in a storage bucket (**C**). A device on a desk needs pairing and unlock by hand (**V**, [Apple](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device)). | Use: a hosted farm |
| 7 | Multiplayer across machines | Medium | Medium to high | Several clients on one machine are supported by the engines. Network shaping acts machine-wide and needs an administrator (**I**). | Adapt: the engine's several local instances; defer several machines |
| 8 | Engine and toolchain licences on the machine | Medium | Medium | A Unity build machine needs an activated licence (**V**, [docs](https://docs.unity.com/en-us/engine/6000.0/manual/get-started/install-and-upgrade/licenses-and-activation/managing-your-unity-license)). It is a secret on the machine that job code can reach (**I**). | Use: set up by the operator |
| 9 | USB devices, audio, drivers | Low | High | Test-signed Windows drivers need a reboot (**V**, [docs](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/the-testsigning-boot-configuration-option)); macOS extensions need approval by a person (**C**). The common virtual gamepad driver is archived (**V**, [repo](https://github.com/nefarius/ViGEmBus)). | Defer: a `dedicated` machine, case by case |

Rank 8 is our own addition to the list we were given.

## Candidates against the contract

### CI runners and build agents

None covers the whole contract. All lack J3, the lease: they have timeouts and a cancel call. None
hides its own credential from job code of the same account by default. Each cell states what the
runner does for that item, **V** from the vendor's docs or source unless marked. "Not found" and
"not stated" mean we did not find it. They are not verified absences.

| Runner | Licence; control plane | J1 commit | J6 Windows tree kill | J5 digest | Desktop |
| --- | --- | --- | --- | --- | --- |
| [GitHub Actions runner](https://github.com/actions/runner) | MIT; github.com | Dispatch takes a branch or tag; the commit goes in as an input | Parent-PID walk, no job object | SHA-256 | Service has none (**I**); macOS LaunchAgent |
| [GitLab Runner](https://docs.gitlab.com/runner/) | MIT; free self-hosted | Branch or tag | Job object behind a flag, off by default | Not found | Foreground run in a logged-in session |
| [Buildkite agent](https://buildkite.com/docs/agent) | MIT; hosted only | Build on a commit | Job object | SHA-1 and SHA-256 (the REST docs list SHA-1 only) | macOS LaunchAgent; Windows not stated |
| [Jenkins agent](https://www.jenkins.io/doc/book/using/using-agents/) | MIT; free self-hosted | Parameter (**I**) | Tree kill by environment mark; a job can opt out | MD5 fingerprint | Not stated |
| [TeamCity agent](https://www.jetbrains.com/help/teamcity/) | Proprietary; free up to 3 agents | Build pinned to a revision | Not found | Not found | Service mode has known desktop problems |
| [Azure Pipelines agent](https://learn.microsoft.com/en-us/azure/devops/pipelines/agents/agents) | MIT; hosted free tier | `sourceVersion` | Process tree walk, no job object | Not found | Best documented: interactive with autologon |
| [Gitea runner](https://gitea.com/gitea/runner) | MIT; free self-hosted | Branch or tag | Job object, created suspended | Not found | Not stated |
| [Woodpecker agent](https://woodpecker-ci.org/docs/intro) | Apache-2.0; free self-hosted | Branch | `taskkill`, "non perfect" in source | No artifact store | Not stated |

All eight had a release between October and December 2026 (**V**, their release pages).

Vendors warn about untrusted code on a self-hosted runner. GitHub: such runners "can be
persistently compromised" (**V**, [docs](https://docs.github.com/en/actions/reference/security/secure-use)).
GitLab says to use its shell executor only for builds from "users you trust on a server you trust
and own" (**V**, [docs](https://docs.gitlab.com/runner/executors/shell/)). J2 is covered by all:
one job per runner. J4 is partial: all have a job timeout, and a limit per step is documented for
GitHub, Azure, Buildkite and Jenkins. J8 is partial: each has a clean or fresh checkout option, but
a reused machine keeps hooks, config and caches unless the runner is ephemeral or the machine is
destroyed (**I**).

Two findings bear on roadmap stage 2. Four of the eight dispatch APIs take a branch or tag, not
a commit. And no runner ends a job because the caller went away. Both can be met in the workflow
on the CI side and by the engine's own limits (**I**), but neither comes for free.

### The other groups

| Group | Covers | Lacks | Licence, state, security |
| --- | --- | --- | --- |
| Remote execution: REAPI servers, Horde, Incredibuild, FASTBuild | Hermetic actions with declared inputs, a digest per output, a timeout per action (**V**, [proto](https://github.com/bazelbuild/remote-apis/blob/main/build/bazel/remote/execution/v2/remote_execution.proto)) | A commit, a job, a window, state across steps. Only Horde documents GPU tests (**C**). Tree kill on Windows is uneven (**I**) | Apache-2.0 (Buildbarn, Buildfarm), MIT core with a separately licensed executor (BuildBuddy), FSL (NativeLink), commercial (EngFlow, Incredibuild); releases in December 2026 (**C**). Isolation per action varies by system and product. Use beneath a job as compile help (**I**) |
| Tool servers of editors and engines: Xcode, JetBrains, Unity, Unreal, Godot, Blender, browsers | Live editor state, run, logs, screenshots, input, debugger, a warm editor between calls | J1, J3, J5, J7, J8: they act on the open tree as the desktop user. Most need the editor open in a session | Vendor-run for Xcode, JetBrains, Unreal, Blender and the browsers; community for Godot. Unity deprecated its in-editor server for a CLI (**V**, [docs](https://docs.unity.com/en-us/unity-cli/replace-mcp-server-unity-cli)). Unreal's has no authentication "so don't expose the server beyond the local machine" (**V**, [docs](https://dev.epicgames.com/documentation/unreal-engine/unreal-mcp-in-unreal-editor)) |
| UI drivers: [Windows-MCP](https://github.com/CursorTouch/Windows-MCP), [FlaUI-MCP](https://github.com/shanselman/FlaUI-MCP), [Peekaboo](https://github.com/openclaw/Peekaboo), [Cua Driver](https://github.com/trycua/cua), Appium | Screenshot, UI tree, click and type, window list | Any notion of a job, cancel, cleanup or a commit. Need a logged-in, unlocked session | MIT or Apache-2.0, active. WinAppDriver's last release is from 2020. Appium documents no server authentication (**V**, [docs](https://appium.io/docs/en/latest/guides/security/)). No separation between the caller and the desktop user (**I**) |
| Computer use by a model vendor's desktop app | A model drives the screen | Unattended use: approval per app by a person (**V**, [docs](https://code.claude.com/docs/en/computer-use)) | Proprietary, current. Suits a supervised check |
| Device farms | AWS Device Farm, Firebase Test Lab, BrowserStack, Sauce Labs: J1 on a built binary, cancel, logs, screenshots, video, real devices | The build itself; iOS builds still come from a Mac | Commercial services, priced per device minute or per slot (**C**); reached with cloud account credentials. Self-hosted: DeviceFarmer STF (Apache-2.0) and GADS (AGPL-3.0), where devices are not fully reset (**C**) |
| VM managers | A fresh machine per job, which gives J8 and no carry-over between jobs | The job itself | Tart (FSL), Lume (MIT), UTM (Apache-2.0), Hyper-V, Proxmox; all active. The host and the hypervisor stay trusted. Details below |

**Disposable machines.** On a Mac: [Tart](https://github.com/openai/tart) clones, runs and deletes
VMs. Its maker joined OpenAI in April 2026 and dropped licence fees (**V**,
[notice](https://cirruslabs.org/)). Its licence is FSL, not an open-source one (**V**,
[licence](https://github.com/openai/tart/blob/main/LICENSE)).
[Lume](https://github.com/trycua/cua/tree/main/libs/lume) is MIT, and UTM has a disposable start
(**V**, [docs](https://docs.getutm.app/scripting/scripting/)). The cap is two per Mac. Guests get
a paravirtual GPU with a reduced feature set (**C**). On Windows: Hyper-V differencing disks, or
linked clones on a Linux hypervisor, which are "nearly instantaneous" (**V**,
[Proxmox](https://pve.proxmox.com/pve-docs/qm.1.html)). Windows Sandbox discards its state and runs
one instance (**V**,
[overview](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/)),
and its `exec` command returns no output (**V**,
[docs](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/windows-sandbox-cli)).
GPU partitioning is documented for server hosts only (**V**,
[docs](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/gpu-partitioning)).
So a disposable Windows machine with a real GPU needs a Linux or server host, with the GPU passed
to one VM at a time (**I**).

## Recommendation

| Scenario | Answer | With what |
| --- | --- | --- |
| Build and test a commit, no window | **Use** | An existing CI runner through roadmap stage 2. The project's forge decides which. Send the commit as an input where the API takes only a branch, and check the commit in the result. |
| Run a commit with a window or GPU, one shot | **Adapt**, by configuration | The same runner, run as a logged-in user: autologon on Windows, a LaunchAgent on macOS. No new code. The runner's credential and the job then share one account, so J7 is unmet, and autologon stores a password. For development on a `personal` machine, or on a disposable one. |
| Game tests | **Use** | Logic tests headless with the engine's own runner, in the cell where the engine runs on Linux. Pictures, input and performance on a machine with a GPU: one shot as above, interactive as below. |
| Interactive loop: many tool calls, an editor, a running game, screenshots on demand | **Build** small, and **use** the tools | A job owner in front of existing tool servers and UI drivers. See below. |
| A clean machine per job | **Use** | A VM manager, run by the operator: Tart or Lume on a Mac, linked clones for Windows. |
| Android | **Use**, in the cell | Emulator with KVM. Not a dev machine case. |
| iOS simulator | **Use** | A macOS CI runner for one-shot runs; the interactive case as above, with an Xcode or simulator tool server. |
| Real devices | **Use** | A hosted device farm through an HTTP step. |
| Signing and notarising | **Use** | A signing service, in an environment that runs no agent code. |
| Faster compiles | **Use**, later | A remote execution or distributed build system beneath the job. |
| A model that drives the desktop | **Use**, supervised | Only with a person present. Not for unattended jobs. |

Adapting a CI runner to the interactive case was weighed: one long CI job that starts the tool
servers and holds a tunnel open. It keeps the vendor's checkout, limits and cleanup. It has no
lease, puts the tool servers in the job's own account, and needs a tunnel that the job itself
controls (**I**). It is worth one try in the spike before anything is built (**H**).

## The smallest thing to build

A **job owner**: one program on the dev machine, in a project of its own. Workcell does not build
or ship it (ADR-0038 decision 1). The spike's throwaway server showed that the contract is small.

Responsibilities:

1. Authenticate the caller, on a protected channel (J9).
2. Start, ask, cancel and result, with a lease and with limits per step and per job (J1, J3, J4).
3. Queue jobs. Hold the desktop, the GPU and named ports as exclusive resources (J2, S).
4. Fetch the named commit into a fresh checkout, with caches outside it (J8).
5. Run job code under a second, low-privilege account, in a job object on Windows and a process
   group on macOS, and end all of it at the end of the job (J6, J7).
6. Keep a small helper in the logged-in session for window work, and say plainly when there is no
   such session (S).
7. Start the tool servers a job asks for inside the job, pass calls to them while the job lives,
   and stop them with it.
8. Return the log and the artifacts, each with a digest, and the commit built (J5).

Which account owns the desktop is an open design point (**H**). In the simplest form the logged-in
desktop user is the job account, and the job owner is the other account, a service. The helper then
runs as the job account, and whatever it starts must still land in the job's job object or process
group. On a `personal` machine the desktop user is the person, so a job with a window runs with that
person's rights.

Boundary. It contains no build logic, no UI automation, no editor knowledge, no VM management and
no signing. It may call an operator's hook that makes and destroys a VM. It holds no forge write
access and no signing key.

Trust. Agent-written code runs on the machine with the rights of the job account. The job owner
keeps its own credential and the forge read key from that account. It does not make a `personal`
or `dedicated` machine safe: whatever a job leaves in the job account stays. Only a machine
destroyed after the job gives that.

What Workcell needs from it:

- an HTTP tool endpoint that the gateway can reach with one injected credential;
- results that name the commit and the digests, for roadmap stage 4;
- a statement of what the machine offers: system, session, GPU, and its trust class;
- an answer that tells "no desktop session" apart from a failed job.

## A follow-up spike, in outline

Not run. It refines roadmap stage 5. Each item tests a claim that this document could only infer.

1. **A CI runner as the one-shot answer.** On a Windows machine, a runner in a logged-in session
   builds a named commit, opens a window, returns a screenshot and its digest. Then cancel a job
   whose child has started a detached grandchild, with and without a job object. Let the caller go
   away, and run past a step limit. Run it once on the machine itself and once in a Windows VM
   cloned for the job. Tests J1, J3, J4, J5, J6.
2. **The session bridge.** From a service, start work in the desktop session. Capture one window
   when it is occluded, minimised, on a locked desktop and after a remote desktop disconnect.
   Tests S and the capture **H** above.
3. **macOS.** The same over SSH: an agent in the GUI session, the one-time screen capture consent,
   a UI test and a simulator recording, and offscreen Metal with nobody logged in. Once on the Mac
   itself and once in a VM cloned for the job.
4. **Two accounts.** Job code tries to read the job owner's credential and the forge key. Tests J7,
   which the remote-tools spike failed. It also settles which account owns the desktop, and whether
   a window started through the helper stays in the job's process group.
5. **A real tool server behind a job.** One editor's or engine's tool server, started inside a
   job and called through the gateway, then stopped by a cancel. Tests responsibility 7, and the
   long-CI-job alternative beside it.
6. **A model as judge.** The same screenshots judged by pixel comparison, by state assertions and
   by a model, with seeded visual bugs. Count misses and false alarms.

## Where this meets accepted decisions

Nothing here contradicts an accepted ADR. Four points refine them, and belong to their owner:

- ADR-0038 expects a CI runner to cover "build and run this commit". It does, with two gaps to
  close in stage 2: the commit is not always an API field, and there is no lease.
- ADR-0038 decision 6 says no desktop helper is needed for an offscreen run. That stands. A helper
  is needed as soon as a job opens a window, drives UI or captures the desktop.
- ADR-0033 makes `disposable` the default trust class. On a Windows client with one GPU that class
  is hard to reach.
- ADR-0038's "still not verified" item on existing tool servers and runners is answered on paper:
  none offers the whole contract. A run should confirm it.

## Sources

All read on 2026-12-28. Links stand next to the facts above. The main groups:

- CI runners: the documentation and source of each runner named in the table.
- Apple: licences at <https://www.apple.com/legal/sla/>, developer documentation and forum replies
  by Apple staff at <https://developer.apple.com/>.
- Microsoft: <https://learn.microsoft.com/> for sessions, Direct3D, Task Scheduler, Windows
  Sandbox, Hyper-V and Azure Pipelines.
- Engines: <https://docs.godotengine.org/>, <https://docs.unity3d.com/>,
  <https://dev.epicgames.com/documentation/>.
- Earlier work in this repository: the two ADRs, platforms-and-hardware.md and the remote-tools
  spike README, linked at the top.
