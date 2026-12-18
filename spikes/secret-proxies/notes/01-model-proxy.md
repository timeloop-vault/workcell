# 01 - Model proxy: agentgateway v1.8.1 in front of a fake Anthropic upstream

Run: `scripts/fetch-agentgateway.sh && model-proxy/run.sh` from WSL (Debian). Raw evidence is
written to `out/model-proxy/` (ignored by git). The fake upstream is `stubs/fake_anthropic.py`.
The client is curl and sends no API key unless a check says so.

Setup facts that matter:

- The gateway watches its config and key files with inotify, which does not work on `/mnt/c`.
  `run.sh` copies the config to a `mktemp -d` on the Linux filesystem and writes key files there.
- Config used: `llm.models[0]` with `name: "*"`, `provider: anthropic`, `baseUrl` pointing at
  the stub, and `apiKey`. The `"*"` pattern worked as written.

## Verdicts

| Check | Verdict |
| --- | --- |
| 1a Anthropic passthrough, key injected | yes |
| 1b client cannot override the key | yes |
| 2 SSE streams incrementally and intact | yes |
| S1 key from env var | yes (fails fast if unset) |
| S2 key from file, live rotation | yes (in place and rename) |
| S3 key redacted in config dump and logs | yes |

### 1a Passthrough with the key injected by the gateway: yes

Client sent no key. Upstream saw (from `1a-upstream.json`):

```
x-api-key: sk-test-not-a-real-key
anthropic-version: 2023-06-01      (client sent none; gateway added it)
anthropic-beta: test-beta-1        (client header, forwarded)
x-probe: probe-1                   (custom client header, forwarded)
```

Body: the client body was parsed and re-serialised, not forwarded byte for byte. The unknown
field survived.

```
sent:     {"model":"claude-test","max_tokens":16,"messages":[...],"x_unknown_field":{"a":1}}
upstream: {"messages":[...],"model":"claude-test","max_tokens":16,"x_unknown_field":{"a":1}}
```

Key order changed and `content-length` was recomputed. Anything that signs the body would
break. The access log line also shows token usage and model name (`gen_ai.*` fields), so the
gateway understands the Anthropic message format.

### 1b Client supplies its own credentials: yes (override is blocked)

Client sent `x-api-key: sk-test-client-supplied` and
`Authorization: Bearer sk-test-client-supplied`. Upstream saw `x-api-key: sk-test-not-a-real-key` and no
`authorization` header at all. The client key was replaced and the bearer header was stripped. Only one extra client header
(`anthropic-beta`, `x-probe`) was tested for smuggling; arbitrary other headers pass through,
so the gateway is not a header allow-list.

### 2 Streaming: yes

Request with `"stream": true`. Response `content-type: text/event-stream`. Per-event arrival
times at the client (seconds, from `2-stream-timestamps.txt`):

```
0.000 event: message_start
0.001 event: content_block_start
0.001 event: content_block_delta   chunk0
0.293 event: content_block_delta   chunk1
0.593 event: content_block_delta   chunk2
0.893 event: content_block_delta   chunk3
1.194 event: content_block_delta   chunk4
1.494 event: content_block_stop
1.495 event: message_delta  /  message_stop
```

Events arrive as the stub emits them (about 300 ms apart), not in one burst. Names, order and
data lines match what the stub sent. Data JSON is passed through unchanged.

### S1 Key from an environment variable: yes

Config holds only `apiKey: $ANTHROPIC_API_KEY`; `run.sh` exports the value. Upstream saw the
exported key. With the variable unset the gateway refuses to start:

```
Error: error looking key 'ANTHROPIC_API_KEY' up: environment variable not found
exit=1
```

Good: no silent empty key. Note the expansion is over the whole config text, so the secret
exists in the gateway process environment.

### S2 Key from a file `{ file: ... }` with rotation: yes

Config: `apiKey: { file: /tmp/tmp.XXXX/key.txt }`. After overwriting the file with
`sk-test-rotated-not-a-real-key` while the gateway ran:

```
in place:      before=sk-test-not-a-real-key after=sk-test-rotated-not-a-real-key  (seen after ~400ms)
write + mv:    before=sk-test-not-a-real-key after=sk-test-rotated-not-a-real-key  (seen after ~400ms)
```

Gateway log: `resource changed, reloading resource="file:.../key.txt"`. No restart. This only works
where inotify works (not on a Windows mount), so the container must keep key files on a Linux
filesystem or a normal volume. Not tested: Kubernetes secret mounts (symlink swap).

### S3 Redaction: yes

`GET http://127.0.0.1:19000/config_dump` returns 200. The key is shown as
`"key": { "value": "<redacted>" }`. `grep -c sk-test` finds 0 hits in the dump and 0 hits in
the gateway stdout/stderr log (including after the request log lines). Other admin paths probed:
`/config` and `/dump` are 404.

## Binary facts

- File: `agentgateway-linux-amd64`, 100,952,616 bytes (about 96 MiB), not stripped.
- `file`: ELF 64-bit, static-pie linked. `ldd`: statically linked (musl build target
  `x86_64-unknown-linux-musl`, crypto backend aws-lc-rs).
- `--version` prints JSON (`"version": "1.8.1"`); `-V` prints the plain string.
- RSS: about 34 MB idle right after startup, about 42 MB after the checks.

## Surprises

- The gateway writes `config.session.key` next to the config file at startup and logs a hint to
  set `SESSION_KEY`. Read-only config directories may need that variable set.
- The request body is re-serialised (key order changes), though unknown fields are kept.
- A static 96 MiB binary: simple to ship, large for an image layer.
- Caveat: the fake upstream is plain HTTP on localhost. TLS to the real Anthropic API and real
  model names were not exercised.
