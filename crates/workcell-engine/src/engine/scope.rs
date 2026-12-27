//! The runtime variables of a run and the resolving of expressions against them.

use serde_json::Value;

use crate::expr::{self, Site};
use crate::model::RunShell;

/// The values the runtime variables stand for at the current point of a run.
pub(super) struct Scope {
    /// `$workflow`: `{ id, input }`.
    pub(super) workflow: Value,
    /// `$task`: `{ name, reference }`.
    pub(super) task: Value,
    /// `$context`.
    pub(super) context: Value,
    /// `$input`: the current task's transformed input.
    pub(super) input: Value,
    /// `$output`: the current task's transformed output.
    pub(super) output: Value,
    /// The loop variables in scope, each name with its leading `$`. An inner loop's variable of
    /// the same name replaces the outer one until the inner loop ends.
    pub(super) loop_vars: Vec<(String, Value)>,
}

impl Scope {
    /// The variables that exist at `site`, with their values.
    pub(super) fn vars(&self, site: Site) -> Vec<(&str, Value)> {
        let loops = self.loop_vars.iter().map(|(n, v)| (n.as_str(), v.clone()));
        site.vars()
            .iter()
            .map(|name| {
                let value = match *name {
                    "$workflow" => &self.workflow,
                    "$task" => &self.task,
                    "$context" => &self.context,
                    "$input" => &self.input,
                    "$output" => &self.output,
                    _ => &Value::Null,
                };
                (*name, value.clone())
            })
            .chain(loops)
            .collect()
    }

    /// Bind a loop variable, hiding an outer one of the same name.
    pub(super) fn bind_loop(&mut self, name: &str, value: Value) {
        let name = format!("${name}");
        self.loop_vars.retain(|(known, _)| *known != name);
        self.loop_vars.push((name, value));
    }

    /// Apply a step's `output.as` and `export.as` to its raw output. Returns the transformed
    /// output (the next task's raw input) and the new `$context`, when the step exports. Leaves
    /// `$output` set for the caller.
    pub(super) fn output_flow(
        &mut self,
        output_as: Option<&Value>,
        export_as: Option<&Value>,
        raw_output: &Value,
    ) -> Result<(Value, Option<Value>), String> {
        let transformed = match output_as {
            None => raw_output.clone(),
            Some(spec) => resolve_field("output.as", spec, raw_output, Site::TaskOutput, self)?,
        };
        self.output = transformed.clone();
        let context = match export_as {
            None => None,
            Some(spec) => Some(resolve_field(
                "export.as",
                spec,
                &transformed,
                Site::TaskExport,
                self,
            )?),
        };
        Ok((transformed, context))
    }
}

/// Resolve a `from` or `as` value, naming the field in the error.
pub(super) fn resolve_field(
    field: &str,
    spec: &Value,
    dot: &Value,
    site: Site,
    scope: &Scope,
) -> Result<Value, String> {
    expr::resolve_value(spec, dot, &scope.vars(site))
        .map_err(|e| format!("expression in `{field}`: {e}"))
}

/// Resolve a `with` field that must be a string.
pub(super) fn resolve_text(
    field: &str,
    text: &str,
    dot: &Value,
    scope: &Scope,
) -> Result<String, String> {
    let spec = Value::String(text.to_owned());
    match resolve_field(field, &spec, dot, Site::TaskDefinition, scope)? {
        Value::String(s) => Ok(s),
        _ => Err(format!("expression in `{field}` must yield a string")),
    }
}

/// A command step with every argument and environment value evaluated.
pub(super) fn resolve_command(run: &RunShell, scope: &Scope) -> Result<RunShell, String> {
    let mut resolved = run.clone();
    for (index, argument) in resolved.arguments.iter_mut().enumerate() {
        let field = format!("run.shell.arguments[{index}]");
        *argument = resolve_scalar(&field, argument, &scope.input, scope)?;
    }
    for (name, value) in &mut resolved.environment {
        let field = format!("run.shell.environment.{name}");
        *value = resolve_scalar(&field, value, &scope.input, scope)?;
    }
    Ok(resolved)
}

/// Resolve a value a command receives as text: a string as it is, a number or a boolean as its
/// JSON text.
fn resolve_scalar(field: &str, text: &str, dot: &Value, scope: &Scope) -> Result<String, String> {
    let spec = Value::String(text.to_owned());
    match resolve_field(field, &spec, dot, Site::TaskDefinition, scope)? {
        Value::String(s) => Ok(s),
        value @ (Value::Number(_) | Value::Bool(_)) => Ok(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => Err(format!(
            "expression in `{field}` must yield a string, a number or a boolean"
        )),
    }
}
