# Code base review, 2026-12-23

A review of the whole Workcell code base and architecture: what to change so the project stays
sustainable and gets faster to work in. It changes no code. It is a snapshot, not a living
document: when a finding is done, record that in the roadmap or the issue, not here.

- Base commit: `dfaf8c5` on `main`. Every path, line number and count below refers to it.
- Scope: everything tracked, with `spikes/` treated as history. Nothing under `crates/` depends
  on `spikes/` (checked by search of the Rust files and manifests).
- Method: twelve narrow questions, each answered by reading the code or by measuring. The main
  claims were then checked again by hand. Each finding says what was verified and what is only
  suspected.
- Sizes are given by complexity (parts, files, uncertainty, risk), never as time.

## Why this review

- The owner asked for it on 2026-12-23.
- Tests and live checks are more than half of the Rust lines.
- An earlier rough count put product code at about 14,400 lines and the live checks at about
  17,100.
- Logic was suspected to be repeated instead of shared.
- Changes kept adding shell although Rust is the rule.
- ADR-0010 and ADR-0013 were reported to call accepted ADRs Proposed.
- Work queued behind the review: the port of the live bed's shell drivers to Rust, pod-mode runs
  on k3s, the HTTP step (roadmap N2), editor stage 3.

## Summary

The project is in better shape than its line counts suggest. The crate split is sound, the tests
mostly earn their size, and the build is fast. Three things cost the most and are worth changing:

1. **Changes are too large to review.** The median code-bearing change added about 2,100 lines
   and the largest 23,291. This, not the build, is what makes work slow and risky (F1).
2. **The engine's inner seams are in the wrong places.** The launch and sandbox layer sits under
   `acp/`, `engine.rs` holds four concerns and may not grow, and the event log has no typed
   contract (F2, F3, F4).
3. **The docs claim things the code does not do**, most of all a second egress layer (F8).

What is fine and should be left alone is listed in [What is fine](#what-is-fine).

| Id | Finding | Recommendation | Size |
|---|---|---|---|
| F1 | Changes are very large | Adopt a written size limit with a stop-and-split rule | small: one rule, one optional tool |
| F2 | Launch layer lives under `acp/` | Move it to `launch/`, share one privilege drop | large, security-sensitive, move-only |
| F3 | `engine.rs` holds four concerns and cannot grow | Split it before the next step kind | large, one file into about eight |
| F4 | Event payloads are untyped JSON | Give the events one typed owner | medium, stored format must not change |
| F5 | 29 files are over 1,000 lines | Split in ordered groups | 6 cheap, 23 real splits |
| F6 | Helpers are copied, a few tests repeat | Share the helpers, drop the twins | small to medium, about 1,200 lines |
| F7 | Security proofs that never run in CI | Make the skips visible; run the real gateway test | small |
| F8 | Living docs contradict the code | Fix the docs; add ADR pointer lines | small, many files |
| F9 | About 850 lines of safety logic are shell | Port to a Rust host crate | large, live-only risks |
| F10 | Warm `just check` is 83% test run time | Look at one slow test binary; nothing else | small |

## The numbers

### Lines

Counted with a script over `git ls-files '*.rs'` without `spikes/`. A code line is a line that is
not blank and does not start with `//`. Each `#[cfg(test)]` module is found by brace matching, and
`tests.rs` files and `mod x;` under `#[cfg(test)]` count as test-only. About 133 lines of
non-module `#[cfg(test)]` items stay in the non-test numbers.

| Category | Physical lines | Code lines | Share |
|---|---|---|---|
| Product code (four product crates, non-test) | 20,657 | 15,646 | 24% |
| Unit tests inside `src/` of the product crates | 17,941 | 16,212 | 21% |
| Integration tests of the product crates | 16,184 | 14,175 | 19% |
| Test doubles (the fake binaries) | 859 | 704 | 1% |
| Live checks: check logic, non-test | 12,938 | 11,056 | 15% |
| Live checks: bed and shared code, non-test | 5,633 | 4,468 | 7% |
| Live checks: tests of the checks themselves | 7,607 | 6,909 | 9% |
| Tools (`workcell-file-size`, `workcell-stress`) | 678 | 575 | 1% |
| Editor prototype | 2,492 | 2,007 | 3% |
| **Total** | **84,989** | **71,752** | |

- The earlier count (product about 14,400, live checks about 17,100) matches neither measure. The
  closest are 15,646 code lines of product and 18,571 non-test lines of live checks.
- The product crates carry 1.69 lines of test per line of product code (1.99 in code lines).
- The live checks crate (26,178 lines) is larger than the product crates' non-test code (20,657),
  but not larger than those crates with their tests (55,641).

### Build, test and hook cost

Measured on a machine with 16 cores and 23 GiB of RAM, rustc 1.100.1, three runs each, median
shown. The compiler cache wrapper was switched off for the measurement, so daily cost with it on
may be lower. No disturbance was seen.

| Step | Cold | After touching `engine.rs` |
|---|---|---|
| `cargo build --workspace` | 12.9 s | 1.1 s |
| `cargo test --workspace --no-run` | 6.7 s | 2.3 s |
| `cargo test --workspace` (run only) | 21.5 s | 21.5 s |
| `cargo clippy --workspace --all-targets` | 7.9 s | 1.0 s |
| Sum | about 49 s | about 26 s |

- The pre-commit hook costs about 1.7 s warm. The full-history leak scan costs 0.4 s.
- A touch changes no content, so the incremental numbers are a floor. With incremental
  compilation off, the same touch costs 4.6 s to build and 6.9 s to compile tests, a rough ceiling.
- Cold, third-party crates are 81% of compile time (the protocol schema crate 4.0 s, the bundled
  SQLite C build 3.9 s). The lock file has 209 packages.
- Taking `workcell-live-checks` out of the workspace would save about 0.7 s (3%) per warm cycle.

**The build is not the problem.** Do not spend work on the crate split, the linker or the
dependencies for speed. See F10 for the one thing worth a look.

### Past changes

A change is a group of consecutive commits with the same session trailer, 52 in all, 31 of them
code-bearing. The grouping is a heuristic: a room that landed twice counts once. `spikes/` and
`Cargo.lock` are left out.

| Per code-bearing change | Median | 75th | 90th | Max |
|---|---|---|---|---|
| All lines added | 2,108 | 4,354 | 5,765 | 23,291 |
| Code added (not test, not docs) | 929 | 1,538 | 2,071 | 16,371 |
| Test lines added | 930 | 2,181 | 3,177 | 8,156 |
| Doc lines added | 487 | 752 | 1,062 | 2,135 |
| Code files touched | 11 | 15 | 27 | 78 |
| Crates touched | 2 | 3 | 3 | 5 |

- Rust under `crates/` grew from 3,556 lines to 84,989 over the history.
- 94% of the lines ever added survive at the base commit. The growth is accumulation, not rework.
  That shows the code was kept, not that all of it was needed.
- Of all lines added: product code 20%, tests 33%, live checks 22%, shell 6%, docs 19%.

## Current and recommended structure

Figure 1 renders the crate manifests and the non-test `use` lines of `workcell-engine/src`. Figure
2 renders findings F2 to F4 and F9. Both are non-normative: the text and the code are
authoritative.

```mermaid
flowchart TD
    subgraph crates_now["Crates today"]
        bin["workcell (binary)"] --> cfg["workcell-config"]
        bin --> eng["workcell-engine"]
        cfg --> eng
        live["workcell-live-checks"] --> eng
        eng --> wf["workcell-workflow"]
    end
    subgraph engine_now["Inside workcell-engine today"]
        engine_rs["engine.rs: walker, scope, preflight, replay"]
        acp["acp/: protocol AND process, session dirs, srt, setpriv"]
        command["command.rs"]
        config["config.rs"]
        status["status.rs, registry.rs"]
        command -->|"launch code"| acp
        config <-->|"cycle"| acp
        config <-->|"cycle"| command
        status -->|"fold, RunState"| engine_rs
        engine_rs --> acp
        engine_rs --> command
        engine_rs --> config
    end
```

*Figure 1: today the crates point the right way, but inside the engine the launch code sits under
`acp/`, `config.rs` is in two cycles, and the read model depends on the walker's file.*

The editor and the two tool crates have no workspace dependencies and are left out of both figures.

```mermaid
flowchart TD
    subgraph crates_next["Crates recommended"]
        bin2["workcell (binary)"] --> cfg2["workcell-config"]
        bin2 --> eng2["workcell-engine"]
        cfg2 --> eng2
        live2["workcell-live-checks"] --> eng2
        host["workcell-live-host (new, replaces the shell drivers)"]
        eng2 --> wf2["workcell-workflow"]
    end
    subgraph engine_next["Inside workcell-engine recommended"]
        engine_dir["engine/: walk, steps, containers, failure, scope, errors"]
        events["events/: log, payload types, replay"]
        launch["launch/: process, session dir, env building, srt, setpriv, git guard"]
        acp2["acp/: protocol only"]
        command2["command.rs"]
        config2["config/: contract types, rules, env name rules"]
        status2["status.rs, registry.rs"]
        engine_dir --> events
        status2 --> events
        engine_dir --> acp2
        engine_dir --> command2
        engine_dir --> launch
        engine_dir --> config2
        acp2 --> launch
        acp2 --> events
        command2 --> launch
        command2 --> config2
        launch --> config2
        acp2 --> config2
    end
```

*Figure 2: the crates stay as they are, plus one host crate for the live bed. Inside the engine,
launch code, events and config each get one home, and the arrows point one way.*

The name `workcell-live-host` is a placeholder.

## Findings

### F1. Changes are too large to review

- **Evidence.** The table under [Past changes](#past-changes). The two largest changes are
  `8d5e696^..db36f0b` (23,291 lines added, 88 files) and `1341b20^..2334b01` (17,320 lines, 129
  files, five kinds of content at once). Verified: the counts. Heuristic: the change boundaries.
- **Why it matters.** One person reviews every branch. A diff of several thousand lines is not
  reviewed, it is accepted. The file size rule limits files, and nothing limits changes.
- **Recommendation.** A written limit per change, with a rule that tells an agent when to stop.
  The proposal is under [Proposed change size limit](#proposed-change-size-limit).
- **Size.** Small. One section in `AGENTS.md`. Optional: a small Rust tool like
  `workcell-file-size` that counts a branch against the limit.
- **Depends on.** Nothing. It should come first, because every later item is then cut to size.

### F2. The launch and sandbox layer lives inside the ACP module

- **Evidence (verified).** A command step speaks no ACP, yet
  `crates/workcell-engine/src/command.rs:25-29` imports process groups, the privilege drop,
  session directories and the srt wrapping from `acp::process` and `acp::session`.
  `acp/session.rs` (2,677 lines) mixes session directories, environment rules, srt settings
  (`:845-980`), launch wrapping (`:982-1090`) and cleanup (`:1092-1178`). `session.rs` and
  `process.rs` import from each other.
- **Evidence (verified).** The privilege drop is written twice with the same flags:
  `crates/workcell-engine/src/acp/session.rs:1064` (`harness_user_command`, `pub(crate)`) and
  `crates/workcell/src/serve/gateway.rs:210` (`drop_to`). The live checks build a different
  `setpriv` line by hand, for serve's own identity with its two capabilities kept, in three places
  (`crates/workcell-live-checks/src/checks/c6.rs:62`, `c8.rs:692`, `setup/start.rs:156`); see F6.
- **Why it matters.** Every change to sandboxing for command steps edits files that agent steps
  share. A hardening of one privilege drop leaves the other on the old flags.
- **Recommendation.** A `launch/` module in the engine: process, session directory, building the
  environment, srt settings and profile, privilege drop, git guard. `acp/` keeps the protocol.
  Export one privilege drop and use it from `serve/gateway.rs`. Do it as a pure move with no logic
  edits. To break the two cycles of `config.rs`, three things move: the harness table
  (`crates/workcell-engine/src/config.rs:792-816`) goes to `acp/`, the constant
  `COMMAND_SESSION_NAME` leaves `command.rs`, and the environment name rules that config
  validation uses (`acp/env_rules.rs` and one constant in `acp/harness.rs`, imported at
  `config.rs:19-22`) go to the config side.
- **Size.** Large. It touches `session.rs`, `process.rs`, `command.rs`, `git_guard`, `acp/mod.rs`,
  `lib.rs` and `serve/gateway.rs`, with about 1,500 lines of tests to cut apart. The risk is in
  the security boundary. Uncertain: which parts of `SessionDir` are harness-specific.
- **Depends on.** The split of `session.rs` in F5 is the same work; do them as one item.
- **ADR.** None, if behaviour and settings output stay the same.

### F3. `engine.rs` holds four concerns and may not grow

- **Evidence (verified by outline, bodies read in part).**
  `crates/workcell-engine/src/engine.rs` is 3,418 lines: errors and command preflight (`:34-269`),
  the engine and `run` (`:271-465`), the walker in one `impl` of about 1,100 lines (`:587-1703`),
  expression scope (`:1886-2008`), the replay model `RunState` and `fold` (`:2049-2306`), and
  1,110 lines of tests from `:2309`.
- **Why it matters.** The file is on the shrink-only list. A new step kind, such as the HTTP step
  (roadmap N2), cannot add a line to it without first moving something out. The walker is one
  state machine and reasonably stays together; replay, scope and preflight are separable.
- **Recommendation.** Split in two steps. First move replay out (with F4), which also frees
  `status.rs` and `registry.rs` from importing the walker's file. Then split the rest: `engine.rs`
  (trait, `run`), `engine/error.rs`, `walk.rs`, `failure.rs`, `steps.rs`, `containers.rs`,
  `scope.rs`, and the tests as a directory.
- **Size.** Large: one file into about eight plus a test directory, many private items become
  `pub(super)`, and the big `impl` becomes several. Most uncertainty of all the splits.
- **Depends on.** F4 first. No feature branch may be editing the walker at the same time. It must
  land **before** the HTTP step.
- **ADR.** None.

### F4. The event log has no typed contract

- **Evidence (verified).** Payloads are built with ad hoc `json!` in `engine.rs` (for example
  `:929`, `:1672`, `:1692`), `registry.rs:105` and `acp/executor.rs:624-688`. They are read back
  by string key in `engine.rs:2139-2306` and `acp/turn.rs:231-250`.
- **Why it matters.** Renaming a payload key compiles cleanly. It fails only at replay, resume or
  status time, on a database that already holds the old key. The event log is the product's
  durable state.
- **Recommendation.** An `events/` module that owns the log, the payload types and the replay
  model. Writers and readers use the same types.
- **Size.** Medium. Four files change their payload code. The risk is the stored format: the JSON
  must stay byte-compatible with existing databases, so the change needs a test that replays
  recorded logs.
- **Depends on.** Nothing. The move of replay is low risk and can go first, on its own.
- **ADR.** None if the stored format is unchanged. Any change to the format needs a new ADR.

### F5. Oversized files: 29 on the allowlist

All 29 can be split now. Six need only their inline tests moved to a sibling file. The rest need
a split by concern. Integration tests should become one binary each (`tests/<name>/main.rs` with
modules), so no link step is added and the stress names stay the same.

| Group | Files | How | Size and risk |
|---|---|---|---|
| A | `acp/executor.rs`, `acp/process.rs`, `command.rs`, engine `config.rs`, `validate.rs`, `generate.rs` | Move inline tests to a sibling; `generate.rs` tests into a directory | 6 files, low. Hazard: de-indenting multi-line string literals by hand |
| B | `gateway.rs` (config) | `gateway.rs` plan and validation, `gateway/render.rs`, tests as a directory | low to medium; `forge.rs` imports need re-exports |
| C | `parse.rs`, `parse/tests.rs`, `edit/tests.rs` | `parse/` into value, agent, run, flow, duration; test files into child modules | low to medium; run `just wasm` |
| D | `tests/diagnostics.rs`, `tests/edits.rs` | One binary each with modules | medium for `edits.rs`: about 1,430 lines are one model and checker |
| E | `api/tests.rs`, `serve/tests.rs` | Child modules under the existing parent file | low. Trap: a test uses the literal path `src/serve/tests.rs` (`:317-325`) |
| F | `git_guard/tests.rs` | Child modules | low; security tests, mechanical move |
| G | `tests/control_flow.rs`, `tests/try_catch.rs`, `tests/acp.rs`, `tests/command.rs` | Shared observers to `tests/common` first (F6), then one binary each | medium. Trap: tests re-run the binary with `--exact <name>` (`command.rs:206`, `:943`) |
| H | `tests/serve.rs` | One binary with modules | medium; the spawn lock at `:91` needs all tests in one binary |
| I | live checks `c8.rs`, `c9.rs`, `c10.rs` | Shared findings and run helpers first (F6), then judge, probe and tests per check | medium, mechanical |
| J | live checks `c6.rs`, `c3.rs` | Judge, search, gather, tests per check | low, mechanical |
| K | live checks `c7/fixed.rs`, `c7/watch.rs` | Report, rules, probe, tests; sample, judge, tests | medium; **wait** until after the pod-mode run |
| L | `acp/session.rs` | With F2 | see F2 |
| M | `engine.rs` | With F3 | see F3 |

- **Order.** A first: it is cheap and removes six entries. Then B to J, one after another,
  because all of them edit `allowlist.txt` and adjacent removals conflict on rebase; do the helper
  moves of F6 before G and I. L and M are done as F2 and F3. K waits for the pod-mode run.
- **Why K waits.** `c7` is the most intricate privilege code and its item G has had two live
  bugs. Pod mode is the open proof; split after it has run once.
- **For every split.** Compare the list of test names (`cargo test -- --list`) before and after.
  Run `just stress` for G and H. Update the file references in
  `scripts/live-e2e/README.md:707` and `scripts/live-e2e/CHECKS.md`.
- **A caution on group A.** Moving tests out passes the rule but leaves the engine's `config.rs`
  with about 860 lines of code beside a test file of about 920, both well over the 600 aim. It is
  the right first step, not the end.
- **Verified:** line counts, outlines, the traps quoted by line. **Projected:** resulting sizes
  and that the layouts compile; nothing was built.

### F6. Copied helpers and a few repeated tests

The suspicion that logic is repeated is right, but the amount is modest: about 1,200 lines in
all (an estimate, and a lower bound), against 42,000 lines of tests. Duplication does not explain
the test volume.

Product tests (verified unless marked):

- **Flow test helpers.** `skips` is defined in `crates/workcell-engine/tests/control_flow.rs:95`,
  `loops.rs:84`, `try_catch.rs:1103` and again in `src/engine.rs:3323`. `append_all`, `failed`,
  `refused`, `step_at`, `task_at`, `do_at` and `for_in` are copied the same way across
  `control_flow.rs`, `loops.rs`, `try_catch.rs` and `wait_and_container_flow.rs`. About 270
  lines. Home: the existing `tests/common`.
- **Unit tests that repeat integration tests.** Seven tests in `engine.rs` (`:2824`, `:2870`,
  `:3277`, `:3303`, `:3338`, `:3371`, `:3402`) cover what `tests/run.rs` and
  `tests/control_flow.rs` cover at the same layer, each with a fake executor (the unit tests have
  their own `Fake` at `engine.rs:2318`). About 200 lines. Compare the assertions pair by pair
  before deleting; `:3371` also checks the recorded switch payload through `fold`, which must be
  kept somewhere. This also shrinks `engine.rs`.
- **Temp guards written about twenty times.** There are more than twenty `impl Drop` guards for temp
  directories, databases and files across four crates, with different uniqueness rules (some use
  a counter, some only a tag and the process id).
- **Port claiming written three times** (`crates/workcell/src/serve/gateway.rs:657`,
  `crates/workcell/tests/serve.rs:903`, `crates/workcell-config/tests/gateway_headers.rs:93`).
  Two of the copies draw from the same port range and rely on the bind to settle a clash. The
  third uses a range of its own, kept apart only by convention. This is a flake risk, not only
  duplication.
- **Three config test pairs** (`crates/workcell-config/src/generate.rs:913`, `:887`, `:602`
  against `tests/generate.rs:434`, `:338`, `:347`), and three small tests that mostly guard the
  test builders (`tests/try_catch.rs:846-861`, `tests/loops.rs:575-583`). Check each before
  deleting: one of them checks that preflight accepts a try.

Live checks (verified unless marked):

- **Driving a run through serve.** `Bed::workflow` is byte-identical in
  `crates/workcell-live-checks/src/checks/c9.rs:1094-1124` and `c10.rs:724-754`, with a variant
  at `c8.rs:867-900`. The preamble repeats at `c8.rs:1057`, `c9.rs:1388`, `c10.rs:1065`. `c9` and
  `c10` import types from `c8`.
- **Finding helpers** (`Finding`, `judged`, `unseen`, `control_failed`) at `c8.rs:102`,
  `c9.rs:106`, `c10.rs:62`.
- **The `setpriv` line for serve with its capabilities** is written at `c6.rs:62`, `c8.rs:692`
  and `setup/start.rs:156`. Home: `identity.rs`. The exact flags matter.
- **Layout paths and ports declared per file**, in about 14 places. The captured-settings path
  is built by its writer (`c4.rs:53`) and by two readers (`sandbox.rs:39`, `c3.rs:583`). Drift
  there would change a check's result.
- **Mirrors of product definitions.** `crates/workcell-live-checks/src/api.rs:48-70` and `:224`
  copy the run states and the run id rule of `crates/workcell/src/api.rs:55` and `:280`, because
  the checks cannot import the binary crate. An independent copy in a black-box check is
  defensible; say so in a comment or move the shared rule into the engine.

**Recommendation.**

- A small dev-only crate (placeholder name `workcell-testkit`) with no dependency on workspace
  crates: temp directory, temp SQLite path, port claiming and the spawn lock.
- Engine flow helpers into `tests/common`. Live check helpers into shared modules under
  `checks/`, and one `layout.rs`.
- Delete the twins, after comparing assertions.

**Size.** Small to medium, several independent parts of 3 to 14 files each. Port claiming is
concurrency-sensitive; run `just stress`. **Depends on:** do the helper moves before splits G
and I of F5. A new crate needs its reason stated in the commit message.

### F7. Security proofs that never run in CI

- **Evidence (verified).** `the_header_allowlist_is_active_in_a_real_agentgateway`
  (`crates/workcell-config/tests/gateway_headers.rs:437`) prints a line and returns success when
  `AGENTGATEWAY_BIN` is not set. Nothing in `.github/`, the `justfile` or `scripts/` sets it. A
  test at `crates/workcell-engine/tests/command.rs:1063` returns success when `setsid` is not on
  `PATH`.
- **Evidence (verified by search).** No test in the product crates runs the real srt. The sandbox
  tests use `fake-srt`: they prove what srt is told, not that it denies. Real denial is proven
  only by the live checks, which no CI job runs.
- **Why it matters.** A skipped test reads as a pass. The project's security claims rest on
  checks that run only when someone starts the live bed by hand.
- **Recommendation.** Decide per skip: either CI provides the binary and the test fails without
  it, or the test is marked `#[ignore]` with a reason so that `cargo test` reports it as ignored.
  Record in the roadmap which security properties are proven only live, and on which commit the
  live bed last ran.
- **Size.** Small for the two skips. Putting a real agentgateway into CI is a pinned download and
  one job step.
- **Depends on.** Nothing.

### F8. Living docs contradict the code

All 38 ADR status lines match the index. The problems are elsewhere. All verified unless marked.

Most misleading first:

1. **A second egress layer that is not built.** `docs/architecture.md:1573-1575` says egress is
   "enforced twice", by the sandbox runtime and by agentgateway at the edge. The srt settings hold
   only allowed and denied domains and no upstream proxy
   (`crates/workcell-engine/src/acp/session.rs:944-958`), the listener is off by default
   (`docs/architecture.md:484-486`), and `scripts/live-e2e/README.md:684` says "Edge egress is not
   built". The same claim is at `docs/architecture.md:440-443`, `479-482`, `937-940` and `987`,
   and in Figures 1 and 6. Fix: mark the second layer as target, in text and figures.
2. **`SECURITY.md:31-32`** says "The proxies are not built yet". The model proxy and the git route
   are built; only the MCP proxy is not. This tells reporters the wrong scope.
3. **`docs/architecture.md:9`** says "This is the design before any implementation".
4. **The MCP proxy described as existing** (`docs/architecture.md:258-263`, `464`, `472-473`),
   while its own Figure 1 says "not built".
5. **`docs/architecture.md:47-50`** says the engine expands parallel and foreach steps and waits
   for approvals. Fork is refused and there is no approver.
6. **Stale "not tested" and "not wired"** statements: `docs/architecture.md:287-289`, `477-478`,
   `531`, `538`.
7. `docs/architecture.md:1928-1934` still lists permanent live checks as open, though checks 9
   and 10 exist. The rest of that list is current.
8. **`docs/roadmap.md:21`** says ADR-0001 to ADR-0023 are all accepted; there are 38. The "Now"
   section (`:104-135`) lists built work as in progress, and "Next" holds finished items.
9. **AGENTS.md, CI section,** says build, test and clippy use `--locked`. In
   `.github/workflows/ci.yml` only the file size step (`:41`) and the editor job do. Either the
   workflow or the sentence is wrong; adding `--locked` matches the stated intent.
10. **AGENTS.md, repo layout,** lists the engine without the command step runner and the git
   guard, and the binary without the `git-guard` helper.
11. **`docs/roadmap.md:302`** refers to the maintainer's own build setup. Reword it generically.

ADRs:

- **Wrong status words.** `docs/adr/0010-drive-harnesses-over-acp.md:111` calls ADR-0013
  "(Proposed)". `docs/adr/0013-harness-permission-policy.md:34` and `:194` call ADR-0009 "still
  Proposed". Both are Accepted. So the report was right for ADR-0010; ADR-0013 is wrong about
  ADR-0009, not about itself.
- **Missing pointers.** Later ADRs amend earlier ones, but the earlier header does not say so:
  ADR-0012 (by 0022 and 0035), ADR-0026, 0018, 0021 and 0034 (by 0037), ADR-0017 (by 0021 and
  0037), ADR-0024 (by 0028, 0034 and 0037), ADR-0014 (by 0027), ADR-0025 (by 0027 and 0028),
  ADR-0027 (by 0028), ADR-0022 (by 0035). ADR-0009, 0017, 0018, 0019 and 0022 already carry such
  lines for other amendments.
- **Stale banners.** `docs/adr/0024-*.md:6` says "Nothing in this ADR is built".

**How to handle the ADRs.** Accepted ADRs are not rewritten, and none needs to be. The index
rules allow small fixes to wording and links. Correct the three status words, and add a dated
"Amended by" line to each header listed above, as those ADRs already do. The status vocabulary in
`docs/adr/README.md` has no "Amended" entry; adding one is the owner's call. No new ADR is
needed.

**Size.** Small per item, many files. Split into: the egress and proxy statements with their
figures; the rest of `architecture.md`; the roadmap; AGENTS, SECURITY and CI; the ADR pointer
lines. **Depends on:** nothing. **Not checked:** `CHECKS.md` row by row, the explainer bodies.

### F9. Shell that holds safety logic

- **Evidence (verified by reading; the split into classes is a judgment).** No JavaScript,
  TypeScript or Python is tracked outside `spikes/`. What remains is `scripts/live-e2e/lib.sh`
  (528 lines), `run.sh` (485), `container.sh` (363) and `test-drivers.sh` (575). Of the 1,376
  driver lines, about 107 are thin glue, about 846 are safety logic (path and name guards,
  ownership of images, builders and AppArmor profiles, secret files, cleanup that must always
  run) and the rest is header and dispatch.
- **Evidence (verified).** The rule "shell only as thin glue" was added in `7ca6f1a`. After the
  port in `559d2ae` the drivers still grew by about 116 net lines, and `b99c95c` added the
  shell test suite (565 lines then, 575 now). So shell kept growing, as a declared exception.
- **Why it matters.** This logic runs as root, decides what gets deleted, and is tested by
  rewriting its own source with `sed` and faking system commands. That is the weakest-tested
  safety code in the repo.
- **What is fine.** The hooks, the `justfile` and the CI workflow are thin glue. The shell does
  not copy the Rust: start, stop, the egress wait, config rendering and the isolation probe are
  called, not repeated.
- **Recommendation.** Port the three drivers to a Rust host program in its own crate (it runs on
  the host, the checks run in the unit). The stub tests become unit tests and scenario tests
  with a fake command runner behind a trait.
- **Open design point.** Bootstrap: the program is built inside the image, but the guards on the
  builder and on foreign image tags protect that very build. Either a few lines of shell keep
  those guards, or a first small build extracts the program. The roadmap does not settle this.
- **Size.** Large: about 10 to 12 files, an estimated 1,500 to 2,200 lines of Rust plus 1,200 to
  1,800 of tests, which is well over any limit in F1 and must be cut into slices (guards and
  work directory; secrets and AppArmor; image and builder; container mode; pod mode). Risks: the
  shell's exit trap also runs on signals and a Rust drop guard does not; "a failing step warns
  and the rest runs" is easy to lose; several paths are root-only and live-only, so one live run
  per mode is needed after the port.
- **Depends on.** The requirements for the port are agreed with the owner before it starts; a
  line-by-line translation is not the goal. See [Order of work](#recommended-order-of-work) for
  its place relative to the pod-mode run.
- **ADR.** A new workspace crate that runs as root on the host is worth a short ADR.

### F10. Warm `just check` is mostly test run time

- **Evidence (measured).** After a one-file change, `just check` costs about 26 s, of which
  running the tests is 21.5 s (83%). One binary, `crates/workcell-workflow/tests/edits.rs`, takes
  8.1 s, and the engine's unit tests 4.5 s. Together they are 59% of the run.
- **Why it matters.** It is the only place where a small change would give a visible gain.
- **Recommendation.** Find out why `edits.rs` takes 8 s (it sweeps every edit over every
  fixture and checks each against an independent model) and whether the sweep can be cut without
  losing coverage. Nothing else: no profile changes, no crate moves, no dependency work.
- **Size.** Small, one code area. Uncertain whether there is anything to gain.
- **Depends on.** Do it with the split of `edits.rs` (F5, group D).
- **Not measured:** the effect of `debug = "line-tables-only"`, and of merging the engine's ten
  integration test binaries into fewer.

## Tests and live checks: is the amount justified?

Mostly yes. The answer to "more than half is tests" is that the security boundary is where the
lines are, and that removing duplication saves about 1,200 lines, not tens of thousands.

**Product tests.** 1,220 tests in the four product crates, about 210 of which start a real
process. Tests of test tools are negligible: the fakes have no tests of their own, and the 19
tests of the two tools are small and justified. Most large behaviours are tested at different
layers on purpose (rules in process, wiring over a real process). The true repeats are in F6.

**Live checks.** Ten checks, 17,888 lines with their tests. They prove what nothing else does:
enforcement by the real srt, the kernel, real uids and a real gateway. About 29% of the crate is
tests of the checks' own judging. That is justified: a check that can pass falsely is worse than
none, and the judges cannot be broken on purpose often.

Two overlaps could go (owner's decision, about 330 lines):

- Check 6 part g repeats `crates/workcell/tests/serve.rs:1229-1247`. The live check adds only "no
  database created". Add that assertion to the product test, then drop part g.
- Check 10 parts G and H mostly repeat the git guard unit tests and `tests/srt.rs`. This is
  ADR-0037 ground. Verified by test names only; read the bodies before cutting.

### Must not be cut

- **Live checks:** check 1 (real credential injection and its refusals); checks 2 and 3 whole,
  and check 4 as their input; check 5 (the only proof of opencode's route); check 6 parts a to e;
  check 7 items A to E, G and H; check 8 items A and C to G; check 9 items A to I with the
  positive controls; check 10 items B to F with their controls. The folding tests in
  `crates/workcell-live-checks/src/items.rs` that pin that a repeat never clears a failure.
- **Sandbox settings content:** `crates/workcell-engine/tests/srt.rs`, the settings tests in
  `acp/session.rs`, `tests/command.rs:502-880`.
- **Cleared environment, no secret to the harness:** `tests/acp.rs:1102`, `tests/srt.rs:171-349`,
  `crates/workcell/tests/serve.rs:1031-1082` and `:1410`.
- **Git guard:** all of `git_guard/tests.rs`, `tests/srt.rs:350-840`,
  `crates/workcell/tests/git_guard.rs`.
- **Permission policy:** `policy.rs`, `acp/turn.rs:622-840`, `tests/acp.rs:188-699`.
- **Uid separation and safe session files:** `acp/process.rs:912-1117`,
  `acp/session.rs:1909-2660`, `tests/command.rs:957-1062`.
- **API token and bind rules:** `crates/workcell/src/api/auth.rs` tests, `api/tests.rs:827-953`,
  `serve/tests.rs:192-345`, `tests/serve.rs:1260-1588`.
- **Secrets by value refused, no token in generated output:** the tests in `validate.rs`,
  `generate.rs`, `gateway.rs` and `forge.rs` of `workcell-config`, and
  `tests/gateway_headers.rs:437` (see F7).

These ranges were collected by reading test names and selected bodies. A split (F5) must keep
every one of them; compare test name lists before and after.

## What is fine

- **The crate split and the dependency directions.** `workcell-workflow` is a clean core with no
  async, storage or process code. `workcell-config` depending on `workcell-engine` is as the
  architecture doc says, and it reuses the engine's rules rather than forking them.
- **The two things called config** own different files (the authoring YAML and the runtime JSON).
  The name clash is cosmetic.
- **`workcell-live-checks` as one crate in the workspace.** It costs 3% of a warm cycle and gives
  early warning when the engine's API drifts. Use modules inside it, not more crates.
- **The shared test support that exists.** The engine's `tests/common` and the fake binaries are
  used across files and crates, not copied.
- **The build.** See [Build, test and hook cost](#build-test-and-hook-cost).
- **The hooks, the `justfile` and CI** are within the thin glue rule.
- **The test rules.** No time floor in the tests is large, and no test ran over 60 seconds.

Lower-priority observations, not findings: the engine exposes about 220 public items, many used
nowhere outside it, so the compiler cannot flag dead code; narrow them after F2. The fake
binaries have no `required-features`, so a plain build also produces them (suspected to be
harmless; the bed image builds only two packages).

## Proposed change size limit

Two variants were proposed. The owner chose the strict one (see [Decisions](#decisions)). It is
not a rule until it is in `AGENTS.md`.

A change is the whole branch diff against `main`. Count added lines that are not pure moves.
Deletions, lock files and `spikes/` are free.

| Limit per change | Strict | Loose |
|---|---|---|
| Code (product, live checks, shell) | 800 | 1,500 |
| Tests | 1,200 | 2,000 |
| Docs | 500 | 800 |
| Code files (not test, not docs) | 12 | 25 |
| Crates | 2 | 3 |
| Past code-bearing changes over any limit | 22 of 31 (71%) | 16 of 31 (52%) |
| Past code-bearing changes over the code limit alone | 17 (55%) | 8 (26%) |

- **Strict** keeps each review near or below today's median. Most past tasks would have been
  split, which means more landings and a risk of half-wired slices.
- **Loose** mainly cuts the tail, but still allows about 4,300 lines in one review.
- The file limit counts code files only, because nearly every change touches the roadmap, the
  architecture doc and the ADR index.

Stop-and-split rule:

1. Before coding, list the slices. If the estimate is over any limit, propose the split first
   and take only the first slice.
2. After each commit, measure the branch against `main`.
3. At 75% of any limit, finish the current unit and start nothing new.
4. At the limit, stop adding. Keep the largest part that works alone, passes `just check` and
   has its tests and docs. Hand it over for review.
5. Write the rest down as a follow-up: what is left, why it was cut, where to start. Do not
   build it in this branch.
6. Review fixes may go over the limit. New features found in review go to a follow-up.
7. Never meet a limit by dropping tests or docs or by compressing code. A change that cannot be
   split (a port, a crate move) needs the owner's yes before it starts, and moves go in a change
   of their own.

Enforcement: `git diff --numstat` cannot tell inline tests from code. The options were a small
Rust tool that counts the branch the way this review counted, a rule that says "inline tests
count as code", or a written rule under which the agent measures its own branch and counts inline
tests as tests. The owner chose the written rule (see [Decisions](#decisions)).

## Recommended order of work

The queued work was: the driver port, pod-mode runs on k3s, the HTTP step (N2), editor stage 3.
The recommended order changes it in two places. The owner accepted it (see
[Decisions](#decisions)).

1. **The change size rule (F1) and the doc fixes (F8).** Cheap, no code, and they make every
   later item smaller and its brief truthful.
2. **Cheap splits and shared helpers** (F5 group A, F6, F7). Small, independent, low risk. The
   other test and live-check splits (F5 groups B to J) follow whenever a room is free.
3. **A baseline pod-mode run on k3s with the current drivers, fixes only.** No version of the
   drivers has run on k3s. A run before the port gives the port a known-good behaviour to match
   and closes an open sandbox proof early. If it needs more than small fixes, stop and port
   first. This departs from the roadmap, which says port first.
4. **The driver port (F9)**, in slices, then both modes run again.
5. **The engine restructuring**: F4, then F3 (group M), then F2 (group L).
6. **The HTTP step (N2).** It must come after F3: it adds a step kind, and `engine.rs` may not
   grow.
7. **Editor stage 3.** It depends on none of the above and can move earlier if wanted.

Items 3 and 4 need the live bed and can run beside items 2 and 5, which do not, as long as no two
rooms edit the same files. Group K of F5 waits for the pod-mode run of step 3.

## Decisions

The owner went through the findings on 2026-12-24 and decided as follows.

| Finding | Decision |
|---|---|
| F1 | Accepted, strict variant: 800 code lines, 1,200 test lines, 500 doc lines, 12 code files and 2 crates per change, with the stop-and-split rule. It goes into `AGENTS.md` as a written rule first, with no tool. An agent counts inline tests as tests by its own measurement. |
| F2, F3, F4 | All three accepted, in the order F4, F3, F2. |
| F5 | Accepted as planned. |
| F6 | Accepted: share the helpers. Delete the seven `engine.rs` twins after comparing assertions. Drop live check 6 part g after its extra assertion is in the product test. Drop live check 10 parts G and H after the test bodies have been read. |
| F7 | Accepted: CI provides a pinned, verified agentgateway and the test must run there. Without the binary the tests are reported as ignored, not passed. |
| F9 | Accepted: the host program gets its own crate and a short ADR. |
| Order of work | Accepted as recommended, with the baseline pod-mode run before the port. |

Decided by the reviewer, as small points:

- F8 is treated as accepted, because every item is a correction. Adding an "Amended" entry to the
  ADR status vocabulary stays the owner's call when that change is made.
- F10 is looked at together with the split of `edits.rs`, not on its own.
- Dropping parts of live checks 6 and 10 changes what ADR-0037 and the live bed README list as
  run. The ADR gets a dated note; it is not rewritten.
- The crate and module names in this document (`workcell-live-host`, `workcell-testkit`,
  `launch/`, `events/`) are placeholders. The change that creates each one picks the name.
- This document is a snapshot. Progress is tracked in the roadmap and the issues.

## What was not checked

- Nothing in the live bed was run. No Docker, pod or other machine was used.
- `scripts/live-e2e/CHECKS.md` was not compared row by row with the checks.
- Test bodies were mostly read by name. Where a finding rests on names only, it says so.
- The proposed file layouts were not built.
- Daily build cost with the compiler cache on was not measured.
- Whether review size caused defects cannot be read from the history.
