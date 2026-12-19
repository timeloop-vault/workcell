# Spike image: Node plus srt and its system dependencies. Build context: spikes/sandbox-in-pod/
FROM node:22-bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bubblewrap socat ripgrep curl ca-certificates procps \
        util-linux mount perl-base \
    && rm -rf /var/lib/apt/lists/*

RUN npm install -g @anthropic-ai/sandbox-runtime@0.0.83

# Harnesses for the start-up checks (no credential, no model call). Versions are the latest on
# npm when this was written; the ACP adapter is the version spikes/acp-drive/ used.
RUN npm install -g @anthropic-ai/claude-code@2.1.353 \
        @agentclientprotocol/claude-agent-acp@0.118.1 opencode-ai@1.19.6

COPY probe/ /opt/spike/

# The node base image already has a user with uid 1000 (node). Replace it with "spike".
RUN (userdel -r node 2>/dev/null || true) \
    && groupadd --gid 1000 spike \
    && useradd --uid 1000 --gid 1000 --create-home --home-dir /home/spike --shell /bin/bash spike

USER 1000
WORKDIR /home/spike
CMD ["sleep", "infinity"]
