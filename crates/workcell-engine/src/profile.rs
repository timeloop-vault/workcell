//! The sandbox profiles and what each may reach (docs/adr/0037, D1).

use crate::config::GitRouteConfig;

/// The profile a sandboxed step runs under, with the parts of the engine config that make its
/// network allow-list (docs/adr/0037, D1). The list of profiles is closed: an agent step is
/// always `Agent`, and a `run` step is `Workspace` or `ForgeGit`, as its `metadata.profile` says.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Profile<'a> {
    /// An agent step.
    Agent {
        /// `sandbox.allowed_domains`.
        allowed_domains: &'a [String],
        /// `sandbox.model_loopback_port`.
        model_loopback_port: Option<u16>,
    },
    /// A command step, by default.
    Workspace {
        /// `command_allowed_domains`.
        command_allowed_domains: &'a [String],
    },
    /// A command step that asks for the git route.
    ForgeGit {
        /// `git_route`.
        git_route: &'a GitRouteConfig,
    },
}

impl Profile<'_> {
    /// The hosts the profile may reach: srt's `allowedDomains`.
    pub(crate) fn allowed_domains(&self) -> Vec<String> {
        match *self {
            Self::Agent {
                allowed_domains,
                model_loopback_port,
            } => {
                let mut domains = allowed_domains.to_vec();
                domains.extend(model_loopback_port.map(|port| format!("127.0.0.1:{port}")));
                domains
            }
            Self::Workspace {
                command_allowed_domains,
            } => command_allowed_domains.to_vec(),
            // srt decides on host and port, and refuses a name that resolves to loopback unless
            // the literal is listed too (D3). Nothing else is added: any listed name can reach
            // any listed literal port.
            Self::ForgeGit { git_route } => vec![
                format!("{}:{}", git_route.host, git_route.port),
                format!("127.0.0.1:{}", git_route.port),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|e| (*e).to_owned()).collect()
    }

    #[test]
    fn an_agent_gets_the_configured_hosts_then_the_model_listener_when_there_is_one() {
        let configured = list(&["example.com", "*.example.org"]);
        for (port, want) in [
            (
                Some(4000),
                list(&["example.com", "*.example.org", "127.0.0.1:4000"]),
            ),
            (None, configured.clone()),
        ] {
            let profile = Profile::Agent {
                allowed_domains: &configured,
                model_loopback_port: port,
            };
            assert_eq!(profile.allowed_domains(), want, "{port:?}");
        }
    }

    #[test]
    fn each_profile_takes_only_its_own_part_of_the_config() {
        let agents = list(&["agents.example.com"]);
        let commands = list(&["git.example.com", "registry.example.com:443"]);
        let route = GitRouteConfig {
            host: "git-route.workcell.internal".to_owned(),
            port: 4101,
        };
        // All of the config is filled in; each profile is made from it.
        let agent = Profile::Agent {
            allowed_domains: &agents,
            model_loopback_port: Some(4000),
        };
        let workspace = Profile::Workspace {
            command_allowed_domains: &commands,
        };
        let forge = Profile::ForgeGit { git_route: &route };
        assert_eq!(
            agent.allowed_domains(),
            list(&["agents.example.com", "127.0.0.1:4000"])
        );
        assert_eq!(workspace.allowed_domains(), commands);
        assert_eq!(
            forge.allowed_domains(),
            list(&["git-route.workcell.internal:4101", "127.0.0.1:4101"])
        );
    }
}
