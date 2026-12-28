//! What a `call: http` step sends, what it gives back and how it fails, against a stub of the
//! forge API route (docs/adr/0040-http-step.md, sections 1, 2, 5 and 6).

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use workcell_engine::{
    Engine, EngineError, EventKind, EventLog, LocalEngine, RunOutcome, Workflow,
};

use common::flow::{
    ROUNDS, count, do_at, failed, for_in, items, prompt_of, refused, status, step_at, task_at,
};
use common::http_stub::{Reply, Stub, engine, response, routes};
use common::{FakeExecutor, agent, events, workflow};

const A: &str = "/do/0/a";
const ERRORS: &str = "https://serverlessworkflow.io/spec/1.0.0/errors";
const JSON_TYPE: &str = "content-type: application/json\r\n";

/// The task `a`: a call with these `with` entries and task-level lines.
fn call(indent: usize, with: &str, extra: &str) -> String {
    task_at(
        indent,
        "a",
        &format!("call: http\nwith: {{ {with} }}\n{extra}"),
    )
}

fn get(with: &str, extra: &str) -> Workflow {
    let with = format!("method: get, endpoint: 'forge:/pulls'{with}");
    workflow(&[call(2, &with, extra)])
}

struct Ran {
    outcome: RunOutcome,
    log: EventLog,
    exec: FakeExecutor,
    requests: Vec<String>,
}

impl Ran {
    /// The payload of the one `step_failed` event.
    fn failure(&self) -> Value {
        let all = events(&self.log, "r");
        let failed = all.into_iter().find(|e| e.kind == EventKind::StepFailed);
        failed.expect("a step_failed event").payload
    }
}

/// Run `w` once against a stub that answers with `replies`.
async fn go(w: &Workflow, input: Value, replies: Vec<Vec<u8>>) -> Ran {
    let stub = Stub::start(replies.into_iter().map(Reply::Close).collect());
    let (log, exec) = (EventLog::open_in_memory().unwrap(), FakeExecutor::new());
    let outcome = engine(&log, &exec, stub.port())
        .run("r", w, input)
        .await
        .unwrap();
    Ran {
        outcome,
        log,
        exec,
        requests: stub.finish(),
    }
}

fn output(ran: &Ran) -> &Value {
    match &ran.outcome {
        RunOutcome::Completed { output } => output,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn content_and_response_outputs_have_these_shapes_and_flow_on() {
    let listed = "etag: \"v1\"\r\nlink: <next>\r\nretry-after: 3\r\n\
                  last-modified: yesterday\r\n";
    let unlisted = "set-cookie: c=1\r\nlocation: /elsewhere\r\n";
    let headers = format!("{JSON_TYPE}{listed}{unlisted}");
    let recorded = json!({
        "content-type": "application/json", "etag": "\"v1\"", "link": "<next>",
        "retry-after": "3", "last-modified": "yesterday",
    });
    let cases = [
        (
            200,
            headers.clone(),
            &b"{\"n\":1}"[..],
            json!({"n": 1}),
            recorded.clone(),
        ),
        (201, headers, b"[2]", json!([2]), recorded),
        (204, String::new(), b"", Value::Null, json!({})),
    ];
    for (status, headers, bytes, body, recorded) in cases {
        for shape in ["content", "response"] {
            let extra = "output: { as: '${ { got: . } }' }\n\
                         export: { as: '${ { kept: .got } }' }";
            let with = format!("method: get, endpoint: 'forge:/pulls', output: {shape}");
            let later = step_at(
                2,
                "later",
                r#"${ "\($context.kept | tojson) \(. | tojson)" }"#,
                "",
            );
            let w = workflow(&[call(2, &with, extra), later]);
            let ran = go(&w, json!({}), vec![response(status, &headers, bytes)]).await;
            output(&ran);
            let expected = if shape == "content" {
                body.clone()
            } else {
                json!({"status": status, "headers": recorded, "body": body})
            };
            let prompt = prompt_of(&ran.exec, "later");
            let mut seen = serde_json::Deserializer::from_str(&prompt).into_iter::<Value>();
            assert_eq!(seen.next().unwrap().unwrap(), expected, "{status} {shape}");
            assert_eq!(seen.next().unwrap().unwrap(), json!({"got": expected}));
        }
    }
}

#[tokio::test]
async fn expressions_reach_the_wire_and_data_is_never_evaluated() {
    let body = "call: http\nwith:\n  method: post\n  endpoint: 'forge:/pulls/{number}'\n  \
                query: { q: '${ .text }', page: '${ .n }', draft: false }\n  body:\n    \
                title: '${ .text }'\n    tags: '${ .tags }'\n    \
                nested: { list: [1, '${ .n }', { deep: '${ .n + 1 }' }], none: null }\n\
                metadata: { path: { number: '${ .n }' } }";
    let w = workflow(&[task_at(2, "a", body)]);
    let input = json!({"n": 7, "text": "${ .secret }", "tags": ["a", 2], "secret": "no"});
    let ran = go(&w, input, vec![response(200, "", b"ok")]).await;
    output(&ran);
    let (head, body) = ran.requests[0].split_once("\r\n\r\n").unwrap();
    assert_eq!(
        head.lines().next().unwrap(),
        "POST /repos/acme/allowed/pulls/7?draft=false&page=7&q=%24%7B%20.secret%20%7D HTTP/1.1"
    );
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap(),
        json!({
            "title": "${ .secret }",
            "tags": ["a", 2],
            "nested": {"list": [1, 7, {"deep": 8}], "none": null},
        })
    );
}

#[tokio::test]
async fn a_value_of_the_wrong_type_fails_before_sending_without_being_named() {
    let body = "method: post, endpoint: 'forge:/pulls', body: { x: '${ .v }' }";
    let query = "method: get, endpoint: 'forge:/pulls', query: { q: '${ .v }' }";
    let path = "method: get, endpoint: 'forge:/pulls/{number}'";
    let number = "metadata: { path: { number: '${ .v }' } }";
    let cases = [
        (body, "", json!({"k": "hidden"})),
        (body, "", json!([{"k": "hidden"}])),
        (body, "", json!([["hidden"]])),
        (path, number, json!("hidden")),
        (path, number, json!(["hidden"])),
        (query, "", json!(["hidden"])),
        (query, "", json!({"k": "hidden"})),
        (query, "", Value::Null),
    ];
    for (with, extra, value) in cases {
        let w = workflow(&[call(2, with, extra)]);
        let ran = go(&w, json!({"v": value}), vec![]).await;
        let (step, message) = failed(&ran.outcome);
        assert_eq!((step, ran.requests.len()), (A, 0), "{with} {value}");
        assert!(!message.contains("hidden"), "{message}");
        assert_eq!(ran.failure()["kind"], "expression", "{with} {value}");
        assert_eq!(ran.failure()["message"], message);
    }
    for value in [json!("s"), json!([1, "s", true, null])] {
        let w = workflow(&[call(2, body, "")]);
        let ran = go(&w, json!({"v": value}), vec![response(200, "", b"")]).await;
        output(&ran);
        assert_eq!(ran.requests.len(), 1, "{value}");
    }
}

/// A `try` around the get `a`, whose `catch.do` is the step `fix`, prompted with the error.
fn caught(extra: &str) -> Workflow {
    let get = call(6, "method: get, endpoint: 'forge:/pulls'", extra);
    let fix = step_at(8, "fix", r#"${ "\($error.type) \($error.status)" }"#, "");
    let body = format!("try:\n{get}catch:\n  do:\n{fix}");
    workflow(&[task_at(2, "t", &body)])
}

#[tokio::test]
async fn an_error_status_fails_the_step_with_the_status_and_an_excerpt() {
    let long = "a".repeat(3000);
    let location = "location: /repos/acme/allowed/pulls\r\n";
    let cases = [
        (404, "", long.as_str(), format!(": {}", "a".repeat(2048))),
        (500, "", "broke", ": broke".to_owned()),
        (302, location, "", String::new()),
    ];
    for (status, headers, body, excerpt) in cases {
        let reply = response(status, headers, body.as_bytes());
        let ran = go(&caught(""), json!({}), vec![reply]).await;
        output(&ran);
        // One request: the redirect is not followed.
        assert_eq!(ran.requests.len(), 1);
        assert_eq!(
            prompt_of(&ran.exec, "fix"),
            format!("{ERRORS}/runtime {status}")
        );
        let message = format!("the call was answered with status {status}{excerpt}");
        assert_eq!(
            ran.failure(),
            json!({"kind": "failed", "message": message, "status": status})
        );
    }
}

#[tokio::test]
async fn an_unusable_body_on_an_error_status_keeps_the_status_and_hides_the_body() {
    for extra in ["", "metadata: { nonSuccess: result }"] {
        let with = if extra.is_empty() {
            ""
        } else {
            ", output: response"
        };
        let reply = response(500, JSON_TYPE, b"{hidden");
        let ran = go(&get(with, extra), json!({}), vec![reply]).await;
        failed(&ran.outcome);
        let message = "status 500, and the response body is not the JSON its content type says";
        assert_eq!(
            ran.failure(),
            json!({"kind": "failed", "message": message, "status": 500})
        );
    }
}

#[tokio::test]
async fn non_success_result_makes_an_error_status_a_normal_result() {
    let w = get(", output: response", "metadata: { nonSuccess: result }");
    for (status, headers) in [(404, ""), (302, "location: /x\r\n")] {
        let ran = go(&w, json!({}), vec![response(status, headers, b"no")]).await;
        assert_eq!(
            output(&ran),
            &json!({"status": status, "headers": {}, "body": "no"})
        );
        assert_eq!(ran.requests.len(), 1);
    }
}

#[tokio::test]
async fn an_over_size_result_of_an_error_status_fails_with_the_status_and_no_outcome() {
    // The body is within the limit, and the response around it is not.
    let body = vec![b'a'; 1_048_576];
    let with = "method: post, endpoint: 'forge:/pulls', output: response";
    let w = workflow(&[call(2, with, "metadata: { nonSuccess: result }")]);
    let ran = go(&w, json!({}), vec![response(422, "", &body)]).await;
    assert!(failed(&ran.outcome).1.contains("the step result is"));
    let failure = ran.failure();
    assert_eq!(
        (&failure["status"], &failure["outcome"]),
        (&json!(422), &Value::Null)
    );
}

/// How far a timeout of some milliseconds gets depends on the machine, so the limit grows until
/// it expires while the engine waits for the answer.
#[tokio::test]
async fn a_server_that_never_answers_times_the_step_out() {
    for of_the_task in [true, false] {
        let mut millis = 5;
        loop {
            let limit = format!("timeout: {{ after: {{ milliseconds: {millis} }} }}");
            let w = caught(if of_the_task { &limit } else { "" });
            let stub = Stub::start(vec![Reply::Hold]);
            let (log, exec) = (EventLog::open_in_memory().unwrap(), FakeExecutor::new());
            let engine = if of_the_task {
                engine(&log, &exec, stub.port())
            } else {
                LocalEngine::new(log.clone(), exec.clone())
                    .with_http(routes(stub.port()), Duration::from_millis(millis))
            };
            engine.run("r", &w, json!({})).await.unwrap();
            let requests = stub.finish();
            let all = events(&log, "r");
            let failure = all.iter().find(|e| e.kind == EventKind::StepFailed);
            let failure = &failure.unwrap().payload;
            let message = failure["message"].as_str().unwrap();
            if message.contains("while connecting") {
                millis *= 2;
                continue;
            }
            assert!(message.contains("waiting for the response"), "{message}");
            assert_eq!(requests.len(), 1);
            assert_eq!(failure["kind"], "timed_out");
            let prompt = prompt_of(&exec, "fix");
            assert_eq!(prompt, format!("{ERRORS}/timeout null"));
            break;
        }
    }
}

#[tokio::test]
async fn a_step_inside_for_and_do_runs() {
    let with = "method: get, endpoint: 'forge:/pulls/{number}'";
    let inner = call(10, with, "metadata: { path: { number: '${ $round }' } }");
    let group = do_at(6, "group", &inner, "");
    let w = workflow(&[for_in(2, "rounds", ROUNDS, "", &[group])]);
    let replies = vec![response(200, "", b"one"), response(200, "", b"two")];
    let ran = go(&w, items(&json!([1, 2])), replies).await;
    output(&ran);
    for (request, n) in ran.requests.iter().zip([1, 2]) {
        let line = format!("GET /repos/acme/allowed/pulls/{n} HTTP/1.1");
        assert!(request.starts_with(&line), "{request}");
        let path = format!("/do/0/rounds/for/{}/do/0/group/do/0/a", n - 1);
        assert_eq!(count(&ran.log, EventKind::StepCompleted, &path), 1);
    }
    assert_eq!(ran.requests.len(), 2);
}

#[tokio::test]
async fn a_call_that_is_not_allowed_is_refused_before_anything_is_logged() {
    let no_route = refused(&get("", ""), json!({})).await;
    assert!(
        matches!(no_route, EngineError::HttpRefused(_)),
        "{no_route:?}"
    );
    assert!(no_route.to_string().starts_with("/do/0/a: "), "{no_route}");

    let unlisted = call(2, "method: get, endpoint: 'forge:/issues'", "");
    let w = workflow(&[agent("first"), unlisted]);
    let stub = Stub::start(vec![]);
    let (log, exec) = (EventLog::open_in_memory().unwrap(), FakeExecutor::new());
    let error = engine(&log, &exec, stub.port())
        .run("r", &w, json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::HttpRefused(_)), "{error:?}");
    assert_eq!(
        error.to_string(),
        "/do/1/a: `GET /issues` is not a listed operation of endpoint `forge`"
    );
    assert_eq!((events(&log, "r").len(), exec.calls().len()), (0, 0));
    assert_eq!(stub.finish().len(), 0);
}

#[tokio::test]
async fn the_run_status_shows_the_message_of_a_failed_http_step() {
    let ran = go(&get("", ""), json!({}), vec![response(404, "", b"gone")]).await;
    let status = status(&ran.log);
    let message = "the call was answered with status 404: gone";
    assert_eq!(status.steps[0].step_path, A);
    assert_eq!(status.steps[0].error.as_deref(), Some(message));
    assert_eq!(status.error.unwrap().message, message);
}
