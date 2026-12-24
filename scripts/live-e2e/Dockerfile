# The one image of the live end-to-end bed (container.sh and run.sh). Build context: a staged
# directory with the cargo inputs only (Cargo.toml, Cargo.lock, rustfmt.toml, crates/), no target/.
#
# Stage 2 repeats the recipe of spikes/sandbox-in-pod/image/Dockerfile (Node 22, bubblewrap, socat,
# ripgrep, srt, Claude Code, claude-agent-acp, uid 1000 "spike") and adds opencode 2.x (a pinned
# release tarball, not npm), agentgateway, `workcell` and `workcell-live-checks`. The spike's probe/
# files are not needed here.

ARG RUST_IMAGE=rust:1-bookworm
ARG NODE_IMAGE=node:22-bookworm-slim

FROM ${RUST_IMAGE} AS build
WORKDIR /src
COPY . .
# The cache mounts keep the registry and the target dir between builds. They live in the bed's own
# buildx builder, which `purge` removes.
RUN --mount=type=cache,id=wce2e-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=wce2e-cargo-target,target=/src/target \
    cargo build --release --locked -p workcell -p workcell-live-checks \
    && install -D -m 755 -t /out target/release/workcell target/release/workcell-live-checks

FROM ${NODE_IMAGE}

# bubblewrap below 0.12.0 has a known sandbox escape (CVE-2026-87766). The package is left unpinned
# on purpose so security updates arrive. The bed separately refuses versions the profiles were not
# measured with (scripts/live-e2e/measured-versions, ADR-0035).
# A cached layer keeps the old package: rebuild with --no-cache to pick up an update.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bubblewrap socat ripgrep curl ca-certificates procps \
        util-linux mount perl-base git openssl \
    && rm -rf /var/lib/apt/lists/* \
    && v=$(dpkg-query -W -f='${Version}' bubblewrap) \
    && echo "bubblewrap $v" \
    && dpkg --compare-versions "$v" ge '0.12.0~'

RUN npm install -g @anthropic-ai/sandbox-runtime@0.0.83

RUN npm install -g @anthropic-ai/claude-code@2.1.353 \
        @agentclientprotocol/claude-agent-acp@0.118.1

# opencode v2.6.6, Linux x64, from the public GitHub release (opencode 2.x is not on npm). The
# sha256 is pinned: the build fails on any other content. The tarball holds one file, `opencode`.
ARG OPENCODE_VERSION=v2.6.6
ARG OPENCODE_SHA256=66c939505a2f03124afbe472501be419ab12c41458563ae09932c8bc6aa5072e
RUN curl -fsSL -o /tmp/opencode.tar.gz \
        "https://github.com/anomalyco/opencode/releases/download/${OPENCODE_VERSION}/opencode-linux-x64.tar.gz" \
    && echo "${OPENCODE_SHA256}  /tmp/opencode.tar.gz" | sha256sum -c - \
    && mkdir /tmp/opencode-x \
    && tar -xzf /tmp/opencode.tar.gz -C /tmp/opencode-x opencode \
    && install -m 755 /tmp/opencode-x/opencode /usr/local/bin/opencode \
    && rm -rf /tmp/opencode.tar.gz /tmp/opencode-x \
    && test "$(opencode --version)" = "opencode ${OPENCODE_VERSION}"

# agentgateway v1.8.1, Linux amd64, from the public release. The sha256 is pinned: the build fails
# on any other content. The same version and sha256 are in .github/workflows/ci.yml; change both
# together.
ARG AGW_VERSION=v1.8.1
ARG AGW_SHA256=69ed119d794b772eaeab84e7384043a8557c3b336c7a1988284ad682549bb191
RUN curl -fsSL -o /tmp/agentgateway \
        "https://github.com/agentgateway/agentgateway/releases/download/${AGW_VERSION}/agentgateway-linux-amd64" \
    && echo "${AGW_SHA256}  /tmp/agentgateway" | sha256sum -c - \
    && install -D -m 755 /tmp/agentgateway /opt/workcell/bin/agentgateway \
    && rm -f /tmp/agentgateway

COPY --from=build /out/ /opt/workcell/bin/

# The node base image already has a user with uid 1000 (node). Replace it with "spike".
RUN (userdel -r node 2>/dev/null || true) \
    && groupadd --gid 1000 spike \
    && useradd --uid 1000 --gid 1000 --create-home --home-dir /home/spike --shell /bin/bash spike

# The throwaway git forge of the bed: a uid of its own, and the one directory it writes, which no
# other uid can enter. It is outside /var/lib/wce2e, /stage, /work and /tmp, which check 6 searches.
RUN groupadd --gid 1003 forge \
    && useradd --uid 1003 --gid 1003 --no-create-home --shell /usr/sbin/nologin forge \
    && install -d -o forge -g forge -m 0700 /var/lib/wce2e-forge

# ADR-0022: the gateway and control-plane uids, so ps and ls show names. No home, no shell. The
# last check makes the build fail if a tool the engine or `workcell-live-checks` needs is missing.
RUN groupadd --gid 1001 gateway \
    && useradd --uid 1001 --gid 1001 --no-create-home --shell /usr/sbin/nologin gateway \
    && groupadd --gid 1002 serve \
    && useradd --uid 1002 --gid 1002 --no-create-home --shell /usr/sbin/nologin serve \
    && for t in setpriv kill find; do \
         p=$(command -v "$t" 2>/dev/null); \
         if [ "$t" = kill ]; then [ -x /bin/kill ] || [ -x /usr/bin/kill ] || exit 1; \
         else [ -n "$p" ] && [ -x "$p" ] && [ -f "$p" ] || exit 1; fi; \
       done

# No /var/lib/wce2e or /work directories here: the unit mounts a root-owned volume on each of
# state, db, sessions, probe and /work, and `workcell-live-checks start` creates the per-uid
# subdirectories.

# The unit overrides this (uid 0 with SETUID and SETGID only; ADR-0022); the plain image
# default stays non-root. generate and the binary extraction run as 1000.
USER 1000
WORKDIR /home/spike
CMD ["sleep", "infinity"]
