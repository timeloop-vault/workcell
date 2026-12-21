//! Errors returned when a workflow document is rejected.

use thiserror::Error;

use crate::expr::ExprError;

/// Why a workflow document was rejected.
///
/// Every variant except [`WorkflowError::Yaml`] carries a `path`: a slash-separated pointer into
/// the document, such as `/do/1/build/with/prompt`. Task lists are indexed by position and then
/// by task name, so the second task of the top-level list, named `build`, is `/do/1/build`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WorkflowError {
    /// The text is not valid YAML, or it repeats a mapping key.
    #[error("invalid YAML{}: {message}", fmt_location(*.line, *.column))]
    Yaml {
        /// What the YAML parser reported.
        message: String,
        /// 1-based line of the problem, when known.
        line: Option<u64>,
        /// 1-based column of the problem, when known.
        column: Option<u64>,
    },

    /// A Serverless Workflow construct that the Workcell subset deliberately leaves out.
    #[error("{path}: {construct} is outside the Workcell workflow subset and is not supported")]
    OutsideSubset {
        /// Where the construct appears.
        path: String,
        /// What the construct is, for example "`timeout`" or "call `http`".
        construct: String,
    },

    /// A field that Workcell does not know at all.
    #[error("{path}: unknown field `{field}`")]
    UnknownField {
        /// Where the field appears (the path includes the field name).
        path: String,
        /// The field name.
        field: String,
    },

    /// A required field is absent.
    #[error("{path}: missing required field `{field}`")]
    MissingField {
        /// The object that should contain the field.
        path: String,
        /// The missing field name.
        field: String,
    },

    /// A value has the wrong YAML type.
    #[error("{path}: expected {expected}, found {found}")]
    WrongType {
        /// Where the value is.
        path: String,
        /// What was expected, for example "a string".
        expected: String,
        /// What was found, for example "a number".
        found: String,
    },

    /// A value has the right type but is not acceptable.
    #[error("{path}: {reason}")]
    InvalidValue {
        /// Where the value is.
        path: String,
        /// Why it is not acceptable.
        reason: String,
    },

    /// A runtime expression that is embedded, does not compile, or uses a variable that does not
    /// exist at its place.
    #[error("{path}: bad expression in `{field}` of {owner}: {source}")]
    BadExpression {
        /// Where the expression is.
        path: String,
        /// The task name, or "workflow".
        owner: String,
        /// The field, for example `with.prompt` or `export.as`.
        field: String,
        /// What is wrong with it.
        source: Box<ExprError>,
    },

    /// Two tasks in one task list share a name.
    #[error("{path}: duplicate task name `{name}` in this task list")]
    DuplicateName {
        /// The second task with that name.
        path: String,
        /// The repeated name.
        name: String,
    },

    /// A `for.each` or `for.at` name that cannot be used as a loop variable.
    #[error("{path}: loop variable `{name}` of task `{task}` {reason}")]
    LoopVariable {
        /// Where the name is (`.../for/each` or `.../for/at`).
        path: String,
        /// The `for` task.
        task: String,
        /// The offending name.
        name: String,
        /// Why it is refused.
        reason: String,
    },
}

fn fmt_location(line: Option<u64>, column: Option<u64>) -> String {
    match (line, column) {
        (Some(l), Some(c)) => format!(" at line {l}, column {c}"),
        (Some(l), None) => format!(" at line {l}"),
        _ => String::new(),
    }
}
