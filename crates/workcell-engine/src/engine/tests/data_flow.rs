//! Tests of the data passed between steps, and of reading recorded results back.

use super::*;

// ---- data flow ----

/// An agent step with a flow-style prompt and `extra` lines at the task's own body indent.
fn flow_step(name: &str, prompt: &str, extra: &str) -> String {
    format!(
        "  - {name}:\n      call: agent-session:1.0.0@default\n      with: {{ agent: a, \
         prompt: {prompt}, cwd: /work }}\n{extra}"
    )
}

/// A workflow with `top` lines before `do:` and `tail` lines after the steps.
fn flow_workflow(top: &str, steps: &[String], tail: &str) -> Workflow {
    let head = "document:\n  dsl: 1.0.0\n  namespace: e\n  name: n\n  version: \"1\"\n";
    parse_workflow(&format!("{head}{top}do:\n{}{tail}", steps.concat())).unwrap()
}

fn prompts(fake: &Fake) -> Vec<String> {
    let requests = fake.requests.lock().unwrap();
    requests.iter().map(|r| r.call.prompt.clone()).collect()
}

fn script(fake: &Fake, name: &str, output: Value) {
    fake.outputs.lock().unwrap().insert(name.to_owned(), output);
}

async fn run_with(fake: &Fake, log: &EventLog, w: &Workflow, input: Value) -> RunOutcome {
    LocalEngine::new(log.clone(), fake)
        .run("r", w, input)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_next_task_sees_the_previous_output_by_default() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    script(&fake, "one", json!({ "n": 1 }));
    let w = flow_workflow(
        "",
        &[
            flow_step("one", "p", ""),
            flow_step("two", r#"'${ "got \(.n)" }'"#, ""),
        ],
        "",
    );
    run_with(&fake, &log, &w, json!(null)).await;
    assert_eq!(prompts(&fake), ["p", "got 1"]);
}

#[tokio::test]
async fn input_from_works_for_the_workflow_and_for_a_task() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "input:\n  from: '${ { ask: $workflow.input.q } }'\n",
        &[
            flow_step("one", r#"'${ "ask=\(.ask)" }'"#, ""),
            flow_step(
                "two",
                r#"'${ "x=\(.x) raw=\($workflow.input.q)" }'"#,
                "      input:\n        from: '${ { x: $context.ask } }'\n",
            ),
        ],
        "",
    );
    run_with(&fake, &log, &w, json!({ "q": "a" })).await;
    assert_eq!(prompts(&fake), ["ask=a", "x=a raw=a"]);
}

#[tokio::test]
async fn a_prompt_reads_the_context_after_an_export() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    script(&fake, "one", json!({ "v": 7 }));
    let w = flow_workflow(
        "",
        &[
            flow_step(
                "one",
                "p",
                "      export:\n        as: '${ $context + { k: .v } }'\n",
            ),
            flow_step(
                "two",
                r#"'${ "k=\($context.k) q=\($workflow.input.q) id=\($workflow.id)" }'"#,
                "",
            ),
        ],
        "",
    );
    run_with(&fake, &log, &w, json!({ "q": "z" })).await;
    assert_eq!(prompts(&fake), ["p", "k=7 q=z id=r"]);
}

#[tokio::test]
async fn output_as_changes_what_the_next_task_sees() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    script(&fake, "one", json!({ "a": 1, "b": 2 }));
    let w = flow_workflow(
        "",
        &[
            flow_step("one", "p", "      output:\n        as: '${ .b }'\n"),
            flow_step("two", r#"'${ "b=\(.)" }'"#, ""),
        ],
        "",
    );
    run_with(&fake, &log, &w, json!(null)).await;
    assert_eq!(prompts(&fake)[1], "b=2");
}

#[tokio::test]
async fn workflow_output_as_shapes_the_run_output() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "",
        &[flow_step("one", "p", ""), flow_step("two", "p", "")],
        "output:\n  as: '${ { r: ., c: $context } }'\n",
    );
    let outcome = run_with(&fake, &log, &w, json!({ "i": 1 })).await;
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            output: json!({ "r": "out:two", "c": { "i": 1 } })
        }
    );
}

#[tokio::test]
async fn task_variables_name_the_step() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "",
        &[flow_step(
            "one",
            r#"'${ $task.name + "@" + $task.reference }'"#,
            "",
        )],
        "",
    );
    run_with(&fake, &log, &w, json!(null)).await;
    assert_eq!(prompts(&fake), ["one@/do/0/one"]);
}

#[tokio::test]
async fn replay_rebuilds_the_context_without_running_the_step_again() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    script(&fake, "one", json!({ "v": "kept" }));
    fake.fail
        .lock()
        .unwrap()
        .insert(("/do/1/two".to_owned(), 1));
    let w = flow_workflow(
        "",
        &[
            flow_step(
                "one",
                "p",
                "      export:\n        as: '${ $context + { k: .v } }'\n",
            ),
            flow_step("two", r#"'${ "k=\($context.k)" }'"#, ""),
        ],
        "",
    );
    let first = run_with(&fake, &log, &w, json!({})).await;
    assert!(matches!(first, RunOutcome::Failed { .. }));
    fake.requests.lock().unwrap().clear();

    let second = run_with(&fake, &log, &w, json!({})).await;
    assert!(matches!(second, RunOutcome::Completed { .. }));
    let requests = fake.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].step_path, "/do/1/two");
    assert_eq!(requests[0].call.prompt, "k=kept");
}

#[tokio::test]
async fn a_prompt_expression_error_fails_the_step_and_names_the_field() {
    use EventKind::*;
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let written = r#"'${ error("bad") }'"#;
    let w = flow_workflow("", &[flow_step("one", written, "")], "");
    let outcome = run_with(&fake, &log, &w, json!(null)).await;
    let RunOutcome::Failed { step_path, message } = outcome else {
        panic!("expected a failed run");
    };
    assert_eq!(step_path, "/do/0/one");
    assert!(message.contains("`with.prompt`"), "{message}");
    assert!(fake.requests.lock().unwrap().is_empty());
    assert_eq!(
        kinds(&log),
        [RunStarted, StepStarted, StepFailed, RunFailed]
    );
    let events = log.events("r").unwrap();
    // The call is logged as written.
    assert_eq!(events[1].payload["prompt"], json!(r#"${ error("bad") }"#));
    assert_eq!(events[2].payload["kind"], json!("expression"));
}

#[tokio::test]
async fn a_prompt_that_is_not_a_string_fails_the_step() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow("", &[flow_step("one", "'${ 5 }'", "")], "");
    let RunOutcome::Failed { message, .. } = run_with(&fake, &log, &w, json!(null)).await else {
        panic!("expected a failed run");
    };
    assert!(message.contains("must yield a string"), "{message}");
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_export_error_fails_the_run_after_the_step_completed() {
    use EventKind::*;
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "",
        &[flow_step(
            "one",
            "p",
            "      export:\n        as: '${ error(\"nope\") }'\n",
        )],
        "",
    );
    let RunOutcome::Failed { step_path, message } = run_with(&fake, &log, &w, json!(null)).await
    else {
        panic!("expected a failed run");
    };
    assert_eq!(step_path, "/do/0/one");
    assert!(message.contains("/do/0/one"), "{message}");
    assert!(message.contains("`export.as`"), "{message}");
    assert_eq!(
        kinds(&log),
        [RunStarted, StepStarted, StepCompleted, RunFailed]
    );
}

#[tokio::test]
async fn a_workflow_input_error_fails_the_run_before_any_step() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "input:\n  from: '${ error(\"no ask\") }'\n",
        &[flow_step("one", "p", "")],
        "",
    );
    let RunOutcome::Failed { step_path, message } = run_with(&fake, &log, &w, json!(null)).await
    else {
        panic!("expected a failed run");
    };
    assert_eq!(step_path, "/");
    assert!(message.contains("`input.from`"), "{message}");
    assert!(fake.requests.lock().unwrap().is_empty());
    assert_eq!(kinds(&log), [EventKind::RunStarted, EventKind::RunFailed]);
}

#[tokio::test]
async fn an_oversize_result_fails_the_step_and_is_not_stored() {
    use EventKind::*;
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    script(&fake, "one", json!("x".repeat(MAX_STEP_RESULT_BYTES)));
    let w = flow_workflow("", &[flow_step("one", "p", "")], "");
    let RunOutcome::Failed { message, .. } = run_with(&fake, &log, &w, json!(null)).await else {
        panic!("expected a failed run");
    };
    assert!(message.contains("1048578 bytes"), "{message}");
    assert!(message.contains("limit of 1048576"), "{message}");
    assert_eq!(
        kinds(&log),
        [RunStarted, StepStarted, StepFailed, RunFailed]
    );
}

#[tokio::test]
async fn rerunning_a_completed_run_returns_the_same_output_without_steps() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "",
        &[flow_step("one", "p", "")],
        "output:\n  as: '${ { r: . } }'\n",
    );
    let first = run_with(&fake, &log, &w, json!(null)).await;
    let calls = fake.calls.lock().unwrap().len();
    assert_eq!(calls, 1);
    let second = run_with(&fake, &log, &w, json!(null)).await;
    assert_eq!(first, second);
    assert_eq!(
        second,
        RunOutcome::Completed {
            output: json!({ "r": "out:one" })
        }
    );
    assert_eq!(fake.calls.lock().unwrap().len(), calls);
}

#[tokio::test]
async fn a_failed_export_fails_again_on_rerun_without_running_the_step() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let w = flow_workflow(
        "",
        &[flow_step(
            "one",
            "p",
            "      export:\n        as: '${ error(\"nope\") }'\n",
        )],
        "",
    );
    let first = run_with(&fake, &log, &w, json!(null)).await;
    assert!(matches!(first, RunOutcome::Failed { .. }), "{first:?}");
    assert_eq!(fake.calls.lock().unwrap().len(), 1);
    let second = run_with(&fake, &log, &w, json!(null)).await;
    assert_eq!(first, second);
    assert_eq!(fake.calls.lock().unwrap().len(), 1);
}

// ---- control flow ----

#[tokio::test]
async fn fold_reads_back_the_recorded_switch_and_set_results() {
    let (log, fake) = (EventLog::open_in_memory().unwrap(), Fake::default());
    let route = "  - route:\n      switch:\n        - hit:\n            when: '${ true }'\n            then: build\n";
    let build = "  - build:\n      set:\n        mode: quick\n";
    let steps = [
        route.to_owned(),
        flow_step("passed", "p", ""),
        build.to_owned(),
    ];
    run_with(&fake, &log, &flow_workflow("", &steps, ""), json!({})).await;
    let state = fold(&log.events("r").unwrap()).unwrap();
    assert_eq!(
        state.completed["/do/0/route"],
        json!({ "case": "hit", "then": "build" })
    );
    assert_eq!(state.completed["/do/2/build"], json!({ "mode": "quick" }));
}
