# 0043. Start-up skips a run it cannot read

- Status: Accepted
- Date: 2026-12-29

## Context

[ADR-0019](0019-control-plane-rest-api.md), section 4, says that `GET /v1/runs` lists a run whose
log cannot be read as failed, with a generic message. The code did that only when the events were
read but did not fold (GitHub issue 120).

When reading the events failed, for example on an unknown event kind or a payload that is not
JSON, the whole list failed. Start-up resume failed too (`RunRegistry::resume_interrupted`), so
`serve` did not start and no healthy run resumed. A run whose events did not fold was already
skipped at start-up.

ADR-0019, section 7, does not say what start-up does with a run it cannot read. One known way to
get such a run is a deeply nested step result (GitHub issue 101).

## Decision

We will keep one unreadable run from stopping the others, in the list and at start-up.

1. **There are two cases.**
   - An **unreadable event** is a stored row that this build cannot decode: an unknown kind, a
     payload that is not readable JSON, or a value of the wrong type or range in any column but
     the run id.
   - An **unreadable database** is any other SQLite error, or an unsupported schema. It stays an
     error for the list and for start-up. So does a failure to read the run ids.
2. **Start-up skips the run.** `serve` resumes the other runs and names this one on stderr, as
   `could not resume run <id>: could not resume: <reason>`.
3. **Nothing is written to the log of that run.** So it is named again at every start. A build
   that can read it resumes it, if it was interrupted.
4. **The API answers as earlier ADRs say.**

| Request | Answer for a run with an unreadable event |
| --- | --- |
| `GET /v1/runs` | Listed as failed, with a generic message. The reason is not shown. |
| `GET /v1/runs/{run_id}` | 500 `internal_error` (ADR-0019). |
| `POST /v1/runs` with its id | 409 `run_exists` (ADR-0019). |
| `POST /v1/runs/{run_id}/rerun` | 500 `internal_error`, nothing written ([ADR-0042](0042-rerun-a-failed-run-through-the-rest-api.md)). |

While the run's own task still holds the id, the list shows it as running, as for every run.

The start-up scan is as follows.

```mermaid
flowchart TD
    ids["1. Read the run ids"] -->|database error| stop["Stop with an error"]
    ids --> read["2. Read the events of every run"]
    read -->|database error| stop
    read --> run{"3. Each run: can its events be read and folded?"}
    run -->|no| skip["Skip, name on stderr, write nothing"]
    run -->|yes| state{"4. Interrupted and not held by a task?"}
    state -->|no| leave["Leave alone"]
    state -->|yes| wf{"5. Workflow found and unchanged?"}
    wf -->|yes| resume["Resume"]
    wf -->|no| failed["Record as failed, name on stderr"]
```

*Renders this section and ADR-0019, section 7; the text is authoritative.*

1. `serve` reads the run ids. A database error stops the start.
2. It reads the events of all runs before it resumes any. A database error stops the start. An
   unreadable event does not.
3. A run with an unreadable event, or with events that do not fold, is skipped and named on
   stderr. Nothing is written for it.
4. A run that is not interrupted, or that a task already holds, is left alone.
5. An interrupted run is resumed if its workflow is found and unchanged. If the workflow is
   missing or changed, the run is recorded as failed (ADR-0019, section 7) and named on stderr.

## Alternatives considered

- **Refuse to start, as before.** One bad run keeps the server down and blocks the healthy runs.
  The way out is another build, or an edit of the database by hand.
- **Skip damaged payloads, but refuse to start on an unknown kind.** An older binary is noticed
  at once. But one run still blocks all the others, and there are two rules to know.
- **Mark the run as failed in its log.** It would be named once. But it would end a run that a
  newer build could resume.

## Consequences

Good:

- One unreadable run no longer keeps the server down or blocks the resume of healthy runs.
- The list shows the other runs, and it shows the bad one.
- The log of the bad run is left as it was, for a build that can read it.

Bad, and risks:

- A run that completed but cannot be read is listed as failed, and its status gives 500.
- An interrupted run can stay unfinished if nobody reads stderr or the list.
- The start-up scan cannot tell whether an unreadable run was interrupted. So a finished one is
  named too.
- An older binary on a newer database now starts and may skip many runs. Only stderr and the list
  show it.
- The run id stays taken.
- Nothing repairs a run.

ADR-0042, section 6, stays true. It says that an older build stops on a `run_rerun` event. A build
without that event also lacks this change. Builds from this change on skip runs that hold event
kinds added later.
