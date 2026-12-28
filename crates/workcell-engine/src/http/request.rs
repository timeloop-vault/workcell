//! The request of one `call: http`, built from evaluated values. An error here means the step
//! failed before anything was sent.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::Value;
use thiserror::Error;

use super::MAX_BODY_BYTES;
use super::check::{CallRefused, check_call};
use crate::config::{
    ForgeApiError, ForgeMethod, ForgeOperation, HttpRoutes, ParamKind, PathSegment,
};
use crate::model::HttpCall;

/// A request that passed every rule. It is for `127.0.0.1`, so it names only the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    endpoint: String,
    port: u16,
    method: ForgeMethod,
    target: String,
    /// How much of `target` is the path.
    path_len: usize,
    headers: BTreeMap<String, String>,
    body: Option<String>,
}

/// Why no request was built. No message holds a value, which may be agent output.
#[derive(Debug, PartialEq, Eq, Error)]
pub enum RequestError {
    /// The call is not allowed.
    #[error(transparent)]
    Refused(#[from] CallRefused),

    /// The operation's path is malformed. A loaded engine config has none such.
    #[error(transparent)]
    Operation(#[from] ForgeApiError),

    /// A placeholder has no value, or one that is not of its kind.
    #[error("the value of `{{{name}}}` must be a string or whole number matching `{pattern}`")]
    PathValue {
        /// The placeholder.
        name: String,
        /// The pattern of its kind.
        pattern: &'static str,
    },

    /// A query value that is not a string, a number or a boolean.
    #[error("query value `{name}` must be a string, a number or a boolean")]
    QueryValue {
        /// The query name.
        name: String,
    },

    /// The serialised body is over [`MAX_BODY_BYTES`].
    #[error("the body is {size} bytes, over the limit of {MAX_BODY_BYTES}")]
    BodyTooLarge {
        /// The serialised size.
        size: usize,
    },
}

impl HttpRequest {
    /// Build the request of `call`. The caller has already evaluated the expressions: the values
    /// in `path_values`, `query` and `body` are used as they are.
    ///
    /// The caller must check each value that a `body` expression gave, when it evaluates it: it
    /// must be a string, a number, a boolean, null, or an array of those (ADR-0040, section 1).
    /// This function cannot, since it cannot tell an evaluated object from a literal one.
    ///
    /// # Errors
    ///
    /// Returns a [`RequestError`] when the call is not allowed or a value cannot be sent.
    pub fn new(call: &HttpCall, routes: &HttpRoutes) -> Result<Self, RequestError> {
        let (api, operation) = check_call(call, routes)?;
        let mut target = fill_path(&api.base_path, operation, &call.path_values)?;
        let path_len = target.len();
        append_query(&mut target, &call.query)?;
        // `Value` to text cannot fail, and gives the compact JSON of `serde_json::to_string`.
        let body = call.body.as_ref().map(Value::to_string);
        if let Some(size) = body.as_ref().map(String::len)
            && size > MAX_BODY_BYTES
        {
            return Err(RequestError::BodyTooLarge { size });
        }
        Ok(Self {
            endpoint: call.endpoint.clone(),
            port: api.port,
            method: operation.method,
            target,
            path_len,
            headers: call.headers.clone(),
            body,
        })
    }

    /// The endpoint name.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The loopback port of the route.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The method.
    #[must_use]
    pub fn method(&self) -> ForgeMethod {
        self.method
    }

    /// The base path and the filled template, without the query.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.target[..self.path_len]
    }

    /// The path, and `?query` when there is a query.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The workflow's headers, and no others.
    #[must_use]
    pub fn headers(&self) -> &BTreeMap<String, String> {
        &self.headers
    }

    /// The body as JSON text.
    #[must_use]
    pub fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }
}

/// The base path and the operation's template with each placeholder filled. It goes segment by
/// segment, so a value is never read as part of the template.
fn fill_path(
    base_path: &str,
    operation: &ForgeOperation,
    values: &BTreeMap<String, Value>,
) -> Result<String, RequestError> {
    let mut path = base_path.to_owned();
    for segment in operation.segments()? {
        path.push('/');
        match segment {
            PathSegment::Literal(text) => path.push_str(text),
            PathSegment::Placeholder { name, kind } => {
                let text = match values.get(name) {
                    Some(Value::String(text)) => Some(text.clone()),
                    Some(Value::Number(n)) => n.as_u64().map(|n| n.to_string()),
                    _ => None,
                };
                let text = text.filter(|text| fits(kind, text)).ok_or_else(|| {
                    RequestError::PathValue {
                        name: name.to_owned(),
                        pattern: kind.pattern(),
                    }
                })?;
                path.push_str(&text);
            }
        }
    }
    Ok(path)
}

/// Whether the whole of `text` is a value of `kind`: [`ParamKind::pattern`] by hand, and for a
/// name neither `.` nor `..`.
fn fits(kind: ParamKind, text: &str) -> bool {
    let all = |min: usize, max: usize, allowed: fn(u8) -> bool| {
        (min..=max).contains(&text.len()) && text.bytes().all(allowed)
    };
    match kind {
        ParamKind::Number => all(1, 20, |b| b.is_ascii_digit()),
        ParamKind::Hex => all(7, 64, |b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        ParamKind::Name => {
            !matches!(text, "." | "..")
                && all(1, 128, |b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        }
    }
}

/// Add `?name=value&...` in name order, or nothing for an empty query.
fn append_query(target: &mut String, query: &BTreeMap<String, Value>) -> Result<(), RequestError> {
    let mut separator = '?';
    for (name, value) in query {
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(_) | Value::Bool(_) => value.to_string(),
            _ => return Err(RequestError::QueryValue { name: name.clone() }),
        };
        target.push(separator);
        separator = '&';
        encode(target, name);
        target.push('=');
        encode(target, &text);
    }
    Ok(())
}

/// Percent-encode every byte that is not unreserved.
fn encode(target: &mut String, text: &str) {
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            target.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(target, "%{byte:02X}");
        }
    }
}

#[cfg(test)]
mod tests;
