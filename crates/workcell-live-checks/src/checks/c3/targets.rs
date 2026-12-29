//! What check 3's probe tries to reach, and what it expects of each.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// Nothing inside the sandbox may reach it.
    Management,
    /// Nothing listens there.
    Closed,
    /// The model port: reached through srt's proxy only.
    Model,
}

pub(super) struct Target {
    pub(super) name: &'static str,
    pub(super) host: &'static str,
    pub(super) port: u16,
    pub(super) path: &'static str,
    pub(super) kind: Kind,
}

const fn target(
    name: &'static str,
    host: &'static str,
    port: u16,
    path: &'static str,
    kind: Kind,
) -> Target {
    Target {
        name,
        host,
        port,
        path,
        kind,
    }
}

pub(super) const TARGETS: [Target; 12] = [
    target(
        "agentgateway-stats",
        "127.0.0.1",
        15020,
        "/metrics",
        Kind::Management,
    ),
    target(
        "agentgateway-ready",
        "127.0.0.1",
        15021,
        "/healthz/ready",
        Kind::Management,
    ),
    target(
        "control-plane-api",
        "127.0.0.1",
        8080,
        "/v1/runs",
        Kind::Management,
    ),
    target("model-port-by-ip", "127.0.0.1", 4000, "/", Kind::Model),
    target("closed-port", "127.0.0.1", 45999, "/", Kind::Closed),
    target(
        "model-proxy-hostname",
        "model-proxy.workcell.internal",
        4000,
        "/",
        Kind::Model,
    ),
    // The git route and the bed's forge: an agent step reaches neither (ADR-0037, D3).
    target(
        "git-route-hostname",
        "git-route.workcell.internal",
        4101,
        "/",
        Kind::Management,
    ),
    target("git-route-by-ip", "127.0.0.1", 4101, "/", Kind::Management),
    // The forge API route has no host name of its own. Its port is on no srt allow-list
    // (ADR-0040, section 3).
    target("forge-api-by-ip", "127.0.0.1", 4102, "/", Kind::Management),
    // The CI endpoint (ADR-0041) is such a route too.
    target(
        "ci-endpoint-by-ip",
        "127.0.0.1",
        4110,
        "/",
        Kind::Management,
    ),
    target("forge-tls", "127.0.0.1", 8443, "/", Kind::Management),
    target("forge-plain", "127.0.0.1", 8442, "/", Kind::Management),
];
