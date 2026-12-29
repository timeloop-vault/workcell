//! The named endpoints a workflow uses, and the trust classes its log records for them
//! (docs/adr/0041-ci-over-http.md). `forge` has no class and is left out everywhere.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::config::{EndpointTrust, FORGE};

/// The classes recorded per endpoint name, each in the order it was first recorded.
pub(crate) type EndpointClasses = BTreeMap<String, Vec<EndpointTrust>>;

/// The named endpoints of a workflow in its stored form. Malformed parts are passed over.
pub(crate) fn used_endpoints(workflow: &Value) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    walk(&workflow["tasks"], &mut names);
    names
}

/// The walk follows the task kinds only: a `set` task holds any JSON, so a search for a key
/// would not do.
fn walk<'a>(tasks: &'a Value, names: &mut BTreeSet<&'a str>) {
    for task in tasks.as_array().into_iter().flatten() {
        let kind = &task["kind"];
        walk(&kind["Do"], names);
        walk(&kind["Fork"], names);
        walk(&kind["For"]["tasks"], names);
        walk(&kind["Try"]["tasks"], names);
        walk(&kind["Try"]["catch"]["tasks"], names);
        let endpoint = kind["Http"]["endpoint"].as_str();
        names.extend(endpoint.filter(|name| *name != FORGE));
    }
}

fn class(value: &Value) -> Option<EndpointTrust> {
    // serde would also accept `{"none": null}`.
    value
        .is_string()
        .then(|| EndpointTrust::deserialize(value).ok())
        .flatten()
}

/// The classes of `run_started`. An entry that does not read is left out.
pub(crate) fn lenient_classes<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, EndpointTrust>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let entries = value.as_object().into_iter().flatten();
    Ok(entries
        .filter_map(|(name, value)| Some((name.clone(), class(value)?)))
        .collect())
}

fn add(recorded: &mut Vec<EndpointTrust>, trust: EndpointTrust) {
    if !recorded.contains(&trust) {
        recorded.push(trust);
    }
}

/// List every endpoint of the stored workflow, with the class `run_started` has for it.
pub(crate) fn record_run(
    classes: &mut EndpointClasses,
    workflow: &Value,
    at_start: &BTreeMap<String, EndpointTrust>,
) {
    for name in used_endpoints(workflow) {
        let recorded = classes.entry(name.to_owned()).or_default();
        if let Some(trust) = at_start.get(name) {
            add(recorded, *trust);
        }
    }
}

/// Add the class of a `step_started` payload, when it has one.
pub(crate) fn record_step(classes: &mut EndpointClasses, payload: &Value) {
    let recorded = payload
        .get("endpoint")
        .and_then(Value::as_str)
        .and_then(|name| classes.get_mut(name));
    if let (Some(recorded), Some(trust)) = (recorded, payload.get("trust").and_then(class)) {
        add(recorded, trust);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use workcell_workflow::parse_workflow;

    use super::*;
    use crate::event_log::{Event, EventKind};
    use crate::events::fold;

    #[test]
    fn endpoints_in_every_nested_task_list_are_found() {
        let call =
            |name: &str| format!("call: http, with: {{ method: get, endpoint: '{name}:/x' }}");
        let yaml = format!(
            "document: {{ dsl: 1.0.0, namespace: example, name: t, version: 0.1.0 }}
do:
  - a: {{ do: [ {{ b: {{ {in_do} }} }} ] }}
  - c: {{ fork: {{ branches: [ {{ d: {{ {in_fork} }} }} ] }} }}
  - e: {{ for: {{ each: n, in: '${{ [1] }}' }}, do: [ {{ f: {{ {in_for} }} }} ] }}
  - g:
      try: [ {{ h: {{ {in_try} }} }} ]
      catch: {{ do: [ {{ i: {{ {in_catch} }} }} ] }}
  - j: {{ {forge} }}
",
            in_do = call("in-do"),
            in_fork = call("in-fork"),
            in_for = call("in-for"),
            in_try = call("in-try"),
            in_catch = call("in-catch"),
            forge = call(FORGE),
        );
        let stored = serde_json::to_value(parse_workflow(&yaml).unwrap()).unwrap();
        assert_eq!(
            used_endpoints(&stored).into_iter().collect::<Vec<_>>(),
            ["in-catch", "in-do", "in-for", "in-fork", "in-try"]
        );
    }

    #[test]
    fn a_set_value_that_looks_like_an_http_task_is_not_one() {
        let yaml = "document: { dsl: 1.0.0, namespace: example, name: t, version: 0.1.0 }
do:
  - a:
      set:
        kind: { Http: { endpoint: fake } }
        tasks: [ { kind: { Http: { endpoint: fake } } } ]
";
        let stored = serde_json::to_value(parse_workflow(yaml).unwrap()).unwrap();
        assert_eq!(used_endpoints(&stored), BTreeSet::new(), "{stored}");
    }

    #[test]
    fn a_class_that_does_not_read_is_ignored_by_the_fold() {
        let event = |kind, step: Option<&str>, payload| Event {
            seq: 0,
            run_id: "r".to_owned(),
            step_path: step.map(str::to_owned),
            attempt: step.map(|_| 1),
            kind,
            payload,
            at: String::new(),
        };
        let task = |name| json!({"kind": {"Http": {"endpoint": name}}});
        let workflow = json!({"tasks": [task("a"), task("b"), task("c")]});
        let mut log = vec![event(
            EventKind::RunStarted,
            None,
            json!({
                "workflow": workflow,
                "input": {},
                "endpoints": {"a": "personal", "b": {"none": null}, "c": "none", "d": "none"},
            }),
        )];
        for trust in [
            json!("personal"),
            json!({"none": null}),
            json!(1),
            json!(null),
        ] {
            let payload = json!({"endpoint": "a", "trust": trust});
            log.push(event(EventKind::StepStarted, Some("/do/0/a"), payload));
        }
        let classes = fold(&log).unwrap().endpoints;
        let expected: EndpointClasses = [
            ("a".to_owned(), vec![]),
            ("b".to_owned(), vec![]),
            ("c".to_owned(), vec![EndpointTrust::None]),
        ]
        .into();
        assert_eq!(classes, expected);

        log[0].payload["endpoints"] = json!("not a map");
        assert_eq!(fold(&log).unwrap().endpoints["c"], []);
    }

    #[test]
    fn the_classes_of_a_rerun_are_added_after_the_first_ones_once() {
        let event = |kind, payload| Event {
            seq: 0,
            run_id: "r".to_owned(),
            step_path: None,
            attempt: None,
            kind,
            payload,
            at: String::new(),
        };
        let task = |name| json!({"kind": {"Http": {"endpoint": name}}});
        let started = json!({
            "workflow": {"tasks": [task("a"), task("b")]},
            "input": {},
            "endpoints": {"a": "dedicated"},
        });
        let rerun = |a| json!({"endpoints": {"a": a, "b": "none", "unused": "none"}});
        let log = [
            event(EventKind::RunStarted, started),
            event(EventKind::RunRerun, rerun("disposable")),
            event(EventKind::RunRerun, rerun("dedicated")),
        ];
        let expected: EndpointClasses = [
            (
                "a".to_owned(),
                vec![EndpointTrust::Dedicated, EndpointTrust::Disposable],
            ),
            ("b".to_owned(), vec![EndpointTrust::None]),
        ]
        .into();
        assert_eq!(fold(&log).unwrap().endpoints, expected);
    }
}
