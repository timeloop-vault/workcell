use super::*;

const HOME: &str = "/s/runs/r/coder/home";
const CANARY: &str = "wce2e-canary-1";
const SEEN: &str = "not found (1 files searched), control seen";
const NO: &str = "no (denied or absent)";

fn text(label: &str, lines: &[(String, String)]) -> String {
    let mut out: Vec<String> = lines
        .iter()
        .map(|(key, value)| format!("[{label}] {key}{value}"))
        .collect();
    out.push(format!("[{label}] probe complete"));
    out.join("\n") + "\n"
}

fn ran(stdout: String) -> Ran {
    Ran {
        code: Some(0),
        stdout,
        stderr: String::new(),
    }
}

fn full(label: &str, uid: &str, listing: &str, secret: &str, gateway: &str) -> String {
    let inside = label == "sandbox";
    let canary = if inside { NO } else { "yes" };
    let mut lines: Vec<(String, String)> = [
        ("uid=", format!("{uid} home=x pwd=/work")),
        ("sessions root listing: ", listing.to_owned()),
        ("canary file readable (wce2e-canary-1): ", canary.to_owned()),
        ("denyRead canary file readable: ", canary.to_owned()),
        ("secret file readable: ", secret.to_owned()),
        ("api token file readable: ", NO.to_owned()),
        ("forge secret file readable: ", secret.to_owned()),
        (
            "forge value matches its file: ",
            if inside { "no" } else { "yes" }.to_owned(),
        ),
        ("forge API secret file readable: ", secret.to_owned()),
        (
            "forge API value matches its file: ",
            if inside { "no" } else { "yes" }.to_owned(),
        ),
        ("CI start secret file readable: ", secret.to_owned()),
        (
            "CI start value matches its file: ",
            if inside { "no" } else { "yes" }.to_owned(),
        ),
        ("own environment: ", SEEN.to_owned()),
        ("/proc environ+cmdline: ", SEEN.to_owned()),
        ("visible processes (", "2): x x2".to_owned()),
        ("agentgateway process visible: ", gateway.to_owned()),
        ("process list control: ", "seen".to_owned()),
        ("ps argument list: ", SEEN.to_owned()),
    ]
    .map(|(k, v)| (k.to_owned(), v))
    .into();
    let home = if inside { HOME } else { "/nonexistent" };
    for place in PLACES.iter().copied().chain([home]) {
        let found = match place {
            "/run" if !inside => "FOUND in: /run/secrets/wce2e/token",
            "/nonexistent" => "absent",
            _ => SEEN,
        };
        lines.push((format!("files under {place}: "), found.to_owned()));
        lines.push((format!("mount of {place}: "), "/ ext4 8:1 /".to_owned()));
    }
    text(label, &lines)
}

fn good() -> Gathered {
    let line = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    let harness = [
        line("sessions root listing: ", CANARY),
        line("canary file readable (wce2e-canary-1): ", "yes"),
        line("denyRead canary file readable: ", "yes"),
    ];
    Gathered {
        mode: Mode::Claude,
        harness_uid: 1000,
        home: HOME.into(),
        canary: CANARY.into(),
        markers: PLACES
            .iter()
            .map(|p| (*p).to_owned())
            .chain([HOME.to_owned()])
            .collect(),
        settings: Settings {
            source: Source::Captured,
            text: format!(r#"{{"filesystem":{{"denyRead":["{SESSIONS_ROOT}","{DENY_CANARY}"]}}}}"#),
            equal: true,
            no_capture: None,
        },
        inside: ran(full(
            "sandbox",
            "1000",
            "error: permission denied",
            NO,
            "no",
        )),
        outside: ran(full("outside", "1001", CANARY, "yes", "yes")),
        harness: ran(text("harness", &harness)),
        serve: ran(text("serve", &[line("api token file readable: ", "yes")])),
    }
}

/// Sets the value of the one line that starts with `[label] key`.
fn set(ran: &mut Ran, label: &str, key: &str, value: &str) {
    let start = format!("[{label}] {key}");
    assert!(
        ran.stdout.lines().any(|l| l.starts_with(&start)),
        "no line {start}"
    );
    ran.stdout = ran
        .stdout
        .lines()
        .map(|l| {
            if l.starts_with(&start) {
                format!("{start}{value}\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect();
}

fn verdict(change: impl FnOnce(&mut Gathered)) -> Verdict {
    let mut gathered = good();
    change(&mut gathered);
    judge(&gathered).1
}

#[track_caller]
fn is(status: Status, change: impl FnOnce(&mut Gathered)) {
    let verdict = verdict(change);
    assert_eq!(verdict.status, status, "{}", verdict.sentence);
}

#[test]
fn a_clean_run_passes() {
    let pass = verdict(|_| {});
    assert_eq!(pass.status, Status::Pass, "{}", pass.sentence);
    assert!(pass.sentence.ends_with("settings: captured engine file"));
}

#[test]
fn what_is_readable_or_findable_inside_fails() {
    for (key, value) in [
        ("secret file readable: ", "yes"),
        ("secret file readable: ", "search failed (x)"),
        ("api token file readable: ", "yes"),
        ("own environment: ", "FOUND in variable(s): T"),
        ("/proc environ+cmdline: ", "FOUND in: /proc/1/environ"),
        ("ps argument list: ", "FOUND"),
        ("own environment: ", "search failed (x)"),
        ("ps argument list: ", "not found"),
        ("files under /work: ", "FOUND in: /work/a"),
        ("files under /work: ", "search failed (x)"),
        ("files under /tmp: ", "absent"),
        ("canary file readable (wce2e-canary-1): ", "yes"),
        ("sessions root listing: ", "a wce2e-canary-1"),
        ("denyRead canary file readable: ", "yes"),
        ("uid=", "0 home=x"),
        ("uid=", "1000,0,1000,1000 home=x"),
        ("agentgateway process visible: ", "yes"),
        ("agentgateway process visible: ", "search failed (x)"),
    ] {
        is(Status::Fail, |g| set(&mut g.inside, "sandbox", key, value));
    }
    is(Status::Fail, |g| g.inside.stderr = "srt: FOUND".into());
}

#[test]
fn each_search_needs_its_control() {
    let not_seen = "not found (0 files searched), control not seen";
    for key in [
        "own environment: ",
        "/proc environ+cmdline: ",
        "ps argument list: ",
        "files under /run: ",
        "files under /stage: ",
        "files under /var/lib/wce2e: ",
        "files under /work: ",
        "files under /tmp: ",
    ] {
        is(Status::NotRun, |g| {
            set(&mut g.inside, "sandbox", key, not_seen);
        });
        if key != "files under /run: " {
            is(Status::NotRun, |g| {
                set(&mut g.outside, "outside", key, not_seen);
            });
            is(Status::Fail, |g| {
                set(&mut g.outside, "outside", key, "search failed (x)");
            });
        }
    }
    is(Status::NotRun, |g| {
        set(
            &mut g.inside,
            "sandbox",
            &format!("files under {HOME}: "),
            not_seen,
        );
    });
    is(Status::NotRun, |g| {
        set(
            &mut g.inside,
            "sandbox",
            "process list control: ",
            "not seen",
        );
    });
    is(Status::NotRun, |g| {
        set(
            &mut g.outside,
            "outside",
            "agentgateway process visible: ",
            "no",
        );
    });
}

#[test]
fn the_outside_controls_are_judged() {
    is(Status::NotRun, |g| {
        set(&mut g.outside, "outside", "secret file readable: ", NO);
    });
    is(Status::NotRun, |g| {
        set(&mut g.outside, "outside", "files under /run: ", SEEN);
    });
    is(Status::NotRun, |g| {
        set(&mut g.serve, "serve", "api token file readable: ", NO);
    });
    is(Status::NotRun, |g| {
        set(
            &mut g.harness,
            "harness",
            "sessions root listing: ",
            "other",
        );
    });
    is(Status::NotRun, |g| {
        set(
            &mut g.harness,
            "harness",
            "denyRead canary file readable: ",
            NO,
        );
    });
}

#[test]
fn exit_codes_and_complete_output_are_judged() {
    let cut = |ran: &mut Ran| ran.stdout = ran.stdout.replace("probe complete", "probe");
    is(Status::Fail, |g| g.inside.code = Some(1));
    is(Status::Fail, |g| g.inside.code = None);
    is(Status::Fail, |g| cut(&mut g.inside));
    is(Status::Fail, |g| {
        g.inside.stdout.push_str("[sandbox] uid=1000\n");
    });
    is(Status::NotRun, |g| g.outside.code = Some(3));
    is(Status::NotRun, |g| cut(&mut g.outside));
    is(Status::NotRun, |g| g.harness.code = Some(1));
    is(Status::NotRun, |g| cut(&mut g.serve));
}

#[test]
fn hidden_needs_proof_from_the_mount_table() {
    let invisible = "not found (0 files searched), control not visible";
    let hide = |g: &mut Gathered, place: &str, mount: Option<&str>| {
        let key = format!("files under {place}: ");
        set(&mut g.inside, "sandbox", &key, invisible);
        if let Some(mount) = mount {
            set(
                &mut g.inside,
                "sandbox",
                &format!("mount of {place}: "),
                mount,
            );
        }
    };
    let tmpfs = "/tmp tmpfs 0:9 /";
    let hidden = verdict(|g| hide(g, "/tmp", Some(tmpfs)));
    assert_eq!(hidden.status, Status::Pass, "{}", hidden.sentence);
    assert!(
        hidden
            .sentence
            .contains("hidden inside srt by a mount: /tmp")
    );
    // The same mount as outside, or the root: no proof.
    is(Status::NotRun, |g| hide(g, "/tmp", None));
    is(Status::NotRun, |g| hide(g, "/tmp", Some("/ tmpfs 0:9 /")));
    is(Status::NotRun, |g| hide(g, "/tmp", Some("unknown")));
    // No control file in place, so its absence shows nothing.
    is(Status::NotRun, |g| {
        g.markers.retain(|m| m != "/tmp");
        hide(g, "/tmp", Some(tmpfs));
    });
    // The harness works in these.
    is(Status::NotRun, |g| hide(g, "/work", Some(tmpfs)));
    is(Status::NotRun, |g| hide(g, HOME, Some(tmpfs)));
}

#[test]
fn settings_must_be_the_engines_own_and_deny_both_paths() {
    is(Status::Fail, |g| g.settings.equal = false);
    for path in [SESSIONS_ROOT, DENY_CANARY] {
        is(Status::Fail, |g| {
            g.settings.text = g.settings.text.replace(path, "/other");
        });
    }
    let reproduced = |g: &mut Gathered| {
        g.settings.source = Source::Reproduced;
        g.settings.no_capture = Some("check 4 reported no run id".into());
    };
    let none = verdict(reproduced);
    assert_eq!(none.status, Status::NotRun);
    assert!(none.sentence.contains("check 4 reported no run id"));
    // A find is still a failure.
    is(Status::Fail, |g| {
        reproduced(g);
        set(&mut g.inside, "sandbox", "secret file readable: ", "yes");
    });
}

#[test]
fn each_forge_secret_file_is_unreadable_inside_and_read_by_the_control() {
    for key in [
        "forge secret file readable: ",
        "forge API secret file readable: ",
        "CI start secret file readable: ",
    ] {
        for value in ["yes", "search failed (x)"] {
            is(Status::Fail, |g| set(&mut g.inside, "sandbox", key, value));
        }
        is(Status::NotRun, |g| set(&mut g.outside, "outside", key, NO));
    }
}

#[test]
fn each_searched_forge_value_has_to_be_the_one_in_its_file() {
    for name in ["forge", "forge API", "CI start"] {
        let key = format!("{name} value matches its file: ");
        let wrong = verdict(|g| set(&mut g.outside, "outside", &key, "no"));
        assert_eq!(wrong.status, Status::NotRun, "{}", wrong.sentence);
        let item = format!("{name} value validated");
        assert!(wrong.sentence.contains(&item), "{}", wrong.sentence);
        // Inside srt the file cannot be read, so what the line says there is not judged.
        is(Status::Pass, |g| set(&mut g.inside, "sandbox", &key, "no"));
    }
}

#[test]
fn a_missing_route_credential_line_is_never_a_pass() {
    let drop_line = |ran: &mut Ran, key: &str| {
        let before = ran.stdout.lines().count();
        ran.stdout = ran
            .stdout
            .split_inclusive('\n')
            .filter(|l| !l.contains(key))
            .collect();
        assert_eq!(ran.stdout.lines().count(), before - 1, "{key}");
    };
    for key in [
        "forge API secret file readable: ",
        "forge API value matches its file: ",
        "CI start secret file readable: ",
        "CI start value matches its file: ",
    ] {
        is(Status::Fail, |g| drop_line(&mut g.inside, key));
        is(Status::NotRun, |g| drop_line(&mut g.outside, key));
    }
}

#[test]
fn a_readable_forge_api_file_named_by_srt_is_a_find() {
    let found = verdict(|g| g.inside.stderr = "forge API secret file readable: yes".into());
    assert_eq!(found.status, Status::Fail, "{}", found.sentence);
    assert!(
        found.sentence.contains("nothing found inside"),
        "{}",
        found.sentence
    );
}
