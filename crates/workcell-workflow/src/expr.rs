//! Runtime expressions: Serverless Workflow `${ jq }` values, evaluated with the pure-Rust jq
//! implementation `jaq`.
//!
//! The rules, in short:
//!
//! - A string is an expression only when the whole string is `${ ... }` (surrounding whitespace
//!   allowed). A string that contains `${` anywhere else is an error: embedded expressions are
//!   refused. Write `${ "text \(.field)" }` instead of `"text ${ .field }"`. Every other string
//!   is a literal.
//! - Expressions are deterministic and cannot reach the outside world. Only the pure core,
//!   base and JSON filters are loaded. Environment variables (`env`, `$ENV`), the clock (`now`),
//!   the time zone (`localtime`), `input` and `inputs`, files (`import`, `include`), `halt` and
//!   the stderr loggers (`debug`, `stderr`) do not exist, so using one is a compile error.
//!   Regex, time, math and format filters are not loaded either.
//! - The caller names the variables that exist at a site (`$context`, `$workflow`, ...). Any
//!   other variable is a compile error.
//! - Only the first value an expression yields is used. No value is an error.
//! - A condition (a task `if`, a switch case `when`) must be a whole-string `${ }` expression
//!   whose first value is `true` or `false`; nothing else is coerced (see
//!   [`evaluate_condition`]).
//! - There is no CPU or stack guard. The workflow author is trusted.
//!
//! Error messages carry the expression source and jaq's own message, never the values of the
//! variables or of `.`. jaq's runtime type errors quote the offending value, so those are cut
//! down to a fixed text (see [`scrub`]). A message the author wrote with `error(...)` is kept
//! as written, because the author chose it.

use jaq_core::compile::Undefined;
use jaq_core::load::lex::{Lexer, Tok, Token};
use jaq_core::load::{Arena, File, Loader};
use jaq_core::{Compiler, Ctx, Vars, data, unwrap_valr};
use jaq_json::Val;
use serde::Deserialize as _;
use serde_json::Value;

use crate::source::Segment;

/// What a string is, once looked at as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classified<'a> {
    /// A plain string, kept as it is.
    Literal,
    /// A whole-string `${ ... }`. Holds the jq source between the braces, trimmed.
    Expression(&'a str),
}

/// What can go wrong with an expression.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExprError {
    /// A `${` that is not the whole string.
    #[error(
        "embedded expressions are not supported: {text:?}; make the whole string an expression, \
         for example `${{ \"text \\(.field)\" }}`"
    )]
    Embedded { text: String },
    /// The expression does not parse or compile.
    #[error("invalid expression `{source_text}`: {message}")]
    Compile {
        source_text: String,
        message: String,
    },
    /// The expression failed while running.
    #[error("expression `{source_text}` failed: {message}")]
    Eval {
        source_text: String,
        message: String,
    },
    /// The expression finished without yielding a value.
    #[error("expression `{source_text}` produced no value")]
    NoValue { source_text: String },
    /// A value cannot be passed to or taken from jq.
    #[error("expression `{source_text}`: {message}")]
    Value {
        source_text: String,
        message: String,
    },
    /// A condition (`if`, `when`) that is not a whole-string `${ ... }` expression.
    #[error("condition {text:?} must be a `${{ ... }}` expression")]
    NotAnExpression { text: String },
    /// A condition that yielded something other than `true` or `false`.
    #[error("condition `{source_text}` must evaluate to true or false, got {got}")]
    NotBoolean {
        source_text: String,
        /// The JSON type of the value: `null`, `string`, `number`, `array` or `object`.
        got: &'static str,
    },
}

/// A place in a workflow where an expression may stand. Serverless Workflow 1.0 fixes which
/// runtime variables exist at each place; the parser and the engine both read this table.
/// `$secrets`, `$runtime` and `$authorization` are never declared, so using them is a compile
/// error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    /// The workflow's `input.from`.
    WorkflowInput,
    /// A task's `input.from`.
    TaskInput,
    /// A task definition: `with.prompt`, `with.cwd`, `run.shell.arguments`,
    /// `run.shell.environment`, and `metadata.path`, `with.query` and `with.body` of
    /// `call: http`.
    TaskDefinition,
    /// A task's `output.as`.
    TaskOutput,
    /// A task's `export.as`.
    TaskExport,
    /// The workflow's `output.as`.
    WorkflowOutput,
    /// A condition: a task's `if` or a switch case's `when`.
    Condition,
    /// A `for` loop's `while` condition. Same variables as [`Site::Condition`]; the loop's own
    /// variables are added by the caller (see [`scoped_vars`]).
    LoopWhile,
}

/// The variables of `site` plus `extra` ones in scope (loop variables, `$error`), each with the
/// leading `$`. Pass the result to [`check`] or [`check_value`].
#[must_use]
pub fn scoped_vars(site: Site, extra: &[String]) -> Vec<&str> {
    site.vars()
        .iter()
        .copied()
        .chain(extra.iter().map(String::as_str))
        .collect()
}

impl Site {
    /// The variable names (with the leading `$`) that exist at this site.
    #[must_use]
    pub fn vars(self) -> &'static [&'static str] {
        match self {
            Site::WorkflowInput => &["$workflow"],
            Site::TaskInput | Site::Condition | Site::LoopWhile => {
                &["$context", "$task", "$workflow"]
            }
            Site::TaskDefinition | Site::TaskOutput => {
                &["$context", "$input", "$task", "$workflow"]
            }
            Site::TaskExport => &["$context", "$input", "$output", "$task", "$workflow"],
            Site::WorkflowOutput => &["$context", "$workflow"],
        }
    }
}

/// Longest runtime message kept, in characters.
const MAX_MESSAGE_CHARS: usize = 200;

/// Look at a string as a whole. See the module docs for the rule.
///
/// This is the hand-written form of `^\s*\$\{.+\}\s*$`, where `.` also matches a newline.
///
/// # Errors
///
/// [`ExprError::Embedded`] when the string holds `${` but is not one whole expression.
pub fn classify(s: &str) -> Result<Classified<'_>, ExprError> {
    let t = s.trim();
    if t.len() >= 4 && t.starts_with("${") && t.ends_with('}') {
        return Ok(Classified::Expression(t[2..t.len() - 1].trim()));
    }
    if s.contains("${") {
        return Err(ExprError::Embedded { text: s.to_owned() });
    }
    Ok(Classified::Literal)
}

/// Parse and compile an expression without running it. `vars` are the variable names that
/// exist at this site, with or without the leading `$`.
///
/// # Errors
///
/// [`ExprError::Compile`] when the source does not parse or compile.
pub fn check(source: &str, vars: &[&str]) -> Result<(), ExprError> {
    compile_and(source, vars, |_, _| Ok(()))
}

/// Run an expression with `dot` as `.` and the given named variables, and return its first
/// value.
///
/// # Errors
///
/// [`ExprError::Compile`] when the source does not compile, [`ExprError::Eval`] when it fails at
/// run time, [`ExprError::NoValue`] when it yields nothing and [`ExprError::Value`] when a value
/// cannot cross into or out of jq.
pub fn evaluate(source: &str, dot: &Value, vars: &[(&str, Value)]) -> Result<Value, ExprError> {
    let names: Vec<&str> = vars.iter().map(|(n, _)| *n).collect();
    compile_and(source, &names, |filter, source| {
        let value_err = |message: String| ExprError::Value {
            source_text: source.to_owned(),
            message,
        };
        let input = to_val(dot).map_err(value_err)?;
        let mut values = Vec::with_capacity(vars.len());
        for (name, v) in vars {
            let v = to_val(v).map_err(|e| value_err(format!("variable ${name}: {e}")))?;
            values.push(v);
        }
        let ctx = Ctx::<data::JustLut<Val>>::new(&filter.lut, Vars::new(values));
        match filter.id.run((ctx, input)).map(unwrap_valr).next() {
            None => Err(ExprError::NoValue {
                source_text: source.to_owned(),
            }),
            Some(Err(e)) => Err(ExprError::Eval {
                source_text: source.to_owned(),
                message: scrub(&error_text(e)),
            }),
            Some(Ok(v)) => from_val(&v).map_err(value_err),
        }
    })
}

/// Split a condition string into its jq source. A condition (a task `if`, a switch case `when`)
/// must be a whole-string `${ ... }` expression; a plain string is an error, so a typo such as
/// `if: "false"` cannot pass for a condition.
fn condition_source(text: &str) -> Result<&str, ExprError> {
    match classify(text)? {
        Classified::Expression(src) => Ok(src),
        Classified::Literal => Err(ExprError::NotAnExpression {
            text: text.to_owned(),
        }),
    }
}

/// Check a condition without running it: it must be a whole-string `${ ... }` expression that
/// compiles with the variables of [`Site::Condition`] (`$context`, `$task`, `$workflow`).
///
/// # Errors
///
/// [`ExprError::NotAnExpression`] for a plain string, [`ExprError::Embedded`] for an embedded
/// `${`, [`ExprError::Compile`] when it does not compile (including an undeclared variable).
pub fn check_condition(text: &str) -> Result<(), ExprError> {
    check_condition_in(text, Site::Condition, &[])
}

/// Like [`check_condition`], for the condition `site` ([`Site::Condition`] or
/// [`Site::LoopWhile`]) with `extra` variables in scope (each with the leading `$`).
///
/// # Errors
///
/// The same as [`check_condition`].
pub fn check_condition_in(text: &str, site: Site, extra: &[String]) -> Result<(), ExprError> {
    check(condition_source(text)?, &scoped_vars(site, extra))
}

/// Evaluate a condition (a task `if`, a switch case `when`) to a boolean.
///
/// The rule: `text` must be a whole-string `${ ... }` expression, and the first value it yields
/// must be the JSON `true` or `false`. Any other value (null, string, number, array, object) is
/// [`ExprError::NotBoolean`]; nothing is coerced. `vars` should be the variables of
/// [`Site::Condition`].
///
/// # Errors
///
/// [`ExprError::NotAnExpression`] for a plain string, [`ExprError::NotBoolean`] for a
/// non-boolean result, and any error of [`evaluate`].
pub fn evaluate_condition(
    text: &str,
    dot: &Value,
    vars: &[(&str, Value)],
) -> Result<bool, ExprError> {
    let source = condition_source(text)?;
    match evaluate(source, dot, vars)? {
        Value::Bool(b) => Ok(b),
        other => Err(ExprError::NotBoolean {
            source_text: source.to_owned(),
            got: json_type(&other),
        }),
    }
}

/// Evaluate a whole-string `${ ... }` expression (the `in` of a `for`) to its first value.
///
/// # Errors
///
/// [`ExprError::NotAnExpression`] for a plain string, and any error of [`evaluate`].
pub fn evaluate_whole(text: &str, dot: &Value, vars: &[(&str, Value)]) -> Result<Value, ExprError> {
    evaluate(condition_source(text)?, dot, vars)
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Check every string in a JSON value: embedded expressions and invalid expressions are errors.
///
/// # Errors
///
/// The first [`ExprError::Embedded`] or [`ExprError::Compile`] found.
pub fn check_value(value: &Value, vars: &[&str]) -> Result<(), ExprError> {
    check_value_located(value, vars).map_err(|(_, error)| error)
}

/// [`check_value`], with the way from `value` to the string that is wrong.
pub(crate) fn check_value_located(
    value: &Value,
    vars: &[&str],
) -> Result<(), (Vec<Segment>, ExprError)> {
    // The path is built only on the way out of a failure, from the string up.
    let under = |segment, (mut path, error): (Vec<Segment>, ExprError)| {
        path.insert(0, segment);
        (path, error)
    };
    match value {
        Value::String(s) => match classify(s) {
            Ok(Classified::Literal) => Ok(()),
            Ok(Classified::Expression(src)) => check(src, vars).map_err(|e| (Vec::new(), e)),
            Err(e) => Err((Vec::new(), e)),
        },
        Value::Array(items) => items.iter().enumerate().try_for_each(|(index, item)| {
            check_value_located(item, vars).map_err(|e| under(Segment::Index(index), e))
        }),
        Value::Object(map) => map.iter().try_for_each(|(key, item)| {
            check_value_located(item, vars).map_err(|e| under(Segment::Key(key.clone()), e))
        }),
        _ => Ok(()),
    }
}

/// Replace every expression string in a JSON value by its result. Literals and other values
/// are kept. Recurses into arrays and object values (not keys).
///
/// # Errors
///
/// The first error from [`classify`] or [`evaluate`].
pub fn resolve_value(
    value: &Value,
    dot: &Value,
    vars: &[(&str, Value)],
) -> Result<Value, ExprError> {
    Ok(match value {
        Value::String(s) => match classify(s)? {
            Classified::Literal => value.clone(),
            Classified::Expression(src) => evaluate(src, dot, vars)?,
        },
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| resolve_value(v, dot, vars))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| Ok((k.clone(), resolve_value(v, dot, vars)?)))
                .collect::<Result<_, ExprError>>()?,
        ),
        _ => value.clone(),
    })
}

/// A compiled jq filter over [`Val`].
type Filter = jaq_core::compile::Filter<jaq_core::Native<data::JustLut<Val>>>;

/// Definitions that call a native filter we do not load, and the definitions built on them.
/// Loading one would be a compile error for every expression.
const REMOVED_DEFS: &[&str] = &[
    // stderr and halt
    "stderr",
    "debug",
    "halt",
    "halt_error",
    // regex
    "capture_of_match",
    "test",
    "scan_",
    "match",
    "capture",
    "splits",
    "sub",
    "gsub",
    "scan",
    // time
    "todate",
    "fromdate",
    // math
    "logb",
    "significand",
    "pow10",
    "drem",
    "nexttoward",
    "scalb",
    "gamma",
    // format
    "@html",
    "@htmld",
    "@uri",
    "@urid",
    "@base64",
    "@base64d",
];

/// Natives of `jaq-std` that stay out although they are in its base set.
const REMOVED_FUNS: &[&str] = &["halt"];

fn compile_and<T>(
    source: &str,
    vars: &[&str],
    run: impl FnOnce(&Filter, &str) -> Result<T, ExprError>,
) -> Result<T, ExprError> {
    let compile_err = |message: String| ExprError::Compile {
        source_text: source.to_owned(),
        message,
    };

    // `split/2` is the regex form; `split/1` stays.
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs())
        .filter(|d| {
            let removed =
                REMOVED_DEFS.contains(&d.name) || (d.name == "split" && d.args.len() == 2);
            !removed
        });
    let funs = jaq_core::funs::<data::JustLut<Val>>()
        .chain(jaq_std::base_funs::<data::JustLut<Val>>())
        .chain(jaq_json::funs::<data::JustLut<Val>>())
        .filter(|(name, _, _)| !REMOVED_FUNS.contains(name));

    let var_names: Vec<String> = vars
        .iter()
        .map(|v| format!("${}", v.trim_start_matches('$')))
        .collect();

    // `import "x" as $x;` would bind a data file as a variable and is not read through the
    // loader's read function, so it is refused here by the first token.
    if let Ok(tokens) = Lexer::new(source).lex()
        && let Some(Token(word, Tok::Word)) = tokens.first()
        && matches!(*word, "import" | "include" | "module")
    {
        return Err(compile_err(
            "modules, `import` and `include` are not supported".to_owned(),
        ));
    }

    let arena = Arena::default();
    let loader = Loader::new(defs);
    let modules = loader
        .load(
            &arena,
            File {
                code: source,
                path: (),
            },
        )
        .map_err(|errs| compile_err(load_errors(&errs)))?;
    let filter = Compiler::default()
        .with_funs(funs)
        .with_global_vars(var_names.iter().map(String::as_str))
        .compile(modules)
        .map_err(|errs| compile_err(compile_errors(&errs)))?;
    run(&filter, source)
}

fn load_errors(errs: &jaq_core::load::Errors<&str, ()>) -> String {
    use jaq_core::load::Error;
    let mut out = Vec::new();
    for (_, err) in errs {
        match err {
            Error::Io(items) => {
                for (path, msg) in items {
                    out.push(format!("cannot load module {path:?}: {msg}"));
                }
            }
            Error::Lex(items) => {
                for (expect, found) in items {
                    out.push(format!(
                        "expected {}, found {}",
                        expect.as_str_lossy(),
                        fragment(found)
                    ));
                }
            }
            Error::Parse(items) => {
                for (expect, found) in items {
                    out.push(format!(
                        "expected {}, found {}",
                        expect.as_str(),
                        fragment(found)
                    ));
                }
            }
        }
    }
    out.join("; ")
}

fn compile_errors(errs: &jaq_core::compile::Errors<&str, ()>) -> String {
    let mut out = Vec::new();
    for (_, items) in errs {
        for (name, undefined) in items {
            out.push(match undefined {
                Undefined::Filter(arity) => format!("undefined filter {name}/{arity}"),
                other => format!("undefined {} {name}", other.as_str()),
            });
        }
    }
    out.join("; ")
}

/// Quote the offending piece of source, shortened.
fn fragment(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return "end of input".to_owned();
    }
    let short: String = s.chars().take(40).collect();
    if short.len() < s.len() {
        format!("`{short}...`")
    } else {
        format!("`{short}`")
    }
}

/// Lexer expectations have a `&'static str` description, but `Delim` carries the delimiter.
trait ExpectText {
    fn as_str_lossy(&self) -> &'static str;
}

impl ExpectText for jaq_core::load::lex::Expect<&str> {
    fn as_str_lossy(&self) -> &'static str {
        use jaq_core::load::lex::Expect;
        match self {
            Expect::Delim("(") => "closing parenthesis",
            Expect::Delim("[") => "closing bracket",
            Expect::Delim("{") => "closing brace",
            Expect::Delim("\"") => "closing quote",
            Expect::Delim(_) => "closing delimiter",
            Expect::Digit => "digit",
            Expect::Ident => "identifier",
            Expect::Escape => "string escape sequence",
            Expect::Unicode => "4-digit hexadecimal code point",
            _ => "token",
        }
    }
}

/// The text of a runtime error. A string error value (from `error("...")`) is used raw.
fn error_text(e: jaq_core::Error<Val>) -> String {
    match e.into_val() {
        Val::TStr(b) => String::from_utf8_lossy(&b).into_owned(),
        other => other.to_string(),
    }
}

/// Keep data out of runtime messages. jaq's type errors read `cannot use <value> as <type>`,
/// `cannot index <value> with <value>` and so on; the values are dropped. Everything else is
/// cut to [`MAX_MESSAGE_CHARS`].
fn scrub(msg: &str) -> String {
    if let Some(rest) = msg.strip_prefix("cannot use ") {
        return match rest.rfind(" as ") {
            Some(i) => format!("cannot use a value as {}", &rest[i + 4..]),
            None => "cannot use a value here".to_owned(),
        };
    }
    if msg.starts_with("cannot calculate ") {
        return "cannot calculate with these values".to_owned();
    }
    if msg.starts_with("cannot index ") {
        return "cannot index a value with another value".to_owned();
    }
    if msg.starts_with("invalid path expression") {
        return "invalid path expression".to_owned();
    }
    if msg.starts_with("cannot parse ") {
        return "cannot parse a value as JSON".to_owned();
    }
    // Any other `cannot ...` message (for example `cannot convert <value> to bytes`) may carry
    // data.
    if msg.starts_with("cannot ") {
        return "cannot apply the operation to a value".to_owned();
    }
    let short: String = msg.chars().take(MAX_MESSAGE_CHARS).collect();
    if short.len() < msg.len() {
        format!("{short}...")
    } else {
        short
    }
}

fn to_val(v: &Value) -> Result<Val, String> {
    Val::deserialize(v).map_err(|e| e.to_string())
}

fn from_val(v: &Val) -> Result<Value, String> {
    use jaq_json::Num;
    Ok(match v {
        Val::Null => Value::Null,
        Val::Bool(b) => Value::Bool(*b),
        Val::Num(Num::Int(i)) => Value::from(*i as i64),
        Val::Num(Num::Float(f)) => {
            // jq prints NaN and infinities as null.
            serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number)
        }
        Val::Num(n) => {
            let text = n.to_string();
            text.parse::<serde_json::Number>()
                .map(Value::Number)
                .or_else(|_| {
                    text.parse::<f64>()
                        .ok()
                        .and_then(serde_json::Number::from_f64)
                        .map(Value::Number)
                        .ok_or_else(|| "number out of range".to_owned())
                })?
        }
        Val::TStr(b) | Val::BStr(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
        Val::Arr(items) => Value::Array(items.iter().map(from_val).collect::<Result<_, _>>()?),
        Val::Obj(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map.iter() {
                // A non-string key is rendered as text, so keys that render alike collide
                // (deterministic: the last one wins).
                let key = match k {
                    Val::TStr(b) | Val::BStr(b) => String::from_utf8_lossy(b).into_owned(),
                    other => other.to_string(),
                };
                out.insert(key, from_val(v)?);
            }
            Value::Object(out)
        }
    })
}

#[cfg(test)]
mod tests;
