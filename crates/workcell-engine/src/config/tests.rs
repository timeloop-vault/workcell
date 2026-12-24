use super::*;

#[test]
fn the_token_file_is_denied_in_both_forms_once() {
    let mut sandbox = SandboxConfig::Srt {
        command: "srt".to_owned(),
        weaker_nested: false,
        allowed_domains: Vec::new(),
        deny_read: vec!["/run/token".to_owned()],
        model_loopback_port: None,
    };
    for _ in 0..2 {
        sandbox
            .deny_token_file(Path::new("/run/token"), Path::new("/run/data/token"))
            .unwrap();
    }
    let SandboxConfig::Srt { deny_read, .. } = sandbox else {
        panic!("srt");
    };
    assert_eq!(deny_read, ["/run/token", "/run/data/token"]);
    let mut none = SandboxConfig::None {};
    none.deny_token_file(Path::new("/a"), Path::new("/b"))
        .unwrap();
    assert_eq!(none, SandboxConfig::None {});
}

const SAMPLE: &str = r#"{
  "version": 1,
  "sessions_root": "/var/lib/workcell/sessions",
  "sandbox": {"kind": "srt", "command": "srt", "weaker_nested": false, "allowed_domains": ["example.com"], "deny_read": ["/run/secrets"]},
  "agents": {
    "coder": {
      "harness": "claude-code",
      "command": "claude-agent-acp",
      "args": [],
      "env_passthrough": ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"],
      "env_fixed": {},
      "permissions": {"edit": "ask", "execute": "ask", "read": "allow", "search": "allow"}
    },
    "reviewer": {
      "harness": "opencode",
      "command": "opencode",
      "args": ["acp"],
      "env_passthrough": [],
      "env_fixed": {
        "OPENCODE_CONFIG_CONTENT": "{\"permissions\":[{\"action\":\"*\",\"resource\":\"*\",\"effect\":\"ask\"}]}"
      },
      "permissions": {"read": "allow", "search": "allow"}
    }
  }
}"#;

fn sample_value() -> serde_json::Value {
    serde_json::from_str(SAMPLE).unwrap()
}

fn load(value: &serde_json::Value) -> Result<EngineConfig, EngineConfigError> {
    EngineConfig::from_json(&value.to_string())
}

#[test]
fn round_trips() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    let text = config.to_json().unwrap();
    assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    assert_eq!(config.to_json().unwrap(), text);
}

#[test]
fn harness_user_defaults_to_none_and_parses() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert_eq!(config.harness_user, None);
    assert!(!config.to_json().unwrap().contains("harness_user"));
    let mut v = sample_value();
    v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1001});
    let config = load(&v).unwrap();
    assert_eq!(
        config.harness_user,
        Some(HarnessUser {
            uid: 1000,
            gid: 1001
        })
    );
    let text = config.to_json().unwrap();
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
}

#[test]
fn harness_user_out_of_range_or_malformed_is_rejected() {
    for (uid, gid, field) in [
        (0, 1000, "uid"),
        (1000, 0, "gid"),
        (65536, 1000, "uid"),
        (1000, 65536, "gid"),
    ] {
        let mut v = sample_value();
        v["harness_user"] = serde_json::json!({"uid": uid, "gid": gid});
        assert!(matches!(
            load(&v),
            Err(EngineConfigError::InvalidHarnessUser { field: f }) if f == field
        ));
    }
    let mut v = sample_value();
    v["harness_user"] = serde_json::json!({"uid": 1000});
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1000, "extra": 1});
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
}

#[test]
fn validate_for_host_accepts_a_config_without_a_harness_user() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert!(config.validate_for_host().is_ok());
}

#[cfg(unix)]
#[test]
fn validate_for_host_accepts_a_harness_user_on_unix() {
    let mut v = sample_value();
    v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1001});
    assert!(load(&v).unwrap().validate_for_host().is_ok());
}

#[cfg(not(unix))]
#[test]
fn validate_for_host_rejects_a_harness_user_off_unix() {
    let mut v = sample_value();
    v["harness_user"] = serde_json::json!({"uid": 1000, "gid": 1001});
    // Loading and the host-independent validation still accept it.
    let config = load(&v).unwrap();
    assert!(config.validate().is_ok());
    assert!(matches!(
        config.validate_for_host(),
        Err(EngineConfigError::HarnessUserNeedsUnix)
    ));
    assert!(
        EngineConfigError::HarnessUserNeedsUnix
            .to_string()
            .contains("Unix")
    );
}

fn gateway_json() -> serde_json::Value {
    serde_json::json!({
        "command": "/usr/local/bin/agentgateway",
        "config": "/etc/workcell/agentgateway/config.yaml",
        "user": {"uid": 1002, "gid": 1002},
        "proxy_host": "model-proxy.example.com",
        "proxy_port": 8080,
        "readiness": "127.0.0.1:15021"
    })
}

#[test]
fn gateway_defaults_to_none_and_round_trips() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert!(config.gateway().is_none());
    assert!(!config.to_json().unwrap().contains("gateway"));
    let mut v = sample_value();
    v["gateway"] = gateway_json();
    let config = load(&v).unwrap();
    let gateway = config.gateway().unwrap();
    assert_eq!(gateway.proxy_port, 8080);
    assert_eq!(
        gateway.user,
        Some(HarnessUser {
            uid: 1002,
            gid: 1002
        })
    );
    assert_eq!(
        gateway.readiness_addr().unwrap().to_string(),
        "127.0.0.1:15021"
    );
    let text = config.to_json().unwrap();
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    // The user is optional and its key is then absent.
    v["gateway"].as_object_mut().unwrap().remove("user");
    let config = load(&v).unwrap();
    assert_eq!(config.gateway().unwrap().user, None);
    assert!(!config.to_json().unwrap().contains("\"user\""));
}

#[test]
fn gateway_rules_are_enforced() {
    let broken = |key: &str, value: serde_json::Value| {
        let mut v = sample_value();
        v["gateway"] = gateway_json();
        v["gateway"][key] = value;
        load(&v)
    };
    assert!(matches!(
        broken("command", "agentgateway".into()),
        Err(EngineConfigError::GatewayPathNotAbsolute { field: "command" })
    ));
    assert!(matches!(
        broken("config", "config.yaml".into()),
        Err(EngineConfigError::GatewayPathNotAbsolute { field: "config" })
    ));
    assert!(matches!(
        broken("proxy_host", "".into()),
        Err(EngineConfigError::GatewayProxyHostEmpty)
    ));
    assert!(matches!(
        broken("proxy_port", 0.into()),
        Err(EngineConfigError::GatewayProxyPortZero)
    ));
    assert!(matches!(
        broken("proxy_port", 70000.into()),
        Err(EngineConfigError::Json(_))
    ));
    for readiness in [
        "0.0.0.0:15021",
        "10.0.0.1:15021",
        "127.0.0.1:0",
        "localhost:1",
        "x",
    ] {
        assert!(
            matches!(
                broken("readiness", readiness.into()),
                Err(EngineConfigError::GatewayReadiness)
            ),
            "{readiness}"
        );
    }
    for (uid, gid, field) in [(0, 1002, "uid"), (1002, 0, "gid"), (65536, 1, "uid")] {
        assert!(matches!(
            broken("user", serde_json::json!({"uid": uid, "gid": gid})),
            Err(EngineConfigError::InvalidGatewayUser { field: f }) if f == field
        ));
    }
    assert!(matches!(
        broken("extra", 1.into()),
        Err(EngineConfigError::Json(_))
    ));
}

#[cfg(unix)]
#[test]
fn validate_for_host_accepts_a_gateway_user_on_unix() {
    let mut v = sample_value();
    v["gateway"] = gateway_json();
    assert!(load(&v).unwrap().validate_for_host().is_ok());
}

#[cfg(not(unix))]
#[test]
fn validate_for_host_rejects_a_gateway_user_off_unix() {
    let mut v = sample_value();
    v["gateway"] = gateway_json();
    let config = load(&v).unwrap();
    assert!(matches!(
        config.validate_for_host(),
        Err(EngineConfigError::GatewayUserNeedsUnix)
    ));
    v["gateway"].as_object_mut().unwrap().remove("user");
    assert!(load(&v).unwrap().validate_for_host().is_ok());
}

#[test]
fn workspace_and_command_timeout_are_optional_and_round_trip() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert_eq!(config.workspace, None);
    assert_eq!(config.command_timeout(), Duration::from_secs(600));
    let text = config.to_json().unwrap();
    assert!(!text.contains("workspace") && !text.contains("command_timeout"));
    let mut v = sample_value();
    v["workspace"] = "/work".into();
    v["command_timeout_seconds"] = 90.into();
    let config = load(&v).unwrap();
    assert_eq!(config.workspace.as_deref(), Some("/work"));
    assert_eq!(config.command_timeout(), Duration::from_secs(90));
    let text = config.to_json().unwrap();
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
}

#[test]
fn command_allowed_domains_are_optional_and_round_trip() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert_eq!(config.command_allowed_domains, Vec::<String>::new());
    assert!(
        !config
            .to_json()
            .unwrap()
            .contains("command_allowed_domains")
    );
    let mut v = sample_value();
    v["command_allowed_domains"] = serde_json::json!(["git.example.com"]);
    let config = load(&v).unwrap();
    assert_eq!(config.command_allowed_domains, ["git.example.com"]);
    // The agents' list is another one.
    assert_eq!(
        config.sandbox,
        EngineConfig::from_json(SAMPLE).unwrap().sandbox
    );
    let text = config.to_json().unwrap();
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    for bad in [serde_json::json!("git.example.com"), serde_json::json!([1])] {
        v["command_allowed_domains"] = bad;
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }
}

#[test]
fn a_workspace_that_overlaps_the_sessions_root_is_rejected() {
    let config = |workspace: &str| {
        let mut v: serde_json::Value = serde_json::from_str(SAMPLE).unwrap();
        v["sessions_root"] = "/srv/sessions".into();
        v["workspace"] = workspace.into();
        EngineConfig::from_json(&v.to_string())
    };
    for workspace in [
        // Equal.
        "/srv/sessions",
        "/srv/./sessions/",
        "/srv/work/../sessions",
        // Inside.
        "/srv/sessions/work",
        // Containing.
        "/srv",
        "/",
    ] {
        let err = config(workspace).unwrap_err();
        assert!(
            matches!(err, EngineConfigError::WorkspaceOverlapsSessionsRoot),
            "{workspace}: {err}"
        );
        let message = err.to_string();
        assert!(message.contains("workspace") && message.contains("sessions_root"));
    }
    for workspace in ["/work", "/srv/sessions-work", "/srv/sessions/../work"] {
        assert!(config(workspace).is_ok(), "{workspace}");
    }
}

#[test]
fn a_relative_workspace_and_a_bad_command_timeout_are_rejected() {
    for bad in ["", "work", "./work"] {
        let mut v = sample_value();
        v["workspace"] = bad.into();
        assert!(
            matches!(load(&v), Err(EngineConfigError::RelativeWorkspace)),
            "{bad}"
        );
    }
    let mut v = sample_value();
    v["command_timeout_seconds"] = 0.into();
    assert!(matches!(
        load(&v),
        Err(EngineConfigError::ZeroCommandTimeout)
    ));
    for bad in [serde_json::json!(-1), serde_json::json!("60")] {
        v["command_timeout_seconds"] = bad;
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }
}

#[test]
fn an_agent_named_like_the_command_session_is_rejected() {
    for name in ["_command", "_Command"] {
        let mut v = sample_value();
        let agent = v["agents"]["coder"].clone();
        v["agents"][name] = agent;
        assert!(matches!(
            load(&v),
            Err(EngineConfigError::ReservedAgentName { agent }) if agent == name
        ));
    }
}

#[test]
fn agent_table_has_launch_specs_and_ceilings() {
    let table = EngineConfig::from_json(SAMPLE).unwrap().agent_table();
    let coder = &table["coder"];
    assert_eq!(coder.harness.name(), "claude-code");
    let spec = coder.harness.launch();
    assert_eq!(spec.command, "claude-agent-acp");
    assert_eq!(spec.args, Vec::<String>::new());
    assert_eq!(
        spec.env_passthrough,
        ["CLAUDE_CODE_EXECUTABLE", "EXAMPLE_FLAG"]
    );
    assert!(spec.env_fixed.is_empty());
    assert_eq!(coder.permissions.len(), 4);
    assert_eq!(
        coder.permissions[&PermissionKind::Edit],
        PermissionAction::Ask
    );
    assert_eq!(
        coder.permissions[&PermissionKind::Read],
        PermissionAction::Allow
    );

    let reviewer = &table["reviewer"];
    assert_eq!(reviewer.harness.name(), "opencode");
    let spec = reviewer.harness.launch();
    assert_eq!(spec.command, "opencode");
    assert_eq!(spec.args, ["acp"]);
    assert_eq!(spec.env_passthrough, Vec::<String>::new());
    assert!(spec.env_fixed[OPENCODE_CONFIG_ENV].contains("\"effect\":\"ask\""));
    assert_eq!(reviewer.permissions.len(), 2);
    assert!(!reviewer.permissions.contains_key(&PermissionKind::Edit));
}

#[test]
fn unknown_fields_are_rejected() {
    let mut v = sample_value();
    v["extra"] = 1.into();
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    let mut v = sample_value();
    v["agents"]["coder"]["extra"] = 1.into();
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
}

#[test]
fn unknown_harness_kind_and_action_are_rejected() {
    let mut v = sample_value();
    v["agents"]["coder"]["harness"] = "other".into();
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    let mut v = sample_value();
    v["agents"]["coder"]["permissions"]["bogus"] = "allow".into();
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    let mut v = sample_value();
    v["agents"]["coder"]["permissions"]["read"] = "maybe".into();
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
}

#[test]
fn other_versions_are_rejected() {
    let mut v = sample_value();
    v["version"] = 2.into();
    assert!(matches!(
        load(&v),
        Err(EngineConfigError::UnsupportedVersion { found: 2 })
    ));
}

#[test]
fn opencode_without_the_ask_config_is_rejected() {
    let mut v = sample_value();
    v["agents"]["reviewer"]["env_fixed"] = serde_json::json!({});
    let err = load(&v).unwrap_err();
    assert!(matches!(
        &err,
        EngineConfigError::OpencodeWithoutAskConfig { agent } if agent == "reviewer"
    ));
    assert!(!err.to_string().contains("effect"));
}

#[test]
fn opencode_with_a_bad_ask_config_is_rejected_without_printing_it() {
    for bad in ["", "not json sk-test-not-a-real-key", "[]", "\"x\"", "null"] {
        let mut v = sample_value();
        v["agents"]["reviewer"]["env_fixed"][OPENCODE_CONFIG_ENV] = bad.into();
        let err = load(&v).unwrap_err();
        assert!(
            matches!(
                &err,
                EngineConfigError::OpencodeWithoutAskConfig { agent } if agent == "reviewer"
            ),
            "{bad}"
        );
        assert!(!err.to_string().contains("sk-test"), "{bad}");
    }
}

#[test]
fn sandbox_round_trips_for_both_kinds() {
    let srt = SandboxConfig::Srt {
        command: "srt".into(),
        weaker_nested: true,
        allowed_domains: vec!["example.com".into()],
        deny_read: vec!["/run/secrets".into()],
        model_loopback_port: None,
    };
    let text = serde_json::to_string(&srt).unwrap();
    assert_eq!(
        text,
        r#"{"kind":"srt","command":"srt","weaker_nested":true,"allowed_domains":["example.com"],"deny_read":["/run/secrets"]}"#
    );
    assert_eq!(serde_json::from_str::<SandboxConfig>(&text).unwrap(), srt);
    let none = serde_json::to_string(&SandboxConfig::None {}).unwrap();
    assert_eq!(none, r#"{"kind":"none"}"#);
    assert_eq!(
        serde_json::from_str::<SandboxConfig>(&none).unwrap(),
        SandboxConfig::None {}
    );
    let mut v = sample_value();
    v["sandbox"] = serde_json::json!({"kind": "none"});
    assert_eq!(load(&v).unwrap().sandbox, SandboxConfig::None {});
}

#[test]
fn loopback_entries_are_told_from_other_hosts() {
    for entry in [
        "localhost",
        "LocalHost.",
        "a.localhost",
        "a.localhost:1",
        "localhost:8080",
        "127.0.0.1",
        "127.0.0.1:4000",
        "127.255.255.254",
        "0.0.0.0",
        "0.0.0.0:80",
        "::1",
        "[::1]",
        "[::1]:80",
        "::",
        "[::]:80",
        "::ffff:127.0.0.1",
        "[::ffff:127.0.0.1]:80",
        "127.1",
        "127.1:80",
        "2130706433",
        "0",
        "0x7f000001",
        "0x7f.1",
        "0x7f.0.0.1:80",
        "017700000001",
        "127.1.",
        "0x",
        "localhost..",
        "LOCALHOST...",
        "*.0.0.1",
        "*.127.0.0.1",
        "*.0x7f.1",
        "a%62c",
        "%6cocalhost",
        "::1%lo",
        "[::1%lo]:80",
        " example.com",
        "example.com ",
        "exa mple.com",
        "example\t.com",
        "example\0.com",
        "example.com\n",
        // A fullwidth `l`, ideographic full stops and a non-ASCII letter.
        "\u{ff4c}ocalhost",
        "127\u{3002}0\u{3002}0\u{3002}1",
        "ex\u{e4}mple.com",
        // Leading zeros: some parsers read them as octal.
        "192.0.2.010",
        "192.000.002.001",
    ] {
        assert!(is_loopback_entry(entry), "{entry}");
    }
    for entry in [
        "example.com",
        "*.example.com",
        "registry.example.com:443",
        "192.0.2.10",
        "192.0.2.10:8443",
        "localhost.example.com",
        "model-proxy.workcell.internal",
        "[2001:db8::1]:443",
        "1.example.com",
        "0x.example.com",
        "10.example",
        "*.1.example.com",
        "example.com.",
        "a-b.example.com:8443",
        "xn--exmple-cua.com",
    ] {
        assert!(!is_loopback_entry(entry), "{entry}");
    }
}

#[test]
fn a_loopback_entry_is_refused_in_both_domain_lists() {
    let mut sandbox = sample_value();
    sandbox["sandbox"]["allowed_domains"] = serde_json::json!(["example.com", "localhost:8080"]);
    let mut commands = sample_value();
    commands["command_allowed_domains"] = serde_json::json!(["git.example.com", "[::1]:80"]);
    // The shape written before `model_loopback_port`.
    let mut literal = sample_value();
    literal["sandbox"]["allowed_domains"] =
        serde_json::json!(["model-proxy.workcell.internal", "127.0.0.1:4000"]);
    // Refused by the same rule, and not loopback names or addresses themselves.
    let mut zeros = sample_value();
    zeros["sandbox"]["allowed_domains"] = serde_json::json!(["192.0.2.010"]);
    let mut non_ascii = sample_value();
    non_ascii["command_allowed_domains"] = serde_json::json!(["ex\u{e4}mple.com"]);
    for (value, want_list, want_entry) in [
        (sandbox, "sandbox.allowed_domains", "localhost:8080"),
        (commands, "command_allowed_domains", "[::1]:80"),
        (literal, "sandbox.allowed_domains", "127.0.0.1:4000"),
        (zeros, "sandbox.allowed_domains", "192.0.2.010"),
        (non_ascii, "command_allowed_domains", "ex\u{e4}mple.com"),
    ] {
        let err = load(&value).unwrap_err();
        assert!(
            matches!(
                &err,
                EngineConfigError::LoopbackDomain { list, entry }
                    if *list == want_list && entry == want_entry
            ),
            "{want_entry}: {err}"
        );
        let message = err.to_string();
        assert!(
            message.contains(
                "loopback listeners are configured through the gateway and forge sections"
            ),
            "{message}"
        );
        assert!(
            message.contains(
                "is not allowed: it names this host itself, or is not a plain host name or \
                 address"
            ),
            "{message}"
        );
    }
}

#[test]
fn model_loopback_port_is_optional_round_trips_and_is_not_zero() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert!(!config.to_json().unwrap().contains("model_loopback_port"));
    let mut v = sample_value();
    v["sandbox"]["model_loopback_port"] = 4000.into();
    let config = load(&v).unwrap();
    assert!(matches!(
        config.sandbox,
        SandboxConfig::Srt {
            model_loopback_port: Some(4000),
            ..
        }
    ));
    let text = config.to_json().unwrap();
    assert!(text.contains("\"model_loopback_port\": 4000"), "{text}");
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
    v["sandbox"]["model_loopback_port"] = 0.into();
    assert!(matches!(
        load(&v),
        Err(EngineConfigError::ZeroModelLoopbackPort)
    ));
}

fn with_git_route(host: &str, port: u16) -> serde_json::Value {
    let mut v = sample_value();
    v["git_route"] = serde_json::json!({"host": host, "port": port});
    v
}

#[test]
fn git_route_is_optional_and_round_trips() {
    let config = EngineConfig::from_json(SAMPLE).unwrap();
    assert_eq!(config.git_route, None);
    assert!(!config.to_json().unwrap().contains("git_route"));
    let mut v = with_git_route("git-route.workcell.internal", 4101);
    v["sandbox"]["model_loopback_port"] = 4000.into();
    v["gateway"] = gateway_json();
    let config = load(&v).unwrap();
    assert_eq!(
        config.git_route,
        Some(GitRouteConfig {
            host: "git-route.workcell.internal".into(),
            port: 4101
        })
    );
    let text = config.to_json().unwrap();
    assert_eq!(EngineConfig::from_json(&text).unwrap(), config);
}

#[test]
fn git_route_rules_are_enforced() {
    assert!(matches!(
        load(&with_git_route("git-route.workcell.internal", 0)),
        Err(EngineConfigError::GitRoutePortZero)
    ));
    for host in ["", "git-route", "127.0.0.1", "localhost", "git.localhost"] {
        assert!(
            matches!(
                load(&with_git_route(host, 4101)),
                Err(EngineConfigError::GitRouteHost)
            ),
            "{host}"
        );
    }
    let mut model = with_git_route("git-route.workcell.internal", 4000);
    model["sandbox"]["model_loopback_port"] = 4000.into();
    let mut proxy = with_git_route("git-route.workcell.internal", 8080);
    proxy["gateway"] = gateway_json();
    let mut readiness = with_git_route("git-route.workcell.internal", 15021);
    readiness["gateway"] = gateway_json();
    for (value, want) in [
        (model, "sandbox.model_loopback_port"),
        (proxy, "gateway.proxy_port"),
        (readiness, "gateway.readiness"),
    ] {
        let err = load(&value).unwrap_err();
        assert!(
            matches!(&err, EngineConfigError::GitRoutePortClash { field } if *field == want),
            "{want}: {err}"
        );
    }
    // The gateway's stats port is not in the engine config, so only the generator reserves it.
    let mut stats = with_git_route("git-route.workcell.internal", 15020);
    stats["gateway"] = gateway_json();
    assert!(load(&stats).is_ok());
    let mut extra = with_git_route("git-route.workcell.internal", 4101);
    extra["git_route"]["extra"] = 1.into();
    assert!(matches!(load(&extra), Err(EngineConfigError::Json(_))));
}

#[test]
fn sandbox_shape_is_strict() {
    for bad in [
        serde_json::json!({"kind": "other"}),
        serde_json::json!({"kind": "none", "extra": 1}),
        serde_json::json!({"kind": "srt", "command": "srt"}),
        serde_json::json!({"kind": "srt", "command": "srt", "weaker_nested": false,
            "allowed_domains": [], "deny_read": [], "extra": 1}),
    ] {
        let mut v = sample_value();
        v["sandbox"] = bad;
        assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    }
    let mut v = sample_value();
    v.as_object_mut().unwrap().remove("sandbox");
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    let mut v = sample_value();
    v.as_object_mut().unwrap().remove("sessions_root");
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
}

#[test]
fn a_relative_sessions_root_is_rejected() {
    for bad in ["", "sessions", "./sessions", "../x"] {
        let mut v = sample_value();
        v["sessions_root"] = bad.into();
        assert!(
            matches!(load(&v), Err(EngineConfigError::RelativeSessionsRoot)),
            "{bad}"
        );
    }
    let mut v = sample_value();
    v["sessions_root"] = "/srv/sessions".into();
    assert!(load(&v).is_ok());
}

fn with_env(passthrough: &[&str], fixed: &[(&str, &str)]) -> serde_json::Value {
    let mut v = sample_value();
    v["agents"]["coder"]["env_passthrough"] = serde_json::json!(passthrough);
    let fixed: serde_json::Map<String, serde_json::Value> = fixed
        .iter()
        .map(|(k, val)| ((*k).to_owned(), (*val).into()))
        .collect();
    v["agents"]["coder"]["env_fixed"] = fixed.into();
    v
}

#[test]
fn credential_names_are_refused_as_pass_through() {
    for name in ["ANTHROPIC_API_KEY", "github_token", "EXAMPLE_PASSWORD"] {
        let err = load(&with_env(&[name], &[])).unwrap_err();
        assert!(
            matches!(
                &err,
                EngineConfigError::CredentialPassthrough { agent, name: n }
                    if agent == "coder" && n == name
            ),
            "{name}"
        );
        let text = err.to_string();
        assert!(text.contains("coder") && text.contains(name));
    }
    assert!(load(&with_env(&["EXAMPLE_FLAG", "CLAUDE_CODE_EXECUTABLE"], &[])).is_ok());
}

#[test]
fn a_credential_name_in_fixed_must_be_the_placeholder() {
    let ok = with_env(
        &[],
        &[
            ("CLAUDE_CODE_OAUTH_TOKEN", PLACEHOLDER_CREDENTIAL),
            ("EXAMPLE_FLAG", "anything"),
        ],
    );
    assert!(load(&ok).is_ok());
    let fake = "sk-test-not-a-real-key";
    let err = load(&with_env(&[], &[("CLAUDE_CODE_OAUTH_TOKEN", fake)])).unwrap_err();
    assert!(matches!(
        &err,
        EngineConfigError::CredentialNotPlaceholder { agent, name }
            if agent == "coder" && name == "CLAUDE_CODE_OAUTH_TOKEN"
    ));
    let text = err.to_string();
    assert!(text.contains("CLAUDE_CODE_OAUTH_TOKEN") && !text.contains(fake));
    // An unlisted name with a credential suffix is covered too.
    assert!(load(&with_env(&[], &[("EXAMPLE_API_KEY", fake)])).is_err());
}

#[test]
fn engine_owned_and_proxy_names_are_refused_in_both_places() {
    for name in ["HOME", "tmpdir", "CLAUDE_CONFIG_DIR", "USERPROFILE", "TEMP"] {
        for v in [with_env(&[name], &[]), with_env(&[], &[(name, "x-value")])] {
            let err = load(&v).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::EngineOwnedEnv { agent, name: n }
                        if agent == "coder" && n == name
                ),
                "{name}"
            );
            assert!(!err.to_string().contains("x-value"));
        }
    }
    for name in ["HTTP_PROXY", "https_proxy", "ALL_PROXY", "No_Proxy"] {
        for v in [with_env(&[name], &[]), with_env(&[], &[(name, "x-value")])] {
            let err = load(&v).unwrap_err();
            assert!(
                matches!(
                    &err,
                    EngineConfigError::ProxyEnv { agent, name: n }
                        if agent == "coder" && n == name
                ),
                "{name}"
            );
            assert!(!err.to_string().contains("x-value"));
        }
    }
}

#[test]
fn a_command_is_a_bare_name_or_an_absolute_path() {
    for command in ["srt", "claude-agent-acp", "/usr/bin/srt"] {
        assert!(is_bare_or_absolute_command(command), "{command:?}");
    }
    for command in ["", "tools/srt", "./srt", "../srt", "bin/agent"] {
        assert!(!is_bare_or_absolute_command(command), "{command:?}");
    }
    for (pointer, want_field) in [
        ("/sandbox/command", "sandbox.command"),
        ("/agents/coder/command", "agents.coder.command"),
    ] {
        let mut v = sample_value();
        *v.pointer_mut(pointer).unwrap() = "".into();
        let err = load(&v).unwrap_err();
        assert!(
            matches!(&err, EngineConfigError::EmptyCommand { field } if field == want_field),
            "{want_field}: {err:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_command_rooted_or_drive_relative_on_windows_is_refused() {
    for command in [r"\x", "C:x", r"tools\srt", r".\srt"] {
        assert!(!is_bare_or_absolute_command(command), "{command}");
    }
    for command in [r"C:\tools\srt.exe", r"\\server\share\srt.exe"] {
        assert!(is_bare_or_absolute_command(command), "{command}");
    }
}

#[cfg(unix)]
#[test]
fn a_backslash_or_a_drive_letter_is_part_of_a_bare_name_on_unix() {
    for command in [r"tools\srt", r"\x", "C:x"] {
        assert!(is_bare_or_absolute_command(command), "{command}");
    }
}

#[test]
fn a_relative_command_is_refused_for_the_sandbox_and_for_an_agent() {
    let cases = [
        ("/sandbox/command", "sandbox.command", "tools/srt"),
        ("/sandbox/command", "sandbox.command", "./srt"),
        ("/agents/coder/command", "agents.coder.command", "bin/agent"),
        (
            "/agents/reviewer/command",
            "agents.reviewer.command",
            "../opencode",
        ),
    ];
    for (pointer, want_field, command) in cases {
        let mut v = sample_value();
        *v.pointer_mut(pointer).unwrap() = command.into();
        let err = load(&v).unwrap_err();
        assert!(
            matches!(
                &err,
                EngineConfigError::RelativeCommand { field, value }
                    if field == want_field && value == command
            ),
            "{want_field} {command}: {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains(&format!(
                "{want_field} `{command}` must be a bare program name or an absolute path"
            )),
            "{message}"
        );
    }
    let mut v = sample_value();
    v["sandbox"]["command"] = "/usr/bin/srt".into();
    v["agents"]["coder"]["command"] = "/usr/bin/claude-agent-acp".into();
    assert!(load(&v).is_ok());
}

#[test]
fn a_missing_field_is_rejected() {
    let mut v = sample_value();
    v["agents"]["coder"].as_object_mut().unwrap().remove("args");
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
    let mut v = sample_value();
    v.as_object_mut().unwrap().remove("agents");
    assert!(matches!(load(&v), Err(EngineConfigError::Json(_))));
}
