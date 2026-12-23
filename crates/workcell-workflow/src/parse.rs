//! YAML text to the typed model, with strict validation.
//!
//! The YAML is read into a `serde_json::Value` and then walked by hand. Nothing relies on serde
//! ignoring unknown fields: every key is checked, and anything not accepted is an error that names
//! its path.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use crate::diagnostic::{Fault, Place};
use crate::error::WorkflowError;
use crate::expr::{self, Classified, Site};
use crate::model::{
    AgentSession, Catch, Document, Duration, DurationParts, FlowDirective, ForTask, Listen,
    NonZeroExit, PermissionAction, PermissionKind, ResultFormat, Retry, RunShell, SandboxProfile,
    SemVer, SwitchCase, Task, TaskKind, TryTask, Workflow,
};
use crate::source::{NodePath, Part, Segment};

type Obj = Map<String, Value>;
type Refused = Fault<WorkflowError>;
type Res<T> = Result<T, Refused>;

/// Variables the engine defines; a loop variable may not reuse one of these names.
const BUILTIN_VARS: &[&str] = &["context", "input", "output", "task", "workflow", "error"];
/// The error variable inside `catch.do`, with its `$`.
const ERROR_VAR: &str = "$error";
/// Fields every task may carry.
const COMMON_TASK_KEYS: &[&str] = &["then", "if", "input", "output", "export"];
/// Serverless Workflow task fields that Workcell leaves out, except on a `run` task.
const EXCLUDED_TASK_KEYS: &[&str] = &["timeout", "metadata"];
/// Serverless Workflow task kinds that Workcell leaves out.
const EXCLUDED_TASK_KINDS: &[&str] = &["emit", "raise"];
/// Keys that define the kind of an accepted task.
const TASK_KIND_KEYS: &[&str] = &[
    "call", "do", "fork", "for", "switch", "set", "listen", "wait", "try", "run",
];

/// Parse and validate a workflow document.
///
/// Anything outside the Workcell subset of Serverless Workflow, and anything unknown, is an error
/// that carries a path into the document. Nothing is ignored.
///
/// # Errors
///
/// Returns a [`WorkflowError`] when the text is not valid YAML, or is not a valid Workcell
/// workflow.
pub fn parse_workflow(yaml: &str) -> Result<Workflow, WorkflowError> {
    parse_located(yaml).map_err(|fault| fault.error)
}

/// [`parse_workflow`], with the place an error points at.
pub(crate) fn parse_located(yaml: &str) -> Res<Workflow> {
    let value: Value = serde_saphyr::from_str_with_options(yaml, yaml_options())
        .map_err(|err| fault(&NodePath::new(), Part::Value, yaml_error(&err)))?;
    build_workflow(&value)
}

/// How serde-saphyr reads a workflow.
pub(crate) fn yaml_options() -> serde_saphyr::Options {
    let mut options = serde_saphyr::Options::default();
    // YAML 1.2 behaviour: only true/false are booleans, so an unquoted `no` or `on` stays a string.
    options.strict_booleans = true;
    // A repeated mapping key is an error, never "last one wins".
    options.duplicate_keys = serde_saphyr::options::DuplicateKeyPolicy::Error;
    options
}

fn yaml_error(err: &serde_saphyr::Error) -> WorkflowError {
    let location = err.location();
    WorkflowError::Yaml {
        message: err.without_snippet().to_string(),
        line: location.map(|l| l.line()),
        column: location.map(|l| l.column()),
    }
}

// ---- helpers ----

fn join(path: &NodePath, key: &str) -> NodePath {
    let mut joined = path.clone();
    joined.push(Segment::Key(key.to_owned()));
    joined
}

fn join_index(path: &NodePath, index: usize) -> NodePath {
    let mut joined = path.clone();
    joined.push(Segment::Index(index));
    joined
}

fn fault(at: &NodePath, part: Part, error: WorkflowError) -> Refused {
    Fault {
        error,
        place: Box::new(Place {
            at: at.clone(),
            part,
        }),
    }
}

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a mapping",
    }
}

fn wrong_type(path: &NodePath, expected: &str, found: &Value) -> Refused {
    let error = WorkflowError::WrongType {
        path: path.to_string(),
        expected: expected.to_owned(),
        found: describe(found).to_owned(),
    };
    fault(path, Part::Value, error)
}

/// Points at the value at `path`.
fn invalid(path: &NodePath, reason: impl Into<String>) -> Refused {
    let error = WorkflowError::InvalidValue {
        path: path.to_string(),
        reason: reason.into(),
    };
    fault(path, Part::Value, error)
}

/// Points at the key at `path`.
fn outside(path: &NodePath, construct: impl Into<String>) -> Refused {
    let error = WorkflowError::OutsideSubset {
        path: path.to_string(),
        construct: construct.into(),
    };
    fault(path, Part::Key, error)
}

/// The second use of a task or case name; points at its key.
fn duplicate(path: &NodePath, name: &str) -> Refused {
    let error = WorkflowError::DuplicateName {
        path: path.to_string(),
        name: name.to_owned(),
    };
    fault(path, Part::Key, error)
}

fn as_object<'a>(value: &'a Value, path: &NodePath) -> Res<&'a Obj> {
    value
        .as_object()
        .ok_or_else(|| wrong_type(path, "a mapping", value))
}

fn as_array<'a>(value: &'a Value, path: &NodePath) -> Res<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| wrong_type(path, "a list", value))
}

/// A non-empty string.
fn as_string(value: &Value, path: &NodePath) -> Res<String> {
    match value {
        Value::String(s) if s.is_empty() => Err(invalid(path, "must not be empty")),
        Value::String(s) => Ok(s.clone()),
        other => Err(wrong_type(path, "a string", other)),
    }
}

fn as_u64(value: &Value, path: &NodePath) -> Res<u64> {
    match value {
        Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| invalid(path, "must be a non-negative whole number")),
        other => Err(wrong_type(path, "a whole number", other)),
    }
}

fn required<'a>(obj: &'a Obj, path: &NodePath, field: &str) -> Res<&'a Value> {
    obj.get(field).ok_or_else(|| {
        let error = WorkflowError::MissingField {
            path: path.to_string(),
            field: field.to_owned(),
        };
        // The key that holds the incomplete mapping.
        fault(path, Part::Key, error)
    })
}

fn required_string(obj: &Obj, path: &NodePath, field: &str) -> Res<String> {
    as_string(required(obj, path, field)?, &join(path, field))
}

fn optional_string(obj: &Obj, path: &NodePath, field: &str) -> Res<Option<String>> {
    obj.get(field)
        .map(|v| as_string(v, &join(path, field)))
        .transpose()
}

/// Reject every key that is not in `allowed`. Keys in `excluded` are known Serverless Workflow
/// constructs left out of the subset; every other key is unknown.
fn check_keys(obj: &Obj, path: &NodePath, allowed: &[&str], excluded: &[&str]) -> Res<()> {
    for key in obj.keys() {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        let key_path = join(path, key);
        if excluded.contains(&key.as_str()) {
            return Err(outside(&key_path, format!("`{key}`")));
        }
        let error = WorkflowError::UnknownField {
            path: key_path.to_string(),
            field: key.clone(),
        };
        return Err(fault(&key_path, Part::Key, error));
    }
    Ok(())
}

// ---- document ----

fn build_workflow(root: &Value) -> Res<Workflow> {
    let top = NodePath::new();
    let obj = as_object(root, &top)?;
    check_keys(
        obj,
        &top,
        &["document", "do", "input", "output"],
        &["use", "schedule", "timeout"],
    )?;
    let document = build_document(required(obj, &top, "document")?)?;
    let tasks = build_task_list(required(obj, &top, "do")?, &join(&top, "do"), &[])?;
    let input_from = build_data_flow(
        obj,
        &top,
        "workflow",
        "input",
        "from",
        Site::WorkflowInput,
        &[],
    )?;
    let output_as = build_data_flow(
        obj,
        &top,
        "workflow",
        "output",
        "as",
        Site::WorkflowOutput,
        &[],
    )?;
    Ok(Workflow {
        document,
        tasks,
        input_from,
        output_as,
    })
}

fn build_document(value: &Value) -> Res<Document> {
    let path = &join(&NodePath::new(), "document");
    let obj = as_object(value, path)?;
    check_keys(
        obj,
        path,
        &["dsl", "namespace", "name", "version", "title", "summary"],
        &["metadata", "tags", "labels", "annotations"],
    )?;
    let dsl = required_string(obj, path, "dsl")?;
    if !is_dsl_1x(&dsl) {
        return Err(invalid(
            &join(path, "dsl"),
            format!("unsupported DSL version `{dsl}`; Workcell accepts 1.x versions such as 1.0.0"),
        ));
    }
    Ok(Document {
        dsl,
        namespace: required_string(obj, path, "namespace")?,
        name: required_string(obj, path, "name")?,
        version: required_string(obj, path, "version")?,
        title: optional_string(obj, path, "title")?,
        summary: optional_string(obj, path, "summary")?,
    })
}

/// `1.y.z`, optionally with a `-prerelease` or `+build` suffix.
fn is_dsl_1x(dsl: &str) -> bool {
    let (rest, build) = match dsl.split_once('+') {
        Some((rest, build)) => (rest, Some(build)),
        None => (dsl, None),
    };
    let (core, prerelease) = match rest.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (rest, None),
    };
    let suffix_ok = |s: &str| {
        s.split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    };
    matches!(parse_semver(core), Some(v) if v.major == 1)
        && prerelease.is_none_or(suffix_ok)
        && build.is_none_or(suffix_ok)
}

fn parse_semver(text: &str) -> Option<SemVer> {
    let mut parts = text.split('.');
    let mut next = || {
        let p = parts.next()?;
        if p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || (p.len() > 1 && p.starts_with('0'))
        {
            return None;
        }
        p.parse::<u64>().ok()
    };
    let version = SemVer {
        major: next()?,
        minor: next()?,
        patch: next()?,
    };
    parts.next().is_none().then_some(version)
}

// ---- data flow and expressions ----

fn bad_expression(path: &NodePath, owner: &str, field: &str, source: expr::ExprError) -> Refused {
    let error = WorkflowError::BadExpression {
        path: path.to_string(),
        owner: owner.to_owned(),
        field: field.to_owned(),
        source: Box::new(source),
    };
    fault(path, Part::Value, error)
}

/// [`expr::check_value`] on the value at `path`. The error text names `path`; the fault points at
/// the string that is wrong.
fn check_expressions(
    value: &Value,
    vars: &[&str],
    path: &NodePath,
    owner: &str,
    field: &str,
) -> Res<()> {
    expr::check_value_located(value, vars).map_err(|(inside, source)| {
        let mut refused = bad_expression(path, owner, field, source);
        for segment in inside {
            refused.place.at.push(segment);
        }
        refused
    })
}

/// A string that may be a literal or a whole-string expression. Expressions are compiled for
/// `site`; an embedded `${` is an error.
fn check_text(
    text: &str,
    path: &NodePath,
    owner: &str,
    field: &str,
    site: Site,
    extra: &[String],
) -> Res<()> {
    match expr::classify(text).map_err(|e| bad_expression(path, owner, field, e))? {
        Classified::Literal => Ok(()),
        Classified::Expression(source) => expr::check(source, &expr::scoped_vars(site, extra))
            .map_err(|e| bad_expression(path, owner, field, e)),
    }
}

/// A string that must be a literal: no `${` anywhere.
fn literal_string(obj: &Obj, path: &NodePath, field: &str) -> Res<String> {
    let text = required_string(obj, path, field)?;
    reject_expression(&text, &join(path, field))?;
    Ok(text)
}

fn reject_expression(text: &str, path: &NodePath) -> Res<()> {
    if text.contains("${") {
        return Err(invalid(
            path,
            "must be a literal; expressions are not supported here",
        ));
    }
    Ok(())
}

/// Read `<key>: { <inner>: <value> }` (`input.from`, `output.as`, `export.as`). The value is a
/// whole-string expression, or a mapping or list whose strings are expressions or literals. A
/// `schema` is outside the subset.
fn build_data_flow(
    obj: &Obj,
    path: &NodePath,
    owner: &str,
    key: &str,
    inner: &str,
    site: Site,
    extra: &[String],
) -> Res<Option<Value>> {
    let Some(wrapper) = obj.get(key) else {
        return Ok(None);
    };
    let wrapper_path = join(path, key);
    let wrapper = as_object(wrapper, &wrapper_path)?;
    check_keys(wrapper, &wrapper_path, &[inner], &["schema"])?;
    let value = required(wrapper, &wrapper_path, inner)?;
    let value_path = join(&wrapper_path, inner);
    let field = format!("{key}.{inner}");
    let vars = expr::scoped_vars(site, extra);
    match value {
        Value::String(text) => {
            match expr::classify(text).map_err(|e| bad_expression(&value_path, owner, &field, e))? {
                Classified::Literal => {
                    return Err(invalid(
                        &value_path,
                        format!(
                            "must be a `${{ ... }}` expression, a mapping or a list; a plain \
                             string would replace the data with that text (write `${{ \"{text}\" }}` \
                             to do that on purpose)"
                        ),
                    ));
                }
                Classified::Expression(source) => expr::check(source, &vars)
                    .map_err(|e| bad_expression(&value_path, owner, &field, e))?,
            }
        }
        Value::Object(_) | Value::Array(_) => {
            check_expressions(value, &vars, &value_path, owner, &field)?;
        }
        other => {
            return Err(wrong_type(
                &value_path,
                "a `${ ... }` expression, a mapping or a list",
                other,
            ));
        }
    }
    Ok(Some(value.clone()))
}

// ---- task lists ----

/// Build a task list and check that every `then` target names a task in the same list.
fn build_task_list(value: &Value, path: &NodePath, extra: &[String]) -> Res<Vec<Task>> {
    let items = as_array(value, path)?;
    if items.is_empty() {
        return Err(invalid(path, "task list must not be empty"));
    }
    let mut tasks = Vec::with_capacity(items.len());
    let mut names = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let item_path = join_index(path, index);
        let entry = as_object(item, &item_path)?;
        let mut keys = entry.iter();
        let (Some((name, body)), None) = (keys.next(), keys.next()) else {
            return Err(invalid(
                &item_path,
                "each task must be a mapping with exactly one key, the task name",
            ));
        };
        let task_path = join(&item_path, name);
        if name.is_empty() {
            let mut refused = invalid(&item_path, "task name must not be empty");
            *refused.place = Place {
                at: task_path,
                part: Part::Key,
            };
            return Err(refused);
        }
        if !names.insert(name.clone()) {
            return Err(duplicate(&task_path, name));
        }
        tasks.push(build_task(name, body, &task_path, extra)?);
    }
    check_targets(&tasks, path, &names)?;
    Ok(tasks)
}

fn check_targets(tasks: &[Task], list_path: &NodePath, names: &HashSet<String>) -> Res<()> {
    let check = |directive: &FlowDirective, path: NodePath| match directive {
        FlowDirective::Task(target) if !names.contains(target) => Err(invalid(
            &path,
            format!("`then` target `{target}` is not a task in the same task list"),
        )),
        _ => Ok(()),
    };
    for (index, task) in tasks.iter().enumerate() {
        let task_path = join(&join_index(list_path, index), &task.name);
        if let Some(then) = &task.then {
            check(then, join(&task_path, "then"))?;
        }
        if let TaskKind::Switch(cases) = &task.kind {
            for (i, case) in cases.iter().enumerate() {
                let case_path = join(&join_index(&join(&task_path, "switch"), i), &case.name);
                check(&case.then, join(&case_path, "then"))?;
            }
        }
    }
    Ok(())
}

fn build_flow_directive(value: &Value, path: &NodePath) -> Res<FlowDirective> {
    Ok(match as_string(value, path)?.as_str() {
        "continue" => FlowDirective::Continue,
        "exit" => FlowDirective::Exit,
        "end" => FlowDirective::End,
        target => FlowDirective::Task(target.to_owned()),
    })
}

fn build_task(name: &str, value: &Value, path: &NodePath, extra: &[String]) -> Res<Task> {
    let obj = as_object(value, path)?;
    // Walk keys in order so the first excluded construct is reported as such.
    for key in obj.keys() {
        if EXCLUDED_TASK_KINDS.contains(&key.as_str()) {
            return Err(outside(&join(path, key), format!("task kind `{key}`")));
        }
    }
    let kind_keys: Vec<&str> = TASK_KIND_KEYS
        .iter()
        .copied()
        .filter(|k| obj.contains_key(*k))
        .collect();
    // Indexing `obj[kind_key]` below is safe: the key was found with `contains_key`.
    // `for` and `try` take a sibling `do` / `catch`; `do` then belongs to them.
    let kind_key = match kind_keys.as_slice() {
        [] => {
            check_keys(obj, path, COMMON_TASK_KEYS, EXCLUDED_TASK_KEYS)?;
            return Err(invalid(
                path,
                "task has no kind; use one of call, do, fork, for, switch, set, listen, wait, try \
                 or run",
            ));
        }
        [one] => *one,
        ["do", "for"] => "for",
        _ => {
            return Err(invalid(
                path,
                format!(
                    "task mixes several kinds ({}); a task has exactly one",
                    kind_keys.join(", ")
                ),
            ));
        }
    };
    let kind = match kind_key {
        "call" => TaskKind::AgentSession(build_call(name, obj, path, extra)?),
        "do" => {
            check_task_keys(obj, path, &["do"], &[])?;
            TaskKind::Do(build_task_list(&obj["do"], &join(path, "do"), extra)?)
        }
        "fork" => build_fork(obj, path, extra)?,
        "for" => build_for(name, obj, path, extra)?,
        "switch" => build_switch(obj, path, extra)?,
        "set" => build_set(name, obj, path, extra)?,
        "listen" => build_listen(obj, path)?,
        "wait" => {
            check_task_keys(obj, path, &["wait"], &[])?;
            TaskKind::Wait(build_duration(&obj["wait"], &join(path, "wait"))?)
        }
        "try" => build_try(obj, path, extra)?,
        "run" => TaskKind::Run(build_run(name, obj, path, extra)?),
        other => return Err(invalid(path, format!("unsupported task kind `{other}`"))),
    };
    let then = obj
        .get("then")
        .map(|v| build_flow_directive(v, &join(path, "then")))
        .transpose()?;
    let condition = optional_string(obj, path, "if")?;
    if let Some(text) = &condition {
        expr::check_condition_in(text, Site::Condition, extra)
            .map_err(|e| bad_expression(&join(path, "if"), name, "if", e))?;
    }
    let input_from = build_data_flow(obj, path, name, "input", "from", Site::TaskInput, extra)?;
    let output_as = build_data_flow(obj, path, name, "output", "as", Site::TaskOutput, extra)?;
    let export_as = build_data_flow(obj, path, name, "export", "as", Site::TaskExport, extra)?;
    Ok(Task {
        name: name.to_owned(),
        condition,
        then,
        kind,
        input_from,
        output_as,
        export_as,
    })
}

/// Check the keys of a task: the common ones plus those of its kind.
fn check_task_keys(obj: &Obj, path: &NodePath, own: &[&str], own_excluded: &[&str]) -> Res<()> {
    let allowed: Vec<&str> = COMMON_TASK_KEYS.iter().chain(own).copied().collect();
    let excluded: Vec<&str> = EXCLUDED_TASK_KEYS
        .iter()
        .chain(own_excluded)
        .copied()
        .collect();
    check_keys(obj, path, &allowed, &excluded)
}

// ---- task kinds ----

fn build_call(name: &str, obj: &Obj, path: &NodePath, extra: &[String]) -> Res<AgentSession> {
    check_task_keys(obj, path, &["call", "with"], &[])?;
    let call_path = join(path, "call");
    let call = as_string(&obj["call"], &call_path)?;
    let function_version = parse_call_name(&call, &call_path)?;
    let with_path = join(path, "with");
    let with = as_object(required(obj, path, "with")?, &with_path)?;
    check_keys(
        with,
        &with_path,
        &["agent", "prompt", "cwd", "session", "permissions", "result"],
        &[],
    )?;
    let prompt = required_string(with, &with_path, "prompt")?;
    check_text(
        &prompt,
        &join(&with_path, "prompt"),
        name,
        "with.prompt",
        Site::TaskDefinition,
        extra,
    )?;
    let cwd = required_string(with, &with_path, "cwd")?;
    check_text(
        &cwd,
        &join(&with_path, "cwd"),
        name,
        "with.cwd",
        Site::TaskDefinition,
        extra,
    )?;
    let session = optional_string(with, &with_path, "session")?;
    if let Some(session) = &session {
        reject_expression(session, &join(&with_path, "session"))?;
    }
    let result = with
        .get("result")
        .map(|v| build_result(v, &join(&with_path, "result")))
        .transpose()?;
    let permissions = match with.get("permissions") {
        Some(v) => build_permissions(v, &join(&with_path, "permissions"))?,
        None => BTreeMap::new(),
    };
    Ok(AgentSession {
        function_version,
        agent: literal_string(with, &with_path, "agent")?,
        prompt,
        cwd,
        session,
        permissions,
        result,
    })
}

/// `run: shell`. Only a `run` task may carry `timeout` and `metadata`.
fn build_run(name: &str, obj: &Obj, path: &NodePath, extra: &[String]) -> Res<RunShell> {
    check_task_keys(obj, path, &["run", "timeout", "metadata"], &[])?;
    let run_path = join(path, "run");
    let run = as_object(&obj["run"], &run_path)?;
    check_keys(
        run,
        &run_path,
        &["shell"],
        &["container", "script", "workflow", "await", "return"],
    )?;
    let shell_path = join(&run_path, "shell");
    let shell = as_object(required(run, &run_path, "shell")?, &shell_path)?;
    check_keys(
        shell,
        &shell_path,
        &["command", "arguments", "environment"],
        &[],
    )?;
    let command = build_command(shell, &shell_path)?;
    let arguments = match shell.get("arguments") {
        Some(v) => build_arguments(v, &join(&shell_path, "arguments"), name, extra)?,
        None => Vec::new(),
    };
    let environment = match shell.get("environment") {
        Some(v) => build_environment(v, &join(&shell_path, "environment"), name, extra)?,
        None => BTreeMap::new(),
    };
    let timeout = obj
        .get("timeout")
        .map(|v| build_timeout(v, &join(path, "timeout")))
        .transpose()?;
    let (non_zero_exit, profile) = match obj.get("metadata") {
        Some(v) => build_run_metadata(v, &join(path, "metadata"))?,
        None => (NonZeroExit::default(), SandboxProfile::default()),
    };
    Ok(RunShell {
        command,
        arguments,
        environment,
        timeout,
        non_zero_exit,
        profile,
    })
}

/// The script is never evaluated. Shell `${VAR}` inside a longer script is plain text, but a
/// script that is one whole `${ ... }` expression is refused: it would read as if run values
/// could become script text.
fn build_command(shell: &Obj, path: &NodePath) -> Res<String> {
    let command = required_string(shell, path, "command")?;
    if matches!(expr::classify(&command), Ok(Classified::Expression(_))) {
        return Err(invalid(
            &join(path, "command"),
            "must be a literal script, not a `${ ... }` expression, because run values must never \
             become script text; pass them in `environment` or `arguments`",
        ));
    }
    Ok(command)
}

/// A string that may be empty, and is a literal or a whole-string expression of a task
/// definition.
fn shell_value(
    value: &Value,
    path: &NodePath,
    owner: &str,
    field: &str,
    extra: &[String],
) -> Res<String> {
    let Value::String(text) = value else {
        return Err(wrong_type(path, "a string", value));
    };
    check_text(text, path, owner, field, Site::TaskDefinition, extra)?;
    Ok(text.clone())
}

fn build_arguments(
    value: &Value,
    path: &NodePath,
    owner: &str,
    extra: &[String],
) -> Res<Vec<String>> {
    as_array(value, path)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let item_path = join_index(path, index);
            shell_value(item, &item_path, owner, "run.shell.arguments", extra)
        })
        .collect()
}

fn build_environment(
    value: &Value,
    path: &NodePath,
    owner: &str,
    extra: &[String],
) -> Res<BTreeMap<String, String>> {
    as_object(value, path)?
        .iter()
        .map(|(name, item)| {
            let item_path = join(path, name);
            if !is_identifier(name) {
                let mut refused = invalid(
                    &item_path,
                    format!(
                        "`{name}` is not an environment variable name (a letter or underscore, \
                         then letters, digits or underscores)"
                    ),
                );
                refused.place.part = Part::Key;
                return Err(refused);
            }
            let value = shell_value(item, &item_path, owner, "run.shell.environment", extra)?;
            Ok((name.clone(), value))
        })
        .collect()
}

/// `timeout: { after: <duration> }`, with the duration forms of `wait`.
fn build_timeout(value: &Value, path: &NodePath) -> Res<Duration> {
    let timeout = as_object(value, path)?;
    check_keys(timeout, path, &["after"], &[])?;
    build_duration(required(timeout, path, "after")?, &join(path, "after"))
}

/// The closed set of Workcell keys under `metadata` of a `run` task.
fn build_run_metadata(value: &Value, path: &NodePath) -> Res<(NonZeroExit, SandboxProfile)> {
    let metadata = as_object(value, path)?;
    check_keys(metadata, path, &["nonZeroExit", "profile"], &[])?;
    let non_zero_exit = match optional_string(metadata, path, "nonZeroExit")?.as_deref() {
        None | Some("fail") => NonZeroExit::Fail,
        Some("result") => NonZeroExit::Result,
        Some(other) => {
            return Err(invalid(
                &join(path, "nonZeroExit"),
                format!("unknown `nonZeroExit` value `{other}`; use fail or result"),
            ));
        }
    };
    let profile = match optional_string(metadata, path, "profile")?.as_deref() {
        None | Some("workspace") => SandboxProfile::Workspace,
        Some("forge-git") => SandboxProfile::ForgeGit,
        Some(other) => {
            return Err(invalid(
                &join(path, "profile"),
                format!("unknown `profile` value `{other}`; use workspace or forge-git"),
            ));
        }
    };
    Ok((non_zero_exit, profile))
}

fn build_result(value: &Value, path: &NodePath) -> Res<ResultFormat> {
    match as_string(value, path)?.as_str() {
        "json" => Ok(ResultFormat::Json),
        other => Err(invalid(
            path,
            format!("unknown result format `{other}`; only `json` is supported"),
        )),
    }
}

/// Accept only `agent-session:<major>.<minor>.<patch>@default`.
fn parse_call_name(call: &str, path: &NodePath) -> Res<SemVer> {
    let (function, rest) = match call.split_once(':') {
        Some((f, r)) => (f, Some(r)),
        None => (call, None),
    };
    if function != "agent-session" {
        let mut refused = outside(path, format!("call `{call}`"));
        refused.place.part = Part::Value;
        return Err(refused);
    }
    let expected = "expected `agent-session:<major>.<minor>.<patch>@default`";
    let Some((version, catalog)) = rest.and_then(|r| r.split_once('@')) else {
        return Err(invalid(path, format!("bad call name `{call}`; {expected}")));
    };
    if catalog != "default" {
        return Err(invalid(
            path,
            format!("unknown catalog `{catalog}`; {expected}"),
        ));
    }
    parse_semver(version).ok_or_else(|| {
        invalid(
            path,
            format!("bad function version `{version}`; {expected}"),
        )
    })
}

fn build_permissions(
    value: &Value,
    path: &NodePath,
) -> Res<BTreeMap<PermissionKind, PermissionAction>> {
    let obj = as_object(value, path)?;
    let mut map = BTreeMap::new();
    for (key, action) in obj {
        let key_path = join(path, key);
        let kind = match key.as_str() {
            "read" => PermissionKind::Read,
            "search" => PermissionKind::Search,
            "edit" => PermissionKind::Edit,
            "delete" => PermissionKind::Delete,
            "move" => PermissionKind::Move,
            "execute" => PermissionKind::Execute,
            "fetch" => PermissionKind::Fetch,
            "think" => PermissionKind::Think,
            "other" => PermissionKind::Other,
            _ => {
                let mut refused = invalid(
                    &key_path,
                    format!(
                        "unknown tool-call kind `{key}`; known kinds are read, search, edit, \
                         delete, move, execute, fetch, think, other"
                    ),
                );
                refused.place.part = Part::Key;
                return Err(refused);
            }
        };
        let action = match as_string(action, &key_path)?.as_str() {
            "allow" => PermissionAction::Allow,
            "ask" => PermissionAction::Ask,
            "deny" => PermissionAction::Deny,
            other => {
                return Err(invalid(
                    &key_path,
                    format!("unknown action `{other}`; use allow, ask or deny"),
                ));
            }
        };
        map.insert(kind, action);
    }
    Ok(map)
}

fn build_fork(obj: &Obj, path: &NodePath, extra: &[String]) -> Res<TaskKind> {
    check_task_keys(obj, path, &["fork"], &[])?;
    let fork_path = join(path, "fork");
    let fork = as_object(&obj["fork"], &fork_path)?;
    check_keys(fork, &fork_path, &["branches"], &["compete"])?;
    let branches = required(fork, &fork_path, "branches")?;
    Ok(TaskKind::Fork(build_task_list(
        branches,
        &join(&fork_path, "branches"),
        extra,
    )?))
}

fn build_for(name: &str, obj: &Obj, path: &NodePath, extra: &[String]) -> Res<TaskKind> {
    check_task_keys(obj, path, &["for", "do", "while"], &[])?;
    let for_path = join(path, "for");
    let spec = as_object(&obj["for"], &for_path)?;
    check_keys(spec, &for_path, &["each", "in", "at"], &[])?;
    let each = required_string(spec, &for_path, "each")?;
    let in_ = required_string(spec, &for_path, "in")?;
    let at = optional_string(spec, &for_path, "at")?;
    let mut for_task = ForTask {
        each,
        in_,
        at,
        while_: optional_string(obj, path, "while")?,
        tasks: Vec::new(),
    };
    check_loop_names(&for_task, name, &for_path)?;
    // `for.in` is read once at loop entry, so only the outer loop variables are in scope.
    expr::check_condition_in(&for_task.in_, Site::TaskInput, extra)
        .map_err(|e| bad_expression(&join(&for_path, "in"), name, "for.in", e))?;
    // The loop variables are visible in `while` and in the body, at any depth. An inner loop
    // may reuse a name: the later binding wins when the variables are bound.
    let inner: Vec<String> = extra
        .iter()
        .cloned()
        .chain([
            format!("${}", for_task.each),
            format!("${}", for_task.at_name()),
        ])
        .collect();
    if let Some(text) = &for_task.while_ {
        expr::check_condition_in(text, Site::LoopWhile, &inner)
            .map_err(|e| bad_expression(&join(path, "while"), name, "while", e))?;
    }
    let body = required(obj, path, "do")?;
    for_task.tasks = build_task_list(body, &join(path, "do"), &inner)?;
    Ok(TaskKind::For(for_task))
}

/// A letter or underscore, then letters, digits or underscores (ASCII).
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Refuse a loop variable that hides a built-in variable, or two loop variables with one name.
fn check_loop_names(for_task: &ForTask, task: &str, for_path: &NodePath) -> Res<()> {
    let refuse = |field: &str, name: &str, reason: &str| {
        let path = join(for_path, field);
        let error = WorkflowError::LoopVariable {
            path: path.to_string(),
            task: task.to_owned(),
            name: name.to_owned(),
            reason: reason.to_owned(),
        };
        // Without `at`, the clash is that `each` is the default index name.
        let written = if field == "at" && for_task.at.is_none() {
            join(for_path, "each")
        } else {
            path
        };
        fault(&written, Part::Value, error)
    };
    for (field, name) in [("each", for_task.each.as_str()), ("at", for_task.at_name())] {
        if !is_identifier(name) {
            return Err(refuse(
                field,
                name,
                "is not a plain identifier (a letter or underscore, then letters, digits or underscores)",
            ));
        }
        if BUILTIN_VARS.contains(&name) {
            return Err(refuse(field, name, "is a built-in variable name"));
        }
    }
    if for_task.each == for_task.at_name() {
        return Err(refuse("at", for_task.at_name(), "is also the `each` name"));
    }
    Ok(())
}

fn build_switch(obj: &Obj, path: &NodePath, extra: &[String]) -> Res<TaskKind> {
    check_task_keys(obj, path, &["switch"], &[])?;
    let switch_path = join(path, "switch");
    let items = as_array(&obj["switch"], &switch_path)?;
    if items.is_empty() {
        return Err(invalid(&switch_path, "switch must have at least one case"));
    }
    let mut names = HashSet::new();
    let mut has_default = false;
    let mut cases = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item_path = join_index(&switch_path, index);
        let entry = as_object(item, &item_path)?;
        let mut keys = entry.iter();
        let (Some((name, body)), None) = (keys.next(), keys.next()) else {
            return Err(invalid(
                &item_path,
                "each switch case must be a mapping with exactly one key, the case name",
            ));
        };
        let case_path = join(&item_path, name);
        if !names.insert(name.clone()) {
            return Err(duplicate(&case_path, name));
        }
        let case = as_object(body, &case_path)?;
        check_keys(case, &case_path, &["when", "then"], &[])?;
        let when = optional_string(case, &case_path, "when")?;
        match &when {
            Some(text) => expr::check_condition_in(text, Site::Condition, extra)
                .map_err(|e| bad_expression(&join(&case_path, "when"), name, "when", e))?,
            None if has_default => {
                return Err(invalid(
                    &case_path,
                    "at most one switch case may omit `when` (the default case)",
                ));
            }
            None => has_default = true,
        }
        cases.push(SwitchCase {
            name: name.clone(),
            when,
            then: build_flow_directive(
                required(case, &case_path, "then")?,
                &join(&case_path, "then"),
            )?,
        });
    }
    Ok(TaskKind::Switch(cases))
}

/// `set`: a mapping, or one whole-string `${ }` expression. Strings inside a mapping are
/// literals or whole-string expressions. Checked with the variables of a task definition.
fn build_set(name: &str, obj: &Obj, path: &NodePath, extra: &[String]) -> Res<TaskKind> {
    check_task_keys(obj, path, &["set"], &[])?;
    let set_path = join(path, "set");
    let value = &obj["set"];
    let vars = expr::scoped_vars(Site::TaskDefinition, extra);
    match value {
        Value::Object(_) => check_expressions(value, &vars, &set_path, name, "set")?,
        Value::String(text) => {
            match expr::classify(text).map_err(|e| bad_expression(&set_path, name, "set", e))? {
                Classified::Expression(source) => expr::check(source, &vars)
                    .map_err(|e| bad_expression(&set_path, name, "set", e))?,
                Classified::Literal => {
                    return Err(invalid(
                        &set_path,
                        "must be a mapping or a `${ ... }` expression",
                    ));
                }
            }
        }
        other => {
            return Err(wrong_type(
                &set_path,
                "a mapping or a `${ ... }` expression",
                other,
            ));
        }
    }
    Ok(TaskKind::Set(value.clone()))
}

fn build_listen(obj: &Obj, path: &NodePath) -> Res<TaskKind> {
    check_task_keys(obj, path, &["listen"], &[])?;
    let listen_path = join(path, "listen");
    let listen = as_object(&obj["listen"], &listen_path)?;
    check_keys(listen, &listen_path, &["to"], &["read", "foreach"])?;
    let to_path = join(&listen_path, "to");
    let to = as_object(required(listen, &listen_path, "to")?, &to_path)?;
    check_keys(to, &to_path, &["one"], &["any", "all", "until"])?;
    let one_path = join(&to_path, "one");
    let one = as_object(required(to, &to_path, "one")?, &one_path)?;
    check_keys(one, &one_path, &["with"], &[])?;
    let with_path = join(&one_path, "with");
    let with = as_object(required(one, &one_path, "with")?, &with_path)?;
    check_keys(with, &with_path, &["type"], &[])?;
    Ok(TaskKind::Listen(Listen {
        event_type: required_string(with, &with_path, "type")?,
    }))
}

/// Check `P[nY][nM][nW][nD][T[nH][nM][n[.n]S]]` by hand. Returns what is wrong, or `None`.
pub(crate) fn iso8601_duration_problem(text: &str) -> Option<&'static str> {
    let Some(rest) = text.strip_prefix('P') else {
        return Some("it must start with `P`");
    };
    let (date, time) = match rest.split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (rest, None),
    };
    if date.is_empty() && time.is_none() {
        return Some("it has no components");
    }
    if let Err(problem) = check_duration_part(date, b"YMWD", false) {
        return Some(problem);
    }
    if let Some(time) = time {
        if time.is_empty() {
            return Some("`T` must be followed by at least one of H, M, S");
        }
        if let Err(problem) = check_duration_part(time, b"HMS", true) {
            return Some(problem);
        }
    }
    None
}

/// Check a run of `<digits><designator>` components. Designators must appear in the order of
/// `allowed`, each at most once. Only the last designator of a time part (`S`) may carry a
/// fraction, when `fraction_on_seconds` is set.
fn check_duration_part(
    part: &str,
    allowed: &[u8],
    fraction_on_seconds: bool,
) -> Result<(), &'static str> {
    let mut next_allowed = 0;
    let mut number_start = 0;
    for (index, byte) in part.bytes().enumerate() {
        if byte.is_ascii_digit() || byte == b'.' {
            continue;
        }
        let Some(offset) = allowed[next_allowed..].iter().position(|d| *d == byte) else {
            return Err(if allowed.contains(&byte) {
                "components are repeated or out of order"
            } else {
                "unexpected character, or a unit in the wrong part"
            });
        };
        let number = &part[number_start..index];
        let digits_only = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        let valid_fraction = fraction_on_seconds
            && byte == b'S'
            && number.split_once('.').is_some_and(|(whole, frac)| {
                !whole.is_empty()
                    && !frac.is_empty()
                    && whole
                        .bytes()
                        .chain(frac.bytes())
                        .all(|b| b.is_ascii_digit())
            });
        if !digits_only && !valid_fraction {
            return Err("each component must be digits followed by its unit");
        }
        next_allowed += offset + 1;
        number_start = index + 1;
    }
    if number_start != part.len() {
        return Err("a number is missing its unit");
    }
    Ok(())
}

fn build_duration(value: &Value, path: &NodePath) -> Res<Duration> {
    match value {
        Value::String(text) => match iso8601_duration_problem(text) {
            None => Ok(Duration::Iso8601(text.clone())),
            Some(problem) => Err(invalid(
                path,
                format!("`{text}` is not an ISO 8601 duration: {problem}"),
            )),
        },
        Value::Object(parts) => {
            check_keys(
                parts,
                path,
                &["days", "hours", "minutes", "seconds", "milliseconds"],
                &[],
            )?;
            if parts.is_empty() {
                return Err(invalid(
                    path,
                    "duration must set at least one of days, hours, minutes, seconds, milliseconds",
                ));
            }
            let get = |field: &str| {
                parts
                    .get(field)
                    .map(|v| as_u64(v, &join(path, field)))
                    .transpose()
            };
            Ok(Duration::Parts(DurationParts {
                days: get("days")?,
                hours: get("hours")?,
                minutes: get("minutes")?,
                seconds: get("seconds")?,
                milliseconds: get("milliseconds")?,
            }))
        }
        other => Err(wrong_type(
            path,
            "an ISO 8601 duration string or a mapping of duration parts",
            other,
        )),
    }
}

fn build_try(obj: &Obj, path: &NodePath, extra: &[String]) -> Res<TaskKind> {
    check_task_keys(obj, path, &["try", "catch"], &[])?;
    let tasks = build_task_list(&obj["try"], &join(path, "try"), extra)?;
    let catch_path = join(path, "catch");
    let catch = as_object(required(obj, path, "catch")?, &catch_path)?;
    check_keys(
        catch,
        &catch_path,
        &["retry", "do"],
        &["errors", "as", "when", "exceptWhen"],
    )?;
    let retry = catch
        .get("retry")
        .map(|v| build_retry(v, &join(&catch_path, "retry")))
        .transpose()?;
    // `$error` exists inside the handler, at any depth.
    let handler_vars: Vec<String> = extra
        .iter()
        .cloned()
        .chain(std::iter::once(ERROR_VAR.to_owned()))
        .collect();
    let handler = catch
        .get("do")
        .map(|v| build_task_list(v, &join(&catch_path, "do"), &handler_vars))
        .transpose()?;
    if retry.is_none() && handler.is_none() {
        return Err(invalid(
            &catch_path,
            "catch must have `retry`, `do`, or both",
        ));
    }
    Ok(TaskKind::Try(TryTask {
        tasks,
        catch: Catch {
            retry,
            tasks: handler,
        },
    }))
}

fn build_retry(value: &Value, path: &NodePath) -> Res<Retry> {
    let retry = as_object(value, path)?;
    check_keys(
        retry,
        path,
        &["limit", "delay"],
        &["backoff", "jitter", "when", "exceptWhen"],
    )?;
    let limit_path = join(path, "limit");
    let limit = as_object(required(retry, path, "limit")?, &limit_path)?;
    check_keys(limit, &limit_path, &["attempt"], &[])?;
    let attempt_path = join(&limit_path, "attempt");
    let attempt = as_object(required(limit, &limit_path, "attempt")?, &attempt_path)?;
    check_keys(attempt, &attempt_path, &["count"], &["duration"])?;
    let count_path = join(&attempt_path, "count");
    let attempts = as_u64(required(attempt, &attempt_path, "count")?, &count_path)?;
    if attempts == 0 {
        return Err(invalid(
            &count_path,
            "retry count must be a positive whole number",
        ));
    }
    let delay = retry
        .get("delay")
        .map(|v| build_duration(v, &join(path, "delay")))
        .transpose()?;
    Ok(Retry { attempts, delay })
}

#[cfg(test)]
mod tests;
