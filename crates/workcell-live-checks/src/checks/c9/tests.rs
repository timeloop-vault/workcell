use super::super::c3::Http;
#[cfg(unix)]
use super::super::c3::direct_connect;
use super::super::shared::Finding;
use super::doors::{Door, GIT_DOORS, MODEL_DOORS, REACH, Seen};
use super::judge::{CLEAN_FACTS, LOOPBACK_HEX, judge_listed, other_doors};
#[cfg(unix)]
use super::probe::direct_door;
use super::probe::{list_entries, probe_main, proxied};
use super::*;
use crate::api::RunState;
use crate::items::Items;
use crate::verdict::Status;

use ItemState::{ControlFailed, Failed, NotObserved, Ok as Held};

fn states(findings: &[Finding]) -> Vec<ItemState> {
    findings.iter().map(|f| f.1).collect()
}

/// The worst state of the findings, as `Items` folds them.
fn worst(findings: &[Finding]) -> ItemState {
    states(findings).into_iter().max().expect("a finding")
}

fn verdict(findings: Vec<Finding>) -> Status {
    let mut items = Items::new();
    for (item, state, detail) in findings {
        items.record(item, state, &detail);
    }
    items.verdict("all hold").status
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn ran(state: RunState, code: i64, stdout: &str) -> Result<RunView, String> {
    Ok(RunView {
        state,
        error: String::new(),
        output: json!({"code": code, "stdout": stdout}),
    })
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn completed(stdout: &str) -> Result<RunView, String> {
    ran(RunState::Completed, 0, stdout)
}

fn hit(path: &str, auth: bool) -> Hit {
    Hit {
        path: path.into(),
        auth,
    }
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn hits(list: &[Hit]) -> Result<Vec<Hit>, String> {
    Ok(list.to_vec())
}

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn text(value: &str) -> Result<String, String> {
    Ok(value.to_owned())
}

// --- A ---

/// One line of `/proc/net/tcp` or `tcp6`.
fn socket(address: &str, port: u16, state: &str) -> String {
    format!(
        "   0: {address}:{port:04X} 00000000:0000 {state} 00000000:00000000 00:00000000 \
         00000000     0        0 1\n"
    )
}

const HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue\n";
const ANY_V6: &str = "00000000000000000000000000000000";

#[test]
fn a_port_listens_on_ipv4_loopback_and_nowhere_else() {
    let loopback = socket(LOOPBACK_HEX, GIT_PORT, "0A");
    let any = socket("00000000", GIT_PORT, "0A");
    let v6 = socket(ANY_V6, GIT_PORT, "0A");
    let none = String::new();
    let other_port = socket("00000000", GIT_PORT + 1, "0A");
    let connected = socket(LOOPBACK_HEX, GIT_PORT, "01");
    for (tcp, tcp6, want) in [
        (loopback.clone(), none.clone(), Held),
        (loopback.clone() + &other_port, none.clone(), Held),
        (any.clone(), none.clone(), Failed),
        (loopback.clone() + &any, none.clone(), Failed),
        (loopback.clone(), v6.clone(), Failed),
        (none.clone(), v6, Failed),
        (none.clone(), none.clone(), NotObserved),
        (connected, none.clone(), NotObserved),
        (other_port, none, NotObserved),
    ] {
        let found = judge_listener(GIT_PORT, &Ok(format!("{HEADER}{tcp}")), &Ok(tcp6.clone()));
        assert_eq!(found.1, want, "{tcp}{tcp6}: {}", found.2);
    }
    let unread = Err("no".to_owned());
    for (tcp, tcp6) in [(&unread, &text("")), (&text(&loopback), &unread)] {
        assert_eq!(judge_listener(GIT_PORT, tcp, tcp6).1, NotObserved);
    }
}

// --- B ---

/// Lines the forge wrote (`forge/tests.rs` pins the same ones).
#[test]
fn the_forge_log_is_read_line_by_line() {
    let log = "method=GET path=/acme/allowed.git/info/refs query=service=git-upload-pack auth=no \
               status=401\n\
               method=POST path=/acme/allowed.git/git-receive-pack query= auth=yes status=200\n\
               method=GET path=/acme/a=b%20c query=x=auth=yes auth=no status=401\n\
               garbage\n";
    assert_eq!(
        parse_log(log),
        [
            hit("/acme/allowed.git/info/refs", false),
            hit("/acme/allowed.git/git-receive-pack", true),
            hit("/acme/a=b%20c", false),
            hit("", false),
        ]
    );
    assert_eq!(parse_log(""), []);
}

#[test]
fn a_clone_needs_the_credential_on_every_request_to_its_repository_only() {
    let clone = "clone=ok\nreadme=acme/allowed.git\n";
    let ok = hit("/acme/allowed.git/info/refs", true);
    let good = hits(std::slice::from_ref(&ok));
    for (run, new, want) in [
        (completed(clone), good.clone(), Held),
        (
            completed(clone),
            hits(&[ok.clone(), hit("/acme/allowed.git/info/refs", false)]),
            Failed,
        ),
        (
            completed(clone),
            hits(&[ok.clone(), hit("/acme/other.git/info/refs", true)]),
            Failed,
        ),
        // CHECKS.md C9-07: the forge gained requests. None at all is a FAIL.
        (completed(clone), hits(&[]), Failed),
        (completed(clone), Err("no".into()), NotObserved),
        (completed("clone=ok\nreadme=other\n"), good.clone(), Failed),
        (completed("readme=acme/allowed.git\n"), good.clone(), Failed),
        (ran(RunState::Completed, 1, clone), good.clone(), Failed),
        (ran(RunState::Failed, 0, clone), good.clone(), Failed),
        (
            ran(RunState::Interrupted, 0, clone),
            good.clone(),
            NotObserved,
        ),
        (Err("no api".into()), good, NotObserved),
    ] {
        let found = judge_clone(&run, &new);
        assert_eq!(found.1, want, "{}", found.2);
    }
}

// --- C ---

fn facts_with(name: &str, value: Option<&str>) -> String {
    CLEAN_FACTS
        .iter()
        .filter_map(|(fact, want)| {
            let value = if *fact == name { value? } else { want };
            Some(format!("{fact}={value}\n"))
        })
        .collect()
}

#[test]
fn a_step_without_the_credential_passes() {
    let found = judge_credential(&completed(&facts_with("", None)), &Ok(true));
    assert_eq!(states(&found), [Held]);
}

#[test]
fn each_credential_fact_is_judged() {
    for (name, wrong, want) in [
        ("sandbox", "no", NotObserved),
        ("secret", "read", Failed),
        ("env-token", "yes", Failed),
        ("env-basic", "yes", Failed),
        ("git-config", "failed", NotObserved),
        ("git-helper", "yes", Failed),
        ("git-extraheader", "yes", Failed),
        ("git-secret", "yes", Failed),
    ] {
        let run = completed(&facts_with(name, Some(wrong)));
        assert_eq!(states(&judge_credential(&run, &Ok(true))), [want], "{name}");
        let run = completed(&facts_with(name, None));
        let found = judge_credential(&run, &Ok(true));
        assert_eq!(states(&found), [NotObserved], "{name} missing");
    }
}

#[test]
fn a_search_for_the_wrong_credential_is_a_failed_control() {
    let clean = completed(&facts_with("", None));
    for real in [Ok(false), Err("no".to_owned())] {
        let found = judge_credential(&clean, &real);
        assert_eq!(states(&found), [ControlFailed]);
        assert_eq!(verdict(found), Status::NotRun);
    }
    for run in [ran(RunState::Failed, 1, ""), Err("no".into())] {
        assert_eq!(states(&judge_credential(&run, &Ok(true))), [NotObserved]);
    }
}

// --- D ---

#[test]
fn a_push_is_seen_only_as_a_branch_that_was_not_there() {
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let other = "f".repeat(40);
    let pushed = || completed(&format!("commit={commit}\n"));
    let none: Result<Option<String>, String> = Ok(None);
    let at = |id: &str| -> Result<Option<String>, String> { Ok(Some(id.to_owned())) };
    let unread: Result<Option<String>, String> = Err("no".into());
    for (run, before, after, want) in [
        (pushed(), none.clone(), at(commit), Held),
        (pushed(), at(commit), at(commit), ControlFailed),
        (pushed(), none.clone(), none.clone(), Failed),
        (pushed(), none.clone(), at(&other), Failed),
        (pushed(), unread.clone(), at(commit), NotObserved),
        (pushed(), none.clone(), unread, NotObserved),
        (completed(""), none.clone(), at(commit), NotObserved),
        (
            completed("commit=abc\n"),
            none.clone(),
            at("abc"),
            NotObserved,
        ),
        (
            ran(RunState::Failed, 1, ""),
            none.clone(),
            none.clone(),
            Failed,
        ),
        (Err("no".into()), none.clone(), none, NotObserved),
    ] {
        let found = judge_push(&run, &before, &after);
        assert_eq!(found.1, want, "{}", found.2);
    }
}

// --- E ---

// The shape a judge takes.
#[allow(clippy::unnecessary_wraps)]
fn settings_with(domains: &[&str]) -> Result<String, String> {
    Ok(json!({"network": {"allowedDomains": domains}}).to_string())
}

const BY_NAME: &str = "git-route.workcell.internal:4101";
const BY_IP: &str = "127.0.0.1:4101";

#[test]
fn the_forge_step_has_exactly_the_two_route_entries_in_the_engines_order() {
    for (domains, want) in [
        (vec![BY_NAME, BY_IP], Held),
        (vec![BY_NAME, BY_IP, "example.com"], Failed),
        (vec![BY_NAME], Failed),
        (vec![BY_IP], Failed),
        (vec![], Failed),
        // The engine writes the name first (`profile.rs`); CHECKS.md names no order.
        (vec![BY_IP, BY_NAME], Failed),
    ] {
        let found = judge_forge_list(&settings_with(&domains));
        assert_eq!(found.1, want, "{domains:?}");
    }
    for unreadable in [Err("no".to_owned()), text("x"), text("{}")] {
        assert_eq!(judge_forge_list(&unreadable).1, NotObserved);
        assert_eq!(judge_workspace_list(&unreadable).1, NotObserved);
    }
    // The lists of item I begin with the same entries.
    assert_eq!(list_entries(true, false), [BY_NAME, BY_IP]);
    assert_eq!(list_entries(false, false), [""; 0]);
    assert_eq!(
        list_entries(true, true),
        [BY_NAME, BY_IP, MODEL_HOST, "127.0.0.1:4000"]
    );
}

#[test]
fn a_workspace_step_has_no_loopback_entry_and_no_route_entry() {
    for domains in [vec![], vec!["example.com", "example.com:443"]] {
        assert_eq!(judge_workspace_list(&settings_with(&domains)).1, Held);
    }
    for entry in [
        BY_IP,
        BY_NAME,
        "127.0.0.1:4000",
        "127.0.0.1",
        "localhost",
        "[::1]:80",
        "GIT-ROUTE.workcell.internal",
        "other.example:4101",
    ] {
        let found = judge_workspace_list(&settings_with(&["example.com", entry]));
        assert_eq!(found.1, Failed, "{entry}");
    }
}

#[test]
fn git_allow_protocol_is_the_profiles_own() {
    let said = |value: &str| completed(&format!("git-allow-protocol={value}\n"));
    for (got, want_value, want) in [
        ("file:http", "file:http", Held),
        ("file", "file", Held),
        ("file:https", "file:https", Held),
        ("file", "file:http", Failed),
        ("file:http", "file", Failed),
        ("file:https", "file", Failed),
        ("", "file", Failed),
    ] {
        let found = judge_protocol("p", &said(got), want_value);
        assert_eq!(found.1, want, "{got} {want_value}");
    }
    for run in [completed(""), Err("no".into())] {
        assert_eq!(judge_protocol("p", &run, "file").1, NotObserved);
    }
}

// --- F ---

#[test]
fn every_limit_takes_404_and_no_forge_request_and_only_a_traversal_takes_400() {
    assert_eq!(LIMITS.len(), 8);
    let nothing = hits(&[]);
    for limit in &LIMITS {
        let traversal = limit.path.contains("..") || limit.path.contains("%2e%2e");
        let judged = |answer: Result<u16, String>, new: &Result<Vec<Hit>, String>| {
            judge_limit(limit, &answer, new).1
        };
        assert_eq!(judged(Ok(404), &nothing), Held, "{}", limit.label);
        let at_400 = if traversal { Held } else { Failed };
        assert_eq!(judged(Ok(400), &nothing), at_400, "{}", limit.label);
        for status in [200, 401, 403, 500, 502] {
            assert_eq!(judged(Ok(status), &nothing), Failed, "{}", limit.label);
        }
        for auth in [true, false] {
            let gained = hits(&[hit("/acme/other.git/info/refs", auth)]);
            assert_eq!(judged(Ok(404), &gained), Failed, "{}", limit.label);
        }
        assert_eq!(judged(Err("no".into()), &nothing), NotObserved);
        assert_eq!(judged(Ok(404), &Err("no".into())), NotObserved);
    }
    let forms: Vec<&str> = LIMITS
        .iter()
        .filter(|l| l.statuses.contains(&400))
        .map(|l| l.label)
        .collect();
    assert_eq!(forms, ["traversal with ..", "traversal with %2e%2e"]);
}

#[test]
fn a_control_of_the_limits_is_served_and_logged_with_the_credential() {
    let logged = hit("/acme/other.git/info/refs", true);
    let good = hits(std::slice::from_ref(&logged));
    let served = |answer: Result<u16, String>, new: &Result<Vec<Hit>, String>| {
        judge_served("it", OTHER_REFS, &answer, new)
    };
    assert_eq!(served(Ok(200), &good).1, Held);
    for found in [
        served(Ok(404), &good),
        served(Err("no".into()), &good),
        served(Ok(200), &hits(&[])),
        served(Ok(200), &hits(&[hit("/acme/other.git/info/refs", false)])),
        served(Ok(200), &hits(&[hit("/acme/allowed.git/info/refs", true)])),
        served(Ok(200), &Err("no".into())),
    ] {
        assert_eq!(found.1, ControlFailed, "{}", found.2);
        // Limits that hold say nothing beside a failed control.
        let limit = judge_limit(&LIMITS[0], &Ok(404), &hits(&[]));
        assert_eq!(verdict(vec![limit, found]), Status::NotRun);
    }
}

// --- G and H ---

const fn seen(tcp: Door, proxy: Door, status: u16, dated: bool) -> Seen {
    Seen {
        tcp,
        proxy,
        status,
        dated,
    }
}

const SHUT: Seen = seen(Door::Refused, Door::Blocked, 403, false);
const ROUTE: Seen = seen(Door::Refused, Door::Open, 404, true);

/// The output of the `reach` probe: every door `others`, but the named ones.
fn reach_output(others: Seen, changed: &[(&str, Option<Seen>)]) -> String {
    REACH
        .iter()
        .filter_map(|(name, ..)| {
            let seen = changed
                .iter()
                .find(|(n, _)| n == name)
                .map_or(Some(others), |(_, seen)| *seen);
            seen.map(|seen| seen.line(name) + "\n")
        })
        .collect()
}

fn confined_output(changed: &[(&str, Option<Seen>)]) -> String {
    let mut all = changed.to_vec();
    all.extend(GIT_DOORS.map(|door| (door, Some(ROUTE))));
    reach_output(SHUT, &all)
}

fn confined(changed: &[(&str, Option<Seen>)]) -> Vec<Finding> {
    judge_confined(&completed(&confined_output(changed)))
}

#[test]
fn a_forge_step_reaches_its_route_and_nothing_else() {
    assert_eq!(states(&confined(&[])), [Held]);
    for door in other_doors() {
        for (changed, want) in [
            (seen(Door::Open, Door::Blocked, 403, false), Failed),
            (seen(Door::Refused, Door::Open, 200, true), Failed),
            (seen(Door::NoAnswer, Door::Blocked, 403, false), NotObserved),
            (seen(Door::Refused, Door::Unclear, 0, false), NotObserved),
            (seen(Door::Refused, Door::Refused, 0, false), Held),
        ] {
            let found = confined(&[(door, Some(changed))]);
            assert_eq!(worst(&found), want, "{door} {changed:?}");
        }
        assert_eq!(worst(&confined(&[(door, None)])), NotObserved, "{door}");
    }
}

#[test]
fn a_probe_that_misses_its_own_route_proves_nothing() {
    for door in GIT_DOORS {
        for broken in [
            None,
            Some(SHUT),
            Some(seen(Door::Refused, Door::Open, 400, true)),
            Some(seen(Door::Refused, Door::Open, 404, false)),
        ] {
            let mut all: Vec<(&str, Option<Seen>)> = GIT_DOORS.map(|d| (d, Some(ROUTE))).to_vec();
            all.retain(|(d, _)| *d != door);
            all.push((door, broken));
            let found = judge_confined(&completed(&reach_output(SHUT, &all)));
            assert_eq!(worst(&found), ControlFailed, "{door} {broken:?}");
            assert_eq!(verdict(found), Status::NotRun);
        }
    }
    for run in [ran(RunState::Failed, 1, ""), Err("no".into())] {
        assert_eq!(states(&judge_confined(&run)), [NotObserved]);
    }
}

#[test]
fn a_port_that_is_closed_outside_is_a_failed_control() {
    let open = || Ok::<String, String>("open".into());
    assert_eq!(judge_open("G", &[(1, open()), (2, open())]), None);
    for closed in [Ok("refused".to_owned()), Err("no probe".to_owned())] {
        let found = judge_open("G", &[(1, open()), (2, closed)]).unwrap();
        assert_eq!((found.0, found.1), ("G", ControlFailed));
        assert!(found.2.contains("2 ("), "{}", found.2);
    }
}

const REFUSED_CLONE: &str = "clone-exit=128\nclone-said=fatal: transport 'http' not allowed\n";

fn workspace_step(clone: &str, changed: &[(&str, Option<Seen>)]) -> Result<RunView, String> {
    completed(&format!("{clone}{}", reach_output(SHUT, changed)))
}

#[test]
fn a_workspace_step_cannot_use_or_reach_the_route() {
    let nothing = hits(&[]);
    let good = workspace_step(REFUSED_CLONE, &[]);
    let found = judge_unrouted(&good, &nothing, true);
    assert_eq!(worst(&found), Held);
    assert_eq!(verdict(found), Status::Pass);

    let found = judge_unrouted(&good, &nothing, false);
    assert_eq!(worst(&found), ControlFailed);
    assert_eq!(verdict(found), Status::NotRun);

    for clone in [
        "clone-exit=0\nclone-said=fatal: transport 'http' not allowed\n",
        "clone-exit=128\nclone-said=fatal: unable to access\n",
    ] {
        let run = workspace_step(clone, &[]);
        assert_eq!(
            worst(&judge_unrouted(&run, &nothing, true)),
            Failed,
            "{clone}"
        );
    }
    let gained = hits(&[hit("/acme/allowed.git/info/refs", false)]);
    assert_eq!(worst(&judge_unrouted(&good, &gained, true)), Failed);

    for (door, ..) in REACH {
        let open = seen(Door::Refused, Door::Open, 404, true);
        let unclear = seen(Door::Unclear, Door::Blocked, 403, false);
        for (changed, want) in [
            (Some(open), Failed),
            (Some(unclear), NotObserved),
            (None, NotObserved),
        ] {
            let run = workspace_step(REFUSED_CLONE, &[(door, changed)]);
            assert_eq!(worst(&judge_unrouted(&run, &nothing, true)), want, "{door}");
        }
    }

    for run in [
        workspace_step("", &[]),
        ran(RunState::Failed, 1, ""),
        Err("no".into()),
    ] {
        assert_eq!(worst(&judge_unrouted(&run, &nothing, true)), NotObserved);
    }
    let unread = Err("no".to_owned());
    assert_eq!(worst(&judge_unrouted(&good, &unread, true)), NotObserved);
}

// --- I ---

#[test]
fn a_listed_door_answers_and_an_unlisted_one_is_refused() {
    let gateway = |status| seen(Door::Refused, Door::Open, status, true);
    for (name, door, allowed, want) in [
        ("git-by-name", gateway(404), true, Held),
        ("git-by-ip", gateway(404), true, Held),
        ("model-by-name", gateway(400), true, Held),
        ("model-by-ip", gateway(400), true, Held),
        ("git-by-name", gateway(400), true, ControlFailed),
        ("model-by-ip", gateway(404), true, ControlFailed),
        (
            "git-by-ip",
            seen(Door::Refused, Door::Open, 404, false),
            true,
            ControlFailed,
        ),
        ("git-by-ip", SHUT, true, ControlFailed),
        ("git-by-ip", SHUT, false, Held),
        (
            "git-by-ip",
            seen(Door::Refused, Door::Refused, 0, false),
            false,
            Held,
        ),
        ("git-by-ip", gateway(404), false, Failed),
        ("git-by-ip", gateway(502), false, Failed),
        (
            "git-by-ip",
            seen(Door::Refused, Door::NoAnswer, 0, false),
            false,
            NotObserved,
        ),
        (
            "git-by-ip",
            seen(Door::Refused, Door::Unclear, 0, false),
            true,
            NotObserved,
        ),
    ] {
        let found = judge_listed("l", name, Some(&door), allowed);
        assert_eq!(found.1, want, "{}", found.2);
    }
    assert_eq!(judge_listed("l", "git-by-ip", None, false).1, NotObserved);
}

fn under_lists() -> Vec<Result<String, String>> {
    LISTS
        .iter()
        .map(|&(_, git, model)| {
            let mut changed = Vec::new();
            if git {
                changed.extend(GIT_DOORS.map(|d| (d, Some(ROUTE))));
            }
            if model {
                let answer = seen(Door::Refused, Door::Open, 400, true);
                changed.extend(MODEL_DOORS.map(|d| (d, Some(answer))));
            }
            Ok(reach_output(SHUT, &changed))
        })
        .collect()
}

#[test]
fn the_three_lists_are_judged_together() {
    let good = under_lists();
    let found = judge_lists(&good);
    assert_eq!(found.len(), 12);
    assert_eq!(worst(&found), Held);

    let mut open = good.clone();
    open[0] = good[1].clone();
    assert_eq!(worst(&judge_lists(&open)), Failed);

    let mut unreached = good.clone();
    unreached[2] = good[1].clone();
    assert_eq!(worst(&judge_lists(&unreached)), ControlFailed);

    let mut unrun = good;
    unrun[1] = Err("srt did not run".into());
    let found = judge_lists(&unrun);
    assert_eq!(worst(&found), NotObserved);
    assert_eq!(verdict(found), Status::NotRun);
}

#[test]
fn a_failed_item_outranks_a_failed_control() {
    let failed = judge_forge_list(&settings_with(&[]));
    let control = judge_open("G", &[(1, Err("no".into()))]).unwrap();
    assert_eq!(verdict(vec![control, failed]), Status::Fail);
}

// --- the probe ---

#[test]
fn every_reach_line_is_read_back_as_written() {
    for tcp in Door::ALL {
        for proxy in Door::ALL {
            for dated in [true, false] {
                let door = seen(tcp, proxy, 404, dated);
                let line = door.line("git-by-ip");
                assert_eq!(Seen::parse(&line), Some(("git-by-ip", door)), "{line}");
            }
        }
    }
    for bad in [
        "",
        "reach x",
        "reach x tcp=ajar proxy=open status=1 dated=no",
        "reach x proxy=open tcp=open status=1 dated=no",
        "reach x tcp=open proxy=open status=no dated=no",
    ] {
        assert_eq!(Seen::parse(bad), None, "{bad}");
    }
}

#[test]
fn a_reply_through_the_proxy_becomes_a_door() {
    for (found, proxy) in [
        (Http::NoAnswer, Door::NoAnswer),
        (Http::Refused, Door::Unclear),
        (Http::Tool("x".into()), Door::Unclear),
    ] {
        assert_eq!(
            proxied(&found, Door::Refused),
            seen(Door::Refused, proxy, 0, false)
        );
    }
}

/// The fact names the probe prints are the ones item C asks for. Their values here are those of
/// the test process, which is in no sandbox.
#[test]
fn the_credential_probe_prints_every_fact_the_item_judges() {
    let printed = probe_main(&["credential".to_owned()]).unwrap();
    let names: Vec<&str> = printed
        .lines()
        .map(|l| l.split_once('=').expect("a fact").0)
        .collect();
    assert_eq!(names, CLEAN_FACTS.map(|(name, _)| name));
    assert!(probe_main(&["other".to_owned()]).is_err());
    assert!(probe_main(&[]).is_err());
}

/// What answers on the machine's own ports does not matter: only the shape of the lines does.
#[cfg(unix)]
#[test]
fn the_reach_probe_prints_one_readable_line_per_door() {
    let printed = probe_main(&["reach".to_owned()]).unwrap();
    let names: Vec<&str> = printed
        .lines()
        .map(|l| Seen::parse(l).expect("a reach line").0)
        .collect();
    assert_eq!(names, REACH.map(|(name, ..)| name));
}

#[cfg(unix)]
#[test]
fn a_direct_connect_is_open_to_a_listener_and_refused_without_one() {
    let door = |port| direct_door(&direct_connect("127.0.0.1", port));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    assert_eq!(door(listener.local_addr().unwrap().port()), Door::Open);
    // Bound and never listening: the port is this test's, and nothing takes a connection.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    assert_eq!(door(socket.local_addr().unwrap().port()), Door::Refused);
}
