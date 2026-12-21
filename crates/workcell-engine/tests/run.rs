//! Integration tests for `LocalEngine` through the public API.

mod common;

use common::*;
use serde_json::{Value, json};
use workcell_engine::{
    Engine, EngineError, Event, EventKind, EventKind::*, EventLog, LocalEngine, NewEvent,
    RunOutcome, StepErrorKind, StepEvents, StepEventsError, StepRequest, TaskKind,
};

fn engine(log: &EventLog, exec: &FakeExecutor) -> LocalEngine<FakeExecutor> {
    LocalEngine::new(log.clone(), exec.clone())
}

fn setup() -> (EventLog, FakeExecutor) {
    (EventLog::open_in_memory().unwrap(), FakeExecutor::new())
}

#[tokio::test]
async fn minimal_fixture_runs_in_order_and_logs_every_step() {
    let (log, exec) = setup();
    let workflow = fixture("minimal.yaml");
    let outcome = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap();
    assert!(matches!(outcome, RunOutcome::Completed { .. }));
    assert_eq!(exec.call_paths(), ["/do/0/plan", "/do/1/build"]);
    assert_eq!(
        shape(&log, "r"),
        [
            run_ev(RunStarted),
            step_ev(StepStarted, "/do/0/plan", 1),
            step_ev(StepCompleted, "/do/0/plan", 1),
            step_ev(StepStarted, "/do/1/build", 1),
            step_ev(StepCompleted, "/do/1/build", 1),
            run_ev(RunCompleted),
        ]
    );
}

#[tokio::test]
async fn prior_outputs_and_run_input_reach_later_steps() {
    let (log, exec) = setup();
    exec.succeed("one", json!({"n": 1}));
    let input = json!({"task": "demo"});
    engine(&log, &exec)
        .run("r", &steps(&["one", "two"]), input.clone())
        .await
        .unwrap();
    let calls = exec.calls();
    assert!(calls[0].prior_outputs.is_empty());
    assert_eq!(calls[0].run_input, input);
    assert_eq!(calls[1].run_input, input);
    assert_eq!(calls[1].prior_outputs.len(), 1);
    assert_eq!(calls[1].prior_outputs["/do/0/one"], json!({"n": 1}));
    assert_eq!(calls[1].run_id, "r");
    assert_eq!(calls[1].name, "two");
    assert_eq!(calls[1].attempt, 1);
}

#[tokio::test]
async fn run_output_is_the_last_steps_output() {
    let (log, exec) = setup();
    exec.succeed("one", json!("first"));
    exec.succeed("two", json!({"final": true}));
    let outcome = engine(&log, &exec)
        .run("r", &steps(&["one", "two"]), json!(null))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!({"final": true})
        }
    );
    let last = events(&log, "r").pop().unwrap();
    assert_eq!(last.kind, RunCompleted);
    assert_eq!(last.payload, json!({"output": {"final": true}}));
}

#[tokio::test]
async fn rerun_of_completed_run_does_nothing() {
    let (log, exec) = setup();
    let workflow = steps(&["one", "two"]);
    let eng = engine(&log, &exec);
    let first = eng.run("r", &workflow, json!({})).await.unwrap();
    let before = events(&log, "r");
    exec.clear_calls();

    let second = eng.run("r", &workflow, json!({})).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
    assert_eq!(events(&log, "r"), before);
}

#[tokio::test]
async fn failed_step_is_retried_on_resume_with_next_attempt() {
    let (log, exec) = setup();
    exec.fail_first("two", 1, "boom");
    let workflow = steps(&["one", "two"]);
    let eng = engine(&log, &exec);

    let first = eng.run("r", &workflow, json!({})).await.unwrap();
    assert_eq!(
        first,
        RunOutcome::Failed {
            step_path: "/do/1/two".to_owned(),
            message: "boom".to_owned()
        }
    );
    exec.clear_calls();

    let second = eng.run("r", &workflow, json!({})).await.unwrap();
    assert_eq!(
        second,
        RunOutcome::Completed {
            output: json!("out:two")
        }
    );
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].step_path, "/do/1/two");
    assert_eq!(calls[0].attempt, 2);
    assert_eq!(calls[0].prior_outputs["/do/0/one"], json!("out:one"));
    assert_eq!(
        shape(&log, "r"),
        [
            run_ev(RunStarted),
            step_ev(StepStarted, "/do/0/one", 1),
            step_ev(StepCompleted, "/do/0/one", 1),
            step_ev(StepStarted, "/do/1/two", 1),
            step_ev(StepFailed, "/do/1/two", 1),
            run_ev(RunFailed),
            step_ev(StepStarted, "/do/1/two", 2),
            step_ev(StepCompleted, "/do/1/two", 2),
            run_ev(RunCompleted),
        ]
    );
}

#[tokio::test]
async fn resume_after_process_restart_skips_completed_steps() {
    let db = TempDb::new("restart");
    let workflow = steps(&["one", "two"]);
    {
        let log = EventLog::open(&db.0).unwrap();
        let exec = FakeExecutor::new();
        exec.fail_always("two", "down");
        let outcome = engine(&log, &exec)
            .run("r", &workflow, json!({}))
            .await
            .unwrap();
        assert!(matches!(outcome, RunOutcome::Failed { .. }));
        assert_eq!(exec.call_names(), ["one", "two"]);
    }

    let log = EventLog::open(&db.0).unwrap();
    let exec = FakeExecutor::new();
    let outcome = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:two")
        }
    );
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "two");
    assert_eq!(calls[0].attempt, 2);
    drop(log);
}

#[tokio::test]
async fn interrupted_step_is_run_again_as_next_attempt() {
    let (log, exec) = setup();
    let workflow = steps(&["one", "two"]);
    let input = json!({"k": "v"});
    // The engine's own payload shapes, as left behind by a crash during step 1.
    let TaskKind::AgentSession(call) = &workflow.tasks[0].kind else {
        panic!("first task is an agent step");
    };
    log.append(&NewEvent {
        run_id: "r".to_owned(),
        step_path: None,
        attempt: None,
        kind: RunStarted,
        payload: json!({ "workflow": serde_json::to_value(&workflow).unwrap(), "input": input }),
    })
    .unwrap();
    log.append(&NewEvent {
        run_id: "r".to_owned(),
        step_path: Some("/do/0/one".to_owned()),
        attempt: Some(1),
        kind: StepStarted,
        payload: serde_json::to_value(call).unwrap(),
    })
    .unwrap();

    let outcome = engine(&log, &exec)
        .run("r", &workflow, input)
        .await
        .unwrap();
    assert!(matches!(outcome, RunOutcome::Completed { .. }));
    let calls = exec.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].name.as_str(), calls[0].attempt), ("one", 2));
    assert_eq!((calls[1].name.as_str(), calls[1].attempt), ("two", 1));
    let shape = shape(&log, "r");
    assert_eq!(shape[2], step_ev(StepStarted, "/do/0/one", 2));
    assert_eq!(shape[3], step_ev(StepCompleted, "/do/0/one", 2));
}

/// Append `run_started` the way the engine writes it.
fn seed_run_started(log: &EventLog, workflow: &workcell_engine::Workflow, input: &Value) {
    log.append(&NewEvent {
        run_id: "r".to_owned(),
        step_path: None,
        attempt: None,
        kind: RunStarted,
        payload: json!({ "workflow": serde_json::to_value(workflow).unwrap(), "input": input }),
    })
    .unwrap();
}

/// Append a step event for step `index` of a top-level agent workflow.
fn seed_step(
    log: &EventLog,
    workflow: &workcell_engine::Workflow,
    index: usize,
    kind: workcell_engine::EventKind,
    payload: Value,
) {
    let task = &workflow.tasks[index];
    let payload = if kind == StepStarted {
        let TaskKind::AgentSession(call) = &task.kind else {
            panic!("not an agent step");
        };
        serde_json::to_value(call).unwrap()
    } else {
        payload
    };
    log.append(&NewEvent {
        run_id: "r".to_owned(),
        step_path: Some(format!("/do/{index}/{}", task.name)),
        attempt: Some(1),
        kind,
        payload,
    })
    .unwrap();
}

#[tokio::test]
async fn resume_with_only_run_started_runs_every_step_once() {
    let (log, exec) = setup();
    let workflow = steps(&["one", "two"]);
    let input = json!({"k": "v"});
    seed_run_started(&log, &workflow, &input);

    let outcome = engine(&log, &exec)
        .run("r", &workflow, input)
        .await
        .unwrap();
    assert!(matches!(outcome, RunOutcome::Completed { .. }));
    let calls = exec.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|c| c.attempt == 1));
    assert_eq!(
        shape(&log, "r"),
        [
            run_ev(RunStarted),
            step_ev(StepStarted, "/do/0/one", 1),
            step_ev(StepCompleted, "/do/0/one", 1),
            step_ev(StepStarted, "/do/1/two", 1),
            step_ev(StepCompleted, "/do/1/two", 1),
            run_ev(RunCompleted),
        ]
    );
}

#[tokio::test]
async fn resume_after_step_failed_without_run_failed_retries_as_attempt_two() {
    let (log, exec) = setup();
    let workflow = steps(&["one", "two"]);
    let input = json!({});
    seed_run_started(&log, &workflow, &input);
    seed_step(&log, &workflow, 0, StepStarted, json!(null));
    seed_step(
        &log,
        &workflow,
        0,
        StepCompleted,
        json!({"output": "out:one"}),
    );
    seed_step(&log, &workflow, 1, StepStarted, json!(null));
    seed_step(&log, &workflow, 1, StepFailed, json!({"message": "boom"}));

    let outcome = engine(&log, &exec)
        .run("r", &workflow, input)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:two")
        }
    );
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!((calls[0].name.as_str(), calls[0].attempt), ("two", 2));
    let shape = shape(&log, "r");
    assert_eq!(shape[5], step_ev(StepStarted, "/do/1/two", 2));
    assert_eq!(shape[6], step_ev(StepCompleted, "/do/1/two", 2));
    assert_eq!(shape[7], run_ev(RunCompleted));
}

#[tokio::test]
async fn resume_with_all_steps_completed_only_appends_run_completed() {
    let (log, exec) = setup();
    let workflow = steps(&["one", "two"]);
    let input = json!({});
    seed_run_started(&log, &workflow, &input);
    for (index, name) in ["one", "two"].into_iter().enumerate() {
        seed_step(&log, &workflow, index, StepStarted, json!(null));
        seed_step(
            &log,
            &workflow,
            index,
            StepCompleted,
            json!({"output": format!("rec:{name}")}),
        );
    }

    let outcome = engine(&log, &exec)
        .run("r", &workflow, input)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("rec:two")
        }
    );
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
    let events = events(&log, "r");
    let completed: Vec<_> = events.iter().filter(|e| e.kind == RunCompleted).collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].payload, json!({"output": "rec:two"}));
    assert_eq!(events.last().unwrap().kind, RunCompleted);
}

#[tokio::test]
async fn then_exit_on_a_top_level_task_ends_the_run_as_completed() {
    let (log, exec) = setup();
    let yaml = format!(
        "{HEAD}{}{}{}",
        agent("a"),
        agent_at(2, "b", "then: exit"),
        agent("c")
    );
    let workflow = workcell_engine::parse_workflow(&yaml).unwrap();
    let outcome = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:b")
        }
    );
    assert_eq!(exec.call_names(), ["a", "b"]);
    assert_eq!(events(&log, "r").last().unwrap().kind, RunCompleted);
}

#[tokio::test]
async fn different_workflow_for_same_run_id_is_rejected() {
    let (log, exec) = setup();
    let eng = engine(&log, &exec);
    eng.run("r", &steps(&["a", "b"]), json!({})).await.unwrap();
    let before = events(&log, "r");
    exec.clear_calls();

    let err = eng
        .run("r", &steps(&["a", "c"]), json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::WorkflowChanged { run_id } if run_id == "r"),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), before);
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
}

#[tokio::test]
async fn different_input_for_same_run_id_is_rejected() {
    let (log, exec) = setup();
    let workflow = steps(&["a", "b"]);
    let eng = engine(&log, &exec);
    eng.run("r", &workflow, json!({"x": 1})).await.unwrap();
    let before = events(&log, "r");
    exec.clear_calls();

    let err = eng.run("r", &workflow, json!({"x": 2})).await.unwrap_err();
    assert!(
        matches!(&err, EngineError::InputChanged { run_id } if run_id == "r"),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), before);
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
}

#[tokio::test]
async fn runs_in_one_log_do_not_affect_each_other() {
    let (log, exec) = setup();
    exec.fail_first("two", 1, "boom");
    let workflow = steps(&["one", "two"]);
    let eng = engine(&log, &exec);

    let a = eng.run("a", &workflow, json!("ia")).await.unwrap();
    assert!(matches!(a, RunOutcome::Failed { .. }));
    // Run "b" has its own input, its own progress and its own attempt counts.
    let b = eng.run("b", &workflow, json!("ib")).await.unwrap();
    assert!(matches!(b, RunOutcome::Completed { .. }));
    let b_calls: Vec<_> = exec
        .calls()
        .into_iter()
        .filter(|c| c.run_id == "b")
        .collect();
    assert_eq!(b_calls.len(), 2);
    assert!(b_calls.iter().all(|c| c.attempt == 1));
    assert_eq!(b_calls[0].run_input, json!("ib"));
    assert!(b_calls[0].prior_outputs.is_empty());

    // Run "a" is still failed and resumes on its own.
    assert_eq!(events(&log, "a").last().unwrap().kind, RunFailed);
    exec.clear_calls();
    let a = eng.run("a", &workflow, json!("ia")).await.unwrap();
    assert!(matches!(a, RunOutcome::Completed { .. }));
    assert_eq!(exec.call_names(), ["two"]);
    assert!(events(&log, "a").iter().all(|e| e.run_id == "a"));
}

#[tokio::test]
async fn nested_do_runs_in_order_with_nested_paths() {
    let (log, exec) = setup();
    let outcome = engine(&log, &exec)
        .run("r", &fixture("nested.yaml"), json!({}))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:last")
        }
    );
    assert_eq!(
        exec.call_paths(),
        [
            "/do/0/first",
            "/do/1/outer/do/0/inner-a",
            "/do/1/outer/do/1/inner-b",
            "/do/2/last"
        ]
    );
    let last = exec.calls().pop().unwrap();
    assert_eq!(last.prior_outputs.len(), 3);
    assert_eq!(
        last.prior_outputs["/do/1/outer/do/1/inner-b"],
        json!("out:inner-b")
    );
}

fn nested_with_then(then: &str) -> String {
    format!(
        "{HEAD}{}  - outer:\n      do:\n{}{}{}{}",
        agent("before"),
        agent_at(8, "x", ""),
        agent_at(8, "y", &format!("then: {then}")),
        agent_at(8, "z", ""),
        agent("after"),
    )
}

#[tokio::test]
async fn then_exit_skips_rest_of_nested_list_only() {
    let (log, exec) = setup();
    let workflow = workcell_engine::parse_workflow(&nested_with_then("exit")).unwrap();
    let outcome = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:after")
        }
    );
    assert_eq!(exec.call_names(), ["before", "x", "y", "after"]);
}

#[tokio::test]
async fn then_end_ends_the_run_as_completed() {
    let (log, exec) = setup();
    let workflow = workcell_engine::parse_workflow(&nested_with_then("end")).unwrap();
    let outcome = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!("out:y")
        }
    );
    assert_eq!(exec.call_names(), ["before", "x", "y"]);
    assert_eq!(events(&log, "r").last().unwrap().kind, RunCompleted);
}

async fn assert_not_executable(workflow: &workcell_engine::Workflow, path: &str) {
    let (log, exec) = setup();
    let err = engine(&log, &exec)
        .run("r", workflow, json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::NotExecutableYet { path: p, .. } if p == path),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), Vec::<Event>::new());
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
}

#[tokio::test]
async fn full_fixture_parses_but_is_not_executable_yet() {
    let workflow = fixture("full.yaml");
    let (log, exec) = setup();
    let err = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, EngineError::NotExecutableYet { .. }),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), Vec::<Event>::new());
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
}

#[tokio::test]
async fn an_unsupported_task_with_an_if_is_still_not_executable_yet() {
    let yaml = format!(
        "{HEAD}  - gated:\n      if: ${{ .go }}\n      listen:\n        to:\n          one:\n            with:\n              type: example.com.approval\n"
    );
    let workflow = workcell_engine::parse_workflow(&yaml).unwrap();
    assert_not_executable(&workflow, "/do/0/gated").await;
}

#[tokio::test]
async fn then_to_an_earlier_task_is_refused_at_run_start() {
    let yaml = format!(
        "{HEAD}{}{}",
        agent("first"),
        agent_at(2, "second", "then: first")
    );
    let workflow = workcell_engine::parse_workflow(&yaml).unwrap();
    let (log, exec) = setup();
    let err = engine(&log, &exec)
        .run("r", &workflow, json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::BackwardJump { path, target }
            if path == "/do/1/second" && target == "first"),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), Vec::<Event>::new());
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
}

#[tokio::test]
async fn an_unsupported_task_inside_a_do_is_still_not_executable_yet() {
    let yaml = format!(
        "{HEAD}  - group:\n      if: ${{ .go }}\n      do:\n        - inner:\n            listen:\n              to:\n                one:\n                  with:\n                    type: example.com.approval\n"
    );
    let workflow = workcell_engine::parse_workflow(&yaml).unwrap();
    assert_not_executable(&workflow, "/do/0/group/do/0/inner").await;
}

#[tokio::test]
async fn executor_message_is_kept_in_outcome_and_event() {
    let (log, exec) = setup();
    exec.fail_always("one", "model quota exceeded: try later");
    let outcome = engine(&log, &exec)
        .run("r", &steps(&["one", "two"]), json!({}))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Failed {
            step_path: "/do/0/one".to_owned(),
            message: "model quota exceeded: try later".to_owned()
        }
    );
    let events = events(&log, "r");
    let failed = events.iter().find(|e| e.kind == StepFailed).unwrap();
    assert_eq!(
        failed.payload,
        json!({"kind": "failed", "message": "model quota exceeded: try later"})
    );
    let run_failed = events.last().unwrap();
    assert_eq!(run_failed.kind, RunFailed);
    assert_eq!(
        run_failed.payload["message"],
        Value::from("model quota exceeded: try later")
    );
    assert_eq!(exec.call_names(), ["one"]);
}

#[tokio::test]
async fn emitted_events_land_in_the_log_between_step_start_and_completion() {
    let (log, exec) = setup();
    exec.emit(
        "two",
        vec![
            (SessionStarted, json!({"session_id": "s-1"})),
            (PromptSent, json!({"n": 1})),
            (TurnEnded, json!({"stop_reason": "end_turn"})),
        ],
    );
    engine(&log, &exec)
        .run("r", &steps(&["one", "two"]), json!({}))
        .await
        .unwrap();
    assert_eq!(
        shape(&log, "r"),
        [
            run_ev(RunStarted),
            step_ev(StepStarted, "/do/0/one", 1),
            step_ev(StepCompleted, "/do/0/one", 1),
            step_ev(StepStarted, "/do/1/two", 1),
            step_ev(SessionStarted, "/do/1/two", 1),
            step_ev(PromptSent, "/do/1/two", 1),
            step_ev(TurnEnded, "/do/1/two", 1),
            step_ev(StepCompleted, "/do/1/two", 1),
            run_ev(RunCompleted),
        ]
    );
    let logged = events(&log, "r");
    assert_eq!(logged[4].payload, json!({"session_id": "s-1"}));
}

#[tokio::test]
async fn rerun_hands_earlier_attempt_events_to_the_executor() {
    let (log, exec) = setup();
    exec.fail_first("two", 1, "boom");
    exec.emit("two", vec![(SessionStarted, json!({"session_id": "s-1"}))]);
    let workflow = steps(&["one", "two"]);
    let eng = engine(&log, &exec);
    eng.run("r", &workflow, json!({})).await.unwrap();
    let first = exec.calls();
    assert_eq!(first[0].prior_events, Vec::<Event>::new());
    assert_eq!(first[1].prior_events, Vec::<Event>::new());
    exec.clear_calls();

    eng.run("r", &workflow, json!({})).await.unwrap();
    let calls = exec.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].attempt, 2);
    let prior: Vec<_> = calls[0]
        .prior_events
        .iter()
        .map(|e| (e.kind, e.step_path.clone().unwrap(), e.attempt.unwrap()))
        .collect();
    let path = "/do/1/two".to_owned();
    assert_eq!(
        prior,
        [
            (StepStarted, path.clone(), 1),
            (SessionStarted, path.clone(), 1),
            (StepFailed, path, 1),
        ]
    );
    assert_eq!(
        calls[0].prior_events[1].payload,
        json!({"session_id": "s-1"})
    );
}

#[tokio::test]
async fn executor_validation_failure_stops_the_run_with_nothing_logged() {
    let (log, exec) = setup();
    exec.reject_workflows("unknown agent `a`");
    let err = engine(&log, &exec)
        .run("r", &steps(&["one"]), json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::ExecutorRejected(e)
            if e.message == "unknown agent `a`" && e.kind == StepErrorKind::Failed),
        "{err:?}"
    );
    assert_eq!(events(&log, "r"), Vec::<Event>::new());
    assert_eq!(exec.calls(), Vec::<StepRequest>::new());
}

#[tokio::test]
async fn step_error_kind_is_recorded_in_step_failed() {
    for (kind, text) in [
        (StepErrorKind::Failed, "failed"),
        (StepErrorKind::PermissionDenied, "permission_denied"),
        (StepErrorKind::Cancelled, "cancelled"),
    ] {
        let (log, exec) = setup();
        exec.fail_always("one", "nope");
        exec.fail_kind("one", kind);
        engine(&log, &exec)
            .run("r", &steps(&["one"]), json!({}))
            .await
            .unwrap();
        let logged = events(&log, "r");
        let failed = logged.iter().find(|e| e.kind == StepFailed).unwrap();
        assert_eq!(failed.payload, json!({"kind": text, "message": "nope"}));
    }
}

#[tokio::test]
async fn engine_owned_kinds_cannot_be_emitted() {
    let (events, recorder) = StepEvents::recorder();
    for kind in [
        RunStarted,
        StepStarted,
        StepCompleted,
        StepFailed,
        RunCompleted,
        RunFailed,
    ] {
        let err = events.emit(kind, json!({})).await.unwrap_err();
        assert!(matches!(err, StepEventsError::EngineOwnedKind(k) if k == kind));
    }
    assert_eq!(recorder.events(), Vec::<(EventKind, Value)>::new());
    events.emit(TurnEnded, json!({"a": 1})).await.unwrap();
    assert_eq!(recorder.events(), [(TurnEnded, json!({"a": 1}))]);
    StepEvents::discard()
        .emit(EventKind::PromptSent, json!({}))
        .await
        .unwrap();
}

#[tokio::test]
async fn dataflow_fixture_chains_prompts_and_shapes_the_run_output() {
    let (log, exec) = setup();
    exec.succeed(
        "plan",
        json!({
            "text": "plan text",
            "json": { "title": "T1" },
            "stop_reason": "end_turn",
            "denied": []
        }),
    );
    exec.succeed(
        "implement",
        json!({ "text": "done", "stop_reason": "end_turn", "denied": [] }),
    );
    let outcome = engine(&log, &exec)
        .run(
            "r",
            &fixture("dataflow.yaml"),
            json!({ "ask": "add a cache" }),
        )
        .await
        .unwrap();
    let calls = exec.calls();
    assert_eq!(calls[0].call.prompt, "Plan this: add a cache");
    assert_eq!(
        calls[1].call.prompt,
        "Implement: T1. Planner said: plan text"
    );
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!({ "title": "T1", "summary": "done" })
        }
    );
}
