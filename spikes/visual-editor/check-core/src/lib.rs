//! Spike: the workflow parse and static checks of `workcell-engine`, without the runtime.
//!
//! `model`, `error`, `expr` and `parse` are verbatim copies. `validate` is the engine's
//! `preflight` tree walk with a smaller error type. See RESULTS.md.

pub mod error;
pub mod expr;
pub mod model;
mod parse;
pub mod validate;

pub use error::WorkflowError;
pub use parse::parse_workflow;

use serde::Serialize;

/// One problem found in a workflow document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// The error text, as the engine prints it.
    pub message: String,
    /// Slash-separated pointer into the document, such as `/do/1/build`. Absent for YAML errors.
    pub path: Option<String>,
    /// 1-based line. Only YAML syntax errors carry it today.
    pub line: Option<u64>,
    /// 1-based column. Only YAML syntax errors carry it today.
    pub column: Option<u64>,
}

/// Parse `yaml` and run the engine's static checks. An empty list means the workflow would pass
/// `preflight` (ignoring the step executor's own checks, which need harness config).
#[must_use]
pub fn check(yaml: &str) -> Vec<Diagnostic> {
    let workflow = match parse_workflow(yaml) {
        Ok(workflow) => workflow,
        Err(err) => return vec![from_workflow_error(&err)],
    };
    match validate::validate(&workflow.tasks, "/do") {
        Ok(()) => Vec::new(),
        Err(err) => vec![Diagnostic {
            message: err.to_string(),
            path: Some(err.path().to_owned()),
            line: None,
            column: None,
        }],
    }
}

fn from_workflow_error(err: &WorkflowError) -> Diagnostic {
    use WorkflowError as E;
    let (path, line, column) = match err {
        E::Yaml { line, column, .. } => (None, *line, *column),
        E::OutsideSubset { path, .. }
        | E::UnknownField { path, .. }
        | E::MissingField { path, .. }
        | E::WrongType { path, .. }
        | E::InvalidValue { path, .. }
        | E::BadExpression { path, .. }
        | E::DuplicateName { path, .. }
        | E::LoopVariable { path, .. } => (Some(path.clone()), None, None),
    };
    Diagnostic {
        message: err.to_string(),
        path,
        line,
        column,
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    fn fixture(name: &str) -> String {
        let path = format!(
            "{}/../../../crates/workcell-workflow/tests/fixtures/{name}.yaml",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(path).expect("fixture is readable")
    }

    #[test]
    fn engine_fixtures_pass() {
        for name in ["minimal", "dataflow", "nested"] {
            let found = check(&fixture(name));
            assert!(found.is_empty(), "{name}: {found:?}");
        }
        // full.yaml exercises the whole subset, including `listen`, which the engine parses but
        // does not execute: the static check reports exactly that.
        let found = check(&fixture("full"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path.as_deref(), Some("/do/1/gate"));
        assert!(found[0].message.contains("not executable yet"));
    }

    #[test]
    fn broken_workflow_reports_each_class() {
        let bad_expr = "document: {dsl: '1.0.0', namespace: n, name: w, version: '0.1.0'}\n\
            do:\n  - a:\n      call: agent-session:1.0.0@default\n      with: {agent: x, prompt: '${ .a | }'}\n";
        let found = check(bad_expr);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("bad expression"), "{found:?}");
        assert_eq!(found[0].path.as_deref(), Some("/do/0/a/with/prompt"));

        let yaml_err = check("do: [unclosed\n");
        assert_eq!(yaml_err.len(), 1);
        assert!(yaml_err[0].line.is_some(), "{yaml_err:?}");

        let backward = "document: {dsl: '1.0.0', namespace: n, name: w, version: '0.1.0'}\n\
            do:\n  - a:\n      set: {x: 1}\n  - b:\n      set: {x: 2}\n      then: a\n";
        let found = check(backward);
        assert_eq!(found.len(), 1, "{found:?}");
    }
}

/// The JS-facing entry point: `check` as a JSON string.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
#[must_use]
pub fn check_json(yaml: &str) -> String {
    serde_json::to_string(&check(yaml)).unwrap_or_default()
}
