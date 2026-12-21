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
    vec!["--config", "e.json", "--workflows", "wf", "--db", "log.db"]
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
    ]);
    let parsed = parse_serve_args(&args).unwrap();
    assert_eq!(parsed.config, Path::new("e.json"));
    assert_eq!(parsed.workflows, Path::new("wf"));
    assert_eq!(parsed.db, Path::new("log.db"));
    assert_eq!(parsed.listen, addr("[::1]:0"));
}

#[test]
fn parse_keeps_an_equals_sign_inside_a_value() {
    let args = strings(&["--config=a=b.json", "--workflows", "wf", "--db", "log.db"]);
    assert_eq!(
        parse_serve_args(&args).unwrap().config,
        Path::new("a=b.json")
    );
}

#[test]
fn parse_a_missing_required_flag_is_a_usage_error() {
    for skip in ["--config", "--workflows", "--db"] {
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
    for flag in ["--config", "--workflows", "--db", "--listen"] {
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
