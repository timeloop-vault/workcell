//! Unit tests of the `serve` argument parser, the loopback rule and the workflow loader. Nothing
//! here opens a socket.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use workcell_engine::EngineConfigError;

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
        model_loopback_port: None,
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

// check_loopback_names --------------------------------------------------------------------------

/// A config with a gateway and a git route, whose names no machine resolves.
fn named_config() -> EngineConfig {
    names_config(true, true)
}

/// `named_config` with each of the two sections only when asked for.
fn names_config(gateway: bool, git_route: bool) -> EngineConfig {
    let mut config = serde_json::json!({
        "version": 1,
        "sessions_root": std::env::temp_dir().join("sessions"),
        "sandbox": {"kind": "none"},
        "agents": {}
    });
    if gateway {
        config["gateway"] = serde_json::json!({
            "command": std::env::temp_dir().join("agentgateway"),
            "config": std::env::temp_dir().join("gateway.yaml"),
            "proxy_host": "model-proxy.example.com",
            "proxy_port": 8080,
            "readiness": "127.0.0.1:15021"
        });
    }
    if git_route {
        config["git_route"] = serde_json::json!({"host": "git-route.example.com", "port": 4101});
    }
    EngineConfig::from_json(&config.to_string()).unwrap()
}

#[tokio::test]
async fn both_names_are_resolved_with_their_ports_and_127_0_0_1_is_accepted() {
    let asked = std::sync::Mutex::new(Vec::new());
    check_loopback_names(&named_config(), &async |host: &str, port: u16| {
        asked.lock().unwrap().push((host.to_owned(), port));
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
    })
    .await
    .unwrap();
    assert_eq!(
        asked.into_inner().unwrap(),
        [
            ("model-proxy.example.com".to_owned(), 8080),
            ("git-route.example.com".to_owned(), 4101),
        ]
    );
}

#[tokio::test]
async fn a_git_route_name_that_is_not_loopback_or_does_not_resolve_is_refused() {
    for (answer, want) in [
        (Some("192.0.2.1:4101"), "every address must be 127.0.0.1"),
        (None, "cannot resolve the git route host"),
    ] {
        let error = check_loopback_names(&named_config(), &async |host: &str, port: u16| {
            if host != "git-route.example.com" {
                return Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
            }
            answer
                .map(|text| vec![addr(text)])
                .ok_or_else(|| std::io::Error::other("no such name"))
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(want) && error.contains("git route") && error.contains("hosts entry"),
            "{error}"
        );
    }
}

/// Checks `config` with a resolver that gives `answer` for every name (`None`: the lookup fails),
/// and returns the outcome and the names asked for.
async fn check_names(
    config: &EngineConfig,
    answer: Option<&[&str]>,
) -> (Result<(), String>, Vec<String>) {
    let asked = std::sync::Mutex::new(Vec::new());
    let checked = check_loopback_names(config, &async |host: &str, _port: u16| {
        asked.lock().unwrap().push(host.to_owned());
        answer
            .map(|texts| texts.iter().map(|text| addr(text)).collect())
            .ok_or_else(|| std::io::Error::other("no such name"))
    })
    .await;
    (
        checked.map_err(|error| error.to_string()),
        asked.into_inner().unwrap(),
    )
}

#[tokio::test]
async fn the_git_route_name_is_checked_without_a_gateway_section() {
    let config = names_config(false, true);
    let (checked, asked) = check_names(&config, Some(&["127.0.0.1:4101"])).await;
    assert_eq!(checked, Ok(()));
    assert_eq!(asked, ["git-route.example.com"]);

    let hint = "; add a hosts entry that maps the name to 127.0.0.1";
    let not_loopback = |addrs: &str| {
        format!(
            "the git route host git-route.example.com resolved to [{addrs}]; every address must \
             be 127.0.0.1{hint}"
        )
    };
    let cases: [(Option<&[&str]>, String); 4] = [
        (
            Some(&["127.0.0.1:4101", "192.0.2.7:4101"]),
            not_loopback("127.0.0.1:4101, 192.0.2.7:4101"),
        ),
        // IPv6 loopback is not enough: the rule is 127.0.0.1 exactly.
        (Some(&["[::1]:4101"]), not_loopback("[::1]:4101")),
        (
            Some(&[]),
            format!(
                "the git route host git-route.example.com resolved to no address; it must resolve \
                 to 127.0.0.1{hint}"
            ),
        ),
        (
            None,
            format!(
                "cannot resolve the git route host git-route.example.com:4101: no such name{hint}"
            ),
        ),
    ];
    for (answer, want) in cases {
        let (checked, _) = check_names(&config, answer).await;
        assert_eq!(checked, Err(want));
    }
}

#[tokio::test]
async fn the_model_proxy_name_is_checked_before_the_git_route_name() {
    let (checked, asked) = check_names(&named_config(), Some(&["192.0.2.7:1"])).await;
    let error = checked.unwrap_err();
    assert!(error.starts_with("the model proxy host "), "{error}");
    assert_eq!(asked, ["model-proxy.example.com"]);
}

#[tokio::test]
async fn without_a_git_route_no_git_route_name_is_resolved() {
    for (gateway, want) in [(true, &["model-proxy.example.com"][..]), (false, &[])] {
        let config = names_config(gateway, false);
        let (checked, asked) = check_names(&config, Some(&["127.0.0.1:1"])).await;
        assert_eq!(checked, Ok(()));
        assert_eq!(asked, want);
    }
}

// check_outside_agent_dirs ----------------------------------------------------------------------

/// A config with these directories, and a `gateway` section when there is a gateway config file.
/// The check reads nothing but the config's paths.
fn engine_config(
    sessions_root: &Path,
    workspace: Option<&Path>,
    gateway_config: Option<&Path>,
) -> EngineConfig {
    let mut config = serde_json::json!({
        "version": 1,
        "sessions_root": sessions_root,
        "sandbox": {"kind": "none"},
        "agents": {}
    });
    if let Some(workspace) = workspace {
        config["workspace"] = serde_json::json!(workspace);
    }
    if let Some(gateway_config) = gateway_config {
        config["gateway"] = serde_json::json!({
            "command": gateway_config.with_file_name("agentgateway"),
            "config": gateway_config,
            "proxy_host": "model-proxy.example.com",
            "proxy_port": 8080,
            "readiness": "127.0.0.1:15021"
        });
    }
    EngineConfig::from_json(&config.to_string()).unwrap()
}

/// The directories of one test: `work` (the workspace) and `sessions` beside what `serve` reads.
struct Layout {
    root: TempDir,
}

impl Layout {
    fn new(tag: &str) -> Self {
        let root = TempDir::new(tag);
        for dir in ["work/wf", "sessions/wf", "wf", "etc"] {
            std::fs::create_dir_all(root.0.join(dir)).unwrap();
        }
        root.write("etc/engine.json", "{}");
        root.write("etc/gateway.yaml", "");
        root.write("work/engine.json", "{}");
        root.write("work/gateway.yaml", "");
        root.write("sessions/engine.json", "{}");
        Self { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.0.join(path)
    }

    /// Workspace `work`, sessions root `sessions`, no gateway.
    fn config(&self) -> EngineConfig {
        engine_config(&self.at("sessions"), Some(&self.at("work")), None)
    }
}

fn assert_accepted(config_file: &Path, workflows: &Path, config: &EngineConfig) {
    if let Err(error) = check_outside_agent_dirs(config_file, workflows, config) {
        panic!(
            "{} with {}: {error:#}",
            workflows.display(),
            config_file.display()
        );
    }
}

/// The start is refused, and the message names both paths.
fn assert_overlap(
    config_file: &Path,
    workflows: &Path,
    config: &EngineConfig,
    input: (&str, &Path),
    dir: (&str, &Path),
) {
    let error = check_outside_agent_dirs(config_file, workflows, config)
        .expect_err("the paths overlap")
        .to_string();
    assert!(error.contains("refusing to start"), "{error}");
    for (name, path) in [input, dir] {
        let path = std::path::absolute(path).unwrap();
        assert!(
            error.contains(&format!("the {name} {}", path.display())),
            "{error} does not name the {name} {}",
            path.display()
        );
    }
}

/// A directory of mode 000 that holds `config.yaml`, as the gateway's directory is to `serve`.
/// The mode is restored on drop, so that the temporary directory can be removed.
#[cfg(unix)]
struct Locked(PathBuf);

#[cfg(unix)]
impl Locked {
    /// `None` when the user of the test can enter the directory anyway, as root can.
    fn new(dir: PathBuf) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.yaml"), "").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let locked = Self(dir);
        std::fs::metadata(locked.0.join("config.yaml"))
            .is_err()
            .then_some(locked)
    }
}

#[cfg(unix)]
impl Drop for Locked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

#[cfg(unix)]
#[test]
fn a_gateway_config_file_that_serve_cannot_reach_outside_the_agent_directories_is_accepted() {
    let layout = Layout::new("overlap-locked-outside");
    // Root enters any directory, so there is nothing to test then.
    let Some(locked) = Locked::new(layout.at("gateway")) else {
        return;
    };
    let config = engine_config(
        &layout.at("sessions"),
        Some(&layout.at("work")),
        Some(&locked.0.join("config.yaml")),
    );
    assert_accepted(&layout.at("etc/engine.json"), &layout.at("wf"), &config);
}

#[cfg(unix)]
#[test]
fn a_gateway_config_file_that_serve_cannot_reach_inside_the_workspace_is_refused() {
    let layout = Layout::new("overlap-locked-inside");
    // Root enters any directory, so there is nothing to test then.
    let Some(locked) = Locked::new(layout.at("work/gateway")) else {
        return;
    };
    let gateway = locked.0.join("config.yaml");
    let config = engine_config(
        &layout.at("sessions"),
        Some(&layout.at("work")),
        Some(&gateway),
    );
    // The gateway command lies beside the config file and is checked after it.
    assert_overlap(
        &layout.at("etc/engine.json"),
        &layout.at("wf"),
        &config,
        ("gateway config file", &gateway),
        ("workspace", &layout.at("work")),
    );
}

#[test]
fn a_workflows_directory_in_or_at_the_workspace_or_the_sessions_root_is_refused() {
    let layout = Layout::new("overlap-inside");
    let config_file = layout.at("etc/engine.json");
    for (workflows, name, dir) in [
        ("work/wf", "workspace", "work"),
        ("work", "workspace", "work"),
        ("sessions/wf", "sessions_root", "sessions"),
        ("sessions", "sessions_root", "sessions"),
    ] {
        let workflows = layout.at(workflows);
        assert_overlap(
            &config_file,
            &workflows,
            &layout.config(),
            ("workflows directory", &workflows),
            (name, &layout.at(dir)),
        );
    }
    assert_accepted(&config_file, &layout.at("wf"), &layout.config());
}

#[test]
fn a_workflows_directory_around_the_workspace_or_the_sessions_root_is_refused() {
    let layout = Layout::new("overlap-around");
    let config_file = layout.at("etc/engine.json");
    for dir in ["around-work/work", "around-sessions/sessions"] {
        std::fs::create_dir_all(layout.at(dir)).unwrap();
    }
    let config = engine_config(
        &layout.at("around-sessions/sessions"),
        Some(&layout.at("around-work/work")),
        None,
    );
    for (workflows, name, dir) in [
        ("around-work", "workspace", "around-work/work"),
        (
            "around-sessions",
            "sessions_root",
            "around-sessions/sessions",
        ),
    ] {
        let workflows = layout.at(workflows);
        assert_overlap(
            &config_file,
            &workflows,
            &config,
            ("workflows directory", &workflows),
            (name, &layout.at(dir)),
        );
    }
}

#[test]
fn a_sibling_whose_name_starts_like_an_agent_directory_is_accepted() {
    let layout = Layout::new("overlap-sibling");
    for dir in ["work2", "sessions2", "wor"] {
        std::fs::create_dir_all(layout.at(dir)).unwrap();
        assert_accepted(
            &layout.at("etc/engine.json"),
            &layout.at(dir),
            &layout.config(),
        );
    }
}

#[test]
fn an_engine_config_file_in_the_workspace_or_the_sessions_root_is_refused() {
    let layout = Layout::new("overlap-config");
    for (file, name, dir) in [
        ("work/engine.json", "workspace", "work"),
        ("sessions/engine.json", "sessions_root", "sessions"),
    ] {
        let file = layout.at(file);
        assert_overlap(
            &file,
            &layout.at("wf"),
            &layout.config(),
            ("engine config file", &file),
            (name, &layout.at(dir)),
        );
    }
}

#[test]
fn a_gateway_config_file_in_the_workspace_is_refused_and_one_outside_is_accepted() {
    let layout = Layout::new("overlap-gateway");
    let config_file = layout.at("etc/engine.json");
    let with = |gateway: &Path| {
        engine_config(
            &layout.at("sessions"),
            Some(&layout.at("work")),
            Some(gateway),
        )
    };
    let inside = layout.at("work/gateway.yaml");
    assert_overlap(
        &config_file,
        &layout.at("wf"),
        &with(&inside),
        ("gateway config file", &inside),
        ("workspace", &layout.at("work")),
    );
    assert_accepted(
        &config_file,
        &layout.at("wf"),
        &with(&layout.at("etc/gateway.yaml")),
    );
}

#[test]
fn dot_dot_segments_are_resolved_before_the_comparison() {
    let layout = Layout::new("overlap-dotdot");
    let config_file = layout.at("etc/engine.json");
    // Also with a directory that does not exist, where only the text can be compared.
    for workflows in ["work/../work/wf", "etc/../work/wf", "etc/../work/absent"] {
        let workflows = layout.at(workflows);
        assert_overlap(
            &config_file,
            &workflows,
            &layout.config(),
            ("workflows directory", &workflows),
            ("workspace", &layout.at("work")),
        );
    }
    // Starts with the workspace as text, and leaves it.
    assert_accepted(&config_file, &layout.at("work/../wf"), &layout.config());
}

#[test]
fn without_a_workspace_only_the_sessions_root_is_compared() {
    let layout = Layout::new("overlap-no-workspace");
    let config = engine_config(&layout.at("sessions"), None, None);
    assert_accepted(
        &layout.at("work/engine.json"),
        &layout.at("work/wf"),
        &config,
    );
    let workflows = layout.at("sessions/wf");
    assert_overlap(
        &layout.at("etc/engine.json"),
        &workflows,
        &config,
        ("workflows directory", &workflows),
        ("sessions_root", &layout.at("sessions")),
    );
}

#[test]
fn relative_paths_are_resolved_against_the_working_directory_of_serve() {
    // Cargo runs unit tests in the crate directory, which is the workspace here.
    let layout = Layout::new("overlap-relative");
    let workspace = std::env::current_dir().unwrap();
    let config = engine_config(&layout.at("sessions"), Some(&workspace), None);
    let outside_config = layout.at("etc/engine.json");
    for relative in ["src/serve", "no-such-directory"] {
        let relative = Path::new(relative);
        assert_overlap(
            &outside_config,
            relative,
            &config,
            ("workflows directory", relative),
            ("workspace", &workspace),
        );
    }
    let relative = Path::new("Cargo.toml");
    assert_overlap(
        relative,
        &layout.at("wf"),
        &config,
        ("engine config file", relative),
        ("workspace", &workspace),
    );
    // A relative path that leaves the working directory and names nothing inside it.
    assert_accepted(&outside_config, Path::new("../no-such-directory"), &config);
}

#[test]
fn a_sessions_root_that_does_not_exist_yet_is_compared_from_its_deepest_existing_ancestor() {
    let layout = Layout::new("overlap-absent");
    let sessions = layout.at("state/sessions");
    let config = engine_config(&sessions, None, None);
    let config_file = layout.at("etc/engine.json");
    std::fs::create_dir(layout.at("state")).unwrap();
    let around = layout.at("state");
    assert_overlap(
        &config_file,
        &around,
        &config,
        ("workflows directory", &around),
        ("sessions_root", &sessions),
    );
    assert_accepted(&config_file, &layout.at("wf"), &config);
    assert!(!sessions.exists());
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_into_the_workspace_is_refused() {
    let layout = Layout::new("overlap-link-in");
    let workflows = layout.at("linked-wf");
    std::os::unix::fs::symlink(layout.at("work/wf"), &workflows).unwrap();
    assert_overlap(
        &layout.at("etc/engine.json"),
        &workflows,
        &layout.config(),
        ("workflows directory", &workflows),
        ("workspace", &layout.at("work")),
    );
    let config_file = layout.at("linked-engine.json");
    std::os::unix::fs::symlink(layout.at("work/engine.json"), &config_file).unwrap();
    assert_overlap(
        &config_file,
        &layout.at("wf"),
        &layout.config(),
        ("engine config file", &config_file),
        ("workspace", &layout.at("work")),
    );
}

#[cfg(unix)]
#[test]
fn a_workspace_that_links_to_a_directory_around_the_workflows_is_refused() {
    let layout = Layout::new("overlap-link-ws");
    std::fs::create_dir_all(layout.at("real/wf")).unwrap();
    let workspace = layout.at("work-link");
    std::os::unix::fs::symlink(layout.at("real"), &workspace).unwrap();
    let config = engine_config(&layout.at("sessions"), Some(&workspace), None);
    let workflows = layout.at("real/wf");
    assert_overlap(
        &layout.at("etc/engine.json"),
        &workflows,
        &config,
        ("workflows directory", &workflows),
        ("workspace", &workspace),
    );
}

#[cfg(unix)]
#[test]
fn an_absent_directory_below_a_link_to_the_workflows_is_refused() {
    let layout = Layout::new("overlap-absent-link");
    std::fs::create_dir(layout.at("other")).unwrap();
    let workflows = layout.at("wf");
    let link = layout.at("link");
    std::os::unix::fs::symlink(&workflows, &link).unwrap();
    let elsewhere = layout.at("elsewhere");
    std::os::unix::fs::symlink(layout.at("other"), &elsewhere).unwrap();
    let config_file = layout.at("etc/engine.json");

    let sessions = link.join("sessions");
    assert_overlap(
        &config_file,
        &workflows,
        &engine_config(&sessions, None, None),
        ("workflows directory", &workflows),
        ("sessions_root", &sessions),
    );
    let workspace = link.join("ws");
    assert_overlap(
        &config_file,
        &workflows,
        &engine_config(&layout.at("sessions"), Some(&workspace), None),
        ("workflows directory", &workflows),
        ("workspace", &workspace),
    );
    assert_accepted(
        &config_file,
        &workflows,
        &engine_config(
            &elsewhere.join("sessions"),
            Some(&elsewhere.join("ws")),
            None,
        ),
    );
}

// check_outside_agent_dirs: the programs serve starts -------------------------------------------

/// The programs of a config under srt with one agent, `coder`. The defaults lie outside the
/// workspace and the sessions root, and need not exist.
struct Programs {
    gateway: PathBuf,
    sandbox: String,
    agent: String,
    /// The agent's fixed `PATH`.
    agent_path: Option<String>,
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// A `PATH` of these directories.
fn search_path(dirs: &[PathBuf]) -> String {
    std::env::join_paths(dirs).unwrap().into_string().unwrap()
}

/// The file a bare `name` is looked up as.
fn program_file(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

/// Something at `path` that the lookup takes for a program. Nothing runs it.
fn place_program(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/bin/sh", path).unwrap();
    #[cfg(not(unix))]
    std::fs::write(path, "").unwrap();
}

impl Programs {
    fn outside(layout: &Layout) -> Self {
        Self {
            gateway: layout.at("etc/agentgateway"),
            sandbox: text(&layout.at("etc/srt")),
            agent: text(&layout.at("etc/agent")),
            agent_path: None,
        }
    }

    fn config(&self, sessions_root: &Path, workspace: &Path, layout: &Layout) -> EngineConfig {
        EngineConfig::from_json(&self.json(sessions_root, workspace, layout)).unwrap()
    }

    fn json(&self, sessions_root: &Path, workspace: &Path, layout: &Layout) -> String {
        let env_fixed: serde_json::Map<String, serde_json::Value> = self
            .agent_path
            .iter()
            .map(|path| ("PATH".to_owned(), serde_json::json!(path)))
            .collect();
        let config = serde_json::json!({
            "version": 1,
            "sessions_root": sessions_root,
            "workspace": workspace,
            "sandbox": {
                "kind": "srt",
                "command": self.sandbox,
                "weaker_nested": false,
                "allowed_domains": [],
                "deny_read": []
            },
            "gateway": {
                "command": self.gateway,
                "config": layout.at("etc/gateway.yaml"),
                "proxy_host": "model-proxy.example.com",
                "proxy_port": 8080,
                "readiness": "127.0.0.1:15021"
            },
            "agents": {"coder": {
                "harness": "claude-code",
                "command": self.agent,
                "args": [],
                "env_passthrough": [],
                "env_fixed": env_fixed,
                "permissions": {}
            }}
        });
        config.to_string()
    }
}

/// The check of `programs` with the layout's workspace and sessions root.
fn assert_programs_accepted(layout: &Layout, programs: &Programs) {
    let config = programs.config(&layout.at("sessions"), &layout.at("work"), layout);
    assert_accepted(&layout.at("etc/engine.json"), &layout.at("wf"), &config);
}

/// The check refuses `program`, named `input`, as lying inside `dir`: `work` or `sessions`.
fn assert_program_refused(
    layout: &Layout,
    programs: &Programs,
    input: &str,
    program: &Path,
    dir: &str,
) {
    let config = programs.config(&layout.at("sessions"), &layout.at("work"), layout);
    let name = if dir == "work" {
        "workspace"
    } else {
        "sessions_root"
    };
    assert_overlap(
        &layout.at("etc/engine.json"),
        &layout.at("wf"),
        &config,
        (input, program),
        (name, &layout.at(dir)),
    );
}

#[test]
fn a_program_in_the_workspace_or_the_sessions_root_is_refused() {
    let layout = Layout::new("program-inside");
    assert_programs_accepted(&layout, &Programs::outside(&layout));
    for dir in ["work", "sessions"] {
        let program = layout.at(&format!("{dir}/bin/tool"));
        let mut gateway = Programs::outside(&layout);
        gateway.gateway.clone_from(&program);
        assert_program_refused(&layout, &gateway, "gateway command", &program, dir);
        let mut sandbox = Programs::outside(&layout);
        sandbox.sandbox = text(&program);
        assert_program_refused(&layout, &sandbox, "sandbox command", &program, dir);
        let mut agent = Programs::outside(&layout);
        agent.agent = text(&program);
        assert_program_refused(&layout, &agent, "command of agent coder", &program, dir);
    }
}

#[test]
fn a_relative_program_path_is_refused_by_the_config_loader() {
    let layout = Layout::new("program-relative");
    let relative = "no-such-directory/tool";
    let mut sandbox = Programs::outside(&layout);
    relative.clone_into(&mut sandbox.sandbox);
    let mut agent = Programs::outside(&layout);
    relative.clone_into(&mut agent.agent);
    for (programs, expected) in [
        (sandbox, "sandbox.command"),
        (agent, "agents.coder.command"),
    ] {
        let json = programs.json(&layout.at("sessions"), &layout.at("work"), &layout);
        let error = EngineConfig::from_json(&json).unwrap_err();
        assert!(
            matches!(
                &error,
                EngineConfigError::RelativeCommand { field, value }
                    if field == expected && value == relative
            ),
            "{error:?}"
        );
    }
}

#[test]
fn a_bare_name_found_on_the_agents_path_in_an_agent_directory_is_refused() {
    let layout = Layout::new("program-bare");
    for dir in ["work", "sessions"] {
        let bin = layout.at(&format!("{dir}/bin"));
        let program = bin.join(program_file("workcell-test-tool"));
        place_program(&program);
        let mut agent = Programs::outside(&layout);
        agent.agent = "workcell-test-tool".to_owned();
        agent.agent_path = Some(search_path(&[layout.at("etc"), bin.clone()]));
        assert_program_refused(&layout, &agent, "command of agent coder", &program, dir);
        // The srt around the agent is looked up on the agent's `PATH` too.
        let mut sandbox = Programs::outside(&layout);
        sandbox.sandbox = "workcell-test-tool".to_owned();
        sandbox.agent_path = Some(search_path(&[bin]));
        assert_program_refused(&layout, &sandbox, "sandbox command", &program, dir);
    }
}

#[test]
fn a_bare_name_that_does_not_resolve_is_skipped() {
    let layout = Layout::new("program-unresolved");
    std::fs::create_dir(layout.at("work/bin")).unwrap();
    let mut programs = Programs::outside(&layout);
    programs.agent = "workcell-test-absent".to_owned();
    programs.sandbox = "workcell-test-absent-srt".to_owned();
    programs.agent_path = Some(search_path(&[layout.at("work/bin")]));
    assert_programs_accepted(&layout, &programs);
}

#[cfg(unix)]
#[test]
fn a_file_on_the_path_that_cannot_be_executed_is_skipped() {
    let layout = Layout::new("program-mode");
    std::fs::create_dir(layout.at("work/bin")).unwrap();
    // Written without an execute bit.
    layout.root.write("work/bin/workcell-test-tool", "");
    let mut programs = Programs::outside(&layout);
    programs.agent = "workcell-test-tool".to_owned();
    programs.agent_path = Some(search_path(&[layout.at("work/bin")]));
    assert_programs_accepted(&layout, &programs);
}

#[cfg(unix)]
#[test]
fn a_program_that_is_a_link_into_the_workspace_is_refused() {
    let layout = Layout::new("program-link");
    layout.root.write("work/tool", "");
    let link = layout.at("etc/tool-link");
    std::os::unix::fs::symlink(layout.at("work/tool"), &link).unwrap();
    let mut gateway = Programs::outside(&layout);
    gateway.gateway.clone_from(&link);
    assert_program_refused(&layout, &gateway, "gateway command", &link, "work");
    let mut sandbox = Programs::outside(&layout);
    sandbox.sandbox = text(&link);
    assert_program_refused(&layout, &sandbox, "sandbox command", &link, "work");
    let mut agent = Programs::outside(&layout);
    agent.agent = text(&link);
    assert_program_refused(&layout, &agent, "command of agent coder", &link, "work");
}

#[test]
fn a_bare_name_is_looked_up_on_the_path_of_the_program_that_starts_it() {
    let layout = Layout::new("program-lookup");
    let (serve_bin, agent_bin) = (layout.at("serve-bin"), layout.at("agent-bin"));
    let served = serve_bin.join(program_file("workcell-test-srt"));
    let own_srt = agent_bin.join(program_file("workcell-test-srt"));
    let own_agent = agent_bin.join(program_file("workcell-test-agent"));
    for program in [&served, &own_srt, &own_agent] {
        place_program(program);
    }
    let serve_path = search_path(std::slice::from_ref(&serve_bin));
    let serve_path = Some(OsStr::new(&serve_path));
    let mut programs = Programs::outside(&layout);
    programs.sandbox = "workcell-test-srt".to_owned();
    programs.agent = "workcell-test-agent".to_owned();
    let found = |programs: &Programs| {
        let config = programs.config(&layout.at("sessions"), &layout.at("work"), &layout);
        started_programs(&config, serve_path)
    };
    let gateway = ("gateway command".to_owned(), programs.gateway.clone());
    let sandbox = ("sandbox command".to_owned(), served.clone());
    // Without a `PATH` of its own the agent is looked up on the one of `serve`, where only srt is.
    assert_eq!(
        found(&programs),
        [gateway.clone(), sandbox.clone(), sandbox.clone()]
    );
    programs.agent_path = Some(search_path(std::slice::from_ref(&agent_bin)));
    assert_eq!(
        found(&programs),
        [
            gateway,
            sandbox,
            ("sandbox command".to_owned(), own_srt),
            ("command of agent coder".to_owned(), own_agent),
        ]
    );
}

#[test]
fn a_workcell_binary_in_the_workspace_or_the_sessions_root_is_refused() {
    let layout = Layout::new("program-self");
    // The check takes the running binary, here the test binary.
    let binary = std::env::current_exe().unwrap();
    let around = binary.parent().unwrap();
    for (config, name) in [
        (
            engine_config(&layout.at("sessions"), Some(around), None),
            "workspace",
        ),
        (engine_config(around, None, None), "sessions_root"),
    ] {
        assert_overlap(
            &layout.at("etc/engine.json"),
            &layout.at("wf"),
            &config,
            ("workcell binary", &binary),
            (name, around),
        );
    }
}

// check_search_paths ----------------------------------------------------------------------------

const PATH_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// `entries` joined as a `PATH`, empty entries kept.
fn raw_path(entries: &[&str]) -> String {
    entries.join(&PATH_SEPARATOR.to_string())
}

/// The config of [`Programs::outside`] with this fixed `PATH` for the agent.
fn config_with_agent_path(layout: &Layout, path: Option<String>) -> EngineConfig {
    let mut programs = Programs::outside(layout);
    programs.agent_path = path;
    programs.config(&layout.at("sessions"), &layout.at("work"), layout)
}

fn assert_path_refused(config: &EngineConfig, serve_path: Option<&str>, whose: &str, entry: &str) {
    let error = check_search_paths(config, serve_path.map(OsStr::new))
        .expect_err("the PATH has a bad entry")
        .to_string();
    let want = format!(
        "refusing to start: the PATH of {whose} has the entry {entry}, which is not an absolute \
         path"
    );
    assert!(error.contains(&want), "{error} does not contain {want}");
}

/// Each `PATH` with one bad entry among absolute ones, and how the message names that entry.
fn bad_paths(layout: &Layout) -> Vec<(String, &'static str)> {
    let (a, b) = (text(&layout.at("etc")), text(&layout.at("wf")));
    let (a, b) = (a.as_str(), b.as_str());
    vec![
        (raw_path(&["", a]), "(empty)"),
        (raw_path(&[a, "", b]), "(empty)"),
        (raw_path(&[a, ""]), "(empty)"),
        (String::new(), "(empty)"),
        (raw_path(&[a, "."]), "."),
        (raw_path(&["bin", a]), "bin"),
        (raw_path(&[a, "./bin", b]), "./bin"),
    ]
}

#[test]
fn an_empty_or_relative_entry_in_an_agents_fixed_path_is_refused() {
    let layout = Layout::new("search-agent");
    let serve_path = search_path(&[layout.at("etc")]);
    for (path, entry) in bad_paths(&layout) {
        let config = config_with_agent_path(&layout, Some(path));
        assert_path_refused(&config, None, "agent coder", entry);
        assert_path_refused(&config, Some(&serve_path), "agent coder", entry);
    }
}

#[test]
fn an_empty_or_relative_entry_in_the_path_of_serve_is_refused() {
    let layout = Layout::new("search-serve");
    let config = config_with_agent_path(&layout, None);
    for (path, entry) in bad_paths(&layout) {
        assert_path_refused(&config, Some(&path), "serve", entry);
    }
}

#[test]
fn absolute_entries_and_unset_paths_are_accepted() {
    let layout = Layout::new("search-accepted");
    let path = search_path(&[layout.at("etc"), layout.at("wf")]);
    // The agent has no fixed `PATH`, then one.
    for agent_path in [None, Some(path.clone())] {
        let config = config_with_agent_path(&layout, agent_path);
        for serve_path in [None, Some(OsStr::new(&path))] {
            check_search_paths(&config, serve_path).unwrap();
        }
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
