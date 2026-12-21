//! The typed workflow model: the Workcell subset of Serverless Workflow (ADR-0008).
//!
//! Expressions (`if`, `when`, `each`, `in`, `at`) are kept as opaque strings and never evaluated.
//! The data-flow expressions (`input.from`, `output.as`, `export.as`, `with.prompt`, `with.cwd`)
//! are checked at parse time (see [`crate::expr`]) and kept as written.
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
    /// The sibling `do` list run per item. Never empty.
    pub tasks: Vec<Task>,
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
