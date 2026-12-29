//! What a held run id and the admissions of this process say about a status that was read.

use std::collections::BTreeMap;

use super::*;
use crate::config::EndpointTrust;
use crate::engine::RunOutcome;

/// An engine that is never called.
struct Idle;

impl Engine for Idle {
    fn preflight(&self, _: &Workflow) -> Result<(), EngineError> {
        unimplemented!()
    }

    fn endpoint_trust(&self, _: &Workflow) -> Result<BTreeMap<String, EndpointTrust>, EngineError> {
        unimplemented!()
    }

    async fn run(&self, _: &str, _: &Workflow, _: Value) -> Result<RunOutcome, EngineError> {
        unimplemented!()
    }
}

/// A status of run `run_id` as the log alone could show it.
fn read(run_id: &str, state: RunPhase) -> RunStatus {
    let mut status = RunStatus::running_without_events(run_id);
    status.state = state;
    status
}

#[test]
fn only_a_run_task_or_a_landed_rerun_reads_running() {
    use RunPhase::{Completed, Failed, Interrupted};
    // Per hold: interrupted, interrupted with a failure in memory, failed, completed.
    let table = [
        (None, [false, false, false, false]),
        (Some(Hold::Check), [false, false, false, false]),
        (Some(Hold::Append), [true, false, false, false]),
        (Some(Hold::Run), [true, true, true, true]),
    ];
    let readings = [
        (Interrupted, false),
        (Interrupted, true),
        (Failed, false),
        (Completed, false),
    ];
    for (hold, expected) in table {
        for ((state, failure), expected) in readings.into_iter().zip(expected) {
            let mut shared = Shared::default();
            if let Some(hold) = hold {
                shared.holds.insert("r".to_owned(), hold);
            }
            if failure {
                shared.failures.insert("r".to_owned(), "lost".to_owned());
            }
            let got = shared.reads_running(&read("r", state));
            assert_eq!(got, expected, "{hold:?} {state:?} failure: {failure}");
        }
    }
}

/// A run can be admitted, end and be released while a status call reads the log. The read may
/// then be older than the end of the run.
#[test]
fn a_run_admitted_during_a_status_call_does_not_read_interrupted() {
    use RunPhase::{Failed, Interrupted, Running};
    let registry = RunRegistry::new(Arc::new(Idle), EventLog::open_in_memory().unwrap());
    let run = |run_id: &str| {
        registry.inner.reserve(run_id).unwrap();
        registry.inner.admit(run_id);
        registry.inner.release(run_id);
    };
    run("early");
    let before = registry.inner.shared().before();
    run("late");
    let overlaid = || {
        let ids = ["late", "early", "never"];
        let read = ids.map(|id| read(id, RunPhase::Interrupted));
        let statuses = registry.overlay(read.into(), &before);
        statuses.into_iter().map(|s| s.state).collect::<Vec<_>>()
    };

    assert_eq!(overlaid(), [Running, Interrupted, Interrupted]);
    let lost = ("late".to_owned(), "lost".to_owned());
    registry.inner.shared().failures.extend([lost]);
    assert_eq!(overlaid(), [Failed, Interrupted, Interrupted]);
}
