use super::*;

#[test]
fn the_token_is_the_encoded_credential_and_the_paths_are_its_own() {
    assert_eq!(
        ci_token(),
        "Y2ktc3RhcnQtdG9rZW46c2stdGVzdC1ub3QtYS1yZWFsLWtleQ=="
    );
    assert!(serves(BASE));
    assert!(serves(&format!("{BASE}/actions/runs")));
    assert!(!serves(&format!("{BASE}-other/actions/runs")));
    assert!(!serves("/api/v1/repos/acme/allowed/pulls"));
}

#[cfg(unix)]
mod served {
    use workcell_testkit::TempDir;

    use super::*;
    use crate::forge::tests::served::{Served, start};
    use crate::forge::{api_token, basic_value};

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    /// The status and the JSON body of one request with the right token.
    fn call(forge: &Served, method: &str, path: &str, body: &str) -> (u16, Value) {
        let token = format!("Bearer {}", ci_token());
        let target = format!("{BASE}/actions{path}");
        let (status, answer) = forge.send(method, &target, Some(&token), body);
        let (_, body) = answer.split_once("\r\n\r\n").unwrap();
        (status, serde_json::from_str(body).unwrap())
    }

    fn dispatch(forge: &Served, request: &str) -> (u16, Value) {
        let body = json!({
            "ref": "main",
            "return_run_details": true,
            "inputs": { "commit": COMMIT, "request": request },
        });
        let path = "/workflows/build.yml/dispatches";
        call(forge, "POST", path, &body.to_string())
    }

    fn get(forge: &Served, path: &str) -> Value {
        let (status, body) = call(forge, "GET", path, "");
        assert_eq!(status, 200, "{path} {body}");
        body
    }

    fn run(id: u64, status: &str, conclusion: Option<&str>) -> Value {
        json!({ "id": id, "status": status, "conclusion": conclusion })
    }

    fn steps(forge: &Served, id: u64) -> Value {
        get(forge, &format!("/runs/{id}/jobs"))["jobs"][0]["steps"].take()
    }

    fn result(sha: &str) -> Value {
        let name = format!("result sha={sha} artifact={DIGEST}");
        json!({ "name": name, "conclusion": "success" })
    }

    #[test]
    fn a_run_is_started_listed_read_and_gives_its_result() {
        let forge = start(TempDir::new("ci"));
        assert_eq!(
            get(&forge, "/runs"),
            json!({"total_count": 0, "workflow_runs": []})
        );
        assert_eq!(
            dispatch(&forge, "one"),
            (200, json!({"workflow_run_id": 4201}))
        );
        assert_eq!(
            dispatch(&forge, "two"),
            (200, json!({"workflow_run_id": 4202}))
        );
        let listed = |id: u64, title: &str| {
            json!({
                "id": id, "display_title": title, "status": "in_progress", "conclusion": null,
            })
        };
        let list = json!({
            "total_count": 2,
            "workflow_runs": [listed(4202, "two"), listed(4201, "one")],
        });
        // Listing twice, and reading the jobs and artifacts, moves no run on.
        assert_eq!(
            get(&forge, "/runs?event=workflow_dispatch&per_page=20"),
            list
        );
        assert_eq!(get(&forge, "/runs"), list);
        let building = json!([{ "name": "build", "conclusion": null }]);
        assert_eq!(steps(&forge, 4201), building);
        let none = json!({"total_count": 0, "artifacts": []});
        assert_eq!(get(&forge, "/runs/4201/artifacts"), none);

        assert_eq!(get(&forge, "/runs/4201"), run(4201, "in_progress", None));
        assert_eq!(steps(&forge, 4201), building);
        assert_eq!(get(&forge, "/runs/4201/artifacts"), none);
        for _ in 0..2 {
            assert_eq!(
                get(&forge, "/runs/4201"),
                run(4201, "completed", Some("success"))
            );
        }
        let built = json!({ "name": "build", "conclusion": "success" });
        assert_eq!(steps(&forge, 4201), json!([built, result(COMMIT)]));
        assert_eq!(
            get(&forge, "/runs/4201/artifacts"),
            json!({
                "total_count": 1,
                "artifacts": [{ "id": 4201, "name": "app", "digest": DIGEST }],
            })
        );
        assert_eq!(get(&forge, "/runs/4202"), run(4202, "in_progress", None));
    }

    #[test]
    fn a_run_is_cancelled_only_before_it_is_completed() {
        let forge = start(TempDir::new("ci-cancel"));
        for request in ["unread", "read", "done"] {
            assert_eq!(dispatch(&forge, request).0, 200);
        }
        get(&forge, "/runs/4202");
        get(&forge, "/runs/4203");
        get(&forge, "/runs/4203");
        // Answered, and changes nothing.
        let forced = |id: u64| call(&forge, "POST", &format!("/runs/{id}/force-cancel"), "");
        assert_eq!(forced(4201), (202, json!({})));
        assert_eq!(
            get(&forge, "/runs")["workflow_runs"][2]["status"],
            "in_progress"
        );

        let cancel = |id: u64| call(&forge, "POST", &format!("/runs/{id}/cancel"), "");
        for id in [4201, 4202] {
            assert_eq!(cancel(id), (202, json!({})));
            assert_eq!(cancel(id).0, 409);
            assert_eq!(
                get(&forge, &format!("/runs/{id}")),
                run(id, "completed", Some("cancelled"))
            );
            assert_eq!(
                steps(&forge, id),
                json!([{ "name": "build", "conclusion": "cancelled" }])
            );
            assert_eq!(
                get(&forge, &format!("/runs/{id}/artifacts")),
                json!({"total_count": 0, "artifacts": []})
            );
        }
        assert_eq!(cancel(4203).0, 409);
        assert_eq!(forced(4203).0, 202);
        assert_eq!(
            get(&forge, "/runs/4203"),
            run(4203, "completed", Some("success"))
        );
    }

    #[test]
    fn a_marked_request_gets_a_result_for_another_commit() {
        let forge = start(TempDir::new("ci-wrong"));
        dispatch(&forge, &format!("run-{WRONG_COMMIT_MARKER}-1"));
        get(&forge, "/runs/4201");
        get(&forge, "/runs/4201");
        assert_eq!(steps(&forge, 4201)[1], result(&"0".repeat(40)));
    }

    #[test]
    fn a_bad_start_makes_no_run_and_an_unknown_path_is_refused() {
        let forge = start(TempDir::new("ci-refused"));
        let good = json!({ "ref": "main", "inputs": { "commit": COMMIT, "request": "r" } });
        let mut bad = vec![String::new(), "nonsense".to_owned(), "[1]".to_owned()];
        for (pointer, value) in [
            ("/ref", json!(null)),
            ("/ref", json!(1)),
            ("/inputs", json!(null)),
            ("/inputs/commit", json!(null)),
            ("/inputs/commit", json!(&COMMIT[1..])),
            ("/inputs/commit", json!(format!("{COMMIT}0"))),
            ("/inputs/commit", json!(COMMIT.to_uppercase())),
            ("/inputs/request", json!("")),
            ("/inputs/request", json!(1)),
        ] {
            let mut body = good.clone();
            *body.pointer_mut(pointer).unwrap() = value;
            bad.push(body.to_string());
        }
        for body in bad {
            let path = "/workflows/build.yml/dispatches";
            assert_eq!(call(&forge, "POST", path, &body).0, 400, "{body}");
        }
        assert_eq!(get(&forge, "/runs")["total_count"], 0);
        dispatch(&forge, "r");
        for (method, path) in [
            ("GET", ""),
            ("POST", "/runs"),
            ("POST", "/workflows/other.yml/dispatches"),
            ("GET", "/runs/1"),
            ("GET", "/runs/1/jobs"),
            ("POST", "/runs/1/cancel"),
            ("POST", "/runs/1/force-cancel"),
            ("GET", "/runs/+4201"),
            ("GET", "/runs/4201/logs"),
            ("POST", "/runs/4201"),
            ("GET", "/runs/4201/cancel"),
        ] {
            assert_eq!(call(&forge, method, path, "{}").0, 404, "{method} {path}");
        }
    }

    #[test]
    fn each_credential_opens_only_its_own_paths() {
        let forge = start(TempDir::new("ci-auth"));
        let ci = format!("Bearer {}", ci_token());
        let api = format!("Bearer {}", api_token());
        let basic = format!("Basic {}", basic_value());
        let runs = format!("{BASE}/actions/runs");
        let pulls = "/api/v1/repos/acme/allowed/pulls/3/reviews";
        let git = "/acme/allowed.git/info/refs";
        let status = |target: &str, value: Option<&str>| forge.send("GET", target, value, "").0;
        for bad in [None, Some(api.as_str()), Some(basic.as_str())] {
            assert_eq!(status(&runs, bad), 401, "{bad:?}");
        }
        assert_eq!(status(&runs, Some(&ci)), 200);
        assert_eq!(status(pulls, Some(&ci)), 401);
        assert_eq!(status(git, Some(&ci)), 401);
        for second in [ci.as_str(), api.as_str()] {
            let both = format!("{ci}\r\nAuthorization: {second}");
            assert_eq!(status(&runs, Some(&both)), 401, "{second}");
        }
        let log = forge.log_text();
        let allowed = format!("method=GET path={runs} query= auth=yes status=200\n");
        assert!(log.contains(&allowed), "{log}");
        for secret in [CI_CREDENTIAL, &ci_token()] {
            assert!(!log.contains(secret), "{log}");
        }
    }
}
