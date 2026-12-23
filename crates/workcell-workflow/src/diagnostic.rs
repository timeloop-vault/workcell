//! Problems with their place in the text: a source span and a task address.
//!
//! Parsing and the static checks run exactly as [`crate::parse_workflow`] and [`crate::validate()`]
//! do. The position index is built only when one of them has refused the text.

use std::error::Error;
use std::fmt;

use serde_json::Value;

use crate::address::TaskAddress;
use crate::error::WorkflowError;
use crate::model::Workflow;
use crate::parse::{parse_located, yaml_options};
use crate::source::{self, NodePath, Part, SourceMap, Span};
use crate::validate::{ValidateError, validate_located};

/// An error on its way out of the parser or the static checks, with where it points.
#[derive(Debug)]
pub(crate) struct Fault<E> {
    pub error: E,
    /// Boxed to keep the `Err` of the parser and the checks small.
    pub place: Box<Place>,
}

/// Where a [`Fault`] points.
#[derive(Debug)]
pub(crate) struct Place {
    /// The node the problem is about, which the path in the error's text need not be.
    pub at: NodePath,
    /// The key or the value of that node. A key asked of a node without one (the root, a list
    /// item) means the start of the node.
    pub part: Part,
}

/// What is wrong with a workflow.
#[derive(Debug)]
pub enum Problem {
    /// The text is not a Workcell workflow.
    Workflow(WorkflowError),
    /// The workflow cannot be run.
    Static(ValidateError),
}

impl Problem {
    fn inner(&self) -> &(dyn Error + 'static) {
        match self {
            Self::Workflow(error) => error,
            Self::Static(error) => error,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.inner(), f)
    }
}

/// A [`Problem`] and where it is.
///
/// It displays as the problem's text followed by ` (line L, column C)`. The text of a YAML syntax
/// error already has the position, so nothing is added to it.
#[derive(Debug)]
pub struct Diagnostic {
    /// What is wrong.
    pub problem: Problem,
    /// Where it is in the text; `None` when it cannot be told.
    pub span: Option<Span>,
    /// The innermost task it is in; `None` outside any task.
    pub address: Option<TaskAddress>,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.problem, f)?;
        match (&self.problem, self.span) {
            (Problem::Workflow(WorkflowError::Yaml { .. }), _) | (_, None) => Ok(()),
            (_, Some(span)) => write!(
                f,
                " (line {}, column {})",
                span.start.line, span.start.column
            ),
        }
    }
}

impl Error for Diagnostic {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // The inner error's text is already in this one, so its source comes next.
        self.problem.inner().source()
    }
}

/// [`crate::parse_workflow`], with the place of the problem. It accepts the same texts.
///
/// # Errors
///
/// A [`Diagnostic`] with a [`Problem::Workflow`].
pub fn parse_workflow_located(yaml: &str) -> Result<Workflow, Box<Diagnostic>> {
    parse_located(yaml).map_err(|fault| {
        let Fault { error, place } = fault;
        diagnose(yaml, Problem::Workflow(error), &place)
    })
}

/// Parse a workflow and run the static checks of [`crate::validate()`] on it.
///
/// # Errors
///
/// The first problem, of parsing or else of the static checks.
pub fn check_workflow(yaml: &str) -> Result<Workflow, Box<Diagnostic>> {
    let workflow = parse_workflow_located(yaml)?;
    match validate_located(&workflow) {
        Ok(()) => Ok(workflow),
        Err(fault) => {
            let Fault { error, place } = fault;
            Err(diagnose(yaml, Problem::Static(error), &place))
        }
    }
}

fn diagnose(yaml: &str, problem: Problem, place: &Place) -> Box<Diagnostic> {
    let (span, address) = match &problem {
        // serde-saphyr refused the text, so there is no index; it says where itself.
        Problem::Workflow(WorkflowError::Yaml { line, column, .. }) => (
            line.zip(*column)
                .map(|(line, column)| source::point(yaml, line, column)),
            None,
        ),
        _ => (locate(yaml, place), TaskAddress::containing(&place.at)),
    };
    // A text without a node has nothing to point at but its start.
    let span = span.or_else(|| is_blank(yaml).then(|| source::point(yaml, 1, 1)));
    Box::new(Diagnostic {
        problem,
        span,
        address,
    })
}

/// Whether `yaml` holds nothing but blank lines, comments and document end markers.
fn is_blank(yaml: &str) -> bool {
    yaml.trim_start_matches('\u{feff}')
        .split(['\r', '\n'])
        .map(str::trim_start)
        .map(|line| line.strip_prefix("...").map_or(line, str::trim_start))
        .all(|line| line.is_empty() || line.starts_with('#'))
}

/// The span of `at` in `yaml`, or `None` when the index does not agree with the data.
fn locate(yaml: &str, place: &Place) -> Option<Span> {
    let Place { at, part } = place;
    let part = *part;
    let value: Value = serde_saphyr::from_str_with_options(yaml, yaml_options()).ok()?;
    let map = SourceMap::build(yaml).filter(|map| map.matches(&value))?;
    map.locate(at, part).or_else(|| {
        let start = map.locate(at, Part::Value)?.start;
        (part == Part::Key).then_some(Span { start, end: start })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo:\n";

    /// The diagnostic for a task list, and the text its span covers.
    fn refused(tasks: &str) -> (Box<Diagnostic>, String) {
        let yaml = format!("{HEAD}{tasks}");
        let diagnostic = check_workflow(&yaml).unwrap_err();
        let span = diagnostic.span.unwrap();
        let text = yaml[span.start.offset..span.end.offset].to_owned();
        (diagnostic, text)
    }

    fn address(diagnostic: &Diagnostic) -> String {
        diagnostic.address.as_ref().unwrap().to_string()
    }

    #[test]
    fn a_parse_error_points_at_the_key() {
        let (diagnostic, text) = refused("  - a:\n      set: { x: 1 }\n      sett: 2\n");
        assert_eq!(
            diagnostic.to_string(),
            "/do/0/a/sett: unknown field `sett` (line 5, column 7)"
        );
        assert_eq!(text, "sett");
        assert_eq!(address(&diagnostic), "/do/a");
    }

    #[test]
    fn a_static_check_points_at_the_value() {
        let (diagnostic, text) = refused("  - a: { set: { x: 1 }, then: a }\n");
        assert!(matches!(
            diagnostic.problem,
            Problem::Static(ValidateError::BackwardJump { .. })
        ));
        assert_eq!(text, "a");
        assert_eq!(address(&diagnostic), "/do/a");
        assert!(diagnostic.to_string().ends_with(" (line 3, column 31)"));
    }

    #[test]
    fn a_yaml_error_says_its_position_once() {
        let yaml = format!("{HEAD}  - a: {{ set: 1\n");
        let diagnostic = check_workflow(&yaml).unwrap_err();
        let text = diagnostic.to_string();
        assert_eq!(text, crate::parse_workflow(&yaml).unwrap_err().to_string());
        // The position is serde-saphyr's own; no suffix is added.
        assert!(!text.contains("(line "), "{text}");
        assert!(diagnostic.span.is_some());
        assert_eq!(diagnostic.address, None);
    }

    #[test]
    fn an_error_in_an_aliased_block_points_at_the_definition() {
        let (diagnostic, text) = refused(
            "  - a: { set: &s { x: '${ nope( }' } }\n  - b: { set: { x: 1 } }\n  - c: { set: *s }\n",
        );
        assert_eq!(text, "'${ nope( }'");
        assert_eq!(address(&diagnostic), "/do/a");

        let (diagnostic, text) =
            refused("  - a: &t { wait: { days: 18446744073709551615 } }\n  - b: *t\n");
        assert_eq!(text, "{ days: 18446744073709551615 }");
        assert_eq!(address(&diagnostic), "/do/a");
    }

    #[test]
    fn a_name_with_a_slash_is_one_name() {
        let (diagnostic, text) = refused("  - a/b: { set: { x: 1 }, sett: 2 }\n");
        assert_eq!(text, "sett");
        assert_eq!(address(&diagnostic), "/do/a~1b");
    }

    #[test]
    fn a_document_end_marker_alone_points_at_the_start() {
        for text in ["...", "# c\n... # d\n"] {
            let span = check_workflow(text).unwrap_err().span.unwrap();
            assert_eq!(span, source::point(text, 1, 1), "{text:?}");
        }
    }
}
