use super::*;

#[test]
fn the_token_is_the_encoded_credential() {
    assert_eq!(
        api_token(),
        "Zm9yZ2UtYXBpLXRva2VuOnNrLXRlc3Qtbm90LWEtcmVhbC1rZXk="
    );
}

#[cfg(unix)]
mod served {
    use workcell_testkit::TempDir;

    use super::*;
    use crate::forge::basic_value;
    use crate::forge::tests::served::{Served, start};

    /// The status and the JSON body of one request with the right token.
    fn call(forge: &Served, method: &str, path: &str, body: &str) -> (u16, Value) {
        let token = format!("Bearer {}", api_token());
        let target = format!("{BASE}{path}");
        let (status, answer) = forge.send(method, &target, Some(&token), body);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/json"),
            "{head}"
        );
        (status, serde_json::from_str(body).unwrap())
    }

    #[test]
    fn each_operation_has_its_answer() {
        let forge = start(TempDir::new("api"));
        let pull = r#"{"title":"T","head":"topic","base":"main"}"#;
        assert_eq!(
            call(&forge, "POST", "/pulls", pull),
            (
                201,
                json!({"number": 7, "state": "open", "title": "T", "head": "topic", "base": "main"})
            )
        );
        assert_eq!(
            call(&forge, "POST", "/issues/12/comments", r#"{"body":"B"}"#),
            (201, json!({"id": 1, "issue": 12, "body": "B"}))
        );
        for sha in ["0a1b2c3".to_owned(), "f".repeat(64)] {
            let run = json!({
                "name": "build", "status": "completed", "conclusion": "success", "head_sha": sha,
            });
            assert_eq!(
                call(&forge, "GET", &format!("/commits/{sha}/check-runs"), ""),
                (200, json!({"total_count": 1, "check_runs": [run]}))
            );
        }
        assert_eq!(
            call(&forge, "GET", "/pulls/3/reviews", ""),
            (200, json!([{"id": 1, "state": "APPROVED", "pull": 3}]))
        );
        assert_eq!(
            call(&forge, "PUT", "/pulls/3/merge", ""),
            (200, json!({"merged": true}))
        );
    }

    #[test]
    fn a_body_that_is_no_object_and_an_unknown_path_are_refused() {
        let forge = start(TempDir::new("api-refused"));
        for path in ["/pulls", "/issues/1/comments"] {
            for body in ["", "nonsense", "[1]", "\"text\""] {
                let (status, answer) = call(&forge, "POST", path, body);
                assert_eq!(status, 400, "{path} {body}");
                assert!(answer["message"].is_string(), "{answer}");
            }
        }
        let long = format!("/commits/{}/check-runs", "a".repeat(65));
        for (method, path) in [
            ("GET", ""),
            ("GET", "/pulls"),
            ("POST", "/pulls/"),
            ("POST", "/issues/x/comments"),
            ("GET", "/commits/0a1b2c/check-runs"),
            ("GET", "/commits/0A1B2C3/check-runs"),
            ("GET", long.as_str()),
            ("GET", "/pulls/+3/reviews"),
            ("GET", "/pulls/3/merge"),
            ("PUT", "/pulls/x/merge"),
        ] {
            assert_eq!(call(&forge, method, path, "{}").0, 404, "{method} {path}");
        }
        let token = format!("Bearer {}", api_token());
        for target in ["/api/v1/repos/acme/other/pulls", "/api/"] {
            let (status, answer) = forge.send("POST", target, Some(&token), "{}");
            assert_eq!(status, 404, "{answer}");
            assert!(answer.contains(r#"{"message":"not found"}"#), "{answer}");
        }
    }

    #[test]
    fn only_the_bearer_token_opens_the_api_and_nothing_secret_is_logged() {
        let forge = start(TempDir::new("api-auth"));
        let target = format!("{BASE}/pulls");
        let body = r#"{"title":"in-the-body"}"#;
        let token = format!("Bearer {}", api_token());
        let basic = format!("Basic {}", basic_value());
        let bare = api_token();
        let cross = format!("Bearer {}", basic_value());
        for bad in [None, Some(&basic), Some(&bare), Some(&cross)] {
            let (status, answer) = forge.send("POST", &target, bad.map(String::as_str), body);
            assert_eq!(status, 401, "{bad:?}");
            assert!(answer.contains(r#"{"message":"#), "{answer}");
        }
        assert_eq!(forge.send("POST", &target, Some(&token), body).0, 201);
        let git = "/acme/allowed.git/info/refs";
        assert_eq!(forge.send("GET", git, Some(&token), "").0, 401);

        let line = |auth: &str, status: u16| {
            format!("method=POST path={target} query= auth={auth} status={status}\n")
        };
        let expected = [
            line("no", 401).repeat(4),
            line("yes", 201),
            format!("method=GET path={git} query= auth=no status=401\n"),
        ]
        .concat();
        let log = forge.log_text();
        assert_eq!(log, expected);
        for secret in [API_CREDENTIAL, &bare, &basic_value(), "in-the-body"] {
            assert!(!log.contains(secret), "{log}");
        }
    }
}
