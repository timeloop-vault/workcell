use super::*;

// No test here has a time limit of its own. Each waits for the event itself (an exit, the end
// of a pipe, a line of output); a hang is stopped by the CI job timeout. So the helpers in the
// scripts sleep for a day: in a test run only a signal ends them, and one that a broken product
// fails to kill still ends by itself.

/// A grace period that never ends a test's child: only the event under test can end the wait.
const NEVER: Duration = Duration::from_hours(24);

#[cfg(unix)]
#[test]
fn group_signal_command_has_the_exact_argv() {
    let user = HarnessUser {
        uid: 4242,
        gid: 4343,
    };
    for signal in ["TERM", "KILL"] {
        let (program, args) = group_signal_command(user, signal, 777);
        assert_eq!(program, "setpriv");
        let want: Vec<String> = [
            "--reuid",
            "4242",
            "--regid",
            "4343",
            "--clear-groups",
            "--inh-caps=-all",
            "--ambient-caps=-all",
            "--",
            "kill",
            &format!("-{signal}"),
            "--",
            "-777",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(args, want);
    }
}

#[cfg(unix)]
#[test]
fn waitid_results_map_to_leader_states() {
    use rustix::io::Errno;
    assert_eq!(leader_state(Ok(false)), LeaderState::Running);
    assert_eq!(leader_state(Ok(true)), LeaderState::ExitedUnreaped);
    assert_eq!(leader_state(Err(Errno::CHILD)), LeaderState::Gone);
    assert_eq!(leader_state(Err(Errno::INVAL)), LeaderState::Gone);
}

#[tokio::test]
async fn the_stderr_tail_of_an_abnormal_exit_is_kept() {
    #[cfg(windows)]
    let (command, args) = ("cmd", ["/C", "echo marker 1>&2 & exit 3"]);
    #[cfg(unix)]
    let (command, args) = ("sh", ["-c", "echo marker >&2; exit 3"]);
    let args = args.map(str::to_owned);
    let vars = crate::launch::env::SESSION_BASE_ENV
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
        .collect();
    let env = ChildEnv {
        vars,
        base: Vec::new(),
    };
    let cwd = std::env::temp_dir();
    let spawned = spawn(command, &args, &env, &cwd, None).expect("the shell starts");
    let Spawned {
        mut process,
        stdin,
        stdout,
    } = spawned;
    // Only the shell's own exit and the end of its stderr can end the waits.
    process.set_exit_grace(NEVER);
    #[cfg(unix)]
    process.set_kill_grace(NEVER);
    process.set_drain_wait(NEVER);
    drop(stdin);
    drop(stdout);
    let exit = process.finish().await;
    assert!(exit.abnormal.is_some(), "{exit:?}");
    assert!(exit.stderr_tail.contains("marker"), "{exit:?}");
}

#[cfg(unix)]
fn unix_env() -> ChildEnv {
    let vars = crate::launch::env::SESSION_BASE_ENV
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
        .collect();
    ChildEnv {
        vars,
        base: Vec::new(),
    }
}

/// Start `sh -c script` and read the helper pid it prints on its first line.
#[cfg(unix)]
async fn spawn_script(script: &str) -> (HarnessProcess, ChildStdin, ChildStdout, i32) {
    spawn_script_as(script, None).await
}

/// [`spawn_script`] with a `harness_user`, so signals go through `setpriv` (the script itself
/// runs as the test's own uid: the drop is not applied to it).
#[cfg(unix)]
async fn spawn_script_as(
    script: &str,
    user: Option<HarnessUser>,
) -> (HarnessProcess, ChildStdin, ChildStdout, i32) {
    let args = ["-c".to_owned(), script.to_owned()];
    let cwd = std::env::temp_dir();
    let Spawned {
        process,
        stdin,
        mut stdout,
    } = spawn("sh", &args, &unix_env(), &cwd, user).expect("the shell starts");
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    // A script that ends without printing closes the pipe, and the parse below fails.
    while stdout.read(&mut byte).await.expect("stdout reads") == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    let pid = String::from_utf8_lossy(&line)
        .trim()
        .parse()
        .expect("a pid");
    (process, stdin, stdout, pid)
}

/// What the script wrote after its first line, up to the end of its stdout.
#[cfg(unix)]
async fn rest_of(stdout: &mut ChildStdout) -> String {
    let mut rest = String::new();
    stdout
        .read_to_string(&mut rest)
        .await
        .expect("stdout reads");
    rest
}

/// Whether the process still runs. A zombie that nobody reaped counts as gone.
#[cfg(unix)]
fn is_alive(pid: i32) -> bool {
    let signalled = StdCommand::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    let zombie =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat.contains(") Z"));
    signalled && !zombie
}

/// Wait until the process is gone. No deadline: a process that survives hangs the test.
#[cfg(unix)]
async fn wait_gone(pid: i32) {
    while is_alive(pid) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_child_that_exits_on_sigterm_is_ended_by_the_terminate_step() {
    let script = "trap 'echo term; exit 0' TERM; sleep 86400 & echo $!; wait";
    let (mut process, stdin, mut stdout, helper) = spawn_script(script).await;
    // No KILL can follow before the leader has exited.
    process.set_term_grace(NEVER);
    process.set_kill_grace(NEVER);
    drop(stdin);
    let exit = process.finish().await;
    assert!(exit.abnormal.is_none(), "{exit:?}");
    assert_eq!(
        rest_of(&mut stdout).await,
        "term\n",
        "SIGTERM did not end it"
    );
    wait_gone(helper).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_child_that_ignores_sigterm_is_killed_after_the_term_grace() {
    let script = "trap '' TERM; sleep 86400 & echo $!; wait";
    let (mut process, stdin, _stdout, helper) = spawn_script(script).await;
    // The wait after SIGKILL must see the exit, however long that takes.
    process.set_kill_grace(NEVER);
    drop(stdin);
    let started = std::time::Instant::now();
    let exit = process.finish().await;
    assert!(exit.abnormal.is_none(), "{exit:?}");
    assert!(exit.stuck.is_none(), "{exit:?}");
    assert!(started.elapsed() >= EXIT_GRACE + TERM_GRACE, "{exit:?}");
    wait_gone(helper).await;
}

// The tests below put a stub `setpriv` first on PATH. PATH is process-wide and cannot be
// changed without `unsafe` (edition 2024), and the other tests run in threads of this
// process. So each "outer" test re-runs this test binary, filtered to one "inner" test, as a
// child process with PATH set through `Command::env`. An inner test does nothing unless
// `WC_STUB_DIR` is set, so a plain `cargo test` run passes it trivially.

#[cfg(unix)]
const STUB_DIR_ENV: &str = "WC_STUB_DIR";
#[cfg(unix)]
const STUB_USER: HarnessUser = HarnessUser {
    uid: 4242,
    gid: 4343,
};

// The stubs are committed executables, one `setpriv` per directory under
// `tests/fixtures/stub-setpriv`. A test must not write an executable and then run it: a child
// that another test thread forks meanwhile holds the file open for writing, and the exec fails
// with "text file busy". Each stub records its arguments (one line per call) in `argv.log` in
// `WC_STUB_DIR`.

/// Runs what follows `--` as the test's own uid.
#[cfg(unix)]
const STUB_PASS: &str = "pass";
/// Fails without doing anything.
#[cfg(unix)]
const STUB_FAIL: &str = "fail";
/// Exits 0 without sending anything: "delivered" to the engine, but the harness does not die.
#[cfg(unix)]
const STUB_NOOP: &str = "noop";

/// Re-run the inner test `name` in a child of this binary with a stub `setpriv` first on PATH.
#[cfg(unix)]
fn run_inner_with_stub(name: &str, stub: &str) {
    let dir = std::env::temp_dir().join(format!(
        "workcell-stub-{}-{}",
        std::process::id(),
        name.replace("::", "-")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("stub dir");
    let stub_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/stub-setpriv")
        .join(stub);
    let path = format!(
        "{}:{}",
        stub_path.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = StdCommand::new(std::env::current_exe().expect("test binary path"))
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env("PATH", path)
        .env(STUB_DIR_ENV, &dir)
        .output()
        .expect("the test binary re-runs");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "inner test {name} failed\n{stdout}\n{stderr}"
    );
}

/// Sends SIGKILL to a pid when dropped.
#[cfg(unix)]
struct KillOnDrop(i32);

#[cfg(unix)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = StdCommand::new("kill")
            .args(["-KILL", &self.0.to_string()])
            .status();
    }
}

#[cfg(unix)]
fn stub_dir() -> Option<std::path::PathBuf> {
    std::env::var_os(STUB_DIR_ENV).map(std::path::PathBuf::from)
}

#[cfg(unix)]
fn stub_calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("argv.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
fn expected_call(signal: &str, pgid: i32) -> String {
    let (program, args) = group_signal_command(STUB_USER, signal, pgid);
    assert_eq!(program, "setpriv");
    args.join(" ")
}

#[cfg(unix)]
#[test]
fn stopping_a_harness_with_a_user_signals_term_then_kill_through_setpriv() {
    run_inner_with_stub(
        "launch::process::tests::inner_term_then_kill_through_the_stub",
        STUB_PASS,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn inner_term_then_kill_through_the_stub() {
    let Some(dir) = stub_dir() else { return };
    let script = "trap '' TERM; sleep 86400 & echo $!; wait";
    let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
    let leader = i32::try_from(process.child.id()).expect("a pid");
    process.set_kill_grace(NEVER);
    drop(stdin);
    let exit = process.finish().await;
    let calls = stub_calls(&dir);
    let leader_alive = is_alive(leader);
    assert!(exit.abnormal.is_none() && exit.stuck.is_none(), "{exit:?}");
    assert_eq!(
        calls,
        [expected_call("TERM", leader), expected_call("KILL", leader)]
    );
    assert!(!leader_alive, "the leader survived");
    // Last: without the group KILL this waits for the helper, which would hide the above.
    wait_gone(helper).await;
}

#[cfg(unix)]
#[test]
fn a_failing_setpriv_is_not_a_delivered_signal_and_finish_does_not_hang() {
    run_inner_with_stub(
        "launch::process::tests::inner_failing_stub_is_bounded_and_not_delivered",
        STUB_FAIL,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn inner_failing_stub_is_bounded_and_not_delivered() {
    let Some(dir) = stub_dir() else { return };
    let script = "trap '' TERM; sleep 86400 & echo $!; wait";
    let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
    // Only the direct kill ends the leader, and the final wait must see that exit.
    process.set_kill_grace(NEVER);
    // Ends the helper by its pid on any exit, also when an assert below fails.
    let helper_guard = KillOnDrop(helper);
    let leader = i32::try_from(process.child.id()).expect("a pid");
    let group = process.group.expect("a group");
    assert!(
        !process.signal_group(group, rustix::process::Signal::TERM),
        "a helper that exits non-zero must not count as delivered"
    );
    assert!(is_alive(leader), "the failed signal still ended the leader");
    drop(stdin);
    // The leader ignores SIGTERM and its helper sleeps for a day: `finish` returns only because
    // the engine stops waiting after the term grace and kills the leader itself.
    let exit = process.finish().await;
    let calls = stub_calls(&dir);
    // The group kill never arrived, so the helper is still there: end it by its pid.
    let helper_left = is_alive(helper);
    drop(helper_guard);
    // Only the engine's own direct kill of the leader works here (same uid), so the leader
    // dies and nothing is stuck; the group signals all went to the failing stub.
    assert!(exit.stuck.is_none(), "{exit:?}");
    assert!(
        helper_left,
        "the failing stub must not have killed the group"
    );
    assert_eq!(
        calls,
        [
            expected_call("TERM", leader),
            expected_call("TERM", leader),
            expected_call("KILL", leader)
        ]
    );
    wait_gone(helper).await;
}

/// Spawn the stuck-harness script under the stub with no direct kill and a short grace, run
/// `finish`, and return the exit, the stub calls and the leader pid. The leader and its helper
/// are killed by pid at the end, also when an assert fails.
///
/// Nothing here can end the leader, so `finish` returning while the leader still runs proves
/// that the engine bounds its final wait. An unbounded wait would hang the test.
#[cfg(unix)]
async fn finish_a_stuck_harness(dir: &Path) -> (Exit, Vec<String>, i32) {
    let script = "trap '' TERM; sleep 86400 & echo $!; wait";
    let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
    let leader = i32::try_from(process.child.id()).expect("a pid");
    // Created right after the spawn: whatever happens below, nothing is left running.
    let _leader_guard = KillOnDrop(leader);
    let _helper_guard = KillOnDrop(helper);
    process.set_skip_direct_kill(true);
    process.set_kill_grace(Duration::from_millis(300));
    drop(stdin);
    let exit = process.finish().await;
    assert!(
        is_alive(leader),
        "the leader must still run after a stuck stop"
    );
    (exit, stub_calls(dir), leader)
}

#[cfg(unix)]
#[test]
fn a_harness_that_survives_a_failing_kill_helper_is_reported_stuck_and_bounded() {
    run_inner_with_stub(
        "launch::process::tests::inner_stuck_with_a_failing_helper",
        STUB_FAIL,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn inner_stuck_with_a_failing_helper() {
    let Some(dir) = stub_dir() else { return };
    let (exit, calls, leader) = finish_a_stuck_harness(&dir).await;
    let stuck = exit.stuck.as_ref().expect("the harness is reported stuck");
    assert_eq!(i64::from(stuck.pid), i64::from(leader));
    assert!(stuck.signal_failed, "{exit:?}");
    assert!(exit.abnormal.is_none(), "{exit:?}");
    // One TERM from `terminate`, and exactly one KILL: the two redundant sends are gone.
    assert_eq!(
        calls,
        [expected_call("TERM", leader), expected_call("KILL", leader)]
    );
}

#[cfg(unix)]
#[test]
fn a_harness_that_survives_a_delivered_kill_is_reported_stuck_without_a_failed_signal() {
    run_inner_with_stub(
        "launch::process::tests::inner_stuck_with_a_delivering_helper",
        STUB_NOOP,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn inner_stuck_with_a_delivering_helper() {
    let Some(dir) = stub_dir() else { return };
    let (exit, calls, leader) = finish_a_stuck_harness(&dir).await;
    let stuck = exit.stuck.as_ref().expect("the harness is reported stuck");
    assert_eq!(i64::from(stuck.pid), i64::from(leader));
    assert!(!stuck.signal_failed, "{exit:?}");
    assert_eq!(
        calls,
        [expected_call("TERM", leader), expected_call("KILL", leader)]
    );
}

#[cfg(unix)]
#[test]
fn a_passing_setpriv_counts_as_delivered() {
    run_inner_with_stub(
        "launch::process::tests::inner_passing_stub_is_delivered",
        STUB_PASS,
    );
}

#[cfg(unix)]
#[tokio::test]
async fn inner_passing_stub_is_delivered() {
    let Some(dir) = stub_dir() else { return };
    let script = "trap '' TERM; sleep 86400 & echo $!; wait";
    let (mut process, stdin, _stdout, helper) = spawn_script_as(script, Some(STUB_USER)).await;
    process.set_kill_grace(NEVER);
    let leader = i32::try_from(process.child.id()).expect("a pid");
    let group = process.group.expect("a group");
    let delivered = process.signal_group(group, rustix::process::Signal::KILL);
    assert!(delivered);
    wait_gone(helper).await;
    assert_eq!(stub_calls(&dir), [expected_call("KILL", leader)]);
    drop(stdin);
    let exit = process.finish().await;
    assert!(exit.stuck.is_none(), "{exit:?}");
}

#[cfg(unix)]
#[test]
fn a_missing_setpriv_is_not_a_delivered_signal() {
    // No stub: an empty PATH makes the helper unstartable, which must read as "not delivered".
    let output = StdCommand::new(std::env::current_exe().expect("test binary path"))
        .args([
            "--exact",
            "launch::process::tests::inner_missing_helper_is_not_delivered",
            "--nocapture",
        ])
        .env("PATH", "/nonexistent-workcell-dir")
        .env(STUB_DIR_ENV, "unused")
        .output()
        .expect("the test binary re-runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn inner_missing_helper_is_not_delivered() {
    if stub_dir().is_none() {
        return;
    }
    // `sh` and `sleep` need PATH, so spawn by absolute path through a script that does not.
    let args = ["-c".to_owned(), "read line".to_owned()];
    let Spawned {
        mut process, stdin, ..
    } = spawn(
        "/bin/sh",
        &args,
        &unix_env(),
        &std::env::temp_dir(),
        Some(STUB_USER),
    )
    .expect("the shell starts");
    process.set_kill_grace(NEVER);
    let group = process.group.expect("a group");
    assert!(!process.signal_group(group, rustix::process::Signal::TERM));
    drop(stdin);
    let exit = process.finish().await;
    assert!(exit.stuck.is_none(), "{exit:?}");
}

/// Run `script` (which prints a helper pid first and then exits by itself), close stdin and
/// finish. Only the leader's own exit can end the wait, so the engine never sends SIGTERM.
#[cfg(unix)]
async fn finish_script(script: &str) -> (Exit, i32) {
    let (mut process, stdin, _stdout, helper) = spawn_script(script).await;
    process.set_exit_grace(NEVER);
    process.set_kill_grace(NEVER);
    process.set_drain_wait(NEVER);
    assert!(is_alive(helper));
    drop(stdin);
    (process.finish().await, helper)
}

#[cfg(unix)]
#[tokio::test]
async fn helpers_die_when_the_leader_exits_by_itself_with_success() {
    let script = "sleep 86400 & echo $!; read line; exit 0";
    let (exit, helper) = finish_script(script).await;
    assert!(exit.abnormal.is_none(), "{exit:?}");
    wait_gone(helper).await;
}

#[cfg(unix)]
#[tokio::test]
async fn helpers_die_when_the_leader_exits_by_itself_with_failure() {
    let script = "sleep 86400 & echo $!; read line; echo marker >&2; exit 3";
    let (exit, helper) = finish_script(script).await;
    assert!(exit.abnormal.is_some(), "{exit:?}");
    assert!(exit.stderr_tail.contains("marker"), "{exit:?}");
    wait_gone(helper).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_helper_that_ignores_sigterm_dies_when_the_leader_exits_on_sigterm() {
    // The helper inherits the ignored SIGTERM at the fork, and the pid is printed after the
    // leader has its own trap: both are in place before the stop can start.
    let script = "trap '' TERM; sleep 86400 & trap 'echo term; exit 0' TERM; echo $!; wait";
    let (mut process, stdin, mut stdout, helper) = spawn_script(script).await;
    process.set_term_grace(NEVER);
    process.set_kill_grace(NEVER);
    assert!(is_alive(helper));
    drop(stdin);
    let exit = process.finish().await;
    assert!(exit.abnormal.is_none(), "{exit:?}");
    assert_eq!(
        rest_of(&mut stdout).await,
        "term\n",
        "SIGTERM did not end it"
    );
    wait_gone(helper).await;
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_the_guard_kills_the_child_and_its_helper_at_once() {
    let script = "trap '' TERM; sleep 86400 & echo $!; wait";
    let (process, stdin, _stdout, helper) = spawn_script(script).await;
    assert!(is_alive(helper));
    drop(process);
    wait_gone(helper).await;
    drop(stdin);
}

#[test]
fn the_stderr_tail_keeps_the_last_bytes() {
    let tail = Mutex::new(Vec::new());
    push_tail(&tail, &vec![b'a'; STDERR_TAIL_BYTES]);
    push_tail(&tail, b"end");
    let tail = tail.lock().unwrap();
    assert_eq!(tail.len(), STDERR_TAIL_BYTES);
    assert!(tail.ends_with(b"aend"));
}
