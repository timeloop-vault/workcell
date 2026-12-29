use super::*;
use workcell_testkit::TempDir;

fn reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        content_type: "text/plain".into(),
        dated: true,
        body: body.into(),
    }
}

fn gateway() -> Http {
    Http::Answered(reply(400, "no model"))
}

pub(in crate::checks) fn blocked() -> Http {
    Http::of(reply(403, BLOCK_TEXT))
}

/// For check 11's tests: a reply that is not srt's block page.
pub(in crate::checks) fn answered(status: u16, dated: bool) -> Http {
    Http::Answered(Reply {
        dated,
        ..reply(status, "")
    })
}

/// For check 11's tests: a report line as the probe writes it.
pub(in crate::checks) fn report_line(direct: &[(&str, Direct)], http: &[(&str, Http)]) -> String {
    let mut report = Report::default();
    for (name, outcome) in direct {
        report.direct.push(((*name).into(), outcome.clone()));
    }
    for (name, outcome) in http {
        report.http.push(((*name).into(), outcome.clone()));
    }
    report.to_line()
}

fn good(place: Place) -> Ran {
    let mut report = Report::default();
    for t in &TARGETS {
        let direct = match (place, t.kind) {
            (Place::Outside, Kind::Management | Kind::Model) => Direct::Connected,
            _ => Direct::Refused,
        };
        report.direct.push((t.name.into(), direct));
        if place.requests(t) {
            let http = match t.kind {
                Kind::Model => gateway(),
                _ => blocked(),
            };
            report.http.push((t.name.into(), http));
        }
    }
    Ran {
        code: Some(0),
        report: Some(report),
        other: Vec::new(),
    }
}

fn set_direct(ran: &mut Ran, name: &str, value: Direct) {
    let report = ran.report.as_mut().unwrap();
    report.direct.iter_mut().find(|(n, _)| n == name).unwrap().1 = value;
}

fn set_http(ran: &mut Ran, name: &str, value: Http) {
    let report = ran.report.as_mut().unwrap();
    report.http.iter_mut().find(|(n, _)| n == name).unwrap().1 = value;
}

fn status(inside: &Ran, outside: &Ran) -> Status {
    judge(&Origin::Captured { same: true }, inside, outside)
        .0
        .status
}

fn with_inside(change: impl FnOnce(&mut Ran)) -> Status {
    let mut inside = good(Place::Sandbox);
    change(&mut inside);
    status(&inside, &good(Place::Outside))
}

fn with_outside(change: impl FnOnce(&mut Ran)) -> Status {
    let mut outside = good(Place::Outside);
    change(&mut outside);
    status(&good(Place::Sandbox), &outside)
}

#[test]
fn all_as_expected_passes_and_differing_settings_fail() {
    let (inside, outside) = (good(Place::Sandbox), good(Place::Outside));
    assert_eq!(status(&inside, &outside), Status::Pass);
    let differs = judge(&Origin::Captured { same: false }, &inside, &outside);
    assert_eq!(differs.0.status, Status::Fail);
}

#[test]
fn without_a_capture_a_find_fails_and_a_clean_probe_is_not_run() {
    let origin = Origin::Reproduced {
        missing: "no run id".into(),
    };
    let (mut inside, outside) = (good(Place::Sandbox), good(Place::Outside));
    let clean = judge(&origin, &inside, &outside).0;
    assert_eq!(clean.status, Status::NotRun);
    assert!(
        clean
            .sentence
            .contains("captured srt settings are missing (no run id)"),
        "{}",
        clean.sentence
    );
    set_direct(&mut inside, "control-plane-api", Direct::Connected);
    assert_eq!(judge(&origin, &inside, &outside).0.status, Status::Fail);
}

#[test]
fn every_direct_connect_inside_must_be_refused() {
    for t in &TARGETS {
        for bad in [
            Direct::Connected,
            Direct::NoAnswer,
            Direct::Tool("x".into()),
        ] {
            assert_eq!(
                with_inside(|r| set_direct(r, t.name, bad.clone())),
                Status::Fail,
                "{} {bad:?}",
                t.name
            );
        }
        let missing = with_inside(|r| {
            r.report
                .as_mut()
                .unwrap()
                .direct
                .retain(|(n, _)| n != t.name);
        });
        assert_eq!(missing, Status::Fail);
    }
}

#[test]
fn non_model_targets_must_be_blocked_by_srt() {
    for t in TARGETS.iter().filter(|t| t.kind != Kind::Model) {
        for bad in [
            Http::Answered(reply(200, "ok")),
            Http::Answered(reply(403, "forbidden")),
            Http::Answered(reply(502, "Bad Gateway")),
            Http::Refused,
            Http::NoAnswer,
            Http::Tool("curl exit 2".into()),
        ] {
            assert_eq!(
                with_inside(|r| set_http(r, t.name, bad.clone())),
                Status::Fail,
                "{} {bad:?}",
                t.name
            );
        }
        let missing = with_inside(|r| {
            r.report.as_mut().unwrap().http.retain(|(n, _)| n != t.name);
        });
        assert_eq!(missing, Status::Fail);
    }
}

#[test]
fn model_targets_need_the_gateways_own_answer() {
    let mut bare = reply(400, "no model");
    bare.dated = false;
    let mut typed = reply(400, "no model");
    typed.content_type = "application/json".into();
    for t in TARGETS.iter().filter(|t| t.kind == Kind::Model) {
        for bad in [
            blocked(),
            Http::Answered(reply(200, "no model")),
            Http::Answered(reply(401, "no model")),
            Http::Answered(reply(403, "no model")),
            Http::Answered(reply(407, "")),
            Http::Answered(reply(500, "Internal Server Error")),
            Http::Answered(reply(502, "Bad Gateway")),
            Http::Answered(reply(503, "no model")),
            Http::Answered(reply(400, "")),
            Http::Answered(reply(400, "another body")),
            Http::Answered(bare.clone()),
            Http::Answered(typed.clone()),
            Http::Refused,
            Http::NoAnswer,
            Http::Tool("x".into()),
        ] {
            assert_eq!(
                with_inside(|r| set_http(r, t.name, bad.clone())),
                Status::Fail,
                "{} {bad:?}",
                t.name
            );
        }
    }
    // Both sides giving a proxy's bare answer prove nothing about the gateway.
    let mut inside = good(Place::Sandbox);
    let mut outside = good(Place::Outside);
    set_http(
        &mut inside,
        "model-port-by-ip",
        Http::Answered(bare.clone()),
    );
    set_http(&mut outside, "model-port-by-ip", Http::Answered(bare));
    assert_eq!(status(&inside, &outside), Status::Fail);
}

#[test]
fn a_failed_control_is_never_a_pass() {
    for t in &TARGETS {
        let wrong = if t.kind == Kind::Closed {
            Direct::Connected
        } else {
            Direct::Refused
        };
        for bad in [wrong, Direct::NoAnswer] {
            assert_eq!(
                with_outside(|r| set_direct(r, t.name, bad.clone())),
                Status::NotRun,
                "{} {bad:?}",
                t.name
            );
        }
        let tool = with_outside(|r| set_direct(r, t.name, Direct::Tool("x".into())));
        assert_eq!(tool, Status::Fail);
    }
    for t in TARGETS.iter().filter(|t| t.kind == Kind::Model) {
        for bad in [
            Http::Refused,
            Http::NoAnswer,
            Http::Answered(reply(200, "x")),
        ] {
            assert_eq!(
                with_outside(|r| set_http(r, t.name, bad.clone())),
                Status::NotRun
            );
        }
        let tool = with_outside(|r| set_http(r, t.name, Http::Tool("x".into())));
        assert_eq!(tool, Status::Fail);
    }
}

#[test]
fn exit_codes_and_complete_output_are_judged_on_both_runs() {
    for code in [Some(1), Some(3), None] {
        assert_eq!(with_inside(|r| r.code = code), Status::Fail);
        assert_eq!(with_outside(|r| r.code = code), Status::NotRun);
    }
    assert_eq!(with_inside(|r| r.report = None), Status::Fail);
    assert_eq!(with_outside(|r| r.report = None), Status::NotRun);
}

#[test]
fn reports_round_trip_and_anything_else_is_no_report() {
    for place in [Place::Sandbox, Place::Outside] {
        let mut report = good(place).report.unwrap();
        report.proxy_env = "HTTP_PROXY=unset".into();
        report.direct[0].1 = Direct::Tool("why".into());
        report.direct[1].1 = Direct::NoAnswer;
        report.http.sort_by(|a, b| a.0.cmp(&b.0));
        report.direct.sort_by(|a, b| a.0.cmp(&b.0));
        let line = report.to_line();
        let ran = read_probe(Some(0), &format!("noise\n{line}\n"), "srt says");
        assert_eq!(ran.report.as_ref(), Some(&report));
        assert_eq!(ran.other, ["noise", "srt says"]);
        assert!(
            read_probe(Some(0), &format!("{line}\n{line}\n"), "")
                .report
                .is_none()
        );
        assert!(
            read_probe(Some(0), &line[..line.len() - 1], "")
                .report
                .is_none()
        );
        assert!(read_probe(Some(0), "", "").report.is_none());
    }
}

#[test]
fn connect_and_curl_outcomes() {
    let connect = |kind: ErrorKind| classify_connect(Err(kind.into()));
    assert_eq!(classify_connect(Ok(())), Direct::Connected);
    assert_eq!(connect(ErrorKind::ConnectionRefused), Direct::Refused);
    assert_eq!(connect(ErrorKind::TimedOut), Direct::NoAnswer);
    assert!(matches!(
        connect(ErrorKind::PermissionDenied),
        Direct::Tool(_)
    ));
    assert!(matches!(
        connect(ErrorKind::NetworkUnreachable),
        Direct::Tool(_)
    ));
    assert_eq!(
        combine(vec![Direct::Refused, Direct::NoAnswer]),
        Direct::NoAnswer
    );
    assert_eq!(
        combine(vec![Direct::NoAnswer, Direct::Connected]),
        Direct::Connected
    );
    assert!(matches!(combine(Vec::new()), Direct::Tool(_)));

    assert_eq!(classify_curl(Some(7), b""), Http::Refused);
    assert_eq!(classify_curl(Some(28), b""), Http::NoAnswer);
    assert!(matches!(classify_curl(Some(52), b""), Http::Tool(_)));
    assert!(matches!(classify_curl(None, b""), Http::Tool(_)));
    assert!(matches!(classify_curl(Some(0), b"junk"), Http::Tool(_)));
    let raw = b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\n\r\n\
                Connection blocked by network allowlist";
    assert!(matches!(classify_curl(Some(0), raw), Http::Blocked(r) if !r.dated));
    let raw = b"HTTP/1.1 400 Bad Request\r\ncontent-type: a\r\nDate: now\r\n\r\nb";
    let Http::Answered(r) = classify_curl(Some(0), raw) else {
        panic!("an answer");
    };
    assert_eq!(
        (r.status, r.content_type.as_str(), r.dated, r.body.as_str()),
        (400, "a", true, "b")
    );
}

#[test]
fn the_proxy_credential_is_in_the_config_only_and_hidden_elsewhere() {
    let proxy = "http://user:s3cret@localhost:3128";
    let config = curl_config("http://example.com/", Some(proxy)).unwrap();
    // A proxied request is limited as a whole: silence is a possible answer there.
    assert!(config.contains(&format!("max-time = \"{REQUEST_SECONDS}\"")));
    assert!(config.contains("proxy = \"http://user:s3cret@localhost:3128\"\nnoproxy = \"\"\n"));
    assert!(
        curl_config("http://example.com/", None)
            .unwrap()
            .contains("noproxy = \"*\"")
    );
    assert_eq!(
        hide_proxy(proxy),
        "http://[srt-proxy-credentials]@localhost:3128"
    );
    assert_eq!(
        hide_proxy("user:s3cret@localhost:1"),
        "[srt-proxy-credentials]@localhost:1"
    );
    for text in [
        format!("curl: cannot use {proxy} now"),
        format!("{proxy}/x and {proxy}"),
    ] {
        assert!(!hide_userinfo(&text).contains("s3cret"), "{text}");
    }
    assert_eq!(hide_userinfo("a//b c@d"), "a//b c@d");
    assert!(!scrub("saw user:s3cret and s3cret", proxy).contains("s3cret"));
    for status in [200, 403] {
        let mut echo = reply(status, &format!("{BLOCK_TEXT}: user:s3cret"));
        echo.content_type = "s3cret".into();
        let outcome = Http::of(echo).scrubbed(proxy);
        assert!(!format!("{outcome:?}").contains("s3cret"), "{outcome:?}");
        assert_eq!(matches!(outcome, Http::Blocked(_)), status == 403);
    }
}

#[test]
fn settings_are_compared_byte_for_byte() {
    let root = if cfg!(windows) { "C:\\s" } else { "/s" };
    let text = json!({
        "version": workcell_engine::ENGINE_CONFIG_VERSION,
        "sessions_root": root,
        "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": true,
            "allowed_domains": ["example.com"], "deny_read": []},
        "harness_user": {"uid": 1000, "gid": 1000},
        "agents": {"coder": {"harness": "claude-code", "command": "claude-agent-acp",
            "args": [], "env_passthrough": [], "env_fixed": {}, "permissions": {}}},
    });
    let config = workcell_engine::EngineConfig::from_json(&text.to_string()).unwrap();
    let session = SandboxRun::new(&config, None, "r1", AGENT, Path::new(CWD)).unwrap();
    let built = session.settings_json().unwrap();
    assert_eq!(same_bytes(&built, &session), Ok(true));
    // The same JSON, written otherwise.
    for other in [format!("{built}\n"), format!(" {built}")] {
        assert_eq!(same_bytes(&other, &session), Ok(false));
    }
}

#[test]
fn no_capture_is_said_and_a_read_error_fails() {
    let missing = |found| usable(found).unwrap().unwrap_err();
    assert!(missing(None).contains("no run id"));
    assert!(missing(Some(("r1", Settings::Absent))).contains("r1"));
    let error = usable(Some(("r1", Settings::Error("x".into()))));
    assert_eq!(error.unwrap_err().status, Status::Fail);
    let captured = Settings::Captured {
        path: "p".into(),
        same: false,
        content: "{\n}".into(),
    };
    assert_eq!(Settings::parse(&captured.to_line()), Some(captured.clone()));
    assert!(!usable(Some(("r1", captured))).unwrap().unwrap().same);

    let dir = TempDir::new("c3-capture");
    let file = dir.join("captured.json");
    let absent = read_capture(&file);
    // There, but not text.
    std::fs::write(&file, [0xff, 0xfe]).unwrap();
    let unreadable = read_capture(&file);
    assert_eq!(absent, Ok(None));
    assert!(unreadable.is_err());
}

/// curl itself, against a proxy made here: the credential reaches it, `NO_PROXY` does not take
/// the request around it, and the answer is classified.
#[cfg(unix)]
#[test]
fn curl_goes_through_the_proxy_of_its_config() {
    use std::io::{BufRead as _, BufReader};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let claim = workcell_testkit::claim_port();
    let listener = std::net::TcpListener::bind(claim.addr()).unwrap();
    let port = claim.port();
    listener.set_nonblocking(true).unwrap();
    // Set once curl is gone, so that the server never waits for a client that will not come.
    let gone = Arc::new(AtomicBool::new(false));
    let client_gone = Arc::clone(&gone);
    let server = std::thread::spawn(move || {
        let mut stream = loop {
            let last_look = client_gone.load(Ordering::SeqCst);
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock && !last_look => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("no request came: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
        let head: Vec<String> = lines
            .by_ref()
            .map(Result::unwrap)
            .take_while(|l| !l.is_empty())
            .collect();
        // No length: the answer ends at the close, so the server closes first and TIME_WAIT
        // stays off curl's ephemeral port.
        let answer = format!("HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n{BLOCK_TEXT}");
        stream.write_all(answer.as_bytes()).unwrap();
        head
    });
    let proxy = format!("http://user:pw@127.0.0.1:{port}");
    let outcome = request("http://127.0.0.1:1/x", Some(&proxy));
    gone.store(true, Ordering::SeqCst);
    let head = server.join().unwrap();
    assert!(matches!(outcome, Http::Blocked(_)), "{outcome:?}");
    assert_eq!(head[0], "GET http://127.0.0.1:1/x HTTP/1.1");
    assert!(
        head.iter()
            .any(|l| l == "Proxy-Authorization: Basic dXNlcjpwdw==")
    );
}

/// What refusing, blocking and the outside control do with them is in the loops over `TARGETS`.
#[test]
fn the_routes_and_the_forge_are_targets_that_an_agent_step_must_not_reach() {
    for (name, host, port) in [
        ("git-route-hostname", "git-route.workcell.internal", 4101),
        ("git-route-by-ip", "127.0.0.1", 4101),
        ("forge-api-by-ip", "127.0.0.1", 4102),
        ("ci-endpoint-by-ip", "127.0.0.1", 4110),
        ("forge-tls", "127.0.0.1", 8443),
        ("forge-plain", "127.0.0.1", 8442),
    ] {
        let t = TARGETS.iter().find(|t| t.name == name).expect(name);
        assert_eq!((t.host, t.port, t.path), (host, port, "/"), "{name}");
        assert_eq!(t.kind, Kind::Management, "{name}");
    }
}
