//! `call` tasks: the function name, and `call: http`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{
    Obj, Res, as_object, as_string, build_timeout, check_expressions, check_keys, check_task_keys,
    check_text, invalid, is_identifier, join, join_index, literal_string, optional_string, outside,
    parse_semver, reject_expression, required, wrong_type,
};
use crate::expr::{self, Classified, Site};
use crate::model::{HttpCall, HttpMethod, HttpOutput, NonSuccess, OnResume, SemVer};
use crate::source::{NodePath, Part};

/// Headers the engine sets itself, so a workflow may not.
const ENGINE_HEADERS: &[&str] = &["content-type", "content-length", "host", "user-agent"];

/// Accept only `agent-session:<major>.<minor>.<patch>@default`.
pub(super) fn parse_call_name(call: &str, path: &NodePath) -> Res<SemVer> {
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

/// `call: http` (ADR-0040), with its sibling `timeout` and `metadata`.
pub(super) fn build_http(
    name: &str,
    obj: &Obj,
    path: &NodePath,
    extra: &[String],
) -> Res<HttpCall> {
    check_task_keys(obj, path, &["call", "with", "timeout", "metadata"], &[])?;
    let with_path = join(path, "with");
    let with = as_object(required(obj, path, "with")?, &with_path)?;
    check_keys(
        with,
        &with_path,
        &["method", "endpoint", "query", "headers", "body", "output"],
        &["redirect"],
    )?;
    let method = build_method(with, &with_path)?;
    let endpoint_path = join(&with_path, "endpoint");
    let (endpoint, template) = build_endpoint(with, &with_path)?;
    let query = match with.get("query") {
        Some(v) => build_query(v, &join(&with_path, "query"), name, extra)?,
        None => BTreeMap::new(),
    };
    let headers = match with.get("headers") {
        Some(v) => build_headers(v, &join(&with_path, "headers"))?,
        None => BTreeMap::new(),
    };
    let body = build_body(with, &with_path, method, name, extra)?;
    let output = build_output(with, &with_path)?;
    let timeout = obj
        .get("timeout")
        .map(|v| build_timeout(v, &join(path, "timeout")))
        .transpose()?;
    let metadata_path = join(path, "metadata");
    let empty = Obj::new();
    let metadata = match obj.get("metadata") {
        Some(v) => as_object(v, &metadata_path)?,
        None => &empty,
    };
    check_keys(
        metadata,
        &metadata_path,
        &["path", "nonSuccess", "onResume"],
        &[],
    )?;
    let path_values = match metadata.get("path") {
        Some(v) => build_path_values(v, &join(&metadata_path, "path"), name, extra)?,
        None => BTreeMap::new(),
    };
    check_placeholders(&template, &path_values, &endpoint_path, &metadata_path)?;
    let non_success = build_non_success(metadata, &metadata_path, output)?;
    let on_resume = build_on_resume(metadata, &metadata_path)?;
    Ok(HttpCall {
        method,
        endpoint,
        path: template,
        path_values,
        query,
        headers,
        body,
        output,
        timeout,
        non_success,
        on_resume,
    })
}

fn build_method(with: &Obj, path: &NodePath) -> Res<HttpMethod> {
    match literal_string(with, path, "method")?.as_str() {
        "get" => Ok(HttpMethod::Get),
        "post" => Ok(HttpMethod::Post),
        "patch" => Ok(HttpMethod::Patch),
        "put" => Ok(HttpMethod::Put),
        "delete" => Ok(HttpMethod::Delete),
        other => Err(invalid(
            &join(path, "method"),
            format!("unknown `method` value `{other}`; use get, post, patch, put or delete"),
        )),
    }
}

/// `<endpoint name>:<path template>`, as the name and the template.
fn build_endpoint(with: &Obj, path: &NodePath) -> Res<(String, String)> {
    let endpoint_path = join(path, "endpoint");
    if required(with, path, "endpoint")?.is_object() {
        return Err(outside(&endpoint_path, "`endpoint` as a mapping"));
    }
    let text = literal_string(with, path, "endpoint")?;
    let refuse = |reason: String| Err(invalid(&endpoint_path, reason));
    if text.contains("://") {
        return refuse(
            "must be an endpoint name and a path, such as `forge:/pulls`, never a URL".to_owned(),
        );
    }
    let Some((name, template)) = text.split_once(':') else {
        return refuse(format!(
            "`{text}` is not `<endpoint name>:<path>`, such as `forge:/pulls`"
        ));
    };
    if !is_scheme(name) {
        return refuse(format!(
            "`{name}` is not an endpoint name (a lower case letter, then lower case letters, \
             digits, `+`, `-` or `.`)"
        ));
    }
    let Some(segments) = template.strip_prefix('/') else {
        return refuse(format!("the path `{template}` must start with `/`"));
    };
    let mut names = BTreeSet::new();
    for segment in segments.split('/') {
        if let Some(placeholder) = placeholder(segment) {
            if !names.insert(placeholder) {
                return refuse(format!("the placeholder `{{{placeholder}}}` appears twice"));
            }
        } else if !is_plain_segment(segment) {
            return refuse(format!(
                "bad path segment `{segment}` in `{template}`; a segment is letters, digits, \
                 `.`, `_` or `-` (not `.` or `..`), or one `{{name}}` placeholder"
            ));
        }
    }
    Ok((name.to_owned(), template.to_owned()))
}

/// A URI scheme written in lower case.
fn is_scheme(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c))
}

/// The name in a segment that is exactly one `{name}`.
fn placeholder(segment: &str) -> Option<&str> {
    segment
        .strip_prefix('{')?
        .strip_suffix('}')
        .filter(|name| is_identifier(name))
}

fn is_plain_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Literal names; each value a number, a boolean, or a literal or whole-string expression.
fn build_query(
    value: &Value,
    path: &NodePath,
    owner: &str,
    extra: &[String],
) -> Res<BTreeMap<String, Value>> {
    as_object(value, path)?
        .iter()
        .map(|(name, item)| {
            let item_path = join(path, name);
            if name.is_empty() || name.contains("${") {
                let mut refused = invalid(
                    &item_path,
                    "a query name must be a literal that is not empty",
                );
                refused.place.part = Part::Key;
                return Err(refused);
            }
            match item {
                Value::Number(_) | Value::Bool(_) => {}
                Value::String(text) => check_text(
                    text,
                    &item_path,
                    owner,
                    "with.query",
                    Site::TaskDefinition,
                    extra,
                )?,
                other => {
                    return Err(wrong_type(
                        &item_path,
                        "a string, a number or a boolean",
                        other,
                    ));
                }
            }
            Ok((name.clone(), item.clone()))
        })
        .collect()
}

/// Literal names and values. The names are kept in lower case.
fn build_headers(value: &Value, path: &NodePath) -> Res<BTreeMap<String, String>> {
    let mut headers = BTreeMap::new();
    for (name, item) in as_object(value, path)? {
        let item_path = join(path, name);
        let refuse_name = |reason: String| {
            let mut refused = invalid(&item_path, reason);
            refused.place.part = Part::Key;
            Err(refused)
        };
        let is_token = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c));
        if !is_token {
            return refuse_name(format!("`{name}` is not an HTTP header name"));
        }
        let lower = name.to_ascii_lowercase();
        if ENGINE_HEADERS.contains(&lower.as_str()) {
            return refuse_name(format!(
                "the engine sets the `{lower}` header; a workflow may not"
            ));
        }
        let text = as_string(item, &item_path)?;
        reject_expression(&text, &item_path)?;
        if !text.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~')) {
            return Err(invalid(
                &item_path,
                "a header value may hold only visible ASCII characters, spaces and tabs",
            ));
        }
        if headers.insert(lower.clone(), text).is_some() {
            return refuse_name(format!(
                "the header `{lower}` is set twice; header names ignore case"
            ));
        }
    }
    Ok(headers)
}

/// Any JSON, with literal keys. It may not be one expression as a whole, so that run values can
/// fill a field but never add one.
fn build_body(
    with: &Obj,
    path: &NodePath,
    method: HttpMethod,
    owner: &str,
    extra: &[String],
) -> Res<Option<Value>> {
    let Some(body) = with.get("body") else {
        return Ok(None);
    };
    let body_path = join(path, "body");
    if matches!(method, HttpMethod::Get | HttpMethod::Delete) {
        let mut refused = invalid(&body_path, "a `get` or `delete` call takes no `body`");
        refused.place.part = Part::Key;
        return Err(refused);
    }
    if let Value::String(text) = body
        && matches!(expr::classify(text), Ok(Classified::Expression(_)))
    {
        return Err(invalid(
            &body_path,
            "must not be one expression as a whole, because data may fill a field but never add \
             one; write the fields out and use expressions as their values",
        ));
    }
    check_body_keys(body, &body_path)?;
    let vars = expr::scoped_vars(Site::TaskDefinition, extra);
    check_expressions(body, &vars, &body_path, owner, "with.body")?;
    Ok(Some(body.clone()))
}

fn check_body_keys(value: &Value, path: &NodePath) -> Res<()> {
    match value {
        Value::Object(map) => map.iter().try_for_each(|(key, item)| {
            let item_path = join(path, key);
            if key.contains("${") {
                let mut refused = invalid(
                    &item_path,
                    "a key must be a literal; only values may be expressions",
                );
                refused.place.part = Part::Key;
                return Err(refused);
            }
            check_body_keys(item, &item_path)
        }),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(index, item)| check_body_keys(item, &join_index(path, index))),
        _ => Ok(()),
    }
}

fn build_output(with: &Obj, path: &NodePath) -> Res<HttpOutput> {
    let output_path = join(path, "output");
    match optional_string(with, path, "output")?.as_deref() {
        None | Some("content") => Ok(HttpOutput::Content),
        Some("response") => Ok(HttpOutput::Response),
        Some("raw") => {
            let mut refused = outside(&output_path, "`output: raw`");
            refused.place.part = Part::Value;
            Err(refused)
        }
        Some(other) => Err(invalid(
            &output_path,
            format!("unknown `output` value `{other}`; use content or response"),
        )),
    }
}

/// `metadata.path`: each value a literal or whole-string expression, or a whole number.
fn build_path_values(
    value: &Value,
    path: &NodePath,
    owner: &str,
    extra: &[String],
) -> Res<BTreeMap<String, Value>> {
    as_object(value, path)?
        .iter()
        .map(|(name, item)| {
            let item_path = join(path, name);
            match item {
                Value::String(text) => check_text(
                    text,
                    &item_path,
                    owner,
                    "metadata.path",
                    Site::TaskDefinition,
                    extra,
                )?,
                Value::Number(n) if n.is_u64() => {}
                Value::Number(_) => {
                    return Err(invalid(&item_path, "must be a non-negative whole number"));
                }
                other => {
                    return Err(wrong_type(
                        &item_path,
                        "a string or a non-negative whole number",
                        other,
                    ));
                }
            }
            Ok((name.clone(), item.clone()))
        })
        .collect()
}

/// Every placeholder of the template has a `metadata.path` entry, and every entry a placeholder.
fn check_placeholders(
    template: &str,
    values: &BTreeMap<String, Value>,
    endpoint_path: &NodePath,
    metadata_path: &NodePath,
) -> Res<()> {
    let names: BTreeSet<&str> = template.split('/').filter_map(placeholder).collect();
    if let Some(name) = names.iter().find(|name| !values.contains_key(**name)) {
        return Err(invalid(
            endpoint_path,
            format!("the placeholder `{{{name}}}` has no `metadata.path.{name}` entry"),
        ));
    }
    if let Some(name) = values.keys().find(|name| !names.contains(name.as_str())) {
        let mut refused = invalid(
            &join(&join(metadata_path, "path"), name),
            format!("the endpoint path has no placeholder `{{{name}}}`"),
        );
        refused.place.part = Part::Key;
        return Err(refused);
    }
    Ok(())
}

fn build_non_success(metadata: &Obj, path: &NodePath, output: HttpOutput) -> Res<NonSuccess> {
    let value_path = join(path, "nonSuccess");
    match optional_string(metadata, path, "nonSuccess")?.as_deref() {
        None => Ok(NonSuccess::Fail),
        Some("result") if output == HttpOutput::Response => Ok(NonSuccess::Result),
        Some("result") => Err(invalid(
            &value_path,
            "`nonSuccess: result` needs `output: response`",
        )),
        Some(other) => Err(invalid(
            &value_path,
            format!("unknown `nonSuccess` value `{other}`; use result, or leave the key out"),
        )),
    }
}

fn build_on_resume(metadata: &Obj, path: &NodePath) -> Res<OnResume> {
    match optional_string(metadata, path, "onResume")?.as_deref() {
        None => Ok(OnResume::Hold),
        Some("rerun") => Ok(OnResume::Rerun),
        Some(other) => Err(invalid(
            &join(path, "onResume"),
            format!("unknown `onResume` value `{other}`; use rerun, or leave the key out"),
        )),
    }
}
