//! The typed workflow model: the Workcell subset of Serverless Workflow (ADR-0008).
//!
//! Conditions (`if`, `when`, `while`) and `for.in` are kept as written; the engine evaluates them
//! at run time. The data-flow expressions (`input.from`, `output.as`, `export.as`, `with.prompt`,
//! `with.cwd`, the arguments and environment values of a `run` task, and the `metadata.path`,
//! `with.query` and `with.body` values of a `call: http` task) are checked at parse time (see
//! [`crate::expr`]) and kept as written.
//!
//! Every data-flow field is optional and skipped when absent, so a workflow that uses none of them
//! serialises exactly as it did before they existed (the event log compares that JSON on resume).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A validated workflow document.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Workflow {
    /// The `document` header.
    pub document: Document,
    /// The top-level task list. Never empty.
    pub tasks: Vec<Task>,
    /// `input.from`: transforms the run input into the first task's input. A whole-string
    /// expression, or a mapping or list with expressions inside.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_from: Option<Value>,
    /// `output.as`: transforms the last task's output into the workflow output. Same form as
    /// `input_from`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_as: Option<Value>,
}

/// The `document` header of a workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Document {
    /// DSL version, a 1.x version string.
    pub dsl: String,
    /// Namespace of the workflow.
    pub namespace: String,
    /// Name of the workflow.
    pub name: String,
    /// Version of the workflow.
    pub version: String,
    /// Optional human title.
    pub title: Option<String>,
    /// Optional human summary.
    pub summary: Option<String>,
}

/// One named task in a task list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Task {
    /// Task name, unique within its list.
    pub name: String,
    /// Optional `if` expression; the task is skipped when it is false.
    pub condition: Option<String>,
    /// Optional `then` flow directive that overrides the default flow.
    pub then: Option<FlowDirective>,
    /// What the task does.
    pub kind: TaskKind,
    /// `input.from`: transforms the task input before the task runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_from: Option<Value>,
    /// `output.as`: transforms the task output before it flows on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_as: Option<Value>,
    /// `export.as`: the new value of the shared `$context`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_as: Option<Value>,
}

/// Where flow goes after a task or a switch case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FlowDirective {
    /// Go on with the next task in the list.
    Continue,
    /// Leave the current task list.
    Exit,
    /// End the whole workflow.
    End,
    /// Jump to the task with this name in the same list.
    Task(String),
}

/// The kinds of task the subset accepts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum TaskKind {
    /// `call: agent-session`, run an agent step.
    AgentSession(AgentSession),
    /// `do`, a nested task list run in sequence.
    Do(Vec<Task>),
    /// `fork`, branches run in parallel.
    Fork(Vec<Task>),
    /// `for`, run a task list once per item.
    For(ForTask),
    /// `switch`, pick a flow directive.
    Switch(Vec<SwitchCase>),
    /// `set`, compute a value. Either an object whose strings may be whole-string `${ }`
    /// expressions, or one `${ }` expression string. Kept as written.
    Set(Value),
    /// `listen`, wait for the approval event.
    Listen(Listen),
    /// `wait`, pause for a duration.
    Wait(Duration),
    /// `try` / `catch`, with optional retry.
    Try(TryTask),
    /// `run: shell`, run a command step.
    Run(RunShell),
    /// `call: http`, an HTTP call made by the engine itself.
    Http(HttpCall),
}

/// A `call: http` task, with its sibling `timeout` and `metadata` (ADR-0040).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HttpCall {
    /// `with.method`.
    pub method: HttpMethod,
    /// The endpoint name of `with.endpoint`.
    pub endpoint: String,
    /// The path template of `with.endpoint`, as written, starting with `/`.
    pub path: String,
    /// `metadata.path`: placeholder name to value, as written: a whole number, a literal or a
    /// whole-string expression.
    pub path_values: BTreeMap<String, Value>,
    /// `with.query`, as written: each value a number, a boolean, a literal or a whole-string
    /// expression.
    pub query: BTreeMap<String, Value>,
    /// `with.headers`: literal values under names in lower case.
    pub headers: BTreeMap<String, String>,
    /// `with.body`, as written. `body: null` is a body; a missing key is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// `with.output`: what the step's output holds.
    pub output: HttpOutput,
    /// `timeout.after`: optional limit on how long the call may take.
    pub timeout: Option<Duration>,
    /// `metadata.nonSuccess`: what a status outside 200 to 299 means.
    pub non_success: NonSuccess,
    /// `metadata.onResume`: what happens to a write whose outcome is unknown.
    pub on_resume: OnResume,
}

/// What `with.method` may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpMethod {
    /// `get`.
    Get,
    /// `post`.
    Post,
    /// `patch`.
    Patch,
    /// `put`.
    Put,
    /// `delete`.
    Delete,
}

/// What `with.output` may ask for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpOutput {
    /// The response body.
    #[default]
    Content,
    /// The status, the headers and the body.
    Response,
}

/// What `metadata.nonSuccess` may ask for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NonSuccess {
    /// The step fails.
    #[default]
    Fail,
    /// Any status is a normal result.
    Result,
}

/// What `metadata.onResume` may ask for (ADR-0040, section 6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnResume {
    /// A write whose outcome is unknown is not sent again. A `get` always runs again. A workflow
    /// gets this by leaving the key out.
    #[default]
    Hold,
    /// The call is sent again, for a call that is safe to repeat.
    Rerun,
}

/// A `run: shell` task, with its sibling `timeout` and `metadata`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunShell {
    /// `run.shell.command`: the script text. Always a literal, never an expression, so run
    /// values cannot become script text.
    pub command: String,
    /// `run.shell.arguments`, as written: each a literal or a whole-string expression.
    pub arguments: Vec<String>,
    /// `run.shell.environment`: variable name to value, as written: each value a literal or a
    /// whole-string expression.
    pub environment: BTreeMap<String, String>,
    /// `timeout.after`: optional limit on how long the command may run.
    pub timeout: Option<Duration>,
    /// `metadata.nonZeroExit`: what a non-zero exit status means.
    pub non_zero_exit: NonZeroExit,
    /// `metadata.profile`: the sandbox profile the command runs under. Skipped when it is the
    /// default, so a stored workflow from before the field existed compares equal on resume.
    #[serde(skip_serializing_if = "SandboxProfile::is_workspace")]
    pub profile: SandboxProfile,
}

/// What `metadata.profile` of a `run` task may ask for (ADR-0037, D1 and D2). An agent step has
/// no profile key: its step kind decides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxProfile {
    /// The command step's own sandbox.
    #[default]
    Workspace,
    /// The sandbox that reaches the git route and nothing else.
    ForgeGit,
}

impl SandboxProfile {
    /// Whether this is the default, `workspace`.
    #[must_use]
    pub fn is_workspace(&self) -> bool {
        *self == Self::Workspace
    }
}

/// What `metadata.nonZeroExit` may ask for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NonZeroExit {
    /// The step fails.
    #[default]
    Fail,
    /// The exit status is part of the step's result.
    Result,
}

/// A `call: agent-session:<semver>@default` task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSession {
    /// Version of the `agent-session` function.
    pub function_version: SemVer,
    /// `with.agent`: name of the agent definition.
    pub agent: String,
    /// `with.prompt`: the prompt text, as written: a literal or a whole-string expression.
    pub prompt: String,
    /// `with.cwd`: working directory for the session, as written: a literal or a whole-string
    /// expression.
    pub cwd: String,
    /// `with.session`: optional session name, to continue an earlier session.
    pub session: Option<String>,
    /// `with.permissions`: tool-call kind to action (ADR-0013). May only narrow the agent's.
    pub permissions: BTreeMap<PermissionKind, PermissionAction>,
    /// `with.result`: ask for the agent's reply to be read as JSON as well as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ResultFormat>,
}

/// What `with.result` may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultFormat {
    /// Also extract a JSON value from the agent's reply.
    Json,
}

/// A `major.minor.patch` version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SemVer {
    /// Major number.
    pub major: u64,
    /// Minor number.
    pub minor: u64,
    /// Patch number.
    pub patch: u64,
}

/// An ACP tool-call kind, as listed in ADR-0013.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionKind {
    /// Read files.
    Read,
    /// Search.
    Search,
    /// Edit files.
    Edit,
    /// Delete files.
    Delete,
    /// Move files.
    Move,
    /// Execute commands.
    Execute,
    /// Fetch from the network.
    Fetch,
    /// Think.
    Think,
    /// Anything else.
    Other,
}

/// What to do with a tool call of some kind. Ordered `Deny < Ask < Allow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionAction {
    /// Refuse.
    Deny,
    /// Ask a human.
    Ask,
    /// Allow.
    Allow,
}

/// A `for` task.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ForTask {
    /// `for.each`: name of the loop variable.
    pub each: String,
    /// `for.in`: expression giving the items.
    pub in_: String,
    /// `for.at`: optional name of the index variable.
    pub at: Option<String>,
    /// The sibling `while` condition, checked before every pass: the loop stops when it is false.
    #[serde(rename = "while", skip_serializing_if = "Option::is_none")]
    pub while_: Option<String>,
    /// The sibling `do` list run per item. Never empty.
    pub tasks: Vec<Task>,
}

/// The name of the index variable when `for.at` is not given.
pub const DEFAULT_AT: &str = "index";

impl ForTask {
    /// The name of the index variable (without `$`): `for.at`, or `index` when absent.
    #[must_use]
    pub fn at_name(&self) -> &str {
        self.at.as_deref().unwrap_or(DEFAULT_AT)
    }
}

/// One case of a `switch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SwitchCase {
    /// Case name.
    pub name: String,
    /// Optional `when` expression; a case without it always matches.
    pub when: Option<String>,
    /// Where to go when the case matches.
    pub then: FlowDirective,
}

/// A `listen` task for the single approval event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listen {
    /// `listen.to.one.with.type`: the event type to wait for.
    pub event_type: String,
}

/// A `wait` duration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Duration {
    /// An ISO 8601 duration, kept as written.
    Iso8601(String),
    /// Inline parts. At least one is set.
    Parts(DurationParts),
}

/// Inline duration parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DurationParts {
    /// Days.
    pub days: Option<u64>,
    /// Hours.
    pub hours: Option<u64>,
    /// Minutes.
    pub minutes: Option<u64>,
    /// Seconds.
    pub seconds: Option<u64>,
    /// Milliseconds.
    pub milliseconds: Option<u64>,
}

/// Why a model [`Duration`] cannot become a [`std::time::Duration`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DurationError {
    /// The ISO 8601 text is not a duration the parser accepts.
    #[error("`{text}` is not an ISO 8601 duration: {problem}")]
    Invalid {
        /// The text as written.
        text: String,
        /// What is wrong with it.
        problem: &'static str,
    },
    /// The duration is longer than a [`std::time::Duration`] can hold.
    #[error("duration is too long to represent")]
    Overflow,
}

const SECS_PER_MINUTE: u64 = 60;
const SECS_PER_HOUR: u64 = 3_600;
const SECS_PER_DAY: u64 = 86_400;

impl TryFrom<&Duration> for std::time::Duration {
    type Error = DurationError;

    /// Years count as 365 days, months as 30 days and weeks as 7 days, since the text has no
    /// calendar to measure them against. A fraction of a second keeps up to nine digits.
    fn try_from(value: &Duration) -> Result<Self, DurationError> {
        match value {
            Duration::Iso8601(text) => iso8601_to_std(text),
            Duration::Parts(parts) => parts_to_std(parts),
        }
    }
}

fn parts_to_std(parts: &DurationParts) -> Result<std::time::Duration, DurationError> {
    let mut secs: u64 = 0;
    for (count, unit) in [
        (parts.days, SECS_PER_DAY),
        (parts.hours, SECS_PER_HOUR),
        (parts.minutes, SECS_PER_MINUTE),
        (parts.seconds, 1),
    ] {
        let part = count
            .unwrap_or(0)
            .checked_mul(unit)
            .ok_or(DurationError::Overflow)?;
        secs = secs.checked_add(part).ok_or(DurationError::Overflow)?;
    }
    std::time::Duration::from_secs(secs)
        .checked_add(std::time::Duration::from_millis(
            parts.milliseconds.unwrap_or(0),
        ))
        .ok_or(DurationError::Overflow)
}

fn iso8601_to_std(text: &str) -> Result<std::time::Duration, DurationError> {
    if let Some(problem) = crate::parse::iso8601_duration_problem(text) {
        return Err(DurationError::Invalid {
            text: text.to_owned(),
            problem,
        });
    }
    // The text is well formed now: `P`, then `<number><unit>` runs, with `T` before the time
    // part.
    let mut secs: u64 = 0;
    let mut nanos: u32 = 0;
    let mut in_time = false;
    let mut number = String::new();
    for ch in text.chars().skip(1) {
        let unit = match (ch, in_time) {
            ('T', _) => {
                in_time = true;
                continue;
            }
            ('0'..='9' | '.', _) => {
                number.push(ch);
                continue;
            }
            ('Y', false) => 365 * SECS_PER_DAY,
            ('M', false) => 30 * SECS_PER_DAY,
            ('W', false) => 7 * SECS_PER_DAY,
            ('D', false) => SECS_PER_DAY,
            ('H', true) => SECS_PER_HOUR,
            ('M', true) => SECS_PER_MINUTE,
            _ => 1, // `S`; the validator allows nothing else here
        };
        let (whole, fraction) = number.split_once('.').unwrap_or((number.as_str(), ""));
        let count: u64 = whole.parse().map_err(|_| DurationError::Overflow)?;
        let part = count.checked_mul(unit).ok_or(DurationError::Overflow)?;
        secs = secs.checked_add(part).ok_or(DurationError::Overflow)?;
        if !fraction.is_empty() {
            // Only seconds carry a fraction. Keep nine digits, padded on the right.
            let digits: String = fraction
                .chars()
                .chain(std::iter::repeat('0'))
                .take(9)
                .collect();
            nanos = digits.parse().map_err(|_| DurationError::Overflow)?;
        }
        number.clear();
    }
    Ok(std::time::Duration::new(secs, nanos))
}

/// A `try` task with its `catch` block.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TryTask {
    /// The guarded task list. Never empty.
    pub tasks: Vec<Task>,
    /// What to do when a guarded task fails.
    pub catch: Catch,
}

/// A `catch` block. At least one of `retry` and `tasks` is set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Catch {
    /// Retry policy.
    pub retry: Option<Retry>,
    /// Task list to run after the retries are used up. Never empty when set.
    pub tasks: Option<Vec<Task>>,
}

/// A retry policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Retry {
    /// `limit.attempt.count`: how many attempts. Positive.
    pub attempts: u64,
    /// Optional delay between attempts.
    pub delay: Option<Duration>,
}

#[cfg(test)]
mod tests {
    use std::time::Duration as Std;

    use super::*;

    fn iso(text: &str) -> Result<Std, DurationError> {
        Std::try_from(&Duration::Iso8601(text.to_owned()))
    }

    #[test]
    fn iso_durations_convert() {
        assert_eq!(iso("PT1S"), Ok(Std::from_secs(1)));
        assert_eq!(iso("PT1.5S"), Ok(Std::from_millis(1500)));
        assert_eq!(iso("PT0.25S"), Ok(Std::from_millis(250)));
        assert_eq!(
            iso("P1DT2H3M4S"),
            Ok(Std::from_secs(86_400 + 7_200 + 180 + 4))
        );
        assert_eq!(iso("P1W"), Ok(Std::from_hours(7 * 24)));
        assert_eq!(iso("PT90M"), Ok(Std::from_mins(90)));
        // Years and months have fixed lengths here: 365 and 30 days.
        assert_eq!(iso("P1Y1M"), Ok(Std::from_hours(395 * 24)));
        // `M` is minutes after `T`, months before it.
        assert_eq!(iso("PT1M"), Ok(Std::from_secs(60)));
        assert_eq!(iso("PT0S"), Ok(Std::ZERO));
    }

    #[test]
    fn iso_durations_refuse_what_the_parser_refuses() {
        for bad in [
            "", "1S", "P", "PT", "P1S", "PT1D", "PT1.S", "P1.5D", "PT1S1M",
        ] {
            assert!(
                matches!(iso(bad), Err(DurationError::Invalid { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn iso_overflow_is_an_error() {
        assert_eq!(iso("P99999999999999999999D"), Err(DurationError::Overflow));
        assert_eq!(iso("PT18446744073709551615H"), Err(DurationError::Overflow));
        assert_eq!(iso("P18446744073709551615D"), Err(DurationError::Overflow));
    }

    #[test]
    fn parts_convert_including_milliseconds() {
        let parts = |f: fn(&mut DurationParts)| {
            let mut p = DurationParts::default();
            f(&mut p);
            Std::try_from(&Duration::Parts(p))
        };
        assert_eq!(
            parts(|p| p.milliseconds = Some(250)),
            Ok(Std::from_millis(250))
        );
        assert_eq!(
            parts(|p| p.milliseconds = Some(2_500)),
            Ok(Std::from_millis(2_500))
        );
        assert_eq!(
            parts(|p| {
                p.days = Some(1);
                p.hours = Some(1);
                p.minutes = Some(1);
                p.seconds = Some(1);
                p.milliseconds = Some(1);
            }),
            Ok(Std::new(86_400 + 3_600 + 60 + 1, 1_000_000))
        );
        assert_eq!(
            parts(|p| p.days = Some(u64::MAX)),
            Err(DurationError::Overflow)
        );
        assert_eq!(
            parts(|p| {
                p.days = Some(u64::MAX / 86_400);
                p.hours = Some(u64::MAX / 3_600);
            }),
            Err(DurationError::Overflow)
        );
    }

    #[test]
    fn at_defaults_to_index() {
        let mut task = ForTask {
            each: "x".into(),
            in_: "${ . }".into(),
            at: None,
            while_: None,
            tasks: vec![],
        };
        assert_eq!(task.at_name(), "index");
        task.at = Some("i".into());
        assert_eq!(task.at_name(), "i");
    }
}
