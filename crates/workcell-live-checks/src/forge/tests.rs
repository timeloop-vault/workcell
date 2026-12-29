use super::*;

fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

#[test]
fn base64_follows_rfc_4648() {
    for (from, to) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(base64(from.as_bytes()), to, "{from}");
    }
    assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
    assert_eq!(basic_value(), base64(CREDENTIAL.as_bytes()));
    assert!(CREDENTIAL.ends_with(&format!(":{}", token())));
}

#[test]
fn a_cgi_response_gives_its_status_headers_and_body() {
    let (status, headers, body) =
        parse_cgi(b"Status: 404 Not Found\r\nContent-Type: a/b\r\n\r\nx\n\ny").unwrap();
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers.get(CONTENT_TYPE).unwrap(), "a/b");
    assert_eq!(body, b"x\n\ny");
    let (status, ..) = parse_cgi(b"Content-Type: a/b\n\n").unwrap();
    assert_eq!(status, StatusCode::OK);
    for bad in [
        &b"Content-Type: a/b\r\n"[..],
        b"no colon\n\n",
        b"Status: x\n\n",
    ] {
        assert!(parse_cgi(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn serve_and_init_refuse_what_they_cannot_use() {
    let refused = |args: &[&str]| matches!(serve(&words(args)), Err(ForgeError::Arguments(_)));
    assert!(refused(&[]));
    assert!(refused(&["--listen", "127.0.0.1:0", "--root", "r"]));
    assert!(refused(&[
        "--listen", "nonsense", "--root", "r", "--log", "l"
    ]));
    // Refused before anything is opened or bound.
    for wide in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        assert!(
            refused(&["--listen", wide, "--root", "r", "--log", "l"]),
            "{wide}"
        );
    }
    assert!(matches!(init(&[]), Err(ForgeError::Arguments(_))));
    assert!(clean(&[]).is_err());
    assert_eq!(
        serve_args("127.0.0.1:1", "r", "l"),
        [
            "forge",
            "--listen",
            "127.0.0.1:1",
            "--root",
            "r",
            "--log",
            "l"
        ]
    );
}

#[cfg(unix)]
pub(super) mod served {
    use std::io::Read as _;
    use std::net::{Ipv4Addr, TcpStream};

    use workcell_testkit::{PortClaim, TempDir, claim_port};

    use super::*;

    fn has(program: &str, version: &str) -> bool {
        Command::new(program).arg(version).output().is_ok()
    }

    /// The forge's own router on a port of the test's own, over repositories made by [`init`].
    pub(in crate::forge) struct Served {
        pub(in crate::forge) root: PathBuf,
        log: PathBuf,
        // Dropped before the directory it serves.
        _runtime: tokio::runtime::Runtime,
        // Dropped after the server that listens on it.
        claim: PortClaim,
        temp: TempDir,
    }

    pub(in crate::forge) fn served(name: &str) -> Served {
        let temp = TempDir::new(name);
        let root = temp.join("repos");
        init(&words(&["--root", root.to_str().unwrap()])).unwrap();
        start(temp)
    }

    /// The router without repositories, which needs no git.
    pub(in crate::forge) fn start(temp: TempDir) -> Served {
        let root = temp.join("repos");
        let log = temp.join("requests.log");
        let forge = Arc::new(Forge {
            root: root.clone(),
            expected: format!("Basic {}", basic_value()),
            api_expected: format!("Bearer {}", api_token()),
            ci_expected: format!("Bearer {}", ci_token()),
            ci: ci::Ci::default(),
            log: Mutex::new(open_log(&log).unwrap()),
        });
        // Bound before the server starts, so a connect needs no wait.
        let claim = claim_port();
        let listener = TcpListener::bind(claim.addr()).unwrap();
        listener.set_nonblocking(true).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_io()
            .build()
            .unwrap();
        let listener = {
            let _inside = runtime.enter();
            tokio::net::TcpListener::from_std(listener).unwrap()
        };
        let router = Router::new().fallback(handle).with_state(forge);
        runtime.spawn(async move { axum::serve(listener, router).await });
        Served {
            root,
            log,
            _runtime: runtime,
            claim,
            temp,
        }
    }

    impl Served {
        /// The status and the whole answer of one request, its target as written.
        fn ask(&self, target: &str, authorization: Option<&str>) -> (u16, String) {
            self.send("GET", target, authorization, "")
        }

        /// As [`Self::ask`], with a method and a body.
        pub(in crate::forge) fn send(
            &self,
            method: &str,
            target: &str,
            authorization: Option<&str>,
            body: &str,
        ) -> (u16, String) {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.claim.port())).unwrap();
            let header =
                authorization.map_or_default(|value| format!("Authorization: {value}\r\n"));
            let request = format!(
                "{method} {target} HTTP/1.1\r\nHost: forge\r\nConnection: close\r\n{header}\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).unwrap();
            let answer = String::from_utf8_lossy(&answer).into_owned();
            let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
            (status, answer)
        }

        pub(in crate::forge) fn log_text(&self) -> String {
            std::fs::read_to_string(&self.log).unwrap()
        }

        fn log_has_no_credential(&self) {
            let log = self.log_text();
            for secret in [CREDENTIAL.to_owned(), token(), basic_value()] {
                assert!(!log.contains(&secret), "{log}");
            }
        }
    }

    fn right() -> String {
        format!("Basic {}", basic_value())
    }

    const REFS: &str = "/acme/allowed.git/info/refs?service=git-upload-pack";

    #[test]
    fn each_repository_has_one_commit_and_takes_pushes() {
        if !has("git", "--version") {
            return; // No git on PATH: there is nothing to make a repository with.
        }
        let temp = TempDir::new("init");
        init(&words(&["--root", temp.path().to_str().unwrap()])).unwrap();
        for name in ["acme/allowed.git", "acme/other.git"] {
            let dir = temp.join(name);
            let read = |args: &[&str]| {
                let out = git()
                    .arg("--git-dir")
                    .arg(&dir)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{args:?}");
                String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
            };
            assert_eq!(read(&["rev-list", "--count", "--all"]), "1");
            assert_eq!(read(&["cat-file", "-p", "main:README"]), name);
            assert_eq!(read(&["config", "http.receivepack"]), "true");
        }
    }

    #[test]
    fn a_second_authorization_header_is_refused_beside_the_right_one() {
        let forge = start(TempDir::new("two-authorizations"));
        let right = format!("Bearer {}", api_token());
        let other = "Bearer x";
        let path = "/api/v1/repos/acme/allowed/pulls/3/reviews";
        let ask = |value: &str| forge.send("GET", path, Some(value), "").0;
        assert_eq!(ask(&right), 200);
        for (first, second) in [(right.as_str(), other), (other, right.as_str())] {
            // `send` writes the value as it is, so this is a second header line.
            let both = format!("{first}\r\nAuthorization: {second}");
            assert_eq!(ask(&both), 401, "{first} then {second}");
        }
        forge.log_has_no_credential();
    }

    /// These exact lines are what check 9's log parser is tested with (`checks/c9/tests.rs`).
    #[test]
    fn only_the_expected_credential_is_served_and_every_request_is_logged() {
        if !has("git", "--version") {
            return; // No git on PATH: there is no http-backend.
        }
        let forge = served("auth");
        let (status, answer) = forge.ask(REFS, None);
        assert_eq!(status, 401, "{answer}");
        assert!(answer.contains("Basic realm=\"forge\""), "{answer}");
        let wrong = format!("Basic {}", base64(b"x-access-token:wrong"));
        for bad in [wrong.as_str(), basic_value().as_str(), "Bearer x"] {
            assert_eq!(forge.ask(REFS, Some(bad)).0, 401, "{bad}");
        }
        let (status, answer) = forge.ask(REFS, Some(&right()));
        assert_eq!(status, 200, "{answer}");
        assert!(
            answer
                .to_ascii_lowercase()
                .contains("content-type: application/x-git-upload-pack-advertisement"),
            "{answer}"
        );
        let absent = "/acme/absent.git/info/refs?service=git-upload-pack";
        assert_eq!(forge.ask(absent, Some(&right())).0, 404);
        // A `=` in a path stays; a space can only arrive encoded and stays encoded.
        assert_eq!(forge.ask("/acme/a=b%20c?x=auth=yes", None).0, 401);
        let denied = "method=GET path=/acme/allowed.git/info/refs query=service=git-upload-pack auth=no \
             status=401\n";
        let expected = [
            denied,
            denied,
            denied,
            denied,
            "method=GET path=/acme/allowed.git/info/refs query=service=git-upload-pack auth=yes \
             status=200\n",
            "method=GET path=/acme/absent.git/info/refs query=service=git-upload-pack auth=yes \
             status=404\n",
            "method=GET path=/acme/a=b%20c query=x=auth=yes auth=no status=401\n",
        ]
        .concat();
        assert_eq!(forge.log_text(), expected);
        forge.log_has_no_credential();
    }

    #[test]
    fn git_clones_and_pushes_a_new_branch_through_the_forge() {
        if !has("git", "--version") {
            return; // No git on PATH.
        }
        let forge = served("clone");
        let url = format!("http://127.0.0.1:{}/acme/allowed.git", forge.claim.port());
        let clone = forge.temp.join("clone");
        let header = format!("http.extraHeader=Authorization: {}", right());
        let run = |dir: &Path, header: Option<&str>, args: &[&str]| {
            let mut command = git();
            command
                .current_dir(dir)
                .env("GIT_TERMINAL_PROMPT", "0")
                // No proxy of the caller's stands between.
                .args(["-c", "http.proxy="])
                .args(["-c", "user.name=cell", "-c", "user.email=cell@example.com"]);
            if let Some(header) = header {
                command.args(["-c", header]);
            }
            command.args(args).output().unwrap()
        };
        let good = |dir: &Path, args: &[&str]| {
            let out = run(dir, Some(&header), args);
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
        };
        let target = clone.to_str().unwrap();
        let refused = run(forge.temp.path(), None, &["clone", "-q", &url, target]);
        assert!(!refused.status.success());
        good(forge.temp.path(), &["clone", "-q", &url, target]);
        assert_eq!(
            std::fs::read_to_string(clone.join("README")).unwrap(),
            "acme/allowed.git\n"
        );
        good(&clone, &["checkout", "-q", "-b", "topic"]);
        good(&clone, &["commit", "-q", "--allow-empty", "-m", "pushed"]);
        good(&clone, &["push", "-q", "origin", "topic"]);
        let pushed = good(&clone, &["rev-parse", "HEAD"]);
        let repository = forge.root.join("acme/allowed.git");
        let found = git()
            .arg("--git-dir")
            .arg(&repository)
            .args(["rev-parse", "refs/heads/topic"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&found.stdout).trim_end(), pushed);
        let log = forge.log_text();
        assert!(
            log.contains(
                "method=POST path=/acme/allowed.git/git-receive-pack query= auth=yes status=200\n"
            ),
            "{log}"
        );
        forge.log_has_no_credential();
    }

    #[test]
    fn certificates_are_made_and_the_ca_key_is_removed() {
        if !has("openssl", "version") {
            return; // No openssl on PATH.
        }
        let temp = TempDir::new("tls");
        make_certificates(temp.path()).unwrap();
        for file in ["ca.crt", "leaf.crt", "leaf.key"] {
            assert!(temp.join(file).is_file(), "{file}");
        }
        assert!(!temp.join("ca.key").exists());
    }

    #[test]
    fn clean_empties_a_directory_and_keeps_it() {
        let temp = TempDir::new("clean");
        let dir = temp.join("d");
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/c"), "x").unwrap();
        std::fs::write(dir.join("f"), "x").unwrap();
        let args = words(&[dir.to_str().unwrap()]);
        assert_eq!(clean(&args), Ok(()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(clean(&words(&[temp.join("no").to_str().unwrap()])), Ok(()));
    }
}
