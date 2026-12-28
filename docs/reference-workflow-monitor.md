# Reference workflow: scheduled monitor

> **Status: target, not runnable today.** This is a second reference workflow. It tests the
> design against a use case unlike [plan to pull request](reference-workflow.md) and the
> [coding-agent roster](reference-workflow-roster.md): a short,
> mostly deterministic run that fires on a schedule or an event, usually finds nothing, and
> sometimes acts on a home system. The engine refuses the sketch below. The main reason: a
> `call: http` step ([ADR-0040](adr/0040-http-step.md)) names an endpoint and a path, such as
> `forge:/pulls`, never a URL. `forge` is the only endpoint, and Home Assistant is not the forge.
> So none of the HTTP steps can be written today. `listen` is also not executable yet, and
> `profile` on an HTTP step is a proposal. The rest was checked with the parser, not run (see
> [Not verified](#not-verified)). The parts that should run are the
> data flow, `set`, `switch`, `if`, `for`, `try` and `then`
> ([ADR-0025](adr/0025-run-input-step-results-and-expressions.md),
> [ADR-0027](adr/0027-conditional-control-flow.md),
> [ADR-0028](adr/0028-loops-error-handling-and-waits.md), all Accepted). The cell design is
> [ADR-0024](adr/0024-a-workcell-runs-one-task.md).

## What this is

Think of Claude Code's `/loop`, run on Workcell. Every hour, or when something happens, a run
looks at a Home Assistant instance, decides whether anything is wrong, and if so asks an agent
to diagnose it. The agent proposes fixes. The workflow, not the agent, decides which proposals
run. Safe ones run at once. Risky ones wait for a human.

An outside launcher starts the cell. It can be cron, a systemd timer, a Kubernetes CronJob, or
an event: a Home Assistant automation that calls a webhook. One cell runs one run
([ADR-0024](adr/0024-a-workcell-runs-one-task.md)). The timer never lives in the engine
([ADR-0007](adr/0007-own-minimal-workflow-engine.md),
[ADR-0008](adr/0008-workflow-format-serverless-workflow-subset.md): cron and scheduling are
non-goals). The launcher posts `POST /v1/runs` with a run input:

```json
{ "trigger": "schedule", "fired_at": "2026-12-21T14:00:00Z", "window": "PT1H",
  "since": "2026-12-21T13:00:00Z", "door_cutoff": "2026-12-21T13:30:00Z", "act": true,
  "thresholds": { "battery_pct": 20, "temp_min": 5, "temp_max": 30 },
  "event": { "entity_id": "binary_sensor.door_hall", "to": "on" } }
```

`trigger` is `schedule` or `event`. `event` is optional. `act: false` is a dry run: the run
reports what it would do. It carries out no actions and asks for no approval, but it still
sends the report notification. The engine's jq has no date or duration functions and no URL
encoding. So the launcher computes the times: `since` is `fired_at` minus the window, already
URL-safe, and `door_cutoff` is `fired_at` minus the door-open threshold. Both are ISO UTC
strings, which compare correctly as plain strings.

The caller may send its own run id, for example `monitor-2026-12-21T14`. A repeat gets a 409,
but only inside one control plane. With one cell per run, two cells do not see each other, so a
deterministic id does not stop two runs from overlapping. See M3 below.

## The pipeline

| # | Step | Kind | Network profile | What it does |
|---|---|---|---|---|
| 0 | input | run input | none | Trigger, `fired_at`, `since`, `door_cutoff`, `act`, thresholds, optional event. |
| 1 | fetch | HTTP | ha-read | `GET /api/states`. No model. |
| 2 | evaluate | set | none | jq over the states: unavailable entities, low batteries, temperature out of range, doors open too long. |
| 3 | quiet | switch | none | No anomalies: jump forward to `report`. Otherwise continue. |
| 4 | history | HTTP | ha-read | `GET /api/history/period/<since>` for the anomalous entities only. |
| 5 | diagnose | agent `ha-diagnoser` | agent | Reads anomalies and history. Returns a proposal. Never calls Home Assistant. |
| 6 | classify | set | none | Splits the proposed actions into safe and risky by an allowlist in the workflow. |
| 7 | act-safe | loop of HTTP | ha-act | Runs each safe action, with retry. Only when `act` is true. |
| 8 | approve | human gate | none | Only when risky actions exist and `act` is true. The run waits for a human. |
| 9 | act-approved | loop of HTTP | ha-act-approved | Runs the approved actions. |
| 10 | report | set | none | Builds the run output. A quiet run writes a short one. |
| 11 | notify | HTTP | ha-act | Sends the report, only when there were anomalies, also in a dry run. It calls `notify.<target>` only. |

A quiet run is steps 0 to 3, then 10. It makes one HTTP call (`fetch`) and uses no model.

```mermaid
flowchart TD
    launcher["launcher: cron, timer or event"] -->|POST /v1/runs| fetch{{"fetch states"}}
    fetch --> evaluate["evaluate"]
    evaluate --> quiet{"anomalies?"}
    quiet -->|none| report["report"]
    quiet -->|some| history{{"fetch history"}}
    history --> diagnose(["diagnose"])
    diagnose --> classify["classify"]
    classify --> actsafe{{"act safe"}}
    actsafe --> approve((approve risky))
    approve --> actappr{{"act approved"}}
    actappr --> report
    report --> notify{{"notify"}}
    notify --> done(["done"])

    classDef agent fill:#dbeafe,stroke:#1d4ed8,color:#111;
    classDef calc fill:#f3f4f6,stroke:#4b5563,color:#111;
    classDef http fill:#dcfce7,stroke:#15803d,color:#111;
    classDef human fill:#fef3c7,stroke:#b45309,color:#111;
    classDef fin fill:#e5e7eb,stroke:#374151,color:#111;
    class diagnose agent;
    class evaluate,quiet,classify,report calc;
    class fetch,history,actsafe,actappr,notify http;
    class approve human;
    class launcher,done fin;
```

Figure: the monitor run. The rounded `diagnose` box is the agent step (blue), plain boxes and
the diamond are deterministic `set` and `switch` steps (grey), hexagons are HTTP steps
(green), the circle is a human pause (amber). The launcher (plain box, outside the cell) and
`done` (rounded box) are not steps and are drawn light grey. Renders the pipeline table
above, which is authoritative. The `none` branch is the quiet path: no model, no acting.

## The workflow sketch

The syntax is Serverless Workflow DSL 1.0, as in the other reference. Expressions are whole strings
`${ ... }`. The run input is `$workflow.input.<field>`; optional fields use a jq default. A `set`
reaches `$context` only through `export.as`. An `if` works on any task the engine runs, HTTP steps
and `for` included. The sketch guards the two `post` steps and `send` with a `do` around them,
which is not required. A `then` may only name a later task. Inside `for`, the loop variable
`$action` is visible in every nested task. By default the result of an HTTP step is the response
body. With `output: response` it is `{status, headers, body}`.

```yaml
# Target sketch. The engine refuses this file today, for these reasons:
#   - `call: http` names an endpoint and a path (`forge:/...`), never a URL (ADR-0040). `forge`
#     is the only endpoint and Home Assistant is not the forge (steps fetch, history, post, send);
#   - `endpoint` must be a literal, not an expression (steps history and both post);
#   - `listen` is not executable yet (step await-approval);
#   - `metadata.profile` on an HTTP step is a proposal; the parser refuses it there;
#   - a body that is one whole expression is refused (both `post` steps).
# The rest was checked with the parser, not run; see "Not verified".
document:
  dsl: 1.0.0
  namespace: example
  name: scheduled-monitor
  version: 0.1.0
do:
  # Hosts and ports are examples. The gateway holds the Home Assistant token (ADR-0003).
  # TARGET: Home Assistant is not the forge.
  - fetch:
      call: http
      with:
        method: get
        endpoint: http://127.0.0.1:4110/api/states      # route ha-read, host ha.example.com
      metadata: { profile: ha-read }                    # proposed field
      export:
        as: '${ $context + { states: . } }'
  # last_changed and door_cutoff are ISO UTC strings; they compare as plain strings.
  - evaluate:
      set:
        anomalies: >-
          ${ ($workflow.input.thresholds // {}) as $t
          | [ $context.states[] | . as $s
              | ( if $s.state == "unavailable" then "unavailable"
                  elif $s.attributes.device_class == "battery"
                       and (($s.state | tonumber? // 100) < ($t.battery_pct // 20))
                    then "low_battery"
                  elif $s.attributes.device_class == "temperature"
                       and (($s.state | tonumber? // null) as $v
                            | $v != null and ($v < ($t.temp_min // 5) or $v > ($t.temp_max // 30)))
                    then "temperature"
                  elif $s.attributes.device_class == "door" and $s.state == "on"
                       and $s.last_changed < $workflow.input.door_cutoff
                    then "door_open"
                  else null end ) as $kind
              | select($kind != null)
              | { entity_id: $s.entity_id, kind: $kind, state: $s.state } ] }
      export:
        as: '${ $context + . }'
  - quiet:
      switch:
        - none:
            when: '${ ($context.anomalies | length) == 0 }'
            then: report                  # forward jump; the quiet path still reports
        - some:
            then: continue                # default case: no `when`
  # TARGET: not the forge; also a time in the path.
  - history:
      call: http
      with:
        method: get
        endpoint: >-
          ${ "http://127.0.0.1:4110/api/history/period/\($workflow.input.since)"
          + "?minimal_response&filter_entity_id="
          + ([$context.anomalies[].entity_id] | unique | join(",")) }
      metadata: { profile: ha-read }
      export:
        as: '${ $context + { history: . } }'
  - diagnose:
      call: agent-session:1.0.0@default
      with:
        agent: ha-diagnoser                # model proxy only; no Home Assistant route
        prompt: >-
          ${ "Diagnose these anomalies: \($context.anomalies | tojson).
          History: \($context.history | tojson).
          Reply with JSON: {summary, severity, actions: [{domain, service, data, reason}]}.
          You only propose. Nothing you list runs unless the workflow allows it." }
        cwd: /work
        result: json
      export:
        as: '${ $context + { proposal: .json } }'
  - classify:
      # The allowlist lives here, in the workflow, as exact domain.service pairs. The agent's own
      # risk opinion is advisory. Anything not listed is risky. The gateway routes are a second,
      # independent allowlist.
      set:
        safe: >-
          ${ ["light.turn_off", "switch.turn_off", "notify.mobile_example"] as $ok
          | [ $context.proposal.actions[]?
              | ("\(.domain).\(.service)") as $n
              | select(any($ok[]; . == $n)) ] }
        risky: >-
          ${ ["light.turn_off", "switch.turn_off", "notify.mobile_example"] as $ok
          | [ $context.proposal.actions[]?
              | ("\(.domain).\(.service)") as $n
              | select(any($ok[]; . == $n) | not) ] }
      export:
        as: '${ $context + . }'
  - act-safe:
      if: '${ $workflow.input.act == true and ($context.safe | length) > 0 }'
      do:
        - safe-loop:
            for:
              each: action
              in: '${ $context.safe }'     # the list length is the cap
            do:
              - guarded:
                  try:
                    # TARGET: not the forge; also sends an agent-chosen object as the whole body.
                    - post:
                        call: http
                        with:
                          method: post
                          endpoint: >-
                            ${ "http://127.0.0.1:4111/api/services/"
                            + "\($action.domain)/\($action.service)" }
                          body: '${ $action.data }'
                        metadata: { profile: ha-act }
                        export:
                          as: >-
                            ${ $context + { acted: (($context.acted // []) + [$action]) } }
                  catch:
                    retry:
                      limit: { attempt: { count: 3 } }
                      delay: { seconds: 5 }
                    do:
                      - note-failure:
                          set:
                            failed: '${ ($context.failed // []) + [$action] }'
                          export:
                            as: '${ $context + . }'
  - approve:
      if: '${ $workflow.input.act == true and ($context.risky | length) > 0 }'
      do:
        - await-approval:
            # Target: the run waits (Waiting / input-required). The approver answers with the
            # indices of the risky actions it accepts, so it can never add an action.
            # A timeout shorter than the cadence is needed here. `timeout` is refused on `listen`
            # (M4).
            listen:
              to:
                one:
                  with:
                    type: example.com.monitor-actions-approved
            export:
              as: '${ $context + { approved: (.approved // []) } }'
  - act-approved:
      if: '${ $workflow.input.act == true and (($context.approved // []) | length) > 0 }'
      do:
        - approved-loop:
            for:
              each: action
              in: >-
                ${ [ ($context.approved // [])[] as $i
                     | select($i >= 0 and $i < ($context.risky | length))
                     | $context.risky[$i] ] }
            do:
              - guarded:
                  try:
                    # TARGET: not the forge; also sends an agent-chosen object as the whole body.
                    - post:
                        call: http
                        with:
                          method: post
                          endpoint: >-
                            ${ "http://127.0.0.1:4112/api/services/"
                            + "\($action.domain)/\($action.service)" }
                          body: '${ $action.data }'
                        metadata: { profile: ha-act-approved }
                        export:
                          as: >-
                            ${ $context + { acted: (($context.acted // []) + [$action]) } }
                  catch:
                    retry:
                      limit: { attempt: { count: 3 } }
                      delay: { seconds: 5 }
                    do:
                      - note-failure:
                          set:
                            failed: '${ ($context.failed // []) + [$action] }'
                          export:
                            as: '${ $context + . }'
  - report:
      set:
        status: >-
          ${ if (($context.anomalies // []) | length) == 0 then "quiet" else "anomalies" end }
        dry_run: '${ $workflow.input.act != true }'
        fired_at: '${ $workflow.input.fired_at }'
        anomalies: '${ $context.anomalies // [] }'
        summary: '${ $context.proposal.summary // "No anomalies." }'
        proposed: '${ ($context.safe // []) + ($context.risky // []) }'
        acted: '${ $context.acted // [] }'
        failed: '${ $context.failed // [] }'
        waiting_for_human: >-
          ${ if $workflow.input.act == true then (($context.risky // []) | length) else 0 end }
      export:
        as: '${ $context + { report: . } }'
  - notify:
      if: '${ (($context.anomalies // []) | length) > 0 }'   # also in a dry run
      do:
        # TARGET: Home Assistant is not the forge.
        - send:
            call: http
            with:
              method: post
              endpoint: http://127.0.0.1:4111/api/services/notify/mobile_example
              body:
                message: '${ "\($context.report.status): \($context.report.summary)" }'
            metadata: { profile: ha-act }
output:
  as: '${ $context.report }'
```

Two hand traces, against the rules above.

- Quiet run: `fetch` and `evaluate` run and `anomalies` is `[]`. `quiet` takes case `none` and
  jumps forward to `report`. The tasks between them (`history` to `act-approved`) are recorded
  as `step_skipped` with reason `jumped`. `report` sets `status: quiet`. `notify` is skipped with
  reason `condition` (no anomalies). The output is the short report.
- Risky run: `quiet` takes the default case and continues. `diagnose` proposes a light and a
  lock action. `classify` puts the light in `safe` and the lock in `risky`. `act-safe` runs the
  light. `approve` waits for a human; with answer `[0]`, `act-approved` runs the lock action
  through the second route. `report` and `notify` follow. With `act: false` both act steps
  and `approve` are skipped with reason `condition`. The run carries out no actions and asks
  for no approval, but `notify` still sends the report, which lists the proposals.

In the sketch, `domain` and `service` are agent strings that go into the URL. The exact-pair
allowlist in `classify` is the first line of defence. The gateway's exact-path routes are to be the
second. In ADR-0040's syntax that needs one step per listed service. A `{name}` placeholder would
get a route that allows any name.

The `retry` around `post` sends a write again, also when its first outcome is unknown
([ADR-0040](adr/0040-http-step.md), section 6). So an action can be carried out more than once. That
is harmless for turning a light off, but a notification would arrive again.

Even with a Home Assistant endpoint, some steps would not fit ADR-0040's rules. How to solve
this is open.

- `history` puts a time in the path. Its `:` is in no path value kind (`number`, `hex`, `name`).
- The `minimal_response` query flag of `history` has no value. ADR-0040 can only send it as
  `minimal_response=`. Whether Home Assistant accepts that was not checked.
- `post` sends `$action.data`, an object the agent chose, as the whole body. ADR-0040 lets data
  fill a field but never add one.

## The Home Assistant credential

The token follows [ADR-0003](adr/0003-no-secrets-in-the-sandbox.md): agentgateway holds it as a
secret reference and injects `Authorization: Bearer <token>` on its routes. The sandbox, the
workflow file and the run input never see it. The pattern is that of
[ADR-0026](adr/0026-forge-token-only-in-agentgateway.md): strict per-endpoint routes, exact path
and method, one upstream host (`ha.example.com`). Only the engine calls the routes.

Home Assistant documents no scope for a long-lived access token. The token carries the full
rights of the user who made it. The only documented limit is that the user is not an admin. So
the gateway routes are the scope. Use a dedicated non-admin Home Assistant user for the token.

| Profile | Used by | Routes |
|---|---|---|
| ha-read | fetch, history | `GET` `/api/states`, `GET` `/api/history/period/...`, `GET` `/api/logbook/...` |
| ha-act | act-safe, notify | `POST` to the safe service paths only, such as `/api/services/light/turn_off` |
| ha-act-approved | act-approved | `POST` to the risky service paths, such as `/api/services/lock/lock` |
| agent | diagnose | the model proxy only (optionally one read-only MCP route, see below) |

Two act profiles are a suggestion. One `ha-act` with all listed paths is simpler. Two ports mean
a bug in `classify` cannot reach a risky service from the safe loop. The paths with an entity or
a time in them (history, logbook) need prefix matching on a `GET`; that is assumed, not checked.
The full `/api/states` response lands in the event log through `export`. That is the home's
state in a store; `fetch` could export a reduced form instead. A response over 1 MiB fails the
step, and the `/api/states` response of a large home could pass that.

**REST or MCP for the agent.** This is open.

- REST through deterministic steps is narrow and auditable. The agent sees only what the
  workflow puts in the prompt. It cannot look further, so a diagnosis may lack a fact.
- MCP through the agentgateway MCP proxy
  ([ADR-0009](adr/0009-reuse-agentgateway-for-proxies-and-egress.md)) lets the agent explore.
  Home Assistant's `mcp_server` integration (2025.2) exposes LLM API tool sets. The "Device
  control" set (`/api/mcp/assist`) covers entities exposed to Assist and can control devices. The
  "Home Assistant" set is full access and admin only. So an MCP route would need tool filtering
  down to read-only tools, and the admin-only set must never be routed.
- Auth for the MCP server is documented as OAuth 2.0 with PKCE. Whether to use it or a token the
  gateway holds is open.

## Memory between runs (open question)

A cell runs one task and is gone. Without memory, an unresolved anomaly is alerted and proposed
again every hour, and a human rejection is forgotten. The options, not decided:

- **A. The launcher passes the previous state in the run input.** Simple, and no store in the
  cell. The state shows in the event log. The launcher becomes stateful.
- **B. Read Home Assistant's own history and logbook each run.** No new store. It cannot
  remember "already proposed" or "human rejected".
- **C. Write a marker into Home Assistant**, such as an `input_text` helper (state up to 255
  characters, default max 100). The state lives next to the data. It needs one more write
  route, and it adds state to the home.
- **D. A persistent volume or external store mounted into the cell.** Any size. It strains the
  disposable cell of ADR-0024.
- **E. Run records that outlive the cell**, queried by the launcher or the next run. It reuses
  the event log idea. It needs a run archive outside the cell.

## Cost

A quiet run costs one HTTP call (`fetch`) and a `set`. It uses no model tokens. The agent runs
only when `evaluate` finds an anomaly. It gets the history of the anomalous entities only, not
the whole home. A small model is enough, and the agent definition caps its turns. What stays is
one cell start per hour, even when quiet. The launcher could do the pre-check itself and start
a cell only for an anomaly. That saves the start but splits the workflow logic between two
places. Open.

## Network profiles

The routes are on no sandbox's allow-list, as in the other reference. Only the engine process
calls them. That keeps the confused deputy closed: an agent step cannot reach a route that
injects the token. The one exception would be the optional read-only MCP route for the agent,
which would be a profile of its own. The built profiles are agent, workspace and forge-git
([ADR-0037](adr/0037-per-step-sandbox-profiles-and-git-protection.md), Accepted). None of them
lists these routes, and the `ha-*` profiles above are a proposal.

## Gap analysis

N-tags are the roadmap items in the
[other reference](reference-workflow.md#new-roadmap-items). M-tags are new here. They are not in
the roadmap yet.

| Step | Today | Missing | Item |
|---|---|---|---|
| input | Any JSON input, optional run id. | Launcher, TLS for network use. | N4 (done), M1, M6 |
| fetch, history, send | The HTTP step is built for the `forge` endpoint only ([ADR-0040](adr/0040-http-step.md), [roadmap](roadmap.md)). | An endpoint for a service that is not the forge, with its routes. `history` also needs its path to fit. | N2, N5 |
| evaluate | `set` with jq and `export.as` run. | Nothing, if the jq is in the subset. | N3, N4 (done) |
| quiet | `switch` with a forward `then`. | Nothing. | N3 (done) |
| diagnose | Agent step, `result: json`. | Schema check of the JSON. | M5 |
| classify | `set` runs. | Nothing. | N3 (done) |
| act-safe, act-approved | `for`, `try`, `retry` and `if` run. The HTTP step is built for the forge only. | An endpoint for a service that is not the forge, with act routes; a way to send `$action.data`. | N2, N5 |
| approve | `listen` is refused. No `Waiting`. | See list below. | approval API, N7, N11, M4 |
| report | `set`, `export.as`, `output.as`. | Nothing. | N4 (done) |
| whole run | Many runs per `serve`. Repeat id gives 409. | See list below. | N9, M1, M2, M3, M6 |

- approve needs the `Waiting` outcome, the approval API, a timeout and durable waits. A channel
  such as A2A is one option.
- The whole run needs a schedule and event trigger, state, an overlap policy and REST auth. Today
  there is no cancel. REST auth is one bearer token over plain HTTP
  ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted).

Needed from the N list, in order: N2 is built for the forge, and missing is an endpoint for a
service that is not the forge; N3 and N4 are done; N5 generalised from forge routes to
service routes (`ha-read`, `ha-act`); the `Waiting` outcome and approval API; N7 (A2A) as one
possible approval channel; N8 (event stream) optional, for a launcher that wants to follow a run;
N9 (one run per cell); N11 (durable waits), because an approval can span hours and a cell may
restart. Not needed: N6 (done, git-specific) and N10 (workspace and git hardening).

N1, the command step, is done. A `curl` stopgap can reach an outside host that
`command_allowed_domains` lists. It cannot reach a gateway route on loopback, and a command step
has no secrets. So it helps only with a service that needs no credential.

New items. All but M5 look architectural.

- **M1. Launcher component.** Schedule or event, start a cell, build the run input, collect the
  output. Architectural.
- **M2. Run-to-run state.** What carries over between cells (see Memory). Architectural.
- **M3. Overlap policy across runs.**
  [ADR-0005](adr/0005-concurrency-is-the-workflows-concern.md) covers concurrency inside one run
  only. A run waiting on approval past the hour meets the next run. Options: the launcher skips
  or replaces, like a CronJob `concurrencyPolicy` of `Forbid` or `Replace`; or the new run sees
  the old run's open approval. Architectural.
- **M4. Task timeout and approval expiry.** `timeout` is accepted on `run` and `call: http` tasks
  only. It is refused on `listen` and at top level. An approval needs an end
  shorter than the cadence, and a defined result (fail, skip, or re-ask). Architectural for the
  result.
- **M5. Result validation for agent proposals.** A schema check on `{summary, severity,
  actions}`. Today only the `classify` allowlist limits what runs. Not architectural; it follows
  input schemas.
- **M6. REST auth for a launcher over the network.** Partly answered: every request needs a
  bearer token ([ADR-0032](adr/0032-rest-api-bearer-token-authentication.md), Accepted). Still
  open: TLS in front, which is the deployment's job. Architectural.

### Open questions

These look architectural. They need decisions before any ADR; none is written here.

1. Who owns the schedule and the state: the launcher (M1, M2), and which of options A to E.
2. Overlap across cells (M3).
3. What an approval timeout does (M4).
4. TLS for a launcher over a network (M6; the bearer token is ADR-0032, Accepted).
5. REST only, or MCP for the agent, and OAuth or a gateway-held token.
6. Pre-check in the launcher or in the workflow (cost).
7. One act profile or two.

### Suggested order

This is a suggestion, not a decision. The HTTP step (N2) is built for the forge. First an
endpoint for a service that is not the forge, with its routes (N5), so a read-only report run
works with no acting. Then the launcher (M1). Then `Waiting`, the approval
API and a timeout (M4), so acting with approval works. Then state (M2) and the overlap policy
(M3).

## Not verified

- What the expressions return. The engine refuses the file as written, and no run was made.
  Checked by hand on 2026-12-28: with each HTTP step replaced by a valid `forge` call and `listen`
  by a `set`, the parser and the static checks accept the rest, and its expressions compile.
- The engine's jq has no date functions and no `@uri`, and that is why the launcher computes
  `since` and `door_cutoff`. ISO strings compare as text.
- The Home Assistant MCP transport. Its Claude Code example uses HTTP; whether it is streamable
  HTTP was not checked.
- Whether agentgateway can match the path prefixes used above. Exact method and path routes are
  measured ([ADR-0040](adr/0040-http-step.md), section 7).
- The result shape of `listen` (`.approved`). It is invented.
- That a long-lived token has no finer scope than its user, beyond the Home Assistant docs read.
