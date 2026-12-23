//! Unit tests of the `serve` argument parser, the loopback rule and the workflow loader. Nothing
//! here opens a socket.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use super::*;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

fn addr(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

fn required() -> Vec<&'static str> {
    vec![
        "--config",
        "e.json",
        "--workflows",
        "wf",
        "--db",
        "log.db",
        "--auth-token-file",
        "token",
    ]
}

// parse_serve_args ------------------------------------------------------------------------------

#[test]
fn parse_all_flags() {
    let args = strings(&[
        "--config",
        "e.json",
        "--workflows",
        "wf",
        "--db",
        "log.db",
        "--auth-token-file",
        "token",
        "--listen",
        "127.0.0.1:9000",
        "--allow-non-loopback",
    ]);
    assert_eq!(
        parse_serve_args(&args),
        Ok(ServeArgs {
            config: PathBuf::from("e.json"),
            workflows: PathBuf::from("wf"),
            db: PathBuf::from("log.db"),
            auth_token_file: PathBuf::from("token"),
            listen: addr("127.0.0.1:9000"),
            allow_non_loopback: true,
        })
    );
}

#[test]
fn parse_defaults_to_loopback_port_8080_without_the_override() {
    let parsed = parse_serve_args(&strings(&required())).unwrap();
    assert_eq!(parsed.listen, addr("127.0.0.1:8080"));
    assert!(!parsed.allow_non_loopback);
    assert!(parsed.listen.ip().is_loopback());
}

#[test]
fn parse_accepts_flag_equals_value_and_any_order() {
    let args = strings(&[
        "--db=log.db",
        "--listen=[::1]:0",
        "--workflows=wf",
        "--config=e.json",
        "--auth-token-file=token",
    ]);
    let parsed = parse_serve_args(&args).unwrap();
    assert_eq!(parsed.config, Path::new("e.json"));
    assert_eq!(parsed.workflows, Path::new("wf"));
    assert_eq!(parsed.db, Path::new("log.db"));
    assert_eq!(parsed.auth_token_file, Path::new("token"));
    assert_eq!(parsed.listen, addr("[::1]:0"));
}

#[test]
fn parse_keeps_an_equals_sign_inside_a_value() {
    let args = strings(&[
        "--config=a=b.json",
        "--workflows",
        "wf",
        "--db",
        "log.db",
        "--auth-token-file",
        "token",
    ]);
    assert_eq!(
        parse_serve_args(&args).unwrap().config,
        Path::new("a=b.json")
    );
}

#[test]
fn parse_a_missing_required_flag_is_a_usage_error() {
    for skip in ["--config", "--workflows", "--db", "--auth-token-file"] {
        let mut args = required();
        let at = args.iter().position(|a| *a == skip).unwrap();
        args.drain(at..at + 2);
        assert_eq!(
            parse_serve_args(&strings(&args)),
            Err(ServeArgError::Usage),
            "without {skip}"
        );
    }
    assert_eq!(parse_serve_args(&[]), Err(ServeArgError::Usage));
}

#[test]
fn parse_a_flag_without_a_value_is_a_usage_error() {
    for flag in [
        "--config",
        "--workflows",
        "--db",
        "--listen",
        "--auth-token-file",
    ] {
        let mut args = required();
        args.push(flag);
        assert_eq!(
            parse_serve_args(&strings(&args)),
            Err(ServeArgError::Usage),
            "{flag}"
        );
    }
}

#[test]
fn parse_unknown_flags_and_positionals_are_usage_errors() {
    for extra in [
        &["--bogus"][..],
        &["--bogus=1"],
        &["--bogus", "1"],
        &["stray"],
        &["--allow-non-loopback=yes"],
    ] {
        let mut args = required();
        args.extend_from_slice(extra);
        assert_eq!(
            parse_serve_args(&strings(&args)),
            Err(ServeArgError::Usage),
            "{extra:?}"
        );
    }
}

#[test]
fn parse_a_malformed_listen_address_names_the_value() {
    for bad in ["8080", "localhost:8080", "127.0.0.1", "127.0.0.1:99999", ""] {
        let mut args = required();
        args.extend_from_slice(&["--listen", bad]);
        assert_eq!(
            parse_serve_args(&strings(&args)),
            Err(ServeArgError::BadListen(bad.to_owned())),
            "{bad:?}"
        );
    }
}

#[test]
fn run_reports_usage_and_listen_errors_with_exit_code_2() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&strings(&["--config", "x"]), &mut out, &mut err);
    assert_eq!(code, ExitCode::from(2));
    assert_eq!(out, Vec::<u8>::new());
    assert!(String::from_utf8_lossy(&err).contains("usage: workcell serve"));

    let mut args = required();
    args.extend_from_slice(&["--listen", "nope"]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&strings(&args), &mut out, &mut err);
    assert_eq!(code, ExitCode::from(2));
    assert_eq!(out, Vec::<u8>::new());
    let err = String::from_utf8_lossy(&err);
    assert!(
        err.contains("--listen must be") && err.contains("nope"),
        "{err}"
    );
}

#[test]
fn run_without_the_auth_token_file_flag_exits_with_code_2() {
    let mut args = required();
    let at = args.iter().position(|a| *a == "--auth-token-file").unwrap();
    args.drain(at..at + 2);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&strings(&args), &mut out, &mut err);
    assert_eq!(code, ExitCode::from(2));
    assert_eq!(out, Vec::<u8>::new());
    let err = String::from_utf8_lossy(&err);
    assert!(err.contains("usage: workcell serve"), "{err}");
    assert!(err.contains("--auth-token-file <path>"), "{err}");
}

// check_listen ----------------------------------------------------------------------------------

#[test]
fn loopback_addresses_pass_with_and_without_the_override() {
    for text in ["127.0.0.1:0", "127.0.0.1:8080", "127.5.5.5:80", "[::1]:0"] {
        assert!(check_listen(addr(text), false).is_ok(), "{text}");
        assert!(check_listen(addr(text), true).is_ok(), "{text} (override)");
    }
}

#[test]
fn an_ipv4_mapped_loopback_counts_as_loopback() {
    assert!(check_listen(addr("[::ffff:127.0.0.1]:0"), false).is_ok());
    assert!(check_listen(addr("[::ffff:192.168.1.5]:0"), false).is_err());
}

#[test]
fn non_loopback_addresses_are_refused_without_the_override() {
    for text in [
        "0.0.0.0:0",
        "0.0.0.0:8080",
        "[::]:0",
        "192.168.1.20:8080",
        "10.0.0.5:80",
        "203.0.113.7:80",
    ] {
        let error = check_listen(addr(text), false).unwrap_err().to_string();
        assert!(error.contains("--allow-non-loopback"), "{text}: {error}");
        assert!(error.contains(text), "{text}: {error}");
    }
}

#[test]
fn non_loopback_addresses_pass_with_the_override() {
    for text in ["0.0.0.0:0", "[::]:0", "192.168.1.20:8080", "203.0.113.7:80"] {
        assert!(check_listen(addr(text), true).is_ok(), "{text}");
    }
}

#[test]
fn a_loopback_address_gets_no_plain_http_warning() {
    for text in ["127.0.0.1:8080", "[::1]:8080", "[::ffff:127.0.0.1]:8080"] {
        assert_eq!(plain_http_warning(addr(text)), None, "{text}");
    }
}

#[test]
fn a_non_loopback_address_gets_the_plain_http_warning() {
    for text in ["0.0.0.0:8080", "192.0.2.1:8080", "[2001:db8::1]:8080"] {
        let warning = plain_http_warning(addr(text)).expect(text);
        assert!(warning.starts_with("warning: "), "{warning}");
        assert!(warning.contains("plain HTTP"), "{warning}");
        assert!(warning.contains("TLS"), "{warning}");
    }
}

// deny_token_file -------------------------------------------------------------------------------

fn environment(sandbox: SandboxConfig) -> HarnessEnvironment {
    HarnessEnvironment {
        sessions_root: PathBuf::from("/var/lib/example/sessions"),
        sandbox,
        harness_user: None,
    }
}

fn srt(deny_read: &[&str]) -> HarnessEnvironment {
    environment(SandboxConfig::Srt {
        command: "srt".to_owned(),
        weaker_nested: false,
        allowed_domains: vec!["example.com".to_owned()],
        deny_read: strings(deny_read),
    })
}

/// The deny list after the token file at `absolute`, canonically `canonical`, was added.
fn denied(deny_read: &[&str], absolute: &str, canonical: &str) -> HarnessEnvironment {
    let mut environment = srt(deny_read);
    deny_token_file(&mut environment, Path::new(absolute), Path::new(canonical)).unwrap();
    environment
}

#[test]
fn the_token_file_is_appended_once_to_the_configured_deny_list() {
    assert_eq!(
        denied(&["/etc/example"], "/run/token", "/run/token"),
        srt(&["/etc/example", "/run/token"])
    );
}

#[test]
fn a_listed_token_file_path_is_not_listed_twice() {
    assert_eq!(
        denied(&["/run/token"], "/run/token", "/run/token"),
        srt(&["/run/token"])
    );
    assert_eq!(
        denied(&["/run/data/token"], "/run/token", "/run/data/token"),
        srt(&["/run/data/token", "/run/token"])
    );
}

#[test]
fn a_symlinked_token_file_is_listed_in_both_forms() {
    assert_eq!(
        denied(&[], "/run/token", "/run/data/token"),
        srt(&["/run/token", "/run/data/token"])
    );
}

#[test]
fn a_relative_token_file_path_is_made_absolute_for_the_deny_list() {
    // Cargo runs unit tests in the crate directory, so this relative path names a real file.
    let relative = Path::new("src/serve/tests.rs");
    let (absolute, canonical) = token_file_paths(relative).unwrap();
    assert!(absolute.is_absolute(), "{}", absolute.display());
    assert!(absolute.ends_with(relative), "{}", absolute.display());
    assert!(canonical.is_absolute(), "{}", canonical.display());
    assert!(canonical.ends_with(relative), "{}", canonical.display());
}

#[test]
fn without_a_sandbox_the_environment_is_unchanged() {
    let mut unchanged = environment(SandboxConfig::None {});
    deny_token_file(
        &mut unchanged,
        Path::new("/run/token"),
        Path::new("/run/data/token"),
    )
    .unwrap();
    assert_eq!(unchanged, environment(SandboxConfig::None {}));
}

#[cfg(unix)]
#[test]
fn a_token_file_path_that_is_not_utf_8_is_an_error_naming_the_flag() {
    use std::os::unix::ffi::OsStrExt;
    let bad = Path::new(std::ffi::OsStr::from_bytes(b"/run/\xff/token"));
    let error = deny_token_file(&mut srt(&[]), Path::new("/run/token"), bad)
        .unwrap_err()
        .to_string();
    assert!(error.contains("--auth-token-file"), "{error}");
    assert!(error.contains("not valid UTF-8"), "{error}");
}

// load_workflows --------------------------------------------------------------------------------

/// A unique directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("workcell-serve-unit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn workflow_text(name: &str) -> String {
    format!(
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: {name}\n  version: 0.1.0\n\
         do:\n  - work:\n      call: agent-session:1.0.0@default\n      \
         with: {{ agent: a, prompt: p, cwd: /work }}\n"
    )
}

#[test]
fn load_two_files_keyed_by_the_document_name_not_the_file_name() {
    let dir = TempDir::new("two");
    dir.write("first-file.yaml", &workflow_text("alpha"));
    dir.write("second.yml", &workflow_text("beta"));
    dir.write("UPPER.YAML", &workflow_text("gamma"));
    let map = load_workflows(&dir.0).unwrap();
    let names: Vec<_> = map.keys().map(String::as_str).collect();
    assert_eq!(names, ["alpha", "beta", "gamma"]);
    assert_eq!(map["alpha"].document.name, "alpha");
}

#[test]
fn load_ignores_files_that_are_not_yaml_and_subdirectories() {
    let dir = TempDir::new("ignored");
    dir.write("ok.yaml", &workflow_text("alpha"));
    dir.write("notes.txt", "not a workflow");
    dir.write("data.json", "{}");
    dir.write("README", "x");
    dir.write("backup.yaml.bak", "garbage: [");
    std::fs::create_dir(dir.0.join("nested.yaml")).unwrap();
    std::fs::create_dir(dir.0.join("sub")).unwrap();
    std::fs::write(dir.0.join("sub").join("deep.yaml"), workflow_text("deep")).unwrap();
    let map = load_workflows(&dir.0).unwrap();
    assert_eq!(map.keys().collect::<Vec<_>>(), ["alpha"]);
}

#[test]
fn load_an_empty_directory_is_an_empty_map() {
    let dir = TempDir::new("empty");
    assert!(load_workflows(&dir.0).unwrap().is_empty());
}

#[test]
fn load_a_bad_expression_names_the_file_task_and_field() {
    let dir = TempDir::new("bad-expr");
    dir.write(
        "embedded.yaml",
        "document:\n  dsl: 1.0.0\n  namespace: example\n  name: embedded\n  version: 0.1.0\n\
         do:\n  - refine:\n      call: agent-session:1.0.0@default\n      \
         with: { agent: a, prompt: 'Refine: ${ .ask }', cwd: /work }\n",
    );
    let error = format!("{:#}", load_workflows(&dir.0).unwrap_err());
    assert!(error.contains("embedded.yaml"), "{error}");
    assert!(error.contains("refine"), "{error}");
    assert!(error.contains("prompt"), "{error}");
    // The quote that opens the prompt.
    assert!(error.contains("(line 9, column 33)"), "{error}");
}

#[test]
fn load_a_parse_error_names_the_file() {
    let dir = TempDir::new("bad");
    dir.write("good.yaml", &workflow_text("alpha"));
    dir.write("broken.yaml", "document: [not, a, workflow\n");
    let error = format!("{:#}", load_workflows(&dir.0).unwrap_err());
    assert!(error.contains("broken.yaml"), "{error}");
    assert!(!error.contains("good.yaml"), "{error}");
}

#[test]
fn load_a_workflow_that_fails_validation_names_the_file() {
    let dir = TempDir::new("invalid");
    dir.write("wrong.yml", "document:\n  dsl: 1.0.0\n");
    let error = format!("{:#}", load_workflows(&dir.0).unwrap_err());
    assert!(error.contains("wrong.yml"), "{error}");
    // The `document` key holds the mapping that lacks a field.
    assert!(
        error.ends_with("missing required field `namespace` (line 1, column 1)"),
        "{error}"
    );
}

#[test]
fn load_a_duplicate_name_is_an_error_naming_both_files() {
    let dir = TempDir::new("dup");
    dir.write("a.yaml", &workflow_text("same"));
    dir.write("b.yml", &workflow_text("same"));
    let error = load_workflows(&dir.0).unwrap_err().to_string();
    assert!(error.contains("same"), "{error}");
    assert!(
        error.contains("a.yaml") && error.contains("b.yml"),
        "{error}"
    );
}

#[test]
fn load_a_missing_directory_is_an_error_naming_it() {
    let dir = TempDir::new("missing");
    let gone = dir.0.join("not-here");
    let error = format!("{:#}", load_workflows(&gone).unwrap_err());
    assert!(error.contains("not-here"), "{error}");
}

#[test]
fn load_a_file_instead_of_a_directory_is_an_error() {
    let dir = TempDir::new("file");
    dir.write("plain.yaml", &workflow_text("alpha"));
    assert!(load_workflows(&dir.0.join("plain.yaml")).is_err());
}

fn gateway_death() -> gateway::GatewayError {
    gateway::GatewayError::Exited("exit status: 1".to_owned())
}

#[test]
fn a_gateway_death_is_an_error_only_when_it_ended_serve() {
    // The gateway's death stopped the server: exit 1.
    let error = finish(Ok(()), true, Some(gateway_death())).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("the gateway exited while serving")
    );
    // A signal stopped the server and the gateway died during the graceful stop: exit 0.
    assert!(finish(Ok(()), false, Some(gateway_death())).is_ok());
    // Nothing died.
    assert!(finish(Ok(()), false, None).is_ok());
    // A server failure wins over everything.
    let failed = finish(
        Err(anyhow::anyhow!("the server failed")),
        false,
        Some(gateway_death()),
    );
    assert!(
        failed
            .unwrap_err()
            .to_string()
            .contains("the server failed")
    );
}
