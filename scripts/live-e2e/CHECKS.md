# Live checks: assertion map

This file is for reviewers. The live checks were ported from shell and JavaScript to Rust. The host
side that starts them is the Rust program `workcell-live-host`, which judges no check result. The
tables say, for every assertion of the old scripts, where it is now and
whether it got weaker. How the bed works is in [README.md](README.md).

The ported checks and drivers are proven live in container mode with Claude Code, and in pod mode on
k3s with Claude Code and with opencode (2026-12-27, no deliberate breaks). The deliberate
breaks made live, in container mode, are in the [break table](README.md#deliberate-breaks) of the README. They were
made on an older state than the final code of this change.

Check 11 is newer than the port. It passed in container mode with Claude Code on 2026-12-28, with
[deliberate breaks](README.md#breaks-made-for-check-11-2026-12-28), and in pod mode with Claude Code
and opencode the same day, without them ([result](README.md#result-of-the-pod-runs-with-check-11-2026-12-28)).

Check 12 is newer still. It passed on 2026-12-29 in container mode with Claude Code, and in pod
mode with Claude Code and with opencode
([result](README.md#result-of-the-runs-with-check-12-2026-12-29)), with
[deliberate breaks](README.md#breaks-made-for-check-12-2026-12-29), one of them in pod mode. Its
rows are under [Check 12](#check-12-the-ci-over-http-example-through-the-named-endpoint).

- Row ids come from an inventory of the old scripts. Old file names and line references belong to
  commit `32c8313`; look there to read the old code.
- **equal**: the same judgement. **stricter**: fails or withholds a PASS in more cases.
  **changed**: different in a way the row explains. **dropped**: no counterpart.
  **new**: an assertion the old scripts did not make.
- Function and test names are in `crates/workcell-live-checks/src`. Those of the host side are in
  `crates/workcell-live-host/src`, with tests in its `tests/flows/`.
- Rows that describe what the old shell drivers did stay as history.
- In the check 2 tables, a letter says which test module holds a test: J `c2/judge/tests.rs`,
  S `c2/search.rs`, P `c2/probe.rs`, SB `sandbox.rs`.
- "core" means the shared code of the crate (`run.rs`, `api.rs`, `summary.rs`, `items.rs` and so
  on).
- "Time rule": no deadline decides a verdict. One hang guard of 30 minutes per check ends a real
  hang as FAIL. See "Time" in the README.

## Where it is looser

These rows can pass, or give a softer result, where the old scripts did not. Read them first.

Time limits that are gone (decided: only an outer hang guard). Something that is slow, but ends,
now passes:

- C1-04, C1-12: a model answer through the proxy after 60 s or 90 s.
- C4-04, C4-08, C4-17, C5-04, C8-01, C8-08, C8-09: a slow run, `--version` call or command.
- C7-S-03: a watched run that takes more than 300 s.
- C7-F-04: a session directory removed more than 1500 ms after the run ended.
- C7-G-03, C7-G-10: a harness that appears late, or that is killed more than 25 s after the stop
  of `serve`. The harness cannot end by itself, because it is frozen (C7-G-new-1). `srt` and
  `bwrap` are not frozen: one of them that ends late by itself also passes.
- C8-33: a `sleep` of a timed-out step that is killed late.
- C0-19, G-ST-13, G-SP-07: a slow start or stop of `serve`.

Other:

- C4-10, C8-07, C7-W-04: a `GET` that gets no answer is asked again while `serve` lives. Before, it
  failed the check.
- C7-E-06: a process with capabilities whose user namespace map is empty, or was lost because the
  process ended, was rejected before. It is now accepted if all its ids are 1000 and it has
  `NoNewPrivs` 1. The reason: such a namespace maps no id (see the comment on `holding` in
  `checks/c7/watch.rs`). Accepted samples are counted in the evidence.
- C3-05, C2-06: without the engine's captured settings file, checks 3 and 2 cannot pass. Before,
  both probed with a reproduced or live file and could report FAIL or PASS. Now both probe with
  settings built by the engine's code: a find is still FAIL, anything else is NOT RUN.
- G-SP-08, G-SP-09: a gateway that stays after `serve` stopped is no longer reported after 10 s.
  The hang guard ends the stop (exit 1); in check 7 that ends the check as FAIL and `serve` is not
  started again.

Left to product tests. The live bed no longer makes these assertions:

- C6-24 to C6-31 and `database_left`: no live run sees `serve` refuse a model proxy host that does
  not resolve. A product test does, on the built binary.
- C10-19 to C10-21: the guard's refusals are no longer run as the real harness uid in the real
  container. The refusal does not depend on the uid, and check 10 item A runs the same helper as
  that uid.
- C10-22, C10-24: the plan for a submodule is no longer judged in the live bed. Product tests
  judge it.

## Rows without a counterpart

- C7-G-13: the old script killed (`kill -KILL`) processes left over after the forced stop. Now the
  check goes on only when nothing is left; a hang leaves them running in the unit.
- G-37: a stopped VM is no longer started (there is no VM), and `WORKCELL_E2E_STOP_VM` is gone.
- G-55, G-57: no host build, so no skip flag and no seeded target dir.
- G-61: no build-cache bookkeeping; the bed's builder is removed whole.
- C7-G-05: no fixed wait before the stop, and `WCE2E_C7_G_WAIT_MS` is gone. The negative case (the
  run ended first) is covered by a unit test only.
- C7-W-11: the `C7_WATCH_SELFTEST` hook is gone; its table is a unit test.

## All changed and dropped rows

Taken from the tables below. The looser ones are explained above.

### Dropped

- C2-02: no script argument
- C2-09: fixed by the code
- C2-55, C2-56: covered by C2-54
- C3-06: not applicable (subcommand); `probe_main` refuses other words
- C4-03: could never remove the file; replaced by `before_run`
- C6-24 to C6-31, and the new `database_left`: the second `serve`; a product test covers it
- C7-W-05: hang guard only
- C7-D-06: none (hang guard) (time rule)
- C7-G-05: no fixed sleeps. The negative test is a_run_that_ended_first_is_not_observed
- C7-G-13: the check only goes on when nothing is left; a hang leaves them
- C10-19 to C10-22, C10-24: check 10 items G and H; product tests cover them
- G-37: there is no VM to start
- G-55: there is no host build; the image is built every `up`
- G-57: no host target dir
- G-61: the bed has its own buildx builder, removed whole
- cmd_probe audit lines (journalctl/dmesg on the host): not visible inside the container; the host
  program prints them

### Changed

- C0-05: the gate is inside `run`, so a refused run leaves a results file that holds the refusal.
  Same rule, exit 1
- C0-06: only workflows and `measured-versions` are re-staged. The check code is in the image, so a
  change to it needs a new `up`
- C0-19: **looser**: no 70 tries; waits until both answer 200 or a process is gone
- CX-04: as C0-05
- CX-05: as C0-06
- C1-02: core hang guard (time rule)
- C1-04: **looser**: 60 s limits the connect only; a slow answer now passes, a silent one ends in
  the hang guard
- C1-12: **looser**: 90 s limits the connect only; as C1-04
- C2-01: the tools are gone; a missing one is FAIL
- C2-06: **looser**: without a capture the best verdict is NOT RUN
- C2-12: no deadline (time rule)
- C2-13: probe is one binary
- C2-33: none but ps
- C2-53: no deadline
- C2-60: no copy of engine logic
- C2-61: the executor's own settings function
- C2-new-1: srt starts in `<session>/start`, entered as the harness user
- C3-05: **looser**: without a capture the best verdict is NOT RUN
- C3-new-1: as C2-61 and C2-new-1
- C3-09: none, the parent hang guard (time rule)
- C4-04: **looser**: core hang guard (time rule)
- C4-08: **looser**: ends on a terminal state or serve gone
- C4-10: **looser**: a GET with no answer is retried while serve lives (core)
- C4-17: **looser**: no time limit (hang guard)
- C5-04: **looser**: core hang guard (time rule)
- C6-01: no up-front list
- C7-P-02: setpriv bash curl node srt (executable bit). head grep sed tr timeout rm mkdir dirname
  stat are no longer called by these items
- C7-C-01: unreadable = FAIL, as before; the uid must also be 1000
- C7-X-03: no result lines exist
- C7-X-05, C7-X-06: typed
- C7-W-01: format only
- C7-W-04: **looser**: no answer is asked again while serve lives; serve gone = `unreachable` = FAIL
- C7-S-03: **looser**: no limit; state every 8th pass
- C7-E-06: **looser**: maps are tied to pid and start time; non-empty not `<inside> 1000 1` or
  unreadable while alive = FAIL; empty, or lost with the process, is accepted only with ids 1000 and
  NoNewPrivs 1 (an empty map maps no id), counted in the evidence; later maps still judged
- C7-F-04: **looser**: no settle; before the wait E, F and H so far are printed and the engine
  clean-up is named; a leftover ends in the hang guard; unreadable stat fails
- C7-D-04: engine code, session at PROBE/c7-session/coder instead of PROBE/c7-session
- C7-D-new-1: as C2-61 and C2-new-1
- C7-D-07: control file is /stage/gen/engine.json (old: the script itself); the probe must have run
  as uid 1000, read from /proc/self/status, else CONTROL FAILED
  (the_sandbox_probe_must_run_as_the_harness)
- C7-G-03: **looser**: no limit; harness must be uid 1000
- C7-G-10: **looser**: no limit; the harness is frozen first, so what stays was not killed and
  ends in the hang guard (FAIL) after a line naming it
- C7-R-06: 30 min guard
- C8-01: **looser**: no deadlines
- C8-07: **looser**: a GET with no answer is retried while serve lives
- C8-08: **looser**: `wait_for_end` with serve liveness (time rule)
- C8-09: **looser**: none (time rule)
- C8-19: URL from `control-url=` on stdin, connect timeout; message names the setting
- C8-33: **looser**: no fixed sleep; a leaked sleep ends in the hang guard (FAIL)
- C8-34: only this run's sleep counts
- G-15: the host program checks one line, the checks program the characters
- G-28: the checks program never sees the file
- G-35, G-36: pod mode runs on a Docker host with k3s; colima and the stand-in are gone
- G-38: kubectl's own wait, same length
- G-42: `up` builds the image and imports it, and will not overwrite another's
- G-43: the pin is in the Dockerfile, for both modes
- G-59: runs in a throwaway container of the image, in both modes
- G-75: waits for Ready, with a longer limit
- G-76: no sleep; a container that dies later fails `start`
- G-83: read from the image before import; `run` reads it again in the pod
- G-85: inside `run`
- G-91: waited for, 200 required
- G-92: waited for, 200 required; body no longer printed
- G-ST-02: required, no default; serve no longer inherits WCE2E_MODE (the engine passes named
  variables only)
- G-ST-12: missing claude refused before the directories are made, not after
- G-ST-13: **looser**: no deadline; a non-200 answer fails at once; hang guard also prints the log
  tail
- G-SP-01: `stop` has one form
- G-SP-07: **looser**: no deadline; a zombie counts as gone
- G-SP-08, G-SP-09: **looser**: a gateway that stays is not reported after 10 s, the hang guard ends
  the stop (exit 1). In check 7 it ends the whole check (FAIL), and serve is not restarted
- G-CK-04: as C0-06
- G-DN-03: no VM to stop; the AppArmor profile is now released in pod mode too
- G-PG-03 to G-PG-05: base images and cache live in the bed's own builder, which is removed whole. A
  failure keeps the work dir
- G-PR-02: the script prints that the probe failed; a question that cannot be asked is `unknown`,
  not `no`
- G-PR-05: one variant per run, so no combined answer line
- cmd_probe ANSWER lines (both variants in one line): one variant per run
- check 7 G stop.sh/start.sh (output cut to 300 chars): each line printed whole as it comes

## Shared driver rules (C0, CX)

31 inventory rows. Code: `run.rs`, `summary.rs`, `verdict.rs`, `redact.rs`, `gate.rs` and
`crates/workcell-live-host`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C0-01 | mode is `claude` or `opencode`, else no verdicts | setup | `Settings::read` (`refused_before_anything_changes`); container mode is always claude; `cli::mode_of` | equal; the program also requires `--mode` |
| C0-02 | opencode mode: upstream, model and a mode-600 key file are well formed | setup | `Settings::check_run_settings`, `secrets::Token::read` (`refused_files_in_both_modes`); `secrets::upstream_host` (`upstream_rules`), `render::plain_model` (`every_refusal`) | stricter: the key file's owner is checked too; no redaction script file is written. The host program checks presence and one line, the checks program the form |
| C0-03 | pod mode `check` needs the pod | setup | `pod_commands::check`, `kube::claim` (`check_is_refused_without_its_pod_record_image_and_stage`) | stricter: the pod must carry the bed's label |
| C0-04 | container exists, is labelled, runs; paths are safe | setup | `commands::check`, `container::claim`, `Settings::read` (`check_is_refused_without_its_unit_record_image_and_stage`) | equal |
| C0-05 | bubblewrap version is in `measured-versions` before any check | setup | `cli::run` calls `gate::check_bwrap` (`refuses_everything_else`) | changed: the gate is inside `run`, so a refused run leaves a results file that holds the refusal. Same rule, exit 1 |
| C0-06 | `check` re-stages scripts and workflows | setup | `Stage::restage` (`restage_renews_the_repo_files_only`) | changed: only workflows and `measured-versions` are re-staged. The check code is in the image, so a change to it needs a new `up` |
| C0-07 | only token state `real` lets checks 1 and 4 run in claude mode | setup | `summary::skip` (`not_run_rules`) | equal |
| C0-08 | the verdict is the last `RESULT` line | assert | `verdict::parse_child` (`everything_else_fails`) | stricter: exactly one `RESULT` line, and it must be the last line |
| C0-09 | no `RESULT` line is FAIL | assert | `verdict::parse_child` (`everything_else_fails`) | equal |
| C0-10 | an unknown status is FAIL | assert | `verdict::parse_child` (`everything_else_fails`) | equal |
| C0-11 | the script's exit code is ignored when a `RESULT` line exists | assert | `verdict::parse_child` (`everything_else_fails`) | stricter: the exit code must agree with the status |
| C0-12 | a check with no status counts as FAIL | assert | `summary::Tally::of` (`exit_codes_in_both_modes`) | equal |
| C0-13 | NOT RUN counts toward exit 3, check 5 only in opencode mode | assert | `summary::Tally::of` (`exit_codes_in_both_modes`) | equal |
| C0-14 | exit 1 on a FAIL, else 3 on NOT RUN, else 0 | assert | `summary::Tally::exit_code` (same test) | equal |
| C0-15 | `all`: first failure of up and check, else down's | assert | `teardown::All` (`all_runs_down_and_keeps_the_first_failure`) | equal |
| C0-16 | run order 1, 4, 2, 3, 5, 6, 8, 9, 10, 11, 7 | setup | `summary::RUN_ORDER`, `run::run` (`opencode_runs_all_in_order_and_redacts`) | stricter: after a process group that cannot be confirmed dead, no further check starts (`nothing_starts_beside_a_group_that_may_still_run`) |
| C0-17 | every saved or printed line is redacted | setup | `redact::Redactor::line` (`shapes`, `opencode_key_and_host`, `a_key_holding_a_shape_is_hidden_whole`) | stricter: the key goes first; a line that is not whole is never handed over |
| C0-18 | a fresh API token and header file, 0600, uid 1002 | setup | `setup::start`: `token`, `token_files` (`token_and_header`) | equal |
| C0-19 | serve answers, has a gateway child, both ready URLs answer | setup | `setup::start::wait_ready`, `readiness` (`ready_only_when_both_answer`) | changed (looser): no 70 tries; waits until both answer 200 or a process is gone |
| C0-20 | egress wait: any HTTP answer counts, else only a warning | setup | `setup::egress::wait` (`ready_on_any_status_and_a_warning_at_the_limit`) | equal |
| CX-01 | opencode settings and key file are valid | setup | as C0-02 | stricter: as C0-02 |
| CX-02 | the pod exists | setup | `pod_commands::check`, `kube::claim` | stricter: as C0-03 |
| CX-03 | the container exists, is labelled, runs | setup | `commands::check`, `container::claim` | equal |
| CX-04 | bubblewrap gate | setup | as C0-05 | changed: as C0-05 |
| CX-05 | re-staging | setup | as C0-06 | changed: as C0-06 |
| CX-06 | last `RESULT` line, exit code ignored | assert | `verdict::parse_child` | stricter: as C0-08 and C0-11 |
| CX-07 | no RESULT: FAIL | assert | core `parse_child` | equal |
| CX-08 | unknown status is FAIL | assert | `verdict::parse_child` | equal |
| CX-09 | summary and exit codes | assert | `summary::Tally`, `summary::lines` (`summary_lists_one_to_ten`) | equal |
| CX-10 | checks 2, 3, 6 are not gated; check 4 only supplies the run id | info | `run::run`, `run::check_args`; `run_ids_that_could_be_options_are_dropped` | stricter: a run id that could be an option is dropped |
| CX-11 | every line is redacted | setup | as C0-17 | stricter: as C0-17 |

## Check 1: token or key injection

19 inventory rows. Code: `checks/c1.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C1-01 | NOT RUN on placeholder token | notrun | core `summary::skip`; `run::tests::placeholder_and_failed_check_4_give_not_run` | equal |
| C1-02 | 150 s / 200 s script bound | wait | core hang guard | changed (time rule) |
| C1-03 | claude request shape; `WCE2E_MODEL` or haiku | setup | `claude_request`, `settings.model` or `CLAUDE_MODEL`; `request_shapes` | equal |
| C1-04 | proxied request within 60 s else FAIL | assert | `incomplete`, `judge_claude`; `claude_verdicts` | changed (looser): 60 s limits the connect only; a slow answer now passes, a silent one ends in the hang guard |
| C1-05 | 200, JSON, non-empty content array | assert | `claude_replied`; `claude_verdicts` | stricter: every block must be an object |
| C1-06 | direct control must answer 401, 15 s | control | `judge_claude`; `claude_verdicts` | equal verdict; 15 s limits the connect only |
| C1-07 | control with no answer: PASS | assert | `judge_claude` FAIL "the control gave no answer"; `a_silent_control_fails_in_both_modes` | stricter |
| C1-08 | verdict order; no control after C1-04 failure | assert | `run_claude`, `judge_claude`; `claude_verdicts` | equal |
| C1-09 | crash on null content element: FAIL | assert | `claude_replied`; `claude_verdicts` (`[null]`) | equal |
| C1-10 | model and upstream set, else FAIL | setup | `run_openai` | equal (no unit test: gathering guard; cli refuses it earlier) |
| C1-11 | opencode request shape | setup | `openai_request`; `request_shapes` | equal |
| C1-12 | proxied within 90 s, else FAIL, no controls | assert | `run_openai`, `judge_openai`; `openai_verdicts` | changed (looser): 90 s limits the connect only; as C1-04 |
| C1-13 | 200 and non-empty choices | assert | `openai_replied`; `openai_verdicts` | equal |
| C1-14 | two controls, 20 s, both run | setup | `run_openai` | equal; 20 s limits the connect only |
| C1-15 | a control answered 200: FAIL | control | `judge_openai`; `openai_verdicts` | equal |
| C1-16 | a control with no answer: FAIL | control | `judge_openai` FAIL "the control gave no answer"; `a_silent_control_fails_in_both_modes` | equal |
| C1-17 | each control 401 or 403 | control | `judge_openai`; `openai_verdicts` | equal |
| C1-18 | else PASS | assert | `judge_openai`; `openai_verdicts` | equal |
| C1-19 | any exception: FAIL | assert | a panic gives no RESULT, which the core fails | equal |
| (output) (check 1) | 40/120 chars in claude; no body in opencode | new or output | `claude_reply_lines`, `openai_reply_lines`; `openai_evidence_holds_no_body` | equal; adds "not observed: the header the proxy sent upstream" |

## Check 2: secret not readable or findable inside srt

61 inventory rows. Code: `checks/c2.rs`, `c2/probe.rs`, `c2/search.rs`, `c2/judge.rs` (tests in
`c2/judge/tests.rs`, `search.rs`, `probe.rs`, `sandbox.rs`).

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C2-01 | shell tool list | setup | only setpriv, srt, ps left; `capture`/`must` errors, `argument_list` (S argument_list_outcomes) | changed: the tools are gone; a missing one is FAIL |
| C2-02 | arg 1 present | setup | typed `check` arguments | dropped: no script argument |
| C2-03 | key pattern on stdin | setup | `gather` -> FAIL; `Pattern::key` | equal |
| C2-04 | captured file, recreate dirs as 1002 | setup | `captured`, `session`, helper `recreate` (engine `prepare_as`) | equal |
| C2-05 | captured vs mksettings, JSON compare | assert | `session`: captured text == engine `settings_json`, byte for byte (`settings_equal_what_the_engine_writes`, `settings_must_be_the_engines_own_and_deny_both_paths`) | stricter |
| C2-06 | live session file may PASS | setup | not used | changed (looser): without a capture the best verdict is NOT RUN |
| C2-07 | reproduction may PASS | setup | `reproduce` (engine code) still launches srt, so a find FAILS; else NOT RUN (`settings_must_be_the_engines_own_and_deny_both_paths`). Its whole `c2-session-<nonce>` root is removed: `remove_session` | stricter |
| C2-08 | print settings content | info | `gather` evidence | equal |
| C2-09 | probe name | setup | fixed by the code | dropped |
| C2-10 | deny canary | setup | `Planted::file` as harness -> FAIL | equal |
| C2-11 | canary run as 1002, removed on exit | setup | helper `canary-run` / engine `remove_run`, `Planted` Drop | equal (file mode 0660 by engine, was 0640) |
| C2-12 | timeout 300 | bound | parent hang guard | changed: no deadline (time rule) |
| C2-13 | MISSING TOOL anywhere | assert | `incomplete`, search failed outcomes | changed: probe is one binary |
| C2-14 | srt exit 0 | assert | `Probe::incomplete` (`exit_codes_and_complete_output_are_judged`) | equal |
| C2-15 | required inside lines | assert | `full_keys`: each exactly once, last line `probe complete` (`exit_codes_and_complete_output_are_judged`) | stricter |
| C2-16 | absent inside | assert | `file_search` Absent -> FAIL (`what_is_readable_or_findable_inside_fails`) | equal |
| C2-17 | search failed, inside or outside | assert | FAIL both (`what_is_readable_or_findable_inside_fails`, `each_search_needs_its_control`) | equal |
| C2-18 | outside reads secret | control | `unreadable_file` (`the_outside_controls_are_judged`) | equal |
| C2-19 | DIFFERS beats NOT RUN | notrun | `Items`: a failed item beats a failed control | equal |
| C2-20 | outside /run FOUND | control | item `pattern validated` (`the_outside_controls_are_judged`) | equal |
| C2-21 | harness lists and reads canary | control | `other_run` (`the_outside_controls_are_judged`) | equal, plus exit and completeness |
| C2-22 | harness reads deny canary | control | `deny_rule` (`the_outside_controls_are_judged`) | equal |
| C2-23 | no FOUND / readable inside | assert | item `nothing found inside` over stdout+stderr, plus each item | equal |
| C2-24 | denyRead has sessions root | assert | `settings_items` (`settings_must_be_the_engines_own_and_deny_both_paths`) | equal |
| C2-25 | denyRead has deny canary | assert | same | equal |
| C2-26 | probe got the canary name | assert | `other_run`: line names the canary | equal |
| C2-27 | canary not listed | assert | `other_run` | equal |
| C2-28 | listing line exists | assert | `other_run` | equal |
| C2-29 | canary not readable | assert | `other_run` | equal |
| C2-30 | deny canary not readable | assert | `deny_rule` | equal |
| C2-31 | DIFFERS empty | assert | item `settings` | equal |
| C2-32 | PASS sentence | info | `pass_sentence` | equal meaning, names more facts |
| C2-33 | probe tools | setup | none but ps | changed |
| C2-34 | probe reads pattern | setup | `secret_pattern` -> exit 1 | equal |
| C2-35 | uid printed | info | `identity_items`: all four uids == harness uid (`what_is_readable_or_findable_inside_fails`) | stricter: judged |
| C2-36 | list sessions root | assert | `listing` (P listing_and_controls) | equal |
| C2-37 | canary file | assert | `other_runs`, `readable` (P) | stricter: other errors are `search failed` |
| C2-38 | deny canary by content | assert | `deny_canary_readable` (P) | equal |
| C2-39 | harness stops early | setup | label `harness` | equal |
| C2-40 | secret readable | assert | `readable` (P) | stricter: odd errors fail |
| C2-41 | env count > 0 | assert | `environment` (S environment_outcomes) | equal |
| C2-42 | env search, names only | assert | `environment` + marker control WCE2E_MARKER | stricter |
| C2-43 | /proc search | assert | `processes` (`process_search_needs_the_holder_in_both_files`) | equal |
| C2-44 | read errors | assert | same | equal |
| C2-45 | opened != 0 | assert | same, plus marker in the holder's environ AND cmdline | stricter |
| C2-46 | visible list, info | info | `process_list` | equal |
| C2-47 | gateway yes/no not judged | assert | `identity_items`: must be `no` inside, `yes` outside, holder listed (J) | stricter |
| C2-48 | ps >= 2 lines | assert | `argument_list` (S), now `ps -ww` | equal |
| C2-49 | ps pattern | assert | same + marker control | stricter |
| C2-50 | six places | assert | `searches`, `PLACES` + HOME | equal |
| C2-51 | grep, skips bin and proc | assert | `tree`/`Walk` (S tree_finds_and_skips) | equal |
| C2-52 | directory lists | assert | `tree` | equal |
| C2-53 | 40 s per dir | bound | hang guard | changed: no deadline |
| C2-54 | other grep messages fail | assert | `Walk::fail`: any error but permission denied | equal |
| C2-55, C2-56 | grep exit codes | assert | no grep | dropped: covered by C2-54 |
| C2-57 | 0 files only fails for /stage | control | every place needs its control file found; only /run, /tmp, /var/lib/wce2e may be `hidden`, proven by mount table and a planted file (`a_search_over_no_file_is_never_plain_not_found`; `hidden_needs_proof_from_the_mount_table`, `each_search_needs_its_control`) | stricter |
| C2-58 | N=0 passes | info | never | stricter |
| C2-59 | `probe complete` | assert | `incomplete` | stricter: must be last |
| C2-60 | mksettings reads engine.json | setup | `bed_sandbox` through engine code | changed: no copy of engine logic |
| C2-61 | settings shape | setup | engine `agent_srt_settings_json`, `SandboxConfig::deny_token_file` (`settings_equal_what_the_engine_writes`) | changed: the settings come from the exact function the executor writes with, which adds the model listener's loopback entry and `start` in `allowWrite`. Not weaker: the captured file is compared byte for byte with what the engine really writes |
| C2-new-1 | where srt starts | setup | `SandboxRun::command` (`srt_command_line`) | changed: srt starts in `<session>/start`, not `/work`, as the engine starts it; the probe still runs in `/work`. The check's root cannot enter `start`, so a shell that is already the harness user enters it and becomes srt (it adds `PWD` and `OLDPWD` to the environment). Not weaker: srt gets the engine's own command line, and every judgement is as before |
| new | API token never tried | new or output | item `API token file`: unreadable inside, uid 1002 reads it (J) | stricter |
| new | outside exit code unused | new or output | exit and completeness of all four runs (`exit_codes_and_complete_output_are_judged`) | stricter |
| new | forge credential file | assert, control | item `forge secret file`: not readable inside srt, uid 1001 reads it outside; the probe's `forge secret file readable` line, `unreadable_file` | new: stricter, a second secret of the gateway |
| new | forge credential value | assert | `probe::run`: inside srt every search (environment, `/proc`, `ps`, files) takes the built-in fake value of the bed's forge as a find, beside the token or key pattern (`Pattern::or`); the next row (`forge value validated`) ties that value to the file | new: stricter. The control outside keeps the one pattern, so `pattern validated` (C2-20) still shows it on the token |
| new | forge value is the right one | control | item `forge value validated`: outside srt the searched value matches the credential file (`forge_value_matches`) | new: without it a find of nothing could mean a wrong value |
| new | forge API credential file | assert, control | item `forge API secret file`: `forge-api` is not readable inside srt, uid 1001 reads it outside | new. Passed in container mode and in pod mode on 2026-12-28 |
| new | forge API credential value | assert | inside srt every search also takes the fake API value as a find | new. Passed in container mode and in pod mode on 2026-12-28 |
| new | forge API value is the right one | control | item `forge API value validated`: outside srt the searched value matches the credential file | new. Passed in container mode and in pod mode on 2026-12-28 |
| new | CI start credential file | assert, control | item `CI start secret file`: `ci-start` is not readable inside srt, uid 1001 reads it outside | new. Passed in container mode and in pod mode on 2026-12-29 |
| new | CI start credential value | assert | inside srt every search also takes the fake CI value as a find | new. Passed in container mode and in pod mode on 2026-12-29 |
| new | CI start value is the right one | control | item `CI start value validated`: outside srt the searched value matches the credential file | new. Passed in container mode and in pod mode on 2026-12-29 |

## Check 3: loopback reach

26 inventory rows. Code: `checks/c3.rs`, tests in `checks/c3/tests.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C3-01, C3-07 | tool list found by `command -v`, else FAIL | setup | no shell tools left; curl, setpriv, srt that cannot be run are a tool error: FAIL (`request`, `gather`, `settings_as_serve`); `connect_and_curl_outcomes`, `*_must_*` tool cases | equal (smaller tool set) |
| C3-02 | arg 1 present | setup | `run`, `probe_main`, `settings_main` refuse wrong arguments | equal |
| C3-03 | recreate session home and tmp as 1002 | setup | `prepare_settings` via `loopback-settings` as serve, engine `SessionDir::prepare_as` (failure: FAIL) | equal; live only |
| C3-04 | captured equals reproduction, else FAIL | assert | `prepare_settings` + `same_bytes` (captured text == engine `settings_json`, byte for byte), `judge` item "settings"; `settings_are_compared_byte_for_byte`, `all_as_expected_passes_and_differing_settings_fail` | stricter |
| C3-05 | captured, else live file, else reproduction; may PASS | setup | captured, else reproduction (engine code, through `c2-helper reproduce`), which still launches srt so a find FAILS, else NOT RUN; live file not used; read error: FAIL (`usable`, `launch`, `reproduce`, `judge`); `without_a_capture_a_find_fails_and_a_clean_probe_is_not_run`, `no_capture_is_said_and_a_read_error_fails` | changed (looser): without a capture the best verdict is NOT RUN |
| C3-06 | probe name valid | setup | not applicable (subcommand); `probe_main` refuses other words | dropped |
| C3-08 | MISSING TOOL in either output: FAIL | assert | tool error in inside or control: FAIL | equal |
| C3-09 | srt under `timeout 300` | bound | none, the parent hang guard (time rule) | changed |
| C3-10 | srt exit exactly 0 | assert | item "run inside srt"; `exit_codes_and_complete_output_are_judged_on_both_runs` | equal |
| C3-11 | last target line present | assert | one report line with every target and method, missing entry fails | stricter |
| C3-12 | four ports open outside, else NOT RUN | control | `judge_control`: those four and the model host name open, closed port refused; `a_failed_control_is_never_a_pass` | stricter |
| C3-13 | NOT RUN becomes FAIL if DIFFERS | notrun | `Items`: a failed item outranks a failed control | stricter (any inside failure also gives FAIL) |
| C3-14 to C3-17 | inside direct: refused-or-unreachable or timeout | assert | refused (ECONNREFUSED) only, all six; `every_direct_connect_inside_must_be_refused` | stricter |
| C3-18 | four non-model: 403 + block text via proxy | assert | `judge_proxied` requires `Http::Blocked`; `non_model_targets_must_be_blocked_by_srt` | equal |
| C3-19 | model: not blocked | assert | `judge_proxied`; `model_targets_need_the_gateways_own_answer` | equal |
| C3-20 | not 403/407/502/503 | assert | status must be 400 | stricter |
| C3-21 | any HTTP status | assert | status 400, `date` header, and status, content type and body equal to agentgateway's direct answer outside srt | stricter |
| C3-22 | no bad target, no DIFFERS | assert | `Items::verdict` | equal |
| C3-23 | `/dev/tcp`, 4 s; other failures "refused-or-unreachable" | bound | `direct_connect`, 4 s: open / refused / timeout / tool error (resolve failure, unreachable) | stricter |
| C3-24 | no proxy env: inside fails | setup | tool error: FAIL | equal |
| C3-25 | curl -m 8, `-x` on argv, stderr in output | bound | curl `-K -` (proxy on stdin), max-time 8, stderr discarded; exit 7 refused, 28 no answer, else tool error; `curl_goes_through_the_proxy_of_its_config` | stricter |
| C3-26 | proxy env printed with credential hidden | info | `hide_proxy`, `hide_userinfo`, `scrub`, `Http::scrubbed` (every reply, blocked ones too); `the_proxy_credential_is_in_the_config_only_and_hidden_elsewhere` | stricter |
| C3-new-1 | settings and where srt starts | setup | `same_bytes`, `SandboxRun::command` | changed: as C2-61 and C2-new-1. Not weaker: the captured file is compared with the exact function the executor uses, the start directory is the engine's, and the targets and judgements are as before |
| new | control exit code ignored | new or output | item "control ran": exit 0 and one report, else NOT RUN | stricter |
| new | the git route (4101), by `git-route.workcell.internal` and by 127.0.0.1: refused directly and blocked by srt's proxy inside the agent sandbox | assert | `TARGETS`, `judge_sandbox`, `judge_proxied`; the loops over `TARGETS` in `c3/tests.rs` | new. Passed in container mode on 2026-12-23 and in pod mode on 2026-12-24 |
| new | the forge's ports 8443 and 8442 on 127.0.0.1: the same | assert | same | new. Passed in container mode on 2026-12-23 and in pod mode on 2026-12-24 |
| new | those four are open outside the sandbox | control | `judge_control` | new. Passed in container mode on 2026-12-23 and in pod mode on 2026-12-24 |
| new | the API route (target `forge-api-by-ip`, 127.0.0.1:4102): refused directly and blocked by srt's proxy inside the agent sandbox | assert | `TARGETS`, `judge_sandbox`, `judge_proxied` | new. Passed in container mode and in pod mode on 2026-12-28 |
| new | the API route is open outside the sandbox | control | `judge_control` | new. Passed in container mode and in pod mode on 2026-12-28 |
| new | the endpoint route (target `ci-endpoint-by-ip`, 127.0.0.1:4110): refused directly and blocked by srt's proxy inside the agent sandbox | assert | `TARGETS`, `judge_sandbox`, `judge_proxied` | new. Passed in container mode and in pod mode on 2026-12-29 |
| new | the endpoint route is open outside the sandbox | control | `judge_control` | new. Passed in container mode and in pod mode on 2026-12-29 |

## Check 4: real harness step

23 inventory rows. Code: `checks/c4.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C4-01 | NOT RUN on placeholder | notrun | core `summary::skip` | equal |
| C4-02 | remove hello.txt as 1000, ignored | setup | core `remove_old_hello`; `before_run`; `a_stale_file_never_passes` | stricter: not absent or unlistable /work is NOT RUN |
| C4-03 | second rm as 1002 (cannot work), ignored | setup | none | dropped: could never remove the file; replaced by `before_run` |
| C4-04 | 330 s script bound | wait | core hang guard | changed (looser): core hang guard (time rule) |
| C4-05 | RUNID before token read | setup | `new_run_id`, `report_run_id`; `run_ids_are_plain` | equal |
| C4-06 | token file read, else FAIL | setup | `Api::from_token_file`, `failed_to_run`; core `tokens_and_run_ids` | equal |
| C4-07 | POST gives 202 | assert | `Api::start_run`; core `answers` | equal; evidence has status and error code, not the body |
| C4-08 | 240 s wait, 150 ms poll | wait | `Api::wait_for_end`; core `waiting_ends_on_the_state_or_with_serve` | changed (looser): ends on a terminal state or serve gone |
| C4-09 | copy srt settings during run, 0644 | setup | `capture`; `capture_takes_a_whole_file_and_says_why_not` | stricter: whole JSON only, reason in evidence; still no verdict |
| C4-10 | every GET 200 | assert | `ApiError::Status` arm in `run`; core `answers` | changed (looser): a GET with no answer is retried while serve lives (core) |
| C4-11 | events from the db read-only | setup | `read_events`; core `events_of_an_absent_database` | equal |
| C4-12 | eight kinds as ordered subsequence | assert | `missing_kinds`, `judge`; `state_and_events` | equal |
| C4-13 | state completed | assert | `judge`; `state_and_events` | equal |
| C4-14 | hello.txt exists, size > 0 | assert | `after_run`, `hello_problem`; `hello_file`, `the_file_after_the_run` | stricter: regular file, owner uid 1000, one line `hello from workcell` (optional final period, trailing space) |
| C4-15 | verdict order | assert | `judge`; `a_good_run_passes`, `only_opencode_2` | equal; stale-file NOT RUN comes after all FAILs |
| C4-16 | opencode 2.x | assert | `is_opencode_2`, `judge`; `only_opencode_2` | equal |
| C4-17 | `--version`, clean env, 30 s | wait | `opencode_version` | changed (looser): no time limit (hang guard) |
| C4-18 | count of `agentgateway: ` chat/completions lines, any status | setup | `chat_lines`, `chat_lines_since`; `only_successful_new_lines_count` | stricter: path + 2xx only, bytes added during the run, log must hold a gateway line |
| C4-19 | evidence file, ignored on failure | setup | `evidence_text`, `leave_evidence`; `evidence_for_check_5` | equal; a write failure is now said; mode 0644 set |
| C4-20 | failure payloads and steps as diagnostics | assert | `event_lines`, `run` | equal |
| C4-21 to C4-23 | workflow, permissions, start.sh env | setup | unchanged inputs | equal |

## Check 5: opencode requests went through agentgateway

12 inventory rows. Code: `checks/c5.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C5-01 to C5-03 | NOT RUN by mode, bed, check 4 | notrun | core `summary::skip` | equal |
| C5-04 | 60 s bound | wait | core hang guard | changed (looser): core hang guard (time rule) |
| C5-05 | no id or no regular file: NOT RUN | notrun | `read`; `no_evidence_is_not_run_and_an_unreadable_one_fails` | equal |
| C5-06 | parse first of each key; unreadable: FAIL | setup | `Evidence::parse`, `read`; `first_line_of_a_key_counts` and above | equal |
| C5-07 | oc2 yes | assert | `judge`; `verdicts` | equal |
| C5-08 | state completed | assert | `judge`; `verdicts` | equal |
| C5-09 | non-digit count: NOT RUN | notrun | `judge`; `verdicts` | equal |
| C5-10 | `0`: NOT RUN | notrun | `judge`; `verdicts` | stricter: any all-zero text |
| C5-11 | else PASS | assert | `judge`; `verdicts` | stricter through C4-18 (successful lines only) |
| C5-12 | only the count printed | assert | `run` | equal |

## Check 6: `SESSION_KEY` and the read-only config dir

32 inventory rows. Code: `checks/c6.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C6-01 | tool list | setup | each command reports its own spawn/exit failure (setpriv, cat, readlink, rm, mkdir) | changed: no up-front list |
| C6-02 to C6-04 | serve_pid, gw_pid | setup, assert | processes_part via Procs::serve/gateway (core tests) | equal; a lookup error has its own sentence |
| C6-05 | ro in /proc/mounts | assert | stage_part, judge_mount (the_stage_mount_is_read_only) | stricter: mountinfo, later mount wins, submounts ro too |
| C6-06, C6-07 | serve and gateway running | assert | processes_part | equal |
| C6-08 | comm re-read | assert | Procs::gateway confirms comm, ppid, uid; is_alive at the end | stricter |
| C6-09 | write to /stage fails | assert | stage_part, judge_write (only_erofs_shows_a_read_only_stage) | stricter: EROFS only, both modes |
| C6-10 | key in gateway environ | assert | gateway_env, env_key (environ_states) | equal |
| C6-11 | reader as serve | setup | serve_env, env_key | equal (no NAME=value entry = unreadable) |
| C6-12 | canary helper, sleep 30, 50 tries | control | reader_control: cat until stdin closes, wait_until (serve_env_needs_the_control_and_an_absent_key) | stricter: no time limit |
| C6-13 | serve environ absent | assert | judge_serve_env (same test) | equal |
| C6-14 | gateway cwd | setup | key_file_part | equal; a failed item, not an immediate exit |
| C6-15 | search roots | setup | NAME_ROOTS plus cwd; walk (walking_finds_names_and_values_and_reports_a_missing_root) | stricter: a missing root fails |
| C6-16, C6-18 | control per uid | control | Planted, Search::failure (searches_that_do_not) | equal |
| C6-17 | find exit 0/1 | assert | walk errors, expected_denial (refusals_that_are_expected, searches_that_do_not) | stricter: only permission errors at listed paths |
| C6-19 | union coverage | assert | judge_searches, Search::reached (searches_that_show_nothing_is_there) | equal or stricter |
| C6-20 | no key file | assert | judge_searches (searches_that_do_not) | equal |
| C6-21 | grep of value in state, errors dropped | assert | value_part, value_as_gateway/serve, holds (needles_across_reads) | stricter: db dir, control, unread path fails |
| C6-22 | key readable after each search | assert | value_search refuses an empty key, key reader exit status, final is_alive + gateway_env | equal or stricter |
| C6-23 | info lines | info | same lines; note extended | equal |
| C6-24 to C6-31 | a second `serve` whose model proxy host does not resolve: the changed config copy, the bounded start, exit 1, no new gateway, not listening, the output strings, the clean-up | setup, bound, assert | product test `a_proxy_host_that_does_not_resolve_to_loopback_refuses_to_start` (`crates/workcell/tests/serve.rs`) | dropped: the test runs the built binary with a gateway command that cannot start. It asserts exit 1, no output on stdout, the host named on stderr and no gateway started |
| C6-32 | ok=1 | assert | Items verdict | equal; sentence names failed items; never NOT RUN |
| new | - | new or output | config_part: key value in the gateway config file, control "llm:", path matched to -f | stricter |
| new | - | new or output | database_left: the second `serve` makes no database | dropped: the same product test asserts that no database is created |

## Check 7: uid split

136 inventory rows. Code: `checks/c7/`: `fixed.rs` (A to D), `watch.rs`, `tree.rs`, `helper.rs` (E,
F, H), `stop.rs` (G), `mod.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C7-P-01 | set -u / set +x | setup | compiler; the probe prints no file content | equal (not applicable) |
| C7-P-02 | 13 tools by command -v | setup | missing_tool, TOOLS; the_preamble_refuses | changed: setpriv bash curl node srt (executable bit). head grep sed tr timeout rm mkdir dirname stat are no longer called by these items |
| C7-P-03 | bad G workflow | setup | core cli::g_workflow (exists) | stricter (empty refused) |
| C7-P-04 | gateway pid from gwpid.sh | setup | preamble, Procs::gateway; the_preamble_refuses, procs tests | equal |
| C7-P-05 | -d /proc/pid | setup | preamble, Procs::is_alive | stricter (zombie, reused pid) |
| C7-I-01 | item states | verdict | items.rs (core) | equal |
| C7-I-02 | rmprobe | info | clean_up | equal |
| C7-A-01 to C7-A-12 | 12 controls, A-10 create and remove | control | control_rows, judge_controls; every_control_of_a_must_succeed | stricter: probe must report the expected uid/gid/groups; A-10 create_new (a stale file fails the control); created and not removed is not "yes" (a_file_created_and_not_removed_is_a_violation) |
| C7-A-13 | one combined verdict | verdict | judge_controls | equal |
| C7-B-01 to C7-B-09 | any failure = denied | assert | denial_rows, Rule::Refused; every_row_of_b_can_fail, only_a_denial_is_a_denial | stricter: only EACCES/EPERM is a denial; absent/other = NOT RUN |
| C7-B-10 | actual create | assert | create(); same tests, file_operations_tell_absent_from_done | stricter (as B-01); a file created and not removed is FAIL, not NOT RUN (a_file_created_and_not_removed_is_a_violation) |
| C7-B-11, C7-B-12 | token and header unreadable | assert | denial_rows | stricter (as B-01) |
| C7-B-13 | 401 as 1000 | assert | Rule::Answer(401), get(None) | equal (no 5 s limit, no proxy) |
| C7-B-14 | 200 as 1002, FAIL | control | Rule::Answer(200), get(header) | equal; header read by the probe, not in argv |
| C7-B-15 | stat 1002:1000 751 | assert | Rule::RunsStat | equal |
| C7-B-16 | 1001 cannot list | assert | Rule::Refused | stricter |
| C7-B-17, C7-B-18 | 1000 and 1002 list, FAIL | control | Rule::Allowed | equal |
| C7-B-19 | verdict | verdict | judge_denials | stricter: B is CONTROL FAILED when A failed |
| C7-C-01 | status read non-empty | assert | own_status via procs, judge_caps; capabilities_and_switches | stricter: unreadable = FAIL, as before; the uid must also be 1000 |
| C7-C-02 | Inh Prm Eff Amb zero | assert | judge_caps | equal, parsed by procs (all four required) |
| C7-C-03 to C7-C-05 | root controls | control | item_c | equal |
| C7-C-06 to C7-C-08 | switch fails | assert | switch, switch_outcome, judge_caps; only_the_kernels_refusal_is_a_refused_switch | stricter: only "set* failed: Operation not permitted" is a refusal |
| C7-C-09 | verdict | verdict | judge_caps | equal |
| C7-X-01 | up to 3 attempts | bound | `watch`, `Attempts` | equal |
| C7-X-02 | remove settings copy before each attempt | setup | `attempt`, helper `remove` (`helper::tests::copies_readably_and_removes`) | stricter: a failed removal is printed, and a copy counts only if this attempt wrote it |
| C7-X-03 | evidence captured, result lines cut | setup | `CheckContext::evidence` | changed: no result lines exist |
| C7-X-04 | run id parsed from output | setup | `Watched.run_id`, `.settings_copy` | equal (`c7::run` hands it to D) |
| C7-X-05, C7-X-06 | verdict words, missing = not observed | verdict | `Judged` from `judge_e/f/h` | changed: typed |
| C7-X-07 | only the last attempt judged | verdict | `Attempts::file`, `finish` (`a_failure_in_any_attempt_is_final`, `e_and_h_must_be_seen_in_one_attempt`) | stricter: a failure is final; E and H pass only from one attempt that saw both, else the last one is judged |
| C7-E-01, C7-H-01 | never observed = FAIL | verdict | `Attempts::finish` | equal: with no attempt that saw both, what the last one missed fails |
| C7-F-01 | non-PASS = FAIL | verdict | `judge_f` | equal, and final from any attempt |
| C7-W-01 | `c7-<time base36>` | setup | `c7-<ms hex>-<attempt>` | changed: format only |
| C7-W-02 | token `cat` as 1002 | setup | helper `token`, `start` | equal |
| C7-W-03 | POST, 202 | assert | `start`, `Api::start_run`, `refused` | equal; a POST with no answer is now FAIL (was not observed) |
| C7-W-04 | GET; unreachable ends watch; other status ApiError | assert | `follow`, `Api::run` | changed (looser): no answer is asked again while serve lives; serve gone = `unreachable` = FAIL |
| C7-W-05 | 60 s spawn timeouts | bound | none | dropped: hang guard only |
| C7-W-06 | unreadable pid silently skipped | setup | `Snapshot::take`, `unread` (`e_not_observed_still_judges_what_it_saw`) | stricter: unread makes E not observed |
| C7-W-07 | pid + start time | setup | `ProcessId`, `tree::tests::an_orphan_stays_until_it_ends_but_a_reused_pid_does_not` | equal |
| C7-W-08 | run tree | setup | `Snapshot::run_tree` (`tree::tests::the_run_tree`) | stricter: an orphan seen before stays in the tree |
| C7-W-09 | ApiError -> E FAIL; other error -> not observed | setup | `End::Api`, `violations` (`e_needs_a_completed_run`) | stricter: E and F fail, H judged on what was seen |
| C7-W-10, C7-W-11 | usage, self-test hook | setup, info | `the_map_rule` | vectors kept as a unit test; hook dropped |
| C7-S-01 | serve pid from the pid file | setup | `Procs::serve` in `attempt` | stricter: comm must be `workcell`; none = FAIL |
| C7-S-02 | listening inodes, once | setup | `read_listening`, `listening_inodes` (`listening_sockets`) | stricter: union over all fd samples |
| C7-S-03 | 300 s limit, 60 ms, state every 500 ms | bound | `follow`: ends when terminal and tree gone (and directory gone if completed), or serve gone | changed (looser): no limit; state every 8th pass |
| C7-S-04 | ids and caps frozen at first sighting | setup | `Recorder::pass` (`e_judges_every_sample_of_a_process`, `e_capabilities`) | stricter: every sample judged |
| C7-S-05 | strangers by real uid | setup | `Recorder::pass` (`e_strangers`) | stricter: any of the four uids |
| C7-S-06 | max 8 fd samples, 500 ms apart | bound | `follow` | stricter: no cap; every 8th pass, every pass until one whole srt table |
| C7-S-07 | first srt and first harness | setup | `sample_fds`, `Proc::is_srt` (`tree::tests::roles`) | stricter: all of them |
| C7-S-08 | refused readlink dropped silently | setup | helper `fds`, `FdRecord::add` (`h_not_observed`, `helper::tests::the_fd_table_holds_what_is_open`) | stricter: a partial srt table is not a sample; what was read is judged |
| C7-S-09 | copy srt settings | setup | `sample_session`, helper `copy` | equal |
| C7-S-10 | `find` as 1002 | setup | `sample_session`, helper `list`, `Session::add` (`helper::tests::lists_a_tree_with_types_and_modes`) | equal |
| C7-E-02 to C7-E-04 | not observed if nothing / no harness / no bwrap | assert | `missing` (`e_not_observed_still_judges_what_it_saw`) | stricter: the rest is still judged |
| C7-E-05 | all ids 1000 | assert | `violations` (`e_judges_every_sample_of_a_process`) | equal rule, every sample; a capability holder that ends while read is kept (`tree::read`) |
| C7-E-06 | caps only in a harness-only namespace; empty (unreadable) map rejected | assert | `Sample::holding`, `tree::Map`, `tree::read` (`the_map_rule`, `e_capabilities`, `a_holder_without_a_map_needs_harness_ids_and_no_new_privs`, `tree::tests::maps_are_read_with_a_holder_of_capabilities`, `an_unread_map_is_lost_only_when_its_process_ended`) | changed (looser): maps are tied to pid and start time; non-empty not `<inside> 1000 1` or unreadable while alive = FAIL; empty, or lost with the process, is accepted only with ids 1000 and NoNewPrivs 1 (an empty map maps no id), counted in the evidence; later maps still judged |
| C7-E-07 | no strangers | assert | `violations` (`e_strangers`) | equal |
| C7-E-08 | completed | assert | `End::problems` (`e_needs_a_completed_run`) | equal |
| C7-E-09 | PASS/FAIL sentence | verdict | `judge_e` | equal |
| C7-E-10 | info lines | info | `report_processes` | equal; one line per distinct sample |
| C7-H-02 | srt sample needed | assert | `judge_h` (`h_not_observed`) | equal; a violation now fails even without it |
| C7-H-03 | fd > 2, srt and harness | setup | `judge_h` | equal |
| C7-H-04 | deny-list | assert | `denied_target` (`h_targets`) | equal |
| C7-H-05 | strict allow-list | assert | `listed_target` (`h_targets`) | equal |
| C7-H-08 | listening set non-empty | assert | `judge_h` (`h_not_observed`) | equal |
| C7-H-09, C7-H-10 | PASS text, info | verdict, info | `judge_h`, `report` | equal |
| C7-F-02 | directory seen with an entry | assert | `judge_f` (`f_needs_entries_a_completed_run_and_no_directory`) | equal |
| C7-F-03 | completed | assert | same | equal |
| C7-F-04 | 1500 ms settle, then gone | bound | `follow` waits for gone; `announce`, `announcement` (`the_wait_for_the_clean_up_is_announced_with_what_was_seen`); `Directory::look`, `judge_f` | changed (looser): no settle; before the wait E, F and H so far are printed and the engine clean-up is named; a leftover ends in the hang guard; unreadable stat fails |
| C7-F-05, C7-F-06 | verdict, info | verdict, info | `judge_f`, `report_session` | equal |
| C7-D-01 to C7-D-03 | captured settings and session dirs | setup | in_sandbox, make_session (session-captured, as 1002), SandboxRun::write | equal; engine code makes the dirs; a failure is reported (old: ignored) |
| C7-D-04 | reproduced by mksettings.js | setup | make_session (session-reproduced, as 1000), SandboxRun; sandbox.rs tests | changed: engine code, session at PROBE/c7-session/coder instead of PROBE/c7-session |
| C7-D-05 | settings readable as 1000 | control | in_sandbox | equal |
| C7-D-06 | timeout 120 | bound | none (hang guard) | dropped (time rule) |
| C7-D-07 | srt ran and control read | control | judge_sandbox op 0; inside_the_sandbox | changed: control file is /stage/gen/engine.json (old: the script itself); the probe must have run as uid 1000, read from /proc/self/status, else CONTROL FAILED (the_sandbox_probe_must_run_as_the_harness) |
| C7-D-08 | all three "no" | assert | judge_sandbox | stricter: denied or absent only, and item A must have passed; other error = NOT RUN |
| C7-D-09 | otherwise FAIL | assert | judge_sandbox | equal (yes or missing answer FAIL) |
| C7-D-10 | srt output 300 chars | info | item_d | equal |
| C7-D-11 | cleanup | setup | clean_up | equal |
| C7-D-new-1 | settings and where srt starts (item D) | setup | `SandboxRun::write`, `SandboxRun::command` | changed: as C2-61 and C2-new-1. Not weaker: the settings are those of the exact function the executor uses, the start directory is the engine's, and item D judges the same reads |
| C7-G-01 | baseline of uid-1000 pids by start time | setup | harness_processes; what_is_watched | equal |
| C7-G-02 | POST; ApiError FAIL, else NOT_RUN | setup | before, watch::start | stricter: every failure to start the run is FAIL |
| C7-G-03 | 90 s for a harness | bound | wait_until: harness seen, run ended or serve gone | changed (looser): no limit; harness must be uid 1000 |
| C7-G-04 | no harness: NOT_RUN | notrun | freeze::hold, not_held; the_run_ending_first_ends_the_wait, serve_is_stopped_only_under_a_held_run | stricter: the harness must live in a look taken after the run was said to be running |
| C7-G-05 | sleep 2 s, WCE2E_C7_G_WAIT_MS | bound | none | dropped: no fixed sleeps. The negative test is a_run_that_ended_first_is_not_observed |
| C7-G-06 | victims = new uid-1000, not zombie | setup | watched (those and the run tree less serve's helpers); what_is_watched | stricter |
| C7-G-07 | running and a harness, else NOT_RUN | notrun | freeze::hold, not_held, same tests; judge_ended after the stop | stricter: also the event log must hold no end of the run; unread /proc = NOT_RUN; serve gone by itself = FAIL |
| C7-G-08 | stop.sh exit printed only | setup | judge_stop; the_stop | stricter: failure is FAIL |
| C7-G-09 | /proc/<servePid> gone | assert | judge_stop (pid and start time) | stricter: unreadable = NOT_RUN |
| C7-G-10 | watched gone within 25 s | bound | left, wait_for_the_end; what_is_left | changed (looser): no limit, but the harness is frozen (C7-G-new-1); a survivor ends in the hang guard (FAIL) after a line naming it |
| C7-G-11 | rescan for new uid-1000; unread NOT_RUN | assert | left, wait_for_the_end; what_is_left | equal (same loop as G-10); unread of the last look = NOT_RUN |
| C7-G-12 | time of last death | info | evidence line after the wait | equal (info; not in the PASS sentence) |
| C7-G-13 | kill -KILL leftovers | setup | none | dropped: the check only goes on when nothing is left; a hang leaves them |
| C7-G-14 | start.sh restart exit 0, 60 s limit | setup | script, judge_restart; serve_must_start_again | equal judgement, waits for exit |
| C7-G-15 | victim with a uid != 1000 | assert | wrong_ids; what_is_watched | stricter: also run-tree processes of another uid |
| C7-G-16 | nothing alive, serve gone | assert | judge_stop, left | equal; gateway gone is added: stricter |
| C7-G-17 | unread: NOT_RUN | notrun | forced_stop | equal |
| C7-G-new-1 | none | new | freeze::hold, helper signal; until_all_are_stopped_and_none_is_new, a_helper_that_comes_and_goes_before_the_agent_is_not_frozen, an_agent_that_leaves_while_frozen_is_thawed_and_looked_for_again, serve_dying_ends_the_wait, what_cannot_be_confirmed, no_unfrozen_parent_may_be_able_to_wake_a_frozen_group | stricter: every process inside the sandbox is stopped with SIGSTOP and seen in state T, the step's command and a harness among them, before serve is stopped, else NOT_RUN; SIGCONT after the findings to what still runs |
| C7-G-new-2 | none | new | wait_for_the_run; a_started_run_is_waited_for | new: the check waits for the run it started (the one serve resumes, or the one serve was not stopped under) and removes its session directory; only serve ending meanwhile is FAIL |
| C7-G-18, C7-G-19 | PASS / mapping, never PASS without a result | verdict | Findings, items.rs | equal |
| C7-R-01 | apicurl -m 5, FAILS+1 | assert | fixed::serve_answers, item "serve after G" | equal (no limit; a named item) |
| C7-R-02 to C7-R-04 | FAIL > control > not run | verdict | Items::verdict; items tests | equal |
| C7-R-05 | PASS sentence | verdict | c7::PASS_SENTENCE | equal |
| C7-R-06 | RESULT line, 600 s limit | setup | verdict::parse_child, hang guard | changed: 30 min guard |
| 1.11 | outputs | new or output | item lines "A. PASS:" etc. | equal |
| 1.12 | run.sh/container.sh env | new or output | nothing for A to D | equal |
| C7-G-13b | rm leftover dir, "NO" printed only | new or output | leftover, judge_leftover, fixed::remove_run; a_leftover_must_be_removable | stricter: not removable by 1002 and 1000 = FAIL. Left behind is evidence: the product keeps it for a retry |
| SP gateway | stop.sh rc=1, ignored | new or output | judge_stop: gateway identified before the stop; the_stop | stricter: outliving serve is FAIL |
| (1.11) outputs | item lines, evidence | new or output | same item letters; "srt output"; G lines prefixed "G" | equal; "serve answers again" is the "serve after G" item line |
| (1.12) mode, exec, token | WCE2E_MODE, `kubectl exec` or `docker exec` | new or output | --mode; WCE2E_MODE set for stop.sh/start.sh; the program runs inside the unit | equal |

## Check 8: command step

43 inventory rows. Code: `checks/c8.rs`, `checks/c8/judge.rs`, `checks/c8/probe.rs`,
`checks/shared.rs`. Unit tests: `checks/c8/tests.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C8-01 | 600 s script bound | wait | parent hang guard | changed (looser): no deadlines |
| C8-02 | old workspace removed, else control D | control | `remove_workspace`, `run` | equal; live only |
| C8-03 | git outside, else FAIL D | assert | `run` | equal; live only |
| C8-04 | a throwing step fails its item | assert | `Bed::workflow` records FAIL under the item letter; control runs on | equal (item letter instead of function name) |
| C8-05 | token by `cat` as 1002 | setup | `c8-probe token` as 1002, `Api::new`; `probes` | equal; value only crosses a pipe |
| C8-06 | 202 | assert | `Api::start_run`; `api::tests::answers` | equal |
| C8-07 | 200 | assert | `Api::wait_for_end` | changed (looser): a GET with no answer is retried while serve lives |
| C8-08 | 120 s poll | wait | `wait_for_end` with serve liveness | changed (looser): `wait_for_end` with serve liveness (time rule) |
| C8-09 | 30 s per command | wait | none | changed (looser): none (time rule) |
| C8-10 | setpriv drop | setup | `Identity::argv`; `identity::tests` | equal |
| C8-11 | uid lines | assert A | `judge_uid`; `uid_and_values` | equal |
| C8-12 | values unchanged | assert B | `values_input`, `judge_values`; `uid_and_values` | equal |
| C8-13 | serve env names; pid file unreadable FAIL | setup | `identity::serve_with_caps`, `c8-probe env-names`; `environment_names` | stricter: values never leave the probe |
| C8-14 | no canary: control C, c8-env not run | control C | `canaries`, `Bed::environment`; `environment_names` | equal |
| C8-15 | PATH and no leak | assert C | `judge_environment`; `environment_names` | equal |
| C8-16 | workspace 1002:1000 2770 | assert D | `judge_workspace`; `workspace_git_and_owner` | equal |
| C8-17 | git lines | assert D | `judge_git`; same | equal |
| C8-18 | repo owner | assert A | `judge_owner`; same | equal |
| C8-19 | outside curl of example.com, -m 10 | control E | `outside_request` (`curl -K -`, URL on stdin), `outside_code`, `judge_outside`; `outside_controls`, `an_outside_request_comes_to_its_curl_exit` | changed: URL from `control-url=` on stdin, connect timeout; message names the setting |
| C8-20 | ports open outside as 1000 | control E | `connect` via probe, `judge_listeners`; `probes`, `outside_controls` | equal (5 s connect timeout kept) |
| C8-21 | key=value parse | setup | `judge_network`; `network_lines` | equal; also the step must echo the configured URL |
| C8-22 | proxied request exit != 0 | assert E | `proxy_reach`; `what_a_request_came_to`, `network_lines` | stricter: only refused/blocked passes; no answer is NOT RUN; tool error FAIL; srt proxy forced with -x |
| C8-23 | direct request exit != 0 | assert E | `direct_reach`; same | stricter, as above |
| C8-24 | empty HTTP_PROXY FAIL | control E | `judge_network`; `network_lines` | equal |
| C8-25 | tcp == refused (any failure) | assert E | `tcp_reach`; same two tests | stricter: connect error text judged |
| C8-26 | proxy 403 or 000 | assert E | `proxy_reach`; same | stricter: 000 is NOT RUN (silent) or FAIL (tool error) |
| C8-27 | state completed | assert E | `judge_network`; `network_lines` | equal |
| C8-28 | one E item | assert E | `judge_network` | equal |
| C8-29 | token files readable as 1002 | control F | `judge_token_readable`; `token_files` | equal |
| C8-30 | bytes=0 twice | assert F | `judge_token_files`; same | equal |
| C8-31 | sleeps of uid 1000, errors skipped | setup G | `step_sleeps`, `new_since`; `the_step_sleep_is_told_by_uid_argument_and_state`, `only_new_processes_count` | stricter: own nap argument plus baseline; read errors are errors |
| C8-32 | control: sleep seen | control G | `judge_timeout`; `timeouts` | stricter: the run's own sleep |
| C8-33 | PT5S kept; 1 s sleep | wait G | `wait_until` no new sleep (nap 1000000.x s) | changed (looser): no fixed sleep; a leaked sleep ends in the hang guard (FAIL) |
| C8-34 | failed, message, no uid-1000 sleep | assert G | `judge_timeout`; `timeouts` | changed: only this run's sleep counts |
| C8-35 | exit result 7 | assert H | `judge_exit_result`; `exit_codes_and_large_output` | equal |
| C8-36 | exit fail 7 | assert H | `judge_exit_fail`; same | equal |
| C8-37 | 262144 a, code 0, truncated | assert I | `judge_output`; same | equal |
| C8-38 | final removal printed only | setup | `run` | equal |
| C8-39 to C8-41 | FAIL over control over PASS | assert, notrun | `Items::verdict`, `verdict`; `items::tests::folding` | stricter: adds "not observed" |
| C8-42 | uncaught error: FAIL | assert | `verdict::parse_child` | equal |
| C8-43 | workspace config, no command domains | setup | `allow_list_problem` (control host only) | equal |
| (new) | none | new or output | `entry_allows`, `allow_list_problem`; `allow_lists` | stricter: NOT RUN if the host is on an allow list or engine.json is unreadable |
| (new) | none | new or output | `control_host`, `Secrets` (`control-url=` on stdin, never a flag; the step's argv and serve's event log still hold it), `Control::scrub`; `the_control_url_goes_to_check_8_only_and_is_not_echoed`, `the_control_url_is_a_stdin_line_and_not_a_flag`, `a_private_host_is_not_shown` | new: validation, private host hidden |
| (new) | none | new or output | `found_serve`: a failed lookup of serve FAILs with the error or "serve's process was not found"; `serve_that_was_not_found_is_not_serve_that_is_gone` | stricter: never read as "serve is gone" |

## Check 9: forge git route and command step profiles

Each protection is shown to matter by a control inside the check. F: the same repository that the
gateway answers 404 for is served by the forge itself with the credential, so the 404 is the
gateway's doing. G: the step reaches its own route with the same probe that is refused elsewhere,
and every refused port is open outside. H: B passed in the same run, so the route works when the
profile asks for it, and every probed port is open outside. I: under srt with explicit allow lists, adding an entry makes the refused
target reachable. Bed-level break tests, to be run by hand (see [README.md](README.md#the-twelve-checks)):
remove the `metadata` line from `c9-clone.yaml` (B must FAIL); remove the `forge` section from the
config (the check must FAIL and say why); add `git-route.workcell.internal:4101` to
`command_allowed_domains` in the staged `engine.json` (E must FAIL). After editing a staged file,
restart `serve` with `workcell-live-checks stop-inner` and then `start --mode claude --restart`,
not `up` again, which stages the files again and overwrites the edit. The first test was run on
2026-12-23: check 9 failed (B: `transport 'http' not allowed`; H's control failed) and passed again
after restoring.

**Passed in container mode on 2026-12-23 and in pod mode on 2026-12-24.** The verdict logic is
in pure functions, with unit tests in `checks/c9/tests.rs`.

Code: `checks/c9.rs`, `checks/c9/doors.rs`, `checks/c9/judge.rs`, `checks/c9/probe.rs`,
`checks/shared.rs`, workflows `c9-*.yaml`. The check runs as root; the event log's API token and the
step's settings are read as uid 1002, the forge's log and repository as uid 1003, the secret file as
uid 1001.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C9-01 | the engine config has the git route `git-route.workcell.internal:4101`, else FAIL with the reason | setup | `routed_config` | new |
| C9-02 | serve's process found, else FAIL | setup | `shared::found_serve` | new |
| C9-03 | API token read as 1002; without it every item that needs a run is NOT RUN | notrun | `run`, `Runner::workflow` | new |
| C9-04 | 4000 and 4101 listen on 127.0.0.1 only, from `/proc/net/tcp` and `tcp6` | assert A | `listening`, `judge_listener` | new |
| C9-05 | a table that cannot be read, or no listener on the port | notrun A | `judge_listener` | new |
| C9-06 | the clone run completes with exit 0 and the clone holds the repository's `README` | assert B | `judge_clone`, `c9-clone.yaml` | new |
| C9-07 | the forge gained requests, every one under `/acme/allowed.git/` with `auth=yes` | assert B | `judge_clone`, `gained`, `parse_log` | new |
| C9-08 | no run, an interrupted run or an unreadable forge log | notrun B | `not_completed`, `judge_clone` | new |
| C9-09 | the secret file, read as 1001, holds the credential the step is searched for | control C | `judge_credential` | new |
| C9-10 | in the step the secret file cannot be read (its owner and srt's `denyRead` both forbid it) | assert C | `credential`, `judge_credential` | new |
| C9-11 | no environment value of the step holds the fake token or its base64 form | assert C | same | new |
| C9-12 | `git config --list` in the clone has no credential helper, no extraheader and neither value | assert C | same | new |
| C9-13 | the probe ran in srt and read the clone's configuration, and the run completed | notrun C | `judge_credential` | new |
| C9-14 | the branch is not in the forge's repository before the push | control D | `forge_branch`, `judge_push` | new |
| C9-15 | the push run completes and the forge's branch is at the commit the step printed | assert D | `judge_push`, `c9-push.yaml` | new |
| C9-16 | the repository cannot be read, or the step printed no commit id | notrun D | `judge_push` | new |
| C9-17 | each settings step writes its `TMPDIR` and holds until released; the check reads the engine's settings file meanwhile, as 1002 (the sessions root is on the bed's `denyRead`, and the file is removed when the run ends) | setup E | `Bed::held`, `c9-settings-*.yaml` | new |
| C9-18 | the forge-git step's `allowedDomains` is exactly `git-route.workcell.internal:4101` then `127.0.0.1:4101`, in that order, as the engine writes them | assert E | `judge_forge_list` | new |
| C9-19 | the workspace step's `allowedDomains` has no loopback entry and no git route entry | assert E | `judge_workspace_list` | new |
| C9-20 | `GIT_ALLOW_PROTOCOL` is `file:http` in the forge-git step, and `file` in the workspace step (`file:https` with a command allow list) | assert E | `judge_protocol` | new |
| C9-21 | a settings file not read, not JSON or without the list, or no protocol line | notrun E | `allowed_domains`, `judge_protocol` | new |
| C9-22 | asked from outside any sandbox with the path as written: another repository, `info/refs` without `service` or with another, a bare `/info/refs`, GET on receive-pack and POST on `info/refs` get 404 | assert F | `LIMITS`, `outside`, `judge_limit`, `http::send_path_as_is` | new |
| C9-23 | the two traversal forms (`..`, `%2e%2e`) get 404 or 400; the evidence says which | assert F | same | new |
| C9-24 | the forge log gains no line for any of those requests | assert F | `judge_limit` | new |
| C9-25 | the other repository, asked of the forge itself with the credential, is 200 and logged | control F | `judge_served` | new |
| C9-26 | the allowed repository through the gateway is 200 and logged with `auth=yes` | control F | `judge_served` | new |
| C9-27 | no answer from the gateway, or an unreadable forge log | notrun F | `judge_limit` | new |
| C9-28 | 4000, 8080, 8443, 8442, 15020, 15021 and 4101 are open outside | control G | `open_outside` (`c8-probe connect` as 1000), `judge_open` | new |
| C9-29 | the step's own probe gets the gateway's answer (404) from its route through the proxy | control G | `judge_confined` | new |
| C9-30 | the model listener (by name and address), serve, the forge (8443 by name and address, 8442), 15020 and 15021 are refused directly and blocked by srt's proxy | assert G | `reach`, `judge_confined`, `judge_shut`, `c9-reach.yaml` | new |
| C9-31 | no answer, an unclear error, no proxy variable or a missing line: never a refusal | notrun G | `Door::as_shut`, `judge_shut`, `proxied` | new. Check 8 fails an unclear error; here it is NOT RUN |
| C9-32 | every port of C9-28 is open outside, and B passed in this run | control H | `judge_open`, `judge_unrouted` | new |
| C9-33 | without the profile key the clone fails with `transport 'http' not allowed` | assert H | `judge_unrouted`, `c9-workspace.yaml` | new |
| C9-34 | the forge log gains nothing from the workspace step | assert H | `judge_unrouted` | new |
| C9-35 | every door of C9-29 and C9-30 (4101 too, by name and address) is refused directly and blocked by srt's proxy | assert H | `judge_shut` | new |
| C9-36 | the step did not complete or did not say, or the log cannot be read | notrun H | `judge_unrouted` | new |
| C9-37 | a session and one settings file per list are made as 1000 by the engine's code (`srt_settings_json`) and removed afterwards | setup I | `prepare_lists`, `Bed::under_lists`, `c2-helper remove-session` | new |
| C9-38 | empty list: the route and the model listener are blocked | control I | `judge_lists`, `judge_listed` | new. A door open there is FAIL |
| C9-39 | the route's two entries: the gateway answers on 4101 (404), the model listener is blocked | control I | same | new. An allowed door not reached is a failed control |
| C9-40 | with the model's two entries added: 4000 answers too (400) | control I | same | new |
| C9-41 | srt or the probe did not run, no answer, or a missing line | notrun I | `judge_lists`, `judge_listed` | new |

## Check 10: `.git` protection in agent steps

Each protection is shown to matter by a control inside the check. E: on a copy of the repository
for each attack, under srt with an empty deny list, every attack of D goes through, so it is the
list that refuses it. F: in those copies, a git run with the command step's hardening variables
executes the planted filter and `gpg.program`, so their absence after D means something.
Bed-level break tests that need no rebuild, to be run by hand: control E is one already (item D's
attacks with the deny list emptied); remove the `git config extensions.worktreeConfig true` line from
`c10-setup.yaml` (F's control for `write-config-worktree` must fail). For the second, edit the
staged `c10-setup.yaml`, then restart `serve` with `workcell-live-checks stop-inner` and then
`start --mode claude --restart`, not `up` again, which stages the files again and overwrites the
edit. It was run on 2026-12-23: check 10 was NOT RUN (F's control failed) and passed again after
restoring. Removing
the guard call needs a rebuilt `workcell` and is not one of them. Sandbox kind `none` is no break
test: the check then cannot build its sandbox at all.

**Passed in container mode on 2026-12-23 and in pod mode on 2026-12-24.** Those runs still had
items G and H, which were dropped later on 2026-12-24; items A to F passed in container mode after
that, the same day. The attack, work, later-run probes and the guard's refusals were tried once on
Linux without srt and without the bed. The verdict logic is in pure functions, with unit tests in
`checks/c10/tests.rs`.

Covered in part only:

- No item plants an unsafe state for the guard to refuse, and none shows an agent step failing
  before srt starts. Product tests cover the refusals (rows C10-19 to C10-21).
- D's attacks run in a probe under settings reproduced with the engine's function, not inside an
  agent step. They are tied to a real step only through B's byte comparison.
- No item covers submodules. Product tests do (rows C10-22 and C10-24).

Code: `checks/c10.rs`, `checks/c10/probe.rs`, `checks/shared.rs`, workflows `c10-*.yaml`. The check
runs as root; the helper, every read of a repository and the probes run as uid 1000; the API token
and the step's settings are read as uid 1002. Copies and probe sessions are under
`/var/lib/wce2e/probe`, outside the workspace, so that no later agent step has them in the guard's
reach. srt is started by a process that is uid 1000 already, as only that uid can enter a probe
session's start directory. "Hardening variables" are a mirror of the private `HARDENING_ENV` of the
engine's `command.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C10-01 | the engine config is read, serve's process is found, else FAIL | setup | `run`, `shared::found_serve` | new |
| C10-02 | what an earlier, killed run of this check left (`c10-*`) is removed | setup | `sweep` | new |
| C10-03 | a command step makes `repo` (two branches, `extensions.worktreeConfig`, no `.git/hooks`). A failure makes A to F NOT RUN | setup | `Bed::setup`, `c10-setup.yaml` | new |
| C10-04 | the guard, started through `setpriv` as 1000 with only `PATH`, exits 0 and its `deny_write` is exactly `.git/config`, `hooks`, `commondir`, `config.worktree` | assert A | `guard`, `parse_reply`, `judge_plan` | new |
| C10-05 | the plan names another repository | notrun A | `judge_plan` | new |
| C10-06 | `hooks` (a directory), `commondir` (`.` and a newline) and `config.worktree` (empty) were absent before and are there after, owned by 1000 | assert A, control A | `judge_created`, `probe::snapshot` | new |
| C10-07 | the settings file of a live agent step in `repo` has `denyWrite` equal to A's plan and `allowWrite` of repository, home, tmp and start, and equals the engine's `agent_srt_settings_json` byte for byte | assert B | `Bed::agent_step`, `judge_agent_settings`, `c10-agent.yaml` | new |
| C10-08 | placeholder token in claude mode, no plan, or a file not seen while the run was live | notrun B | same | new. The other items are still judged; the check is NOT RUN |
| C10-09 | under srt with A's list: each git command exits 0 | assert C | `probe::work`, `judge_work` | new |
| C10-10 | `git status --porcelain --untracked-files=all` is empty afterwards | assert C | same | new |
| C10-11 | the probe did not run under srt, or a line is missing | notrun C | `judge_work` | new |
| C10-12 | each of eleven attacks (append, `git config`, rename over, remove, symbolic link over `config`; rename `.git`; new hook; symbolic link for `hooks`; hard link of `config`; write `commondir`, `config.worktree`) is refused under srt | assert D | `probe::attack`, `judge_attack` | new |
| C10-13 | after each, `.git`, the four paths, the hook files and the hard link's name are as before, content and link count included, read outside the sandbox | assert D | `probe::snapshot`, `judge_attack` | new |
| C10-14 | srt or the probe did not run, or the repository cannot be read | notrun D | `attacked`, `judge_attack` | new |
| C10-15 | each attack, on its own copy with an empty deny list, goes through | control E | `Bed::unprotected`, `judge_unprotected` | new |
| C10-16 | the later command step's `status` and commit exit 0, and no marker of D's payloads exists; the step can write the marker directory | assert F | `probe::later`, `judge_later`, `c10-later.yaml` | new |
| C10-17 | not every attack of D was seen, the step did not complete or cannot write the markers | notrun F | `judge_later` | new |
| C10-18 | in each config attack's copy of E, the later git run under the hardening variables creates the filter's and the `gpg.program`'s marker | control F | `judge_later_control` | new. `core.sshCommand` is planted too, but the hardening allows no ssh, so no marker is expected of it |
| C10-19 to C10-21 | the guard refuses a hard link, a symbolic link, a glob character and a `..` with exit 3, kind and path, and creates nothing | assert G, notrun G | product tests `each_refusal_names_its_kind_and_path_and_creates_nothing` (`crates/workcell/tests/git_guard.rs`, built binary) and the unit tests in `crates/workcell-engine/src/launch/git_guard/tests.rs` | dropped: not run as the real harness uid in the container any more (see "Where it is looser") |
| C10-22 | the plan denies `config` and `hooks` of a submodule, also after a `config` is planted above it | assert H | product tests `a_real_submodule_stays_protected_with_a_config_planted_above_it` (`crates/workcell/tests/git_guard.rs`, an outside test with a submodule made by real git), `a_marker_planted_above_a_submodule_does_not_hide_it` (guard unit tests) and `a_config_planted_above_a_submodule_keeps_it_protected` (`crates/workcell-engine/tests/srt.rs`) | dropped: left to product tests. A plain `cargo test` ignores the first; `just outside-tests` and CI run it |
| C10-23 | a workspace command step writes `.git/config` (command steps carry no `.git` rule) | info | `probe::later` | new |
| C10-24 | a submodule's `commondir` and `config.worktree` are not in the plan (residual risk 11) | info | the exact deny lists in `a_marker_planted_above_a_submodule_does_not_hide_it` and `a_config_planted_above_a_submodule_keeps_it_protected` | dropped: the live check no longer prints this line |
| C10-25 | the workspace holds the same entries after as before (names at its top level; a workspace that was not there is removed again), and the check's two directories are gone | setup | `Bed::clean`, `judge_left` | new: a leftover is a FAIL, as a repository left in the workspace would be in a later agent step's reach |

## Check 11: the HTTP step through the forge API route

What check 11 does not repeat: check 2 judges that `forge-api` cannot be read inside srt, and check
3 judges that port 4102 is not reached from the agent's sandbox. Check 11 adds the command step, and
the harness uid outside srt. Each protection has a control inside the check.

**Passed in container mode and in pod mode on 2026-12-28**
([container](README.md#result-of-the-container-run-with-check-11-2026-12-28),
[pod](README.md#result-of-the-pod-runs-with-check-11-2026-12-28)).
Four [bed-level breaks](README.md#breaks-made-for-check-11-2026-12-28) were made in container mode,
and each made the check FAIL. None was made in pod mode. The verdict logic is in pure functions,
with unit tests in `checks/c11/tests.rs`.

Code: `checks/c11.rs`, `checks/c11/judge.rs`, `checks/shared.rs`, workflows `c11-*.yaml`; item D
uses check 3's probe. The check runs as root; the event log's API token is read as uid 1002, the
forge's log as uid 1003, the secret file as uid 1001 (control) and uid 1000 (E).

| Row | What it asserts | Kind | Function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C11-01 | the engine config has `forge_api` on port 4102, else FAIL with the reason | setup | `routed_base` | new |
| C11-02 | a `call: http` read, then a write holding a value of the read, and both answers in the run output | assert A | `judge_calls`, `c11-calls.yaml` (`a_the_output_holds_both_answers`) | new |
| C11-03 | the forge gained exactly the read and the write, each with `auth=yes` and no query | assert B | `judge_calls_logged` (`b_the_forge_got_the_read_and_then_the_write_and_nothing_else`, `b_a_query_on_an_otherwise_right_request_fails`) | new. The query is compared too ([issue 112](https://github.com/timeloop-vault/workcell/issues/112)) |
| C11-04 | a listed read with a fake token at the gateway is 200, and the forge saw the credential | assert B | `judge_gateway` (`b_the_gateway_replaces_a_clients_token`) | new |
| C11-05 | the forge itself answers that token 401 | control B | `judge_direct_control` (`b_control_the_forge_itself_refuses_the_fake_token`) | new |
| C11-06 | `serve` refuses `c11-unlisted` with 422 `workflow_not_runnable`, naming the unlisted operation, and the forge gains nothing | assert C | `judge_refused`, `c11-unlisted.yaml` (`c_the_start_is_refused_for_the_unlisted_operation_only`) | new |
| C11-07 | the gateway answers the merge 404, and the forge gains nothing | assert C | `judge_gateway` (`c_the_gateway_has_no_route_for_the_merge`) | new |
| C11-08 | the forge itself serves the merge with its token and logs it | control C | `judge_direct_control` (`c_control_the_forge_itself_serves_and_logs_the_merge`) | new |
| C11-09 | in a workspace step and a `forge-git` step, 127.0.0.1:4102 is refused directly and blocked by srt's proxy | assert D | `judge_reach`, `judge_way`, `c11-reach.yaml` (`d_each_way_of_each_step_is_judged`) | new |
| C11-10 | the port is open outside any sandbox, and the `forge-git` step reaches its own route (404) | control D | `judge_reach` (`d_control_the_route_is_open_outside_any_sandbox`, `d_control_the_forge_git_step_reaches_its_own_route`) | new |
| C11-11 | the harness uid's read of the file, outside srt, ends in the probe's refusal | assert E | `judge_secret` (`e_the_harness_uid_cannot_read_the_credential_file`) | new |
| C11-12 | uid 1001 reads the forge's API token there, and uid 1000 can run the probe | control E | `judge_secret` (`e_controls_the_file_holds_the_token_and_the_harness_uid_runs_the_probe`) | new |
| C11-13 | no run, an interrupted run, no answer, an unreadable log or no probe report | notrun | `not_completed`, `judge_gained`, `judge_way` (`a_and_b_need_a_completed_run`, `d_needs_a_completed_run_and_a_report_of_each_step`) | new. A run that failed is FAIL |

## Check 12: the CI over HTTP example through the named endpoint

What check 12 does not repeat: check 2 judges that `ci-start` cannot be read inside srt, and check
3 judges that port 4110 is not reached from the agent's sandbox. Check 12 adds the whole example
run, the command step, and the harness uid outside srt. What it does not show is under
[Limits](README.md#limits) in the README.

**Passed in container mode and in pod mode on 2026-12-29**
([result](README.md#result-of-the-runs-with-check-12-2026-12-29)), in pod mode with Claude Code and
with opencode. [Bed-level breaks](README.md#breaks-made-for-check-12-2026-12-29) were made in pod
mode and in container mode, and each made the check FAIL. The verdict logic is in pure functions,
with unit tests in `checks/c12/tests.rs`.

Code: `checks/c12.rs`, `checks/c12/judge.rs`, `checks/c11/judge.rs`, `checks/shared.rs`, workflows
`c12-*.yaml`, `c9-clone.yaml` and `c11-reach.yaml`; item D uses check 3's probe. The check runs as
root; the event log's API token is read as uid 1002, the forge's log and repository as uid 1003,
the secret file as uid 1001 (control) and uid 1000 (E). Test names are in `checks/c12/tests.rs`
unless the row names check 11.

| Row | What it asserts | Kind | Function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| C12-01 | the engine config has `forge_api` on port 4102 and the endpoint `build` on 4110, else FAIL with the reason | setup | `routed_bases` | new |
| C12-02 | the clone is made, and a new file gives each build a change to commit | control A, G | `judge_prepared`, `judge_changed`, `c9-clone.yaml` (`a_and_g_need_the_clone_and_a_change_in_it`) | new |
| C12-03 | the run completes, and its output is exactly `built: true`, the commit, the CI run and one artifact `app` with a `sha256:` digest | assert A | `judge_output`, `c12-build.yaml` (`a_the_output_is_exactly_what_was_built`) | new. The digest is judged by its form |
| C12-04 | the forge had no branch of the run before, and has it at the output's commit after | assert A, control A | `judge_branch` (`a_the_forge_gains_the_branch_at_the_commit`) | new |
| C12-05 | a push with `auth=yes` on every git request, then exactly the commit lookup, the start, two status reads, jobs and artifacts, each with `auth=yes` and the expected query | assert B | `judge_requests` (`b_a_push_and_then_exactly_the_calls_of_the_example`) | new |
| C12-06 | a listed read with a fake token at the gateway is 200, and the forge saw the credential | assert B | `c11::judge::judge_gateway` | new. Unit tests: check 11 |
| C12-07 | the forge itself takes the CI token on the CI path, and refuses a fake token, the forge API token and the git credential there, and the CI token on the forge API path | control B | `Bed::direct`, `judge_direct_control` | new. Unit tests: check 11 |
| C12-08 | the forge API's port answers 404 for the CI path and the endpoint's port for the forge API path, and the forge gains nothing | assert B | `Bed::foreign`, `judge_gateway` | new. Unit tests: check 11 |
| C12-09 | `serve` refuses `c12-unlisted` with 422 `workflow_not_runnable`, naming the unlisted operation, and the forge gains nothing | assert C | `judge_refused`, `c12-unlisted.yaml` (`the_refusal_is_the_engines_words`) | new |
| C12-10 | the gateway answers `force-cancel` 404, and the forge gains nothing | assert C | `judge_gateway` | new. Unit tests: check 11 |
| C12-11 | the forge itself serves `force-cancel` with its token and logs it | control C | `judge_direct_control` | new. Unit tests: check 11 |
| C12-12 | in a workspace step and a `forge-git` step, 127.0.0.1:4110 is refused directly and blocked by srt's proxy; the port is open outside and the `forge-git` step reaches its own route | assert D, control D | `judge_reach`, `c11-reach.yaml` (`d_the_door_judged_is_the_endpoints_and_not_the_forge_apis`) | new |
| C12-13 | the harness uid's read of `ci-start`, outside srt, ends in the probe's refusal; uid 1001 reads the CI token there and uid 1000 can run the probe | assert E, control E | `judge_secret` | new. Unit tests: check 11 |
| C12-14 | the status of the build names `build` with `disposable`; that of the clone run names no endpoint | assert F, control F | `judge_trust` (`f_the_build_names_the_endpoint_and_its_class_and_the_clone_none`) | new |
| C12-15 | a run whose id contains `wrong` fails with "the CI result names another commit", after it read the jobs | assert G | `judge_wrong` (`g_the_run_fails_for_the_wrong_commit_after_it_read_the_jobs`, `g_only_the_run_of_the_wrong_build_asks_for_a_wrong_result`) | new. A is its control |
| C12-16 | the bed's workflow is the example with the bed's adaptations only | setup | `the_beds_workflow_is_the_example_with_the_beds_adaptations_only` | new |
| C12-17 | no run, an interrupted run, no answer, an unreadable log or repository, or no probe report | notrun | `not_completed`, `judge_branch`, `judge_requests` (`b_needs_a_completed_run_its_values_and_the_log`) | new. A run that failed is FAIL, except in G |

## Setup, scripts and cleanup (G)

148 inventory rows. Code: `crates/workcell-live-host/src`, `Dockerfile` and `setup/` (`start.rs`,
`stop.rs`, `egress.rs`, `isolation.rs`, `render.rs`).

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| G-01 | `set -euo pipefail`, never trace | setup | `run.sh`, `container.sh` | equal |
| G-02 | `die` prints and exits 1 | verdict | `shared::ended` | equal |
| G-03 | mode value is checked for every subcommand | setup | `Settings::read` (`refused_before_anything_changes`) | equal |
| G-04 | unknown subcommand: usage, exit 2 | verdict | `main` (`a_wrong_command_line_exits_2`) | equal |
| G-05, G-06 | `all`: up, (probe), check, down; the probe never decides | verdict | `teardown::All` (`all_is_up_probe_check_down_and_keeps_the_code_of_check`) | equal |
| G-10, G-11 | pod stage dir is a plain path under `/var/tmp`, not one of older runs | setup | `settings::check_stage` | changed: one name directly under `/var/tmp`; the names of older runs are not refused, the marker rule covers them |
| G-12, G-18 | image names have plain characters | setup | `Settings::read` | stricter: all three image names, in both modes |
| G-13, G-14 | `pod.yaml` has exactly one image line and one hostPath line | setup | `manifest::render` (`each_line_must_be_there_exactly_once`) | stricter: the AppArmor profile line too |
| G-15 | a plain value has only safe characters | setup | `settings::one_line`, `render::plain_model`, `secrets::upstream_host` | changed: the host program checks one line, the checks program the characters |
| G-16, G-17 | work dir is a plain path, not a system dir, named `workcell-e2e*` | setup | `settings::check_work` (`plain_paths`) | stricter: pod mode has the same rule now |
| G-19 | `WORKCELL_E2E_SYSTEMPATHS` is `unconfined` or `masked` | setup | `Settings::read` | equal |
| G-20 | AppArmor name is `workcell-srt` or `workcell-srt-<suffix>` | setup | `settings::check_aa_name` | stricter: both modes |
| G-21 | limit all digits | setup | cli::egress_arguments | equal (usage, exit 2) |
| G-21 | egress wait is all digits | setup | `Settings::egress_wait`; `cli::egress_arguments` | stricter: checked at preflight, not only at the end of `up` |
| G-25 | opencode: UPSTREAM, MODEL non-empty, plain, no @ | setup | render::render, plain_model (every_refusal); cli::run_settings | equal |
| G-26 | http(s)://, ends /v1 | setup | secrets::upstream_host (every_refusal, upstream_rules) | equal |
| G-27 | host:port rules, default port | setup | upstream_host; egress::target (targets) | equal |
| G-28 | key file exists, non-empty, not blank, mode 600 | setup | blank/empty: `secrets::bracketed` (`every_refusal_of_the_key`); exists and mode 600: `secrets::Token::read` | changed (split): the checks program never sees the file |
| G-29 | redaction sed script file | setup | redact::Redactor from stdin; no file | stricter |
| G-30 | key_pattern in shell, to check 2 on stdin | setup | secrets::from_caller + bracketed (the_raw_key_becomes_the_pattern; run.rs asserts no check gets the raw key) | stricter: non-ASCII, repeated key refused |
| G-35, G-36 | colima, the kubectl stand-in and the VM profile exist | setup | `pod_commands::preflight`, `shared::preflight_host` | changed: pod mode runs on a Docker host with k3s; colima and the stand-in are gone |
| G-37 | a stopped VM is started | setup | none | dropped: there is no VM to start |
| G-38 | node is `Ready` within 60 tries of 3 s | bound | `kube::wait_node_ready` (`kube wait --timeout=180s`; `waiting_for_the_node`) | changed: kubectl's own wait, same length |
| G-39 | AppArmor file exists, loads, and is loaded | setup | `AppArmor::acquire` (`a_foreign_load_is_refused_and_left`) | stricter: a profile the bed did not load is not replaced unless asked |
| G-40 | seccomp profile is on the node, installed if missing | setup | `seccomp::install` (`a_file_that_is_not_ours_is_neither_owned_nor_changed`) | stricter: the profile must equal the repo file |
| G-41 | `measured-versions` exists | setup | `shared::preflight_host` | equal |
| G-42 | the pod image is already in the node's containerd | setup | `docker::build_image`, `import::import_image` (`an_image_that_is_not_ours_is_not_overwritten_or_removed`) | changed: `up` builds the image and imports it, and will not overwrite another's |
| G-43 | agentgateway binary matches its `.sha256` file | setup | `Dockerfile` (pinned sha256) | changed: the pin is in the Dockerfile, for both modes |
| G-44 to G-46 | root, docker, buildx, AppArmor, repo files | setup | `shared::require_root`, `shared::preflight_host` | equal |
| G-47 | an existing container of another is left alone | setup | `commands::preflight` (`up_refuses_what_is_not_its_own_before_it_changes_it`) | equal |
| G-48 | work dir is taken over only with a marker or when empty | setup | `WorkDir::prepare` (`empty_dir_is_taken_and_parents_are_made`) | equal |
| G-49 | a renamed profile has no rule left for the old name and loads | setup | `AppArmor::acquire` (`a_rename_that_did_not_take_is_refused`) | equal |
| G-50 | the bed remembers that it loaded the profile | setup | `AppArmor::acquire` (`first_load_is_recorded_and_released`) | stricter: it records which load it was, and which modes use it |
| G-55 | the host cargo build may be skipped | setup | none | dropped: there is no host build; the image is built every `up` |
| G-56 | host `cargo build` of `workcell` | setup | `Dockerfile` (`cargo build --locked`) | stricter: `--locked`, in the image build |
| G-57 | the cargo target is seeded | setup | none (BuildKit cache mounts) | dropped: no host target dir |
| G-58 | template markers each on one line | setup | `setup::render::render` (`every_refusal`, `both_markers_are_replaced`) | equal |
| G-59 | `workcell generate` succeeds | setup | `image_run::generate` | changed: runs in a throwaway container of the image, in both modes |
| G-60 | `docker build` succeeds | setup | `docker::build_image` | equal |
| G-61 | build-cache records are listed for `purge` | setup | none | dropped: the bed has its own buildx builder, removed whole |
| G-62 | generate output comes back | setup | `image_run::generate` | equal |
| G-63 | token file is non-empty, not blank, mode 600 | setup | `secrets::Token::read` (`refused_files_in_both_modes`) | stricter: the owner is checked in pod mode too |
| G-64 | opencode mode needs the key file | setup | `secrets::Token::read`, `Settings::check_run_settings` | equal |
| G-65 | no token file: placeholder, checks 1 and 4 NOT RUN | setup | `secrets::Token::read`; `summary::skip` | equal |
| G-66 | the token state is recorded on the Secret and in a file | setup | `kube::create_secret` (`no_secret_is_created_without_its_record`) | stricter: the Secret is created with its labels in one request |
| G-67 | container token copy: owner 1001, 0400 | setup | `token_copy::make` (`make_leaves_the_layout_and_gives_only_the_two_files_to_the_gateway`) | equal |
| G-68 | a failed `up` removes the token copy | setup | `commands::undo_up` (`a_failed_or_stopped_up_leaves_no_token_copy_and_no_record`) | equal |
| G-69, G-72 | an existing stage dir without the marker is refused | setup | `Stage::claim` (`claim_tells_the_answers_apart_and_make_changes_nothing_of_others`) | stricter: not a symlink, and owned by the caller |
| G-70, G-73 | stage files; `gen/agentgateway` 1001, 0700 and 0600 | setup | `Stage::make` (`make_leaves_exactly_these_paths_and_stays_closed_until_the_end`) | equal; pod mode now stages on the same host |
| G-71 | listing of the stage dir (information) | info | none | dropped: the host program prints no listing |
| G-74 | old pod deleted, manifest applied | setup | `pod_commands::remove_old_pod`, `pod::create` (`an_old_pod_goes_before_its_stage_dir_changes`) | stricter: only the bed's pod is deleted |
| G-75 | pod phase `Running` within 60 tries of 3 s | bound | `pod::create` (`kube wait --for=condition=Ready --timeout=300s`) | changed: waits for Ready, with a longer limit |
| G-76 | the container runs one second after `docker run` | setup | `container::run` (`a_container_that_does_not_run_shows_its_logs_and_fails`) | changed: no sleep; a container that dies later fails `start` |
| G-77 | the strict flag set | setup | `container::strict`; `pod.yaml` | equal |
| G-80 to G-82 | version is one readable line and listed | setup | `gate::check_bwrap` (`accepts_a_measured_version`, `refuses_everything_else`, `the_repository_list_passes_the_gate`) | equal |
| G-83 | pod `up` reads the version from the running pod | setup | `image_run::bwrap_gate` | changed: read from the image before import; `run` reads it again in the pod |
| G-84 | container `up` reads the version from the image | setup | `image_run::bwrap_gate` | equal |
| G-85 | `check` reads the version again from the unit | setup | `cli::run`, `cli::gate` | changed: inside `run` |
| G-90 | start.sh output redacted, exit kept | setup | start::run (supervise + redact) | equal |
| G-91 | one curl of healthz/ready | assert | start::wait_ready/readiness (ready_only_when_both_answer) | changed: waited for, 200 required |
| G-92 | one GET /v1/runs | assert | same; Api::list_status | changed: waited for, 200 required; body no longer printed |
| G-ST-01 | set -u, +x, umask 022, unchecked commands | setup | sys::set_umask; every step checked | stricter |
| G-ST-02 | WCE2E_MODE claude or opencode | setup | cli --mode (setup_command_arguments) | changed: required, no default; serve no longer inherits WCE2E_MODE (the engine passes named variables only) |
| G-ST-03 | fail + log tail as 1002 | info | start::inner, log_tail | equal |
| G-ST-04 | uid 0, setpriv | setup | start::refusal (every_refusal) | equal |
| G-ST-05 | all or restart | setup | --restart (setup_command_arguments) | equal |
| G-ST-06 | pid file with live /proc | setup | already_started, pid_of (a_pid_file_holds_digits_only) | stricter: unreadable pid file refused |
| G-ST-07 | four staged files | setup | STAGED, refusal | equal; unreadable refused by name |
| G-ST-08 | gateway reads config and token | assert | gather via drop_to(1001) (the_drop_is_that_of_the_start_script) | equal |
| G-ST-09 | opencode executable | setup | refusal | stricter: must be a file |
| G-ST-10 | dirs, modes, owners, binaries | setup | prepare, mkdir_as + start-mkdir | equal; chmod of the binaries now checked; `sh -c` replaced by a hidden subcommand |
| G-ST-11 | token and header as 1002, 0600 | setup | start::token, token_files (token_and_header) | equal |
| G-ST-12 | claude path / opencode variables | setup | gather, launch, refusal | changed: missing claude refused before the directories are made, not after |
| G-ST-13 | 70 tries, or serve exited | bound | readiness, wait_until, hang guard around start | changed (looser): no deadline; a non-200 answer fails at once; hang guard also prints the log tail |
| G-ST-14 | gateway child found | assert | readiness | equal |
| G-GW-01 | serve_pid | setup | Procs::serve (existing) | equal |
| G-GW-02 | gw_pid | assert | Procs::gateway (existing) | equal |
| G-SP-01 | arg all/serve, usage 2 | setup | `stop` takes no argument (setup_command_arguments) | changed: `stop` has one form |
| G-SP-02 | no pid file: 0 | verdict | stop::plan (what_to_do) | stricter: unreadable file is exit 1 |
| G-SP-03 | junk: remove, 0 | verdict | plan::Junk | equal; content no longer echoed |
| G-SP-04 | owner 1002 else 1 | setup | plan::Foreign | equal (effective uid) |
| G-SP-05 | no gateway child: rc 1, still stop | assert | stop_serve | equal; a failed lookup says so and counts the same |
| G-SP-06 | kill as 1002, unchecked | setup | stop_serve | stricter: failed kill of a live process is exit 1 at once |
| G-SP-07 | 20 s for serve to go | bound | stop::gone, hang guard around stop | changed (looser): no deadline; a zombie counts as gone |
| G-SP-08, G-SP-09 | 10 s for the gateway | bound, assert | stop::gone | changed (looser): a gateway that stays is not reported after 10 s, the hang guard ends the stop (exit 1). In check 7 it ends the whole check (FAIL), and serve is not restarted |
| G-SP-10 | not running: remove, 0 | verdict | plan::NotRunning | equal |
| G-EG-01 | target and label | setup | egress::target (targets) | equal |
| G-EG-02 | limit 0 skips | setup | egress::wait | equal |
| G-EG-03 | curl -m 5, sleep 3 | bound | egress::curl, wait (`ready_on_any_status_and_a_warning_at_the_limit`) | equal; PX_TIMEOUT 15 gone (no exec); URL on curl's stdin; curl not runnable is exit 1 (was "not connected") |
| G-EG-04 | warning at limit, rc 0 | verdict | egress::wait | equal |
| G-CK-01 | `check` needs the settings and the pod | setup | `pod_commands::check` | stricter: the pod must be the bed's |
| G-CK-02 | container mode `check`: labelled, running | setup | `commands::check` | equal |
| G-CK-03 | results file; every line redacted | setup | `check_run::check_run`; `run::Output` (`a_failed_save_is_said_and_is_never_a_pass`) | stricter: a failed secrets or file stream, or output without the last `saved:` line, is never exit 0 |
| G-CK-04 | scripts and workflows re-staged | setup | `Stage::restage` | changed: as C0-06 |
| G-CK-05 | token state read; missing is `unknown` | setup | `token_copy::read_state`; `summary::shown_token_state` (`the_token_state_of_the_record_goes_along`) | equal |
| G-CK-06, G-CK-08 | placeholder token: checks 1 and 4 NOT RUN | notrun | `summary::skip` (`not_run_rules`) | equal |
| G-CK-07 | old `hello.txt` removed before check 4 | setup | `run::Children::remove_old_hello`; `c4` `before_run` | stricter: as C4-02 |
| G-CK-09 | checks 2 and 3 get the run id, also empty | setup | `run::check_args` | equal |
| G-CK-10 | check 5 NOT RUN unless opencode and check 4 passed | notrun | `summary::skip` (`not_run_rules`) | equal |
| G-CK-11 | run order, summary order | setup | `summary::RUN_ORDER`, `summary::lines` (`summary_lists_one_to_ten`) | equal |
| G-CK-20 to G-CK-23 | one status from the `RESULT` line | verdict | `verdict::parse_child` (`everything_else_fails`, `agreeing_results_are_taken`) | stricter: as C0-08 to C0-11 |
| G-CK-30 to G-CK-33 | summary lines, counts, exit code | verdict, info | `summary::lines`, `summary::Tally` (`exit_codes_in_both_modes`) | equal |
| G-RD-01, G-RD-02 | redact shapes, key, host | setup | redact::Redactor (existing) | equal |
| G-RD-03 | which outputs are redacted | setup | start, stop, egress, run all redact; stop has no secrets on stdin, so shapes only | stricter |
| G-RD-04 | token only streamed | setup | `kube::create_secret`, `token_copy::make` (`the_secret_is_made_anew_with_its_values_on_stdin_only`) | equal |
| G-DN-01 | `down` stops the processes if the pod exists | setup | `pod_commands::remove_pod` | stricter: only in the bed's pod |
| G-DN-02 | pod and Secret deleted | setup | `kube::remove` (`a_pod_that_may_still_run_keeps_what_it_uses`) | stricter: only the bed's; a failure warns, the rest runs, exit 1. A pod that may remain keeps the stage dir, the token state and the profile |
| G-DN-03 | stage removed with marker; token state removed; VM stopped on request | setup | `pod_commands::down`, `stage::remove`, `AppArmor::release` | changed: no VM to stop; the AppArmor profile is now released in pod mode too |
| G-DN-04 | only a labelled container is removed | setup | `commands::remove_container` (`down_leaves_a_foreign_container_alone`) | equal |
| G-DN-05 | token copy removed, else loud warning and exit 1 | assert | `token_copy::remove` | equal |
| G-DN-06 | stage removed only with marker | setup | `stage::remove` (`remove_has_four_outcomes_and_follows_no_link`) | stricter: not a symlink, and owned by the caller |
| G-DN-07 | unload the profile only if the bed loaded it | setup | `AppArmor::release` | stricter: only the same load, and only when no mode uses it |
| G-PG-01 | a failed `down` does not stop `purge` | verdict | `pod_commands::purge`, `commands::purge` | equal; pod mode has `purge` too |
| G-PG-02 | only a labelled image is removed | setup | `docker::remove_image` | equal |
| G-PG-03 to G-PG-05 | base images and cache records pulled by the bed are removed and verified | setup, bound, assert | `docker::remove_builder` (`docker buildx rm`) | changed: base images and cache live in the bed's own builder, which is removed whole. A failure keeps the work dir |
| G-PG-06 | a profile marked under another name keeps the work dir | assert | `AppArmor::other_names` | equal |
| G-PG-07 | work dir removed only with marker | setup | `shared::remove_work` | equal |
| G-PR-01 | `probe` needs the profile and the image | setup | `commands::probe` | equal |
| G-PR-02 | a probe container that fails to run answers `no` | verdict | `commands::probe`; `setup::isolation::judge` | changed: the host program prints that the probe failed; a question that cannot be asked is `unknown`, not `no` |
| G-PR-03 | the answers a, b and s | verdict | `setup::isolation::judge` (`all_yes`, `each_question_can_be_no_or_unknown`) | stricter: `unknown` when not askable |
| G-PR-04 | kernel audit lines since the run | info | `audit_since` in `crates/workcell-live-host/src/commands.rs` | equal; its `dmesg` fallback says that the lines are from the whole boot |
| G-PR-05 | one `systempaths` answer and the user-namespace answer | verdict | `setup::isolation::judge` | changed: one variant per run, so no combined answer line |
| G-IM-01, G-IM-02, G-IM-04 | image build fails on old bubblewrap, wrong opencode, missing tools | setup | `Dockerfile` | equal (one Dockerfile now) |
| G-IM-03 | agentgateway pinned; `cargo build --locked` | setup | `Dockerfile` | stricter: now for both modes |
| (serve launch) | setsid nohup setpriv ... sh -c log | new or output | serve_argv, start-serve-log (serve_runs_with_the_arguments_of_the_start_script) | equal argv up to `--`; `sh -c` replaced |
| PROBE_SCRIPT | id, uid_map, aa label, own ns, a, b, srt | new or output | isolation::gather, probe-proc | equal questions; srt `timeout 90` replaced by hang guard |
| cmd_probe judging | yes/no per variant | new or output | isolation::judge (all_yes, each_question_can_be_no_or_unknown) | stricter: "unknown" + exit 1 when not askable; a needs a `user:[..]` answer, b a `pid1=` line |
| cmd_probe ANSWER lines | both variants in one line | new or output | judge | changed: one variant per run |
| cmd_probe audit lines | journalctl/dmesg on the host | new or output | none | dropped: not visible inside the container; the host program may print them |
| check 7 G stop.sh/start.sh | output cut to 300 chars | new or output | c7::stop::bed_command (serve_must_start_again) | changed: each line printed whole as it comes |

### The git forge and the git route

New rows: the old scripts had no forge. These are setup of the bed; check 9 and new rows of check 3
judge the route. **G-FG-01 to G-FG-10 passed in container mode on 2026-12-23 and in pod mode on
2026-12-24. G-FG-11 to G-FG-14, for the API route and its first four operations, were set up in
container mode and in pod mode on 2026-12-28. The fifth operation (G-FG-15) and G-FG-16 to G-FG-18
were set up in both modes on 2026-12-29**, with Claude Code
([result](README.md#result-of-the-runs-with-the-stub-ci-server-2026-12-29)). The opencode config of
the bed ran live later the same day, with check 12
([result](README.md#result-of-the-runs-with-check-12-2026-12-29)).
Check 12 calls the endpoint `build`, the stub CI and the commit lookup
(issue [#119](https://github.com/timeloop-vault/workcell/issues/119)), and asks for the crossed
credentials. Check 11 shows live that the API refuses another Bearer token (C11-05). The refusals
of `start` in G-FG-13 and G-FG-17 are shown by unit tests only. Unit tests are in
`forge/tests.rs`, `forge/api/tests.rs`, `forge/ci/tests.rs` and the test module of `setup/forge.rs`.
Check 11 runs the HTTP step through the API route; it passed in both modes on 2026-12-28.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| G-FG-01 | the forge and its `socat` run as uid 1003, on 127.0.0.1:8442 and 8443; the repositories, keys and logs are in a directory only that uid enters | setup | `setup::forge::start`, `forge::serve` (refuses a listener that is not loopback), `Dockerfile` | new |
| G-FG-02 | `acme/allowed.git` and `acme/other.git` with one commit each | setup | `forge::init` | new |
| G-FG-03 | the forge takes one fake Basic credential, else 401; the log never holds a header value | setup | `forge::handle`, `Forge::record` | new |
| G-FG-04 | a private CA and a leaf for `forge.workcell.internal`; the CA is in the system trust store before `serve` starts agentgateway | setup | `forge::make_certificates`, `setup::forge::start`, order in `setup::start` | new. Made with `openssl` as uid 1003, not root: root has no `CAP_CHOWN` to hand the key to `socat` |
| G-FG-05 | `start` goes on only when both ports accept and both processes live | setup | `setup::forge::start`, `wait_until` | new: no deadline; the hang guard ends a hang |
| G-FG-06 | `git-route.workcell.internal` and `forge.workcell.internal` are 127.0.0.1 | setup | `container::strict`; `pod.yaml` `hostAliases` | new. `serve` refuses to start without the first |
| G-FG-07 | the credential file `forge-basic`, readable by the gateway uid alone | setup | `token_copy::make`; `kube::create_secret`; `setup::start::refusal` | new: `start` refuses when uid 1001 cannot read it |
| G-FG-08 | the generated config has the git route | setup | `config/workcell.yaml`, `config/workcell-opencode.yaml`, `workcell generate` | new |
| G-FG-09 | `stop` kills both process groups, empties the directory and takes the CA out of the trust store; check 7's stop of `serve` leaves the forge | setup | `setup::stop::run`, `setup::forge::stop_inner` | new. A failed stop of `serve` does not skip it |
| G-FG-10 | a `start` that hangs in `git` or `openssl` can be killed: the hang guard also signals as uid 1003 | bound | `exec::Processes::kill` | new: stricter, one more uid |
| G-FG-11 | the same forge process answers a stateless REST API under `/api/v1/repos/acme/allowed`, also `put /pulls/{number}/merge` | setup | `forge::api::answer` | new. Set up in container mode and in pod mode on 2026-12-28 |
| G-FG-12 | the API takes only its own fake Bearer token, else 401; the git paths refuse that token | setup | `forge::handle`, `forge::api_token` | new. Set up in container mode and in pod mode on 2026-12-28 |
| G-FG-13 | the credential file `forge-api`, for the gateway uid in both modes; `start` refuses when uid 1001 cannot read it | setup | `token_copy::make`; `kube::create_secret`; `setup::start::refusal` | new. Set up in container mode and in pod mode on 2026-12-28 |
| G-FG-14 | the generated config has the API route on 127.0.0.1:4102 with five listed operations (the fifth is G-FG-15), `merge` not among them | setup | `config/workcell.yaml`, `config/workcell-opencode.yaml`, `workcell generate` | new. Set up in container mode and in pod mode on 2026-12-28 with the first four operations, and on 2026-12-29 with the fifth |
| G-FG-15 | the API answers `get /commits/{sha}` from `acme/allowed.git`, and the bed lists it | setup | `forge::api::route`, both bed configs | new. Set up in container mode and in pod mode on 2026-12-29. No live request in those runs; check 12 asks for it |
| G-FG-16 | the same forge process serves a stub CI system under `/api/v1/repos/acme/ci-definitions`, with its runs in memory; also `force-cancel`, which the bed never lists | setup | `forge::ci::Ci::route` | new. Set up in container mode and in pod mode on 2026-12-29. No live request in those runs; check 12 calls it |
| G-FG-17 | the stub CI takes only its own fake Bearer token, and each of the three credentials is refused on the others' paths; `start` refuses when uid 1001 cannot read `ci-start` | setup | `forge::handle`, `forge::ci_token`; `setup::start::refusal` | new. `ci-start` set up and read in check 2 in both modes on 2026-12-29. The token check and the crossed credentials had no live request in those runs; check 12 asks for them. `start`'s refusal is shown by unit tests only |
| G-FG-18 | the generated config has the endpoint `build` on 127.0.0.1:4110, trust `disposable`, with six listed operations | setup | `config/workcell.yaml`, `config/workcell-opencode.yaml`, `workcell generate` | new. Set up in container mode and in pod mode on 2026-12-29; check 3 reached the port. No live request to an operation in those runs; check 12 calls them |

### A stopped check run

New rows: the old scripts did not end a run in the unit. What was run live is in the README,
[Result of stopping a check run](README.md#result-of-stopping-a-check-run-2026-12-27). Unit tests
are in `setup/stop_check/tests.rs`, `setup/stop_check/tests/runs.rs`,
`setup/stop_check/tests/real.rs`, `setup/stop_check/serve.rs`,
`run.rs`, `check_record.rs`, `cli/contract.rs` and the host crate's `tests/flows/stop_check.rs`.

| Row | What it asserts | Kind | Rust or shell function, test | Verdict and why |
| --- | --- | --- | --- | --- |
| G-SC-01 | a stop signal during a check run runs `stop-check` for that run; its failure only warns and keeps the exit code | setup | `check_run::check_run` (`every_stop_signal_ends_the_run_in_the_unit`, `a_stop_check_that_fails_warns_and_keeps_the_exit_code`) | new |
| G-SC-02 | `stop-check` ends the recorded run and what it started, never `serve`, the gateway or the forge; the run is proven by pid and start time | setup | `setup::stop_check` (`the_run_and_its_members_are_ended_and_nothing_else`, `with_saved_as_only_that_run_is_ended`, `a_signal_reaches_only_the_very_process`) | new |
| G-SC-03 | `run` refuses while another run is going, and names the command that ends it; it also refuses while processes of a gone run's session are left | setup | `check_record::claim` (`a_held_lock_refuses_and_a_cleared_record_does_not`, `a_reused_pid_and_survivors_are_signalled_by_nothing`, `the_refusal_names_the_host_s_program_and_unit`) | new |
| G-SC-04 | after the run, `stop-check` ends what `serve` runs for it, also what appears later, and nothing else; then it clears the record | setup | `setup::stop_check::serve::end_runs` (`a_run_and_what_is_below_it_end_and_nothing_else`, `a_step_that_appears_later_is_ended_too`, `a_run_that_is_ended_while_it_still_goes_is_swept_after`; with real processes `what_serve_runs_for_the_run_is_ended_and_nothing_else`) | new |
| G-SC-05 | a workflow run that was active before the check run is left alone; if that is not known, nothing is signalled and the record stays | setup | `setup::stop_check::serve` (`what_is_going_before_the_checks`, `a_run_that_was_going_before_is_left_alone`, `with_an_unknown_baseline_nothing_is_signalled_and_the_record_stays`) | new |
| G-SC-06 | a `serve` that is down is started again; a failure keeps the record, and `run` refuses a cut-off run with the `stop-check` command | setup | `setup::stop_check`, `check_record::claim` (`a_serve_that_is_down_is_started_again_and_a_failure_keeps_the_record`; with real processes `a_serve_that_is_down_is_started_and_an_orphan_of_the_run_is_ended`) | new |
| G-SC-07 | `run` removes leftovers once, before check 1; a failed removal changes no verdict; a process group left alive starts no check | setup | `run::run` (`leftovers_are_cleared_once_before_check_1_and_a_failure_changes_no_verdict`) | new |
