# 0023. `workcell serve` starts and supervises agentgateway, and the generator emits the hardening baseline

- Status: Accepted
- Date: 2026-12-20

## Context

agentgateway is the in-container model proxy
([ADR-0009](0009-reuse-agentgateway-for-proxies-and-egress.md),
[ADR-0018](0018-model-proxy-over-one-loopback-port.md)). Until now nothing in the product started
it. The live bed did it by script: it set `SESSION_KEY`, staged a read-only config and dropped the
process to the gateway uid ([ADR-0022](0022-separate-uids-for-gateway-serve-and-harness.md)).
`workcell serve` did not check that the gateway was running, or that the proxy hostname pointed at
loopback ([ADR-0019](0019-control-plane-rest-api.md), open items).

ADR-0009 also lists a mandatory hardening baseline. The generator emitted only part of it
([ADR-0020](0020-agentgateway-management-baseline-and-subscription-auth.md)). Three items were
still missing: `SESSION_KEY` owned by the product, a header allowlist on every route, and the
egress port pin. The MCP stdio wrapper is also missing and stays open.

Measured against a real agentgateway 1.8.1 (WSL, a stub upstream, fake credentials only):

- Without `SESSION_KEY` and with a writable config, agentgateway rewrites its config file to add
  `config.session.key`. With a read-only config it only warns. An odd-length or non-hex key makes
  it exit 1.
- On SIGTERM an idle agentgateway exits in 6 to 27 ms.
- `requestHeaderModifier` is rejected under `llm.policies`. A `map + (cond ? {...} : {})`
  expression, and a read of a header the client did not send, both silently let every header
  through. These are fail-open traps.
- The CONNECT egress listener cannot be bound to 127.0.0.1. `bindAddress` is rejected on binds, and
  the listener takes all interfaces. The 443 pin itself works: 443 was allowed, and 8443, 80, 22
  and a host off the list were refused. An unpinned control reached 8443.

A picture of the start, the failure case and the stop order is in
[the explainer](../explainers/serve-starts-agentgateway.html). The text here is authoritative.
Figure 10 in [the architecture](../architecture.md) shows the same lifecycle.

## Decision

We will make `workcell serve` own the agentgateway process, and we will make the generator emit
the rest of the baseline that does not depend on the pod's network policy. The project owner
decided each point on 2026-12-20.

1. **serve starts agentgateway when `engine.json` has a `gateway` block.** The block is generated
   from `model_proxy.gateway.launch` in `workcell.yaml`: `command`, `config` and `user`. Without
   it, `serve` behaves as before.
2. **Start order.** `serve` installs its signal handlers (SIGINT and SIGTERM, Ctrl-C on Windows)
   right after the runtime is built, before anything else. A signal during the host check, the
   gateway wait or the resume stops the gateway and exits 0. Then `serve` resolves the proxy
   hostname (for example `model-proxy.workcell.internal`), with a 10 s lookup limit that ends in a
   "timed out" error. It refuses to start unless every address is IPv4 127.0.0.1. The check fails
   closed: a wrong mapping would send the harness's proxy traffic off the box. Next it refuses to
   start if `127.0.0.1:15021` already answers ("something already listens on the gateway readiness
   address"), so a leftover gateway is never mistaken for the new one. Then it starts the gateway
   and waits for `127.0.0.1:15021/healthz/ready`, for at most 30 s. Only then does it resume
   interrupted runs, bind the REST API and accept runs.
3. **Launch.** The gateway runs behind `setpriv` to the gateway uid with `--clear-groups` and the
   inheritable and ambient capabilities cleared, the same drop as the harness (ADR-0022). It gets
   its own process group and the working directory `/`. Its environment is cleared and holds only
   `SESSION_KEY`. Its stdout and stderr go into serve's log, each line prefixed `agentgateway: `
   and capped at 64 KiB (longer lines end in ` [truncated]`). The drop is one `setpriv` call
   (`--reuid --regid --clear-groups --inh-caps=-all --ambient-caps=-all`).
4. **`SESSION_KEY` is owned by serve.** Each gateway start gets a fresh key of 32 random bytes,
   64 hex characters, from `getrandom`. It exists only in the gateway's environment. It is never in
   serve's own environment, on disk or in a log. Because serve clears the gateway's environment,
   the generator refuses a gateway secret from an `env` source when `launch` is set
   (`GatewayError::LaunchNeedsFileSecret`). Such a secret must come from a file.
5. **The deployment stages the config; serve passes only the path.** The generated config is staged
   read-only, owned by the gateway uid (1001:1001, mode 0600, in a 0700 directory). `serve` never
   reads it. A read-only config also stops agentgateway from writing a session key into it.
6. **Supervision: fail fast.** If the gateway exits while `serve` runs, `serve` logs it, shuts
   down gracefully and exits 1. Interrupted runs resume at the next start, as after any stop. If
   the gateway dies during a shutdown that a signal started, the exit stays 0: only a gateway death
   that ended `serve` is an error. A best-effort `Drop` kills a gateway that is still unreaped, for
   the panic path.
7. **Shutdown on SIGTERM.** The API stops, then the harnesses are stopped, then the gateway gets
   TERM (through the drop to its uid). After 5 s it gets KILL. The gateway goes last so that steps
   never lose the model proxy while they shut down.
8. **The header allowlist is always generated** on the model route, as
   `llm.policies.transformations.conditional`. There are 8 entries (the cross product of `accept`,
   `anthropic-beta` and `user-agent`, each present or absent). Each entry is a `replace` of
   exactly the headers that are present. The kept list is `content-type`, `anthropic-version`
   (default `2023-06-01`), `accept`, `user-agent` and `anthropic-beta`, each only when sent. The
   OpenAI-compatible variant keeps `content-type`, `accept` and `user-agent`, in 4 entries. That
   variant was not measured against a real binary at the time of writing. In subscription mode the
   OAuth beta `set` goes inside every entry, because `set` runs after `replace`. The list is
   enumerated because of the fail-open traps above. Dropped: `cookie`, the client's
   `authorization`, the client's `x-api-key`, `x-stainless-*` and everything else. The injected
   credential still reaches the upstream. A test with a real agentgateway, gated on the
   `AGENTGATEWAY_BIN` environment variable, checks the headers a stub target receives.
9. **The egress port pin is generated, but off by default.** The generator can emit a CONNECT
   egress listener (a `binds:` block in the same file). Its dynamic target is
   `destination.port == 443 ? destination.hostname + ":443" : ""`, with a host allowlist. It is
   emitted only when `workcell.yaml` sets `model_proxy.gateway.egress` with `port` and `hosts`.
   It is off by default because agentgateway 1.8.1 cannot bind it to 127.0.0.1. Enabling it
   without a network policy would open a pinned egress proxy on the pod IP. The edge-egress work
   enables it together with a network policy.
10. **No parent-death signal.** When `serve` is killed with SIGKILL, the gateway keeps running. We
    tried `setpriv --pdeathsig=TERM` on the drop, and a second `setpriv --pdeathsig=TERM` chained
    after the drop. In the pod (kernel 6.8.0-117, util-linux setpriv 2.38.1, AppArmor) the gateway
    survived a SIGKILL of `serve` in 1 of 1 and 3 of 3 tries. Diagnostics with a root parent show
    that the signal is lost whenever a uid change is in the exec chain, and works without one. The
    mechanism is not confirmed. The project owner decided on 2026-12-21 to accept this and
    document it. The residual: a SIGKILL of `serve` (needs uid 1002, or a container kill) leaves
    the gateway running and holding ports 4000 and 15021. The next `serve` start refuses, because
    15021 answers (point 2). In a deployment `serve` should be the container's main process, so its
    death ends the container.
11. **Not done here: the MCP stdio wrapper** (`clear_env`). It stays open.

## What this changes in earlier ADRs

- **ADR-0009's baseline** is now generated in part. `SESSION_KEY` and the read-only config are
  handled by serve and the deployment (points 4 and 5). The header allowlist is always emitted
  (point 8). The egress port pin is implemented but opt-in (point 9). Still not done: the MCP
  stdio wrapper. ADR-0009 is not rewritten; it gets a pointer to this ADR in its amendment list.
- **ADR-0019's open item** "who starts agentgateway and whether `serve` checks the hostname" is
  answered by points 1 and 2.
- **ADR-0022's residual** (serve can become the gateway uid, because it holds SETUID and SETGID)
  is now used on purpose: serve launches the gateway and stops it through that drop.
- **ADR-0020's known gap** (no `SESSION_KEY` in the product) is closed by points 4 and 5.

## Alternatives considered

- **Keep starting the gateway by script.** No product change. But every deployment would have to
  repeat the key, the read-only config and the drop, and `serve` could not tell a dead proxy from
  a live one. Rejected.
- **Bounded restart of a dead gateway.** Hides a crash and loses the in-flight step anyway.
  Rejected.
- **Restart forever.** A crash loop that looks healthy from outside, and a run could be sent to a
  proxy that keeps dying. Rejected.
- **The deployment owns `SESSION_KEY`.** Then it lives in the process list or a file, and a
  deployment mistake brings back the config rewrite. Rejected: serve generates and holds it.
- **serve writes the gateway config.** It would need to read the generated file and write it as
  the gateway uid. Rejected: the deployment stages it, so serve never reads it.
- **Start the gateway first, check the hostname after.** A wrong mapping would already have let
  the gateway run with the harness pointed elsewhere. Rejected.
- **Subtract headers with `requestHeaderModifier` or a conditional `map + {...}` expression.**
  Measured as rejected or as failing open. Rejected for an enumerated allowlist.
- **Always generate the egress listener.** Opens a pinned egress proxy on the pod IP until a
  network policy exists. Rejected for now.
- **Do not generate the egress route yet.** Leaves the port pin untested in the generator and the
  baseline item open. Rejected for generate-but-off.
- **A pipe watchdog wrapper** that ends the gateway when serve's pipe closes. It adds a process and
  changes the process tree. Rejected.
- **`unsafe` `pre_exec` with `prctl(PR_SET_PDEATHSIG)`.** Needs lifting the workspace `unsafe` ban,
  which needs its own ADR, and the signal would be lost across the uid change anyway. Rejected.
- **`setpriv --pdeathsig` on the drop, or chained after it.** Measured not to work across the uid
  change (point 10). Rejected: it adds complexity and gives no protection.

## Consequences

- `serve` holds the gateway as a child. A SIGKILL of `serve` leaves the gateway running. This was
  measured (point 10): it keeps ports 4000 and 15021, and the next `serve` start refuses because
  15021 answers. The operator has to stop the leftover gateway, or the container ends. Every other
  stop path (SIGINT, SIGTERM, a gateway death, a failed start) stops the gateway.
- A gateway crash takes every running run down to `interrupted`. The runs resume at the next start.
  There is no restart of the gateway while `serve` runs.
- One gateway per `serve`.
- The header allowlist can break a client that needs a header off the list. `x-stainless-*` is
  telemetry. We add a header only when a client breaks.
- Header handling relies on measured 1.8.1 behaviour. A new agentgateway version needs the
  `AGENTGATEWAY_BIN` test re-run.
- `workcell` gets one new direct dependency, `getrandom`, for the session key. No other new
  dependency.
- With the egress listener off, the harness's own HTTPS traffic still has no controlled route out
  of the pod. Restricting the pod's egress stays on the roadmap (edge-egress).
- The gateway's log lines share serve's log, so a log reader sees one stream.
- The MCP stdio wrapper is still not generated, so ADR-0009's baseline is not complete.

## Live result

Pod mode (colima VM, k3s v1.35.0+k3s1, kernel 6.8.0-117-generic, agentgateway 1.8.1, srt 0.0.83,
Claude Code 2.1.353, opencode v2.6.6, util-linux setpriv 2.38.1, amd64, one machine). Real
credentials were used for the live checks and are not recorded. Three runs are recorded here. The
[live bed README](../../scripts/live-e2e/README.md) has the detail.

Run 1 (2026-12-20, before the review fixes):

| Check | Result |
| --- | --- |
| Claude mode | checks 1, 2, 3, 4, 6, 7 PASS; check 5 NOT RUN; exit 0 |
| opencode mode | all seven checks PASS, exit 0; check 5 saw 3 chat-completions lines |
| Check 6 | `/stage` read-only; gateway is `serve`'s direct child; `SESSION_KEY` only in the gateway's environ; no `config.session.key` file; key in no state file; unresolvable host: exit 1, no new gateway |
| E (processes) | 20 (claude), 18 (opencode), all uid and gid 1000 |
| F (entries) | 21 (claude), 29 (opencode) |
| G (gateway stop) | 18 processes gone 1.0 s after the stop began |
| H (file descriptors) | 27 (claude), 25 (opencode) |
| Gateway | direct child of `serve`, uid and gid 1001, no groups, all capability sets 0 except the bounding set; environ holds only `SESSION_KEY` |
| Timing | restart until `serve` answered 1.03 s; stop of both processes 1.02 s |

Run 2 (after the review fixes, `--pdeathsig` on the drop `setpriv`):

| Check | Result |
| --- | --- |
| Claude mode, checks 1, 2, 3, 4, 6, 7 | PASS (check 6 ran twice, both passed) |
| Claude mode, check 5 | NOT RUN |
| opencode mode, all seven checks | PASS, exit 0; check 5 saw 3 chat-completions lines |
| Check 6 part g | "cannot resolve the model proxy host", no new gateway |
| G (gateway stop) | 1.0 s in both modes |
| SIGKILL of `serve` (as uid 1002; pod root has no CAP_KILL) | gateway survived more than 5 s, 15021 still 200 |
| Restart after the kill | 1.04 s |
| `serve` log | no 64-hex string |

Run 3 (chained second `setpriv --pdeathsig=TERM` after the drop):

| Check | Result |
| --- | --- |
| Claude mode | PASS (first check, and a rerun after kill 1) |
| opencode mode, all seven checks | PASS, exit 0 |
| E (processes) | 19, 20, 18 |
| F (entries) | 21, 20, 29 |
| G (gateway stop) | 1.0 s |
| H (file descriptors) | 27, 27, 26 |
| 3 SIGKILLs of `serve` | the gateway survived each; restarts 1.15, 1.04, 1.04 s; fresh pids and a fresh key each time |

Runs 2 and 3 are the evidence for point 10. The final code uses a single `setpriv` and no
`--pdeathsig`. A final run with the final code is recorded below.

### Final run

Pod mode, 2026-12-21, on the final code: a single `setpriv` drop and no `--pdeathsig`. Colima VM,
k3s v1.35.0+k3s1, kernel 6.8.0-117-generic (re-checked), agentgateway 1.8.1, srt 0.0.83, Claude
Code 2.1.353, opencode v2.6.6, util-linux setpriv 2.38.1, amd64, one machine, one cycle per mode.

| Check | Result |
| --- | --- |
| Claude mode | checks 1, 2, 3, 4, 6, 7 PASS; check 5 NOT RUN; failures 0; exit 0 |
| opencode mode | all seven checks PASS (check 5: 3 chat-completions lines); failures 0; exit 0 |
| Check 6 (claude) | all parts PASS: gateway pid 50 is a child of `serve` pid 41, uid 1001; `SESSION_KEY` absent from `serve`'s environ; no `config.session.key`; key in no state file; part g exit 1 with no gateway started |
| E (processes) | 20 (claude), 18 (opencode), all uid and gid 1000; capability holders only the two `apply-seccomp` helpers, in one-line namespaces |
| F (entries) | 21 (claude), 8 not removable by uid 1002 alone, directory gone after the run; 29 (opencode), 14 |
| G (gateway stop) | 18 uid-1000 processes gone 1.1 s after the stop began (claude), 1.2 s (opencode); restart worked |
| H (file descriptors) | 28 fd targets over 8 samples (claude), 25 over 6 (opencode); none sensitive |

Evidence: agentgateway is `serve`'s direct child. Its command line is
`/var/lib/wce2e/state/bin/agentgateway -f /stage/gen/agentgateway/config.yaml`, with no `setpriv`.
CapInh, CapPrm, CapEff and CapAmb are 0, CapBnd is 0xc0, and there are no supplementary groups.
Its environ holds only `SESSION_KEY` (64 characters). `/etc/hosts` maps
`model-proxy.workcell.internal` only to 127.0.0.1. `serve`'s log has 10 to 11 `agentgateway: `
lines and no 64-hex string. No `config.session.key` exists anywhere.

In this run the claude-mode `down` failed because the VM had been stopped first, which had already
removed the pod. The opencode cycle built a fresh pod and its `down` ran normally.
