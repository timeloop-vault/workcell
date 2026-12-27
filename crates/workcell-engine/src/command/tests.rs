use super::*;

#[test]
fn the_tail_keeps_the_last_bytes_and_flags_the_cut() {
    let mut tail = Tail::default();
    tail.push(&vec![b'a'; OUTPUT_TAIL_BYTES]);
    assert!(!tail.output().truncated);
    tail.push(b"end");
    let output = tail.output();
    assert!(output.truncated);
    assert_eq!(output.text.len(), OUTPUT_TAIL_BYTES);
    assert!(output.text.ends_with("aend"));
}

#[test]
fn a_character_the_cut_goes_through_is_left_out() {
    // Two, three and four byte characters, cut after their first byte.
    for character in ["é", "€", "𝄞"] {
        let mut tail = Tail::default();
        tail.push(character.as_bytes());
        let rest = OUTPUT_TAIL_BYTES - (character.len() - 1);
        tail.push(&vec![b'z'; rest]);
        let output = tail.output();
        assert!(output.truncated);
        assert_eq!(output.text, "z".repeat(rest), "{character}");
    }
}

#[test]
fn output_that_was_not_cut_is_only_converted_lossily() {
    let mut tail = Tail::default();
    tail.push(&[0x80, b'a', 0xff]);
    assert_eq!(tail.output().text, "\u{fffd}a\u{fffd}");
}

#[test]
fn the_cut_counts_the_bytes_of_the_json_string() {
    let text = "a\"\\\n\r\t\u{8}\u{c}\0\u{1f}\u{7f}é€𝄞";
    let size = serde_json::to_string(text).unwrap().len() - 2;
    assert_eq!(json_tail_start(text, size), 0);
    assert_eq!(json_tail_start(text, size - 1), 1);
    // Fewer raw bytes than the cap, but not as a JSON string.
    let mut tail = Tail::default();
    tail.push(&vec![0; 100_000]);
    let output = tail.output();
    assert!(output.truncated);
    assert_eq!(output.text.len(), OUTPUT_TAIL_BYTES / 6);
}

#[test]
fn the_error_carries_the_end_of_stderr_on_a_character_boundary() {
    assert_eq!(stderr_end(""), "");
    let long = format!("{}{}", "é".repeat(2000), "!");
    let end = stderr_end(&long);
    assert!(end.ends_with("é!"));
    assert!(end.len() <= "; stderr ends: ".len() + ERROR_STDERR_BYTES);
}

#[test]
fn reserved_names() {
    for name in [
        "HOME",
        "tmpdir",
        "GIT_TERMINAL_PROMPT",
        "git_allow_protocol",
        "GIT_CONFIG",
        "GIT_CONFIG_KEY_7",
        "Git_Config_Parameters",
    ] {
        assert!(is_reserved_env_name(name), "{name}");
    }
    for name in ["PATH", "GIT_AUTHOR_NAME", "GIT", "EXAMPLE", ""] {
        assert!(!is_reserved_env_name(name), "{name}");
    }
    for (name, _) in HARDENING_ENV {
        assert!(is_reserved_env_name(name), "{name}");
    }
}

#[test]
fn the_wrapper_writes_the_marker_that_is_looked_for_right_before_the_command() {
    let line = std::str::from_utf8(START_MARKER).unwrap().trim_end();
    assert!(WORKSPACE_WRAPPER.ends_with(&format!("echo '{line}' >&2 || exit 125; exec \"$@\"")));
}

#[test]
fn the_first_byte_of_the_marker_occurs_only_once_in_it() {
    assert!(!START_MARKER[1..].contains(&START_MARKER[0]));
}

/// The output of a searched stream read in these chunks.
fn searched(chunks: &[&[u8]]) -> Output {
    let mut tail = Tail::expecting_marker();
    for chunk in chunks {
        tail.push(chunk);
    }
    tail.output()
}

#[test]
fn the_marker_is_found_wherever_the_stream_is_split() {
    let stream = [b"warning\n", START_MARKER, b"after\n"].concat();
    let expected = Output {
        text: "warning\nafter\n".to_owned(),
        truncated: false,
        started: true,
    };
    for split in 0..=stream.len() {
        let (first, second) = stream.split_at(split);
        assert_eq!(searched(&[first, second]), expected, "split at {split}");
    }
    let bytes: Vec<&[u8]> = stream.chunks(1).collect();
    assert_eq!(searched(&bytes), expected);
}

#[test]
fn the_marker_is_found_after_more_output_than_is_kept() {
    let early = b"launcher line\n".repeat(OUTPUT_TAIL_BYTES / 14 * 2);
    assert!(early.len() > OUTPUT_TAIL_BYTES);
    let mut chunks: Vec<&[u8]> = early.chunks(16 * 1024).collect();
    let (first, second) = START_MARKER.split_at(7);
    chunks.extend([first, second, b"after\n".as_slice()]);
    let output = searched(&chunks);
    assert!(output.started);
    assert!(output.truncated);
    assert!(output.text.ends_with("launcher line\nafter\n"));
    assert!(!output.text.contains("workcell:"));
}

#[test]
fn a_long_first_line_does_not_stop_the_search() {
    let long = vec![b'x'; OUTPUT_TAIL_BYTES + 100];
    let mut chunks: Vec<&[u8]> = long.chunks(16 * 1024).collect();
    chunks.extend([b"\n".as_slice(), START_MARKER, b"after\n".as_slice()]);
    let output = searched(&chunks);
    assert!(output.started);
    assert!(output.text.ends_with("x\nafter\n"));
    assert!(!output.text.contains("workcell:"));
}

#[test]
fn a_marker_right_after_text_without_a_newline_is_detected() {
    let expected = Output {
        text: "warnafter\n".to_owned(),
        truncated: false,
        started: true,
    };
    let stream = [b"warn".as_slice(), START_MARKER, b"after\n"].concat();
    assert_eq!(searched(&[&stream]), expected);
    assert_eq!(searched(&[b"warn", START_MARKER, b"after\n"]), expected);
}

#[test]
fn the_search_starts_again_after_a_partial_marker() {
    // Broken off by another byte, and by the first byte of the marker itself.
    for before in ["work and ", "workcell: comm"] {
        let output = searched(&[before.as_bytes(), START_MARKER]);
        assert!(output.started, "{before}");
        assert_eq!(output.text, before);
    }
}

#[test]
fn a_partly_read_marker_does_not_count_against_the_cap() {
    let mut early = vec![b'a'; OUTPUT_TAIL_BYTES];
    early[OUTPUT_TAIL_BYTES - 1] = b'\n';
    let (first, second) = START_MARKER.split_at(7);
    let mut tail = Tail::expecting_marker();
    tail.push(&early);
    tail.push(first);
    tail.push(second);
    assert_eq!(tail.marker, Marker::Found);
    assert!(!tail.truncated);
    assert_eq!(tail.bytes, early);
}

#[test]
fn variable_names() {
    for name in ["A", "_x1"] {
        assert!(is_variable_name(name), "{name}");
    }
    for name in ["", "1A", "A=B", "HOME=/x", "-i", "A B", "A\0"] {
        assert!(!is_variable_name(name), "{name}");
    }
}

/// The time limit with a real process. The tests make the limit pass themselves, once the
/// script has said it is ready.
#[cfg(unix)]
mod time_limit {
    use std::path::Path;

    use tokio::sync::Notify;

    use super::*;
    use crate::executor::StepErrorKind;

    /// A time, as a limit or a grace, that no test run reaches.
    const NEVER: Duration = Duration::from_hours(24);

    /// One test's directories, removed on drop.
    struct Rig {
        dir: PathBuf,
    }

    impl Rig {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "workcell-command-limit-{test}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("work")).unwrap();
            Self { dir }
        }

        fn workspace(&self) -> PathBuf {
            self.dir.join("work")
        }

        fn runner(&self, seam: TestSeam) -> CommandRunner {
            let mut runner = CommandRunner::new(
                HarnessEnvironment {
                    sessions_root: self.dir.join("sessions"),
                    sandbox: SandboxConfig::None {},
                    harness_user: None,
                },
                NEVER,
            );
            runner.seam = seam;
            runner
        }

        fn request(&self, command: &str) -> CommandRequest {
            CommandRequest {
                run_id: "r1".to_owned(),
                workspace: self.workspace(),
                command: command.to_owned(),
                arguments: Vec::new(),
                environment: BTreeMap::new(),
                timeout: Some(NEVER),
                non_zero_exit: NonZeroExit::Result,
                profile: SandboxProfile::Workspace,
            }
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Kills the helper `sleep` of a script if the test fails before it saw it gone.
    struct Helper(Option<String>);

    impl Drop for Helper {
        fn drop(&mut self) {
            if let Some(pid) = &self.0 {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", pid])
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }

    /// Wait for a script to write a whole line with a pid to `file`.
    async fn read_pid(file: &Path) -> String {
        loop {
            if let Ok(text) = std::fs::read_to_string(file)
                && text.ends_with('\n')
            {
                return text.trim().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait for the process to end. A zombie counts as gone.
    async fn gone(pid: &str) {
        loop {
            let signalled = std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| stat.contains(") Z"));
            if !signalled || zombie {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn the_time_limit_ends_the_whole_group() {
        let rig = Rig::new("group");
        let expired = Arc::new(Notify::new());
        let runner = rig.runner(TestSeam {
            limit_expiry: Some(Arc::clone(&expired)),
            term_grace: None,
            kill_grace: Some(NEVER),
        });
        // The shell and its grandchild both ignore TERM, so only the KILL ends them. A
        // grandchild that ends without writing `pid` ends the step, which fails the test.
        let request = rig.request(
            "trap '' TERM; sh -c 'sleep 86400 & echo $! > pid; wait' & wait; [ -s pid ] || exit 1; sleep 86400",
        );
        let pid_file = rig.workspace().join("pid");
        let run = runner.run(&request);
        tokio::pin!(run);
        let pid = tokio::select! {
            result = &mut run => panic!("the command ended before the limit: {result:?}"),
            pid = read_pid(&pid_file) => pid,
        };
        let mut helper = Helper(Some(pid.clone()));
        let started = tokio::time::Instant::now();
        expired.notify_one();
        let err = run.await.unwrap_err();
        // Both ignore TERM, so the KILL came only after the grace.
        let elapsed = started.elapsed();
        assert!(elapsed >= crate::launch::process::TERM_GRACE, "{elapsed:?}");
        assert_eq!(err.kind, StepErrorKind::TimedOut);
        assert_eq!(
            err.message,
            format!("the command ran longer than {NEVER:?}")
        );
        gone(&pid).await;
        helper.0 = None;
    }

    #[tokio::test]
    async fn the_time_limit_sends_term_first() {
        let rig = Rig::new("term");
        let expired = Arc::new(Notify::new());
        // No KILL follows a TERM that did nothing: the step ends only if the trap runs.
        let runner = rig.runner(TestSeam {
            limit_expiry: Some(Arc::clone(&expired)),
            term_grace: Some(NEVER),
            kill_grace: Some(NEVER),
        });
        let request =
            rig.request("trap 'echo got > term; exit 0' TERM; sleep 86400 & echo $! > ready; wait");
        let ready = rig.workspace().join("ready");
        let run = runner.run(&request);
        tokio::pin!(run);
        let pid = tokio::select! {
            result = &mut run => panic!("the command ended before the limit: {result:?}"),
            pid = read_pid(&ready) => pid,
        };
        let mut helper = Helper(Some(pid.clone()));
        expired.notify_one();
        let err = run.await.unwrap_err();
        assert_eq!(err.kind, StepErrorKind::TimedOut);
        assert!(rig.workspace().join("term").exists());
        gone(&pid).await;
        helper.0 = None;
    }
}
