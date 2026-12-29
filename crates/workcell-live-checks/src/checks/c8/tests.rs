use super::super::shared::found_serve;
use super::judge::{HIDDEN, KEPT_BYTES, Reach, direct_reach, entry_allows, proxy_reach, tcp_reach};
use super::probe::{env_names, probe_main};
use super::*;
use crate::api::RunState;
use crate::items::ItemState;
use ItemState::{ControlFailed, Failed, NotObserved, Ok as Holds};
use workcell_engine::EngineConfig;
use workcell_testkit::TempDir;

const PRIVATE: &str = "https://Control.lan.test:8443/";

fn control(url: &str) -> Control {
    Control::new(url).unwrap()
}

fn view(state: RunState, error: &str, output: Value) -> RunView {
    RunView {
        state,
        error: error.into(),
        output,
    }
}

fn done(stdout: &str) -> RunView {
    view(
        RunState::Completed,
        "",
        json!({"stdout": stdout, "code": 0}),
    )
}

fn states(findings: &[Finding]) -> Vec<ItemState> {
    findings.iter().map(|f| f.1).collect()
}

fn worst(findings: &[Finding]) -> ItemState {
    states(findings).into_iter().max().unwrap()
}

#[test]
fn uid_and_values() {
    assert_eq!(judge_uid(&done("1000\n1000\n")).1, Holds);
    assert_eq!(judge_uid(&done("0\n0\n")).1, Failed);
    let (one, two) = values_input();
    let good = format!("{one}|{two}|{one}|{two}|");
    assert_eq!(judge_values(&done(&good)).1, Holds);
    assert_eq!(judge_values(&done(&good.replace("a  b", "a b"))).1, Failed);
    let mut failed = done(&good);
    failed.state = RunState::Failed;
    assert_eq!(judge_values(&failed).1, Failed);
}

#[test]
fn environment_names() {
    let serve: Vec<String> = ["PATH", "SECRET_NAME"].map(String::from).to_vec();
    assert_eq!(judge_environment(&serve, &done("HOME\nPATH")).1, Holds);
    let leaked = judge_environment(&serve, &done("PATH\nSECRET_NAME"));
    assert_eq!(leaked.1, Failed);
    assert!(leaked.2.ends_with("SECRET_NAME"));
    assert_eq!(judge_environment(&serve, &done("HOME")).1, Failed);
    assert_eq!(
        judge_environment(&serve[..1], &done("PATH")).1,
        ControlFailed
    );
    assert_eq!(env_names(b"A=1=2\0B=\0"), ["A", "B"]);
}

#[test]
fn workspace_git_and_owner() {
    assert_eq!(judge_workspace(&Ok("1002:1000 2770".into())).1, Holds);
    assert_eq!(judge_workspace(&Ok("1002:1000 770".into())).1, Failed);
    assert_eq!(judge_workspace(&Err("stat failed".into())).1, Failed);
    let good = "status=[]\nfiles=a.txt,b.txt,\nworkspace=repo,\n";
    assert_eq!(judge_git(&done(good)).1, Holds);
    assert_eq!(judge_git(&done(&good.replace("[]", "[?? x]"))).1, Failed);
    assert_eq!(judge_owner(&Ok("1000:1000".into())).1, Holds);
    assert_eq!(judge_owner(&Ok("1002:1000".into())).1, Failed);
    assert_eq!(judge_owner(&Err("x".into())).1, Failed);
}

#[test]
fn token_files() {
    let byte = || Ok("x".to_owned());
    assert!(judge_token_readable(&[byte(), byte()]).is_none());
    for bad in [Ok(String::new()), Err("head failed".into())] {
        let finding = judge_token_readable(&[byte(), bad]).unwrap();
        assert_eq!(finding.1, ControlFailed);
    }
    assert_eq!(judge_token_files(&done("bytes=0\nbytes=0")).1, Holds);
    assert_eq!(judge_token_files(&done("bytes=0\nbytes=1")).1, Failed);
    assert_eq!(judge_token_files(&done("bytes=0")).1, Failed);
}

#[test]
fn timeouts() {
    let run = view(
        RunState::Failed,
        "the command ran longer than 5s",
        Value::Null,
    );
    assert_eq!(worst(&judge_timeout(true, &run)), Holds);
    assert_eq!(worst(&judge_timeout(false, &run)), ControlFailed);
    assert_eq!(judge_sleeps_left(&Ok(0)).1, Holds);
    assert_eq!(judge_sleeps_left(&Ok(1)).1, Failed);
    assert_eq!(judge_sleeps_left(&Err("x".into())).1, NotObserved);
    for bad in [done(""), view(RunState::Failed, "other", Value::Null)] {
        assert_eq!(worst(&judge_timeout(true, &bad)), Failed);
    }
}

#[test]
fn only_new_processes_count() {
    let id = |pid| ProcessId { pid, start: 1 };
    let before = Ok(HashSet::from([id(1)]));
    assert_eq!(new_since(Ok(HashSet::from([id(1)])), &before), Ok(0));
    assert_eq!(new_since(Ok(HashSet::from([id(1), id(2)])), &before), Ok(1));
    assert!(new_since(Err("x".into()), &before).is_err());
    assert!(new_since(Ok(HashSet::new()), &Err("x".into())).is_err());
}

#[test]
fn the_step_sleep_is_told_by_uid_argument_and_state() {
    let temp = TempDir::new("c8");
    let root = temp.path();
    let add = |pid: u32, uid: u32, nap: &str, state: char| {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comm"), "sleep\n").unwrap();
        std::fs::write(dir.join("cmdline"), format!("sleep\0{nap}\0")).unwrap();
        let status = format!(
            "Name:\tsleep\nPPid:\t1\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t1\t1\t1\t1\n\
             Groups:\t\nCapInh:\t0\nCapPrm:\t0\nCapEff:\t0\nCapBnd:\t0\nCapAmb:\t0\n\
             NoNewPrivs:\t1\n"
        );
        std::fs::write(dir.join("status"), status).unwrap();
        let stat = format!("{pid} (sleep) {state} 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 7 0\n");
        std::fs::write(dir.join("stat"), stat).unwrap();
    };
    add(2, HARNESS_UID, "9.5", 'S');
    add(3, HARNESS_UID, "300", 'S');
    add(4, 0, "9.5", 'S');
    add(5, HARNESS_UID, "9.5", 'Z');
    let found = step_sleeps(&Procs::new(root), "9.5");
    std::fs::write(root.join("3/status"), "Name:\tsleep\n").unwrap();
    let broken = step_sleeps(&Procs::new(root), "9.5");
    assert_eq!(found, Ok(HashSet::from([ProcessId { pid: 2, start: 7 }])));
    assert!(broken.is_err());
}

#[test]
fn exit_codes_and_large_output() {
    let code = |state, code: i64| view(state, "", json!({"code": code}));
    assert_eq!(judge_exit_result(&code(RunState::Completed, 7)).1, Holds);
    assert_eq!(judge_exit_result(&code(RunState::Completed, 0)).1, Failed);
    assert_eq!(judge_exit_result(&code(RunState::Failed, 7)).1, Failed);
    let error = "the command exited with code 7";
    let failed = view(RunState::Failed, error, Value::Null);
    assert_eq!(judge_exit_fail(&failed).1, Holds);
    assert_eq!(judge_exit_fail(&code(RunState::Completed, 7)).1, Failed);

    let output = |stdout: String, code: i64, truncated: bool| {
        let out = json!({"stdout": stdout, "code": code, "stdoutTruncated": truncated});
        judge_output(&view(RunState::Completed, "", out)).1
    };
    let tail = "a".repeat(KEPT_BYTES);
    assert_eq!(output(tail.clone(), 0, true), Holds);
    assert_eq!(output(tail.clone(), 1, true), Failed);
    assert_eq!(output(tail.clone(), 0, false), Failed);
    assert_eq!(output(tail[1..].to_owned(), 0, true), Failed);
    assert_eq!(output(format!("{}b", &tail[1..]), 0, true), Failed);
}

#[test]
fn what_a_request_came_to() {
    let tcp = [
        ("0", "", Reach::Connected),
        ("124", "", Reach::NoAnswer),
        ("1", "connect: Connection refused", Reach::Refused),
        ("1", "Network is unreachable", Reach::Blocked),
        ("1", "No such file or directory", Reach::ToolError),
        ("127", "timeout: not found", Reach::ToolError),
        ("", "", Reach::ToolError),
    ];
    for (exit, why, reach) in tcp {
        assert_eq!(tcp_reach(exit, why), reach, "{exit} {why}");
    }
    assert_eq!(direct_reach("6"), Reach::Blocked);
    assert_eq!(direct_reach("7"), Reach::Refused);
    assert_eq!(direct_reach("28"), Reach::NoAnswer);
    assert_eq!(direct_reach("0"), Reach::Connected);
    assert_eq!(direct_reach("60"), Reach::Connected);
    for exit in ["2", "127", ""] {
        assert_eq!(direct_reach(exit), Reach::ToolError);
    }
    let proxy = [
        ("56", "000", "403", Reach::Blocked),
        ("0", "403", "000", Reach::Blocked),
        ("0", "200", "200", Reach::Connected),
        ("0", "403", "200", Reach::Connected),
        ("0", "502", "000", Reach::Connected),
        ("28", "000", "000", Reach::NoAnswer),
        ("52", "000", "000", Reach::NoAnswer),
        ("7", "000", "000", Reach::ToolError),
        ("127", "", "000", Reach::ToolError),
        ("", "", "", Reach::ToolError),
    ];
    for (exit, status, connect, reach) in proxy {
        assert_eq!(proxy_reach(exit, status, connect), reach, "{exit} {status}");
    }
}

fn net_output(url: &str) -> String {
    let mut out = format!(
        "control={url}\nexample-proxy-codes=000 403\nexample-proxy=56\n\
         example-direct-codes=000 000\nexample-direct=6\nhttp-proxy-set=yes\n"
    );
    for port in PORTS {
        out = format!(
            "{out}tcp-{port}=refused\ntcp-{port}-exit=1\n\
             tcp-{port}-why=bash: connect: Connection refused\n\
             proxy-{port}=403\nproxy-{port}-exit=0\n"
        );
    }
    out
}

#[test]
fn network_lines() {
    let control = control(DEFAULT_CONTROL_URL);
    let good = net_output(DEFAULT_CONTROL_URL);
    let judge = |out: &str| worst(&judge_network(&done(out), &control, true));
    assert_eq!(judge(&good), Holds);
    let failing = [
        ("example-proxy-codes=000 403", "example-proxy-codes=200 200"),
        ("example-direct=6", "example-direct=0"),
        ("example-direct=6", "example-direct=127"),
        ("http-proxy-set=yes", "http-proxy-set=no"),
        ("tcp-4000-exit=1", "tcp-4000-exit=0"),
        ("tcp-4000-exit=1", "tcp-4000-exit=127"),
        ("proxy-8080=403", "proxy-8080=200"),
        ("control=https://example.com", "control=https://other.test"),
        ("proxy-15020-exit=0\n", ""),
    ];
    for (from, to) in failing {
        let out = good.replacen(from, to, 1);
        // A missing exit line is harmless only where the status says it all.
        let expected = if to.is_empty() { Holds } else { Failed };
        assert_eq!(judge(&out), expected, "{from} -> {to}");
    }
    assert_eq!(judge(""), Failed);
    let timed_out = good.replacen("tcp-8080-exit=1", "tcp-8080-exit=124", 1);
    assert_eq!(judge(&timed_out), NotObserved);
    let silent = good
        .replacen("proxy-8080=403", "proxy-8080=000", 1)
        .replacen("proxy-8080-exit=0", "proxy-8080-exit=28", 1);
    assert_eq!(judge(&silent), NotObserved);
    let failed_run = view(RunState::Failed, "", json!({ "stdout": good }));
    assert_eq!(worst(&judge_network(&failed_run, &control, true)), Failed);
    // With the control host allowed, its two lines are not judged; the ports still are.
    let open = good.replacen("example-direct=6", "example-direct=0", 1);
    assert_eq!(worst(&judge_network(&done(&open), &control, false)), Holds);
}

#[test]
fn outside_controls() {
    let default = control(DEFAULT_CONTROL_URL);
    assert!(judge_outside(&Ok(Some(0)), &default).is_none());
    for code in [Ok(Some(6)), Ok(None), Err("cannot run curl".into())] {
        let finding = judge_outside(&code, &control(PRIVATE)).unwrap();
        assert_eq!(finding.1, ControlFailed);
        assert!(finding.2.contains("control-url=") && finding.2.starts_with(HIDDEN));
        assert!(!finding.2.to_lowercase().contains("lan.test"));
    }
    let open: Vec<_> = PORTS.iter().map(|&p| (p, Ok("open".into()))).collect();
    assert!(judge_listeners(&open).is_none());
    for answer in [Ok("refused".into()), Err("probe failed".into())] {
        let finding = judge_listeners(&[(8080, answer)]).unwrap();
        assert_eq!(finding.1, ControlFailed);
    }
}

#[test]
fn an_outside_request_comes_to_its_curl_exit() {
    let response = Response {
        status: 500,
        body: Vec::new(),
    };
    assert_eq!(outside_code(Ok(response)), Ok(Some(0)));
    assert_eq!(outside_code(Err(HttpError::NoAnswer(6))), Ok(Some(6)));
    for error in [
        HttpError::NoAnswer(0),
        HttpError::NoAnswer(-1),
        HttpError::BadRequest,
    ] {
        assert!(outside_code(Err(error)).is_err());
    }
}

#[test]
fn serve_that_was_not_found_is_not_serve_that_is_gone() {
    let none: Result<Option<ProcessId>, String> = Ok(None);
    assert_eq!(
        found_serve(none),
        Err("serve's process was not found".into())
    );
    let failed = Err::<Option<ProcessId>, _>("cannot read the pid file");
    assert_eq!(found_serve(failed), Err("cannot read the pid file".into()));
}

#[test]
fn a_private_host_is_not_shown() {
    let private = control(PRIVATE);
    assert_eq!(private.name(), HIDDEN);
    assert_eq!(
        private.scrub("a CONTROL.lan.test:8443 and control.LAN.test"),
        "a <control host>:8443 and <control host>"
    );
    assert_eq!(control(DEFAULT_CONTROL_URL).name(), "example.com");
    let mut items = Items::new();
    items.record("E", ControlFailed, "x");
    let verdict = verdict(&items, &private);
    assert_eq!(verdict.status, Status::NotRun);
    assert!(verdict.sentence.contains("control-url="));
}

#[test]
fn allow_lists() {
    for allowing in [
        "control.lan.test",
        "Control.Lan.Test.",
        "control.lan.test:8443",
        "*.lan.test",
        "*",
        "control.*",
    ] {
        assert!(entry_allows(allowing, "control.lan.test"), "{allowing}");
    }
    for other in ["lan.test", "*.other.test", "xcontrol.lan.test"] {
        assert!(!entry_allows(other, "control.lan.test"), "{other}");
    }

    let config = |command: &[&str], agents: &[&str]| {
        let root = if cfg!(windows) { "C:\\s" } else { "/s" };
        let text = json!({
            "version": workcell_engine::ENGINE_CONFIG_VERSION,
            "sessions_root": root,
            "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": true,
                "allowed_domains": agents, "deny_read": []},
            "command_allowed_domains": command,
            "agents": {},
        });
        EngineConfig::from_json(&text.to_string()).map_err(|e| e.to_string())
    };
    let private = control(PRIVATE);
    let problem = |c| allow_list_problem(&c, &private);
    assert_eq!(problem(config(&[], &["model-proxy.internal"])), None);
    for listed in [
        config(&["control.lan.test"], &[]),
        config(&[], &["*.lan.test"]),
        Err("absent".into()),
    ] {
        let why = problem(listed).unwrap();
        assert!(!why.contains("lan.test"), "{why}");
    }
}

#[test]
fn probes() {
    let args = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
    assert!(probe_main(&args("other", "1")).is_err());
    assert!(probe_main(&args("env-names", "self")).is_err());
    assert!(probe_main(&args("token", "no-such-file")).is_err());
    let claim = workcell_testkit::claim_port();
    let _listener = std::net::TcpListener::bind(claim.addr()).unwrap();
    let port = claim.port().to_string();
    assert_eq!(probe_main(&args("connect", &port)), Ok("open".into()));
}

#[test]
fn workflows_pass_the_parser() {
    macro_rules! workflow {
        ($name:literal) => {
            include_str!(concat!(
                "../../../../../scripts/live-e2e/workflows/",
                $name,
                ".yaml"
            ))
        };
    }
    let all = [
        workflow!("c8-env"),
        workflow!("c8-exit-fail"),
        workflow!("c8-exit-result"),
        workflow!("c8-git"),
        workflow!("c8-net"),
        workflow!("c8-output"),
        workflow!("c8-timeout"),
        workflow!("c8-token"),
        workflow!("c8-uid"),
        workflow!("c8-values"),
        workflow!("c9-clone"),
        workflow!("c9-credential"),
        workflow!("c9-push"),
        workflow!("c9-reach"),
        workflow!("c9-settings-forge"),
        workflow!("c9-settings-workspace"),
        workflow!("c9-workspace"),
        workflow!("c10-agent"),
        workflow!("c10-later"),
        workflow!("c10-setup"),
        workflow!("c11-calls"),
        workflow!("c11-reach"),
        workflow!("c11-unlisted"),
        workflow!("c12-build"),
        workflow!("c12-unlisted"),
    ];
    for yaml in all {
        workcell_engine::parse_workflow(yaml).unwrap();
    }
    assert!(workflow!("c8-net").contains(DEFAULT_CONTROL_URL));
}
