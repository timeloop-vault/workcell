//! Task addresses: the name of a task in the text of a workflow.
//!
//! An address is the YAML path of the task without list numbers, such as `/do/each-file/do/check`
//! or `/do/retrying/catch/do/give-up`, so it stays the same when tasks move within their list. It
//! is not the step path of a run ([`crate::path`]).

use std::fmt::{self, Write as _};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::source::{NodePath, Segment};

/// A kind of task list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TaskList {
    /// `do`: the top-level list, and the body of a `do` or `for` task.
    Do,
    /// The guarded list of a `try` task.
    Try,
    /// `catch/do` of a `try` task.
    CatchDo,
    /// `fork/branches` of a `fork` task.
    ForkBranches,
}

impl TaskList {
    const ALL: [Self; 4] = [Self::Do, Self::Try, Self::CatchDo, Self::ForkBranches];

    /// The keys that lead from a task (or the root) to this list.
    fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Do => &["do"],
            Self::Try => &["try"],
            Self::CatchDo => &["catch", "do"],
            Self::ForkBranches => &["fork", "branches"],
        }
    }
}

/// One task on the way to the addressed one: the list it is in, and its name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AddressStep {
    /// The list of the enclosing task, or [`TaskList::Do`] at the top level.
    pub list: TaskList,
    /// The task name, not escaped.
    pub name: String,
}

/// The names that lead to a task. In the string form, `~` in a name is written `~0` and `/` is
/// written `~1`, as in a JSON Pointer.
///
/// Names in one list are unique in an accepted workflow. Two tasks with a duplicate name share an
/// address; a diagnostic's span tells them apart.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TaskAddress {
    /// Never empty, and the first step is in [`TaskList::Do`].
    steps: Vec<AddressStep>,
}

impl TaskAddress {
    /// The tasks from the top-level one down to the addressed one; never empty.
    #[must_use]
    pub fn steps(&self) -> &[AddressStep] {
        &self.steps
    }

    /// The address of the innermost task that the node at `path` is in.
    pub(crate) fn containing(path: &NodePath) -> Option<Self> {
        let mut rest = path.segments();
        let mut steps = Vec::new();
        loop {
            let next = TaskList::ALL.into_iter().find_map(|list| {
                if steps.is_empty() && list != TaskList::Do {
                    return None;
                }
                let mut after = rest;
                for key in list.keys() {
                    match after.split_first() {
                        Some((Segment::Key(found), tail)) if found == key => after = tail,
                        _ => return None,
                    }
                }
                match after {
                    [Segment::Index(_), Segment::Key(name), tail @ ..] if !name.is_empty() => {
                        Some((list, name, tail))
                    }
                    _ => None,
                }
            });
            let Some((list, name, tail)) = next else {
                break;
            };
            steps.push(AddressStep {
                list,
                name: name.clone(),
            });
            rest = tail;
        }
        (!steps.is_empty()).then_some(Self { steps })
    }
}

impl fmt::Display for TaskAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for step in &self.steps {
            for key in step.list.keys() {
                write!(f, "/{key}")?;
            }
            f.write_char('/')?;
            for c in step.name.chars() {
                match c {
                    '~' => f.write_str("~0")?,
                    '/' => f.write_str("~1")?,
                    other => f.write_char(other)?,
                }
            }
        }
        Ok(())
    }
}

/// Why a string is not a [`TaskAddress`].
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{text:?} is not a task address: {reason}")]
pub struct TaskAddressError {
    text: String,
    reason: &'static str,
}

impl FromStr for TaskAddress {
    type Err = TaskAddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refuse = |reason| TaskAddressError {
            text: text.to_owned(),
            reason,
        };
        let Some(relative) = text.strip_prefix('/') else {
            return Err(refuse("it must start with `/do/`"));
        };
        let mut parts = relative.split('/');
        let mut steps = Vec::new();
        while let Some(first) = parts.next() {
            let list = match first {
                "do" => TaskList::Do,
                _ if steps.is_empty() => return Err(refuse("it must start with `/do/`")),
                "try" => TaskList::Try,
                "catch" if parts.next() == Some("do") => TaskList::CatchDo,
                "fork" if parts.next() == Some("branches") => TaskList::ForkBranches,
                _ => {
                    return Err(refuse(
                        "after a task name comes `do`, `try`, `catch/do` or `fork/branches`",
                    ));
                }
            };
            let name = match parts.next() {
                Some(name) if !name.is_empty() => {
                    unescape(name).ok_or_else(|| refuse("`~` must be followed by 0 or 1"))?
                }
                _ => return Err(refuse("a task name is missing")),
            };
            steps.push(AddressStep { list, name });
        }
        if steps.is_empty() {
            return Err(refuse("it names no task"));
        }
        Ok(Self { steps })
    }
}

fn unescape(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '~' => match chars.next()? {
                '0' => '~',
                '1' => '/',
                _ => return None,
            },
            other => other,
        });
    }
    Some(out)
}

impl TryFrom<String> for TaskAddress {
    type Error = TaskAddressError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<TaskAddress> for String {
    fn from(address: TaskAddress) -> Self {
        address.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> TaskAddress {
        text.parse().unwrap()
    }

    fn path(parts: &[&str]) -> NodePath {
        parts
            .iter()
            .map(|part| {
                part.parse()
                    .map_or_else(|_| Segment::Key((*part).to_owned()), Segment::Index)
            })
            .collect()
    }

    #[test]
    fn addresses_round_trip() {
        for text in [
            "/do/each-file",
            "/do/each-file/do/check",
            "/do/retrying/try/flaky",
            "/do/retrying/catch/do/give-up",
            "/do/parallel/fork/branches/left",
            "/do/do/do/try",
            "/do/a~1b/do/c~0d",
        ] {
            assert_eq!(address(text).to_string(), text);
        }
    }

    #[test]
    fn names_are_escaped_like_a_json_pointer() {
        let parsed = address("/do/a~1b~0c~01");
        assert_eq!(parsed.steps()[0].name, "a/b~c~1");
    }

    #[test]
    fn what_is_not_an_address_is_refused() {
        for text in [
            "",
            "do/a",
            "/do",
            "/do/",
            "/try/a",
            "/do/a/do",
            "/do/a/catch/b",
            "/do/a/fork/b",
            "/do/a/set/b",
            "/do/a~2",
            "/do/a~",
            "/do/a/",
        ] {
            assert!(text.parse::<TaskAddress>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn serde_uses_the_string_form() {
        let value = serde_json::to_value(address("/do/a/try/b")).unwrap();
        assert_eq!(value, serde_json::json!("/do/a/try/b"));
        assert_eq!(
            serde_json::from_value::<TaskAddress>(value).unwrap(),
            address("/do/a/try/b")
        );
        assert!(serde_json::from_value::<TaskAddress>(serde_json::json!("/x")).is_err());
    }

    #[test]
    fn a_node_path_gives_the_innermost_task() {
        let cases: [(&[&str], Option<&str>); 6] = [
            (&["do", "0", "a", "set", "x"], Some("/do/a")),
            (
                &["do", "1", "a", "catch", "do", "0", "b", "wait"],
                Some("/do/a/catch/do/b"),
            ),
            (
                &["do", "0", "f", "fork", "branches", "1", "l/r"],
                Some("/do/f/fork/branches/l~1r"),
            ),
            (&["do", "0", "a", "do", "0"], Some("/do/a")),
            (&["do", "0"], None),
            (&["output", "as"], None),
        ];
        for (parts, want) in cases {
            let got = TaskAddress::containing(&path(parts)).map(|a| a.to_string());
            assert_eq!(got.as_deref(), want, "{parts:?}");
        }
    }
}
