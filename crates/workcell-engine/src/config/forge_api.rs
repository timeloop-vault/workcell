//! The forge API route: the gateway's loopback listener for `call: http`, and the operations it
//! allows (docs/adr/0040-http-step.md, sections 2 and 4). The generator in `workcell-config`
//! reads [`ForgeOperation`] too and uses the same checks.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::SandboxConfig;

/// The forge API route as the engine sees it. It holds no upstream and no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeApiConfig {
    /// The port the route listens on, on 127.0.0.1.
    pub port: u16,
    /// The path every operation path is relative to.
    pub base_path: String,
    /// The calls the route allows.
    pub operations: Vec<ForgeOperation>,
    /// Header names a workflow may set besides `accept`. The generator checks them. The key is
    /// absent when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
}

/// One allowed call: a method and a path template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgeOperation {
    /// The HTTP method.
    pub method: ForgeMethod,
    /// The path template, relative to the base path. A whole segment may be `{name}`.
    pub path: String,
    /// The kind of each placeholder that is not a number. The key is absent when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ParamKind>,
}

/// The method of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeMethod {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PATCH`.
    Patch,
    /// `PUT`.
    Put,
    /// `DELETE`.
    Delete,
}

impl ForgeMethod {
    /// The method as it is sent, in upper case.
    #[must_use]
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

impl fmt::Display for ForgeMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.wire_name())
    }
}

/// What a placeholder's value may be.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamKind {
    /// A number, such as an issue number.
    #[default]
    Number,
    /// A commit id.
    Hex,
    /// A free name.
    Name,
}

impl ParamKind {
    /// The regex a value of this kind matches as a whole. That of [`Name`](Self::Name) also
    /// matches `.` and `..`, which are not values: a caller refuses them separately.
    #[must_use]
    pub fn pattern(self) -> &'static str {
        match self {
            Self::Number => "[0-9]{1,20}",
            Self::Hex => "[0-9a-f]{7,64}",
            Self::Name => "[A-Za-z0-9._-]{1,128}",
        }
    }
}

/// One segment of an operation path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathSegment<'a> {
    /// Text that stands for itself.
    Literal(&'a str),
    /// A `{name}` that a value fills.
    Placeholder {
        /// The name without the braces.
        name: &'a str,
        /// The kind from `params`, or the default.
        kind: ParamKind,
    },
}

/// Why a forge API route is refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ForgeApiError {
    /// `port` is 0.
    #[error("forge_api.port must not be 0")]
    PortZero,

    /// `port` is also the port of another loopback listener.
    #[error("forge_api.port must differ from {field}")]
    PortClash {
        /// The field that has the same port.
        field: &'static str,
    },

    /// The route is configured without a sandbox.
    #[error("forge_api is not allowed with sandbox kind `none`: every step could reach it")]
    NoSandbox,

    /// `base_path` is not a plain path below `/`.
    #[error(
        "forge_api.base_path `{value}` must be one or more `/`-led segments of letters, digits, \
         `.`, `_` and `-`, none of them `.` or `..`, with no trailing `/`"
    )]
    BasePath {
        /// The configured value.
        value: String,
    },

    /// There is no operation.
    #[error("forge_api.operations must not be empty")]
    NoOperations,

    /// An operation path has a segment that is neither a literal nor a placeholder.
    #[error(
        "forge_api operation `{method} {path}`: the path must be one or more `/`-led segments, \
         each one `{{name}}` or letters, digits, `.`, `_` and `-` other than `.` and `..`, with \
         no trailing `/`"
    )]
    OperationPath {
        /// The operation's method.
        method: ForgeMethod,
        /// The operation's path.
        path: String,
    },

    /// A path has the same placeholder name twice.
    #[error("forge_api operation `{method} {path}`: the placeholder `{name}` appears twice")]
    RepeatedPlaceholder {
        /// The operation's method.
        method: ForgeMethod,
        /// The operation's path.
        path: String,
        /// The placeholder name.
        name: String,
    },

    /// `params` names a placeholder the path does not have.
    #[error("forge_api operation `{method} {path}`: params names `{name}`, not in the path")]
    UnknownParam {
        /// The operation's method.
        method: ForgeMethod,
        /// The operation's path.
        path: String,
        /// The entry in `params`.
        name: String,
    },

    /// Two operations have the same method and, placeholder names aside, the same path.
    #[error("forge_api operation `{method} {path}` is listed twice")]
    DuplicateOperation {
        /// The second operation's method.
        method: ForgeMethod,
        /// The second operation's path.
        path: String,
    },
}

/// The segments of a `/`-led path. `None` when it does not start with `/`.
fn split(path: &str) -> Option<std::str::Split<'_, char>> {
    path.strip_prefix('/').map(|rest| rest.split('/'))
}

fn is_literal(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The name in a segment of the form `{name}`.
fn placeholder_name(segment: &str) -> Option<&str> {
    let name = segment.strip_prefix('{')?.strip_suffix('}')?;
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    (name.bytes().all(word) && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
        .then_some(name)
}

/// Check a base path: literal segments only, and at least one.
///
/// # Errors
///
/// Returns [`ForgeApiError::BasePath`].
pub fn check_base_path(base_path: &str) -> Result<(), ForgeApiError> {
    if split(base_path).is_some_and(|mut segments| segments.all(is_literal)) {
        return Ok(());
    }
    Err(ForgeApiError::BasePath {
        value: base_path.to_owned(),
    })
}

/// Check an operation list: not empty, each operation valid, and none listed twice.
///
/// # Errors
///
/// Returns a [`ForgeApiError`] for the first rule the list breaks.
pub fn check_operations(operations: &[ForgeOperation]) -> Result<(), ForgeApiError> {
    if operations.is_empty() {
        return Err(ForgeApiError::NoOperations);
    }
    let mut seen = BTreeSet::new();
    for operation in operations {
        // Without the placeholder names: they do not change which requests match.
        let shape: Vec<Option<&str>> = operation
            .segments()?
            .into_iter()
            .map(|segment| match segment {
                PathSegment::Literal(text) => Some(text),
                PathSegment::Placeholder { .. } => None,
            })
            .collect();
        if !seen.insert((operation.method, shape)) {
            return Err(ForgeApiError::DuplicateOperation {
                method: operation.method,
                path: operation.path.clone(),
            });
        }
    }
    Ok(())
}

impl ForgeOperation {
    /// The segments of the path, each placeholder with its kind.
    ///
    /// # Errors
    ///
    /// Returns a [`ForgeApiError`] when the path is malformed, repeats a placeholder name, or
    /// `params` names a placeholder it does not have.
    pub fn segments(&self) -> Result<Vec<PathSegment<'_>>, ForgeApiError> {
        let (method, path) = (self.method, || self.path.clone());
        let malformed = || ForgeApiError::OperationPath {
            method,
            path: path(),
        };
        let mut names = BTreeSet::new();
        let mut segments = Vec::new();
        for text in split(&self.path).ok_or_else(malformed)? {
            if let Some(name) = placeholder_name(text) {
                if !names.insert(name) {
                    return Err(ForgeApiError::RepeatedPlaceholder {
                        method,
                        path: path(),
                        name: name.to_owned(),
                    });
                }
                let kind = self.params.get(name).copied().unwrap_or_default();
                segments.push(PathSegment::Placeholder { name, kind });
            } else if is_literal(text) {
                segments.push(PathSegment::Literal(text));
            } else {
                return Err(malformed());
            }
        }
        match self.params.keys().find(|k| !names.contains(k.as_str())) {
            Some(name) => Err(ForgeApiError::UnknownParam {
                method,
                path: path(),
                name: name.clone(),
            }),
            None => Ok(segments),
        }
    }
}

impl ForgeApiConfig {
    /// The rules of `forge_api`, alone and against the sandbox and the other loopback ports.
    pub(super) fn validate(
        &self,
        sandbox: &SandboxConfig,
        other_ports: impl IntoIterator<Item = (&'static str, Option<u16>)>,
    ) -> Result<(), ForgeApiError> {
        if matches!(sandbox, SandboxConfig::None {}) {
            return Err(ForgeApiError::NoSandbox);
        }
        if self.port == 0 {
            return Err(ForgeApiError::PortZero);
        }
        if let Some((field, _)) = other_ports
            .into_iter()
            .find(|(_, port)| *port == Some(self.port))
        {
            return Err(ForgeApiError::PortClash { field });
        }
        check_base_path(&self.base_path)?;
        check_operations(&self.operations)
    }
}

#[cfg(test)]
mod tests;
