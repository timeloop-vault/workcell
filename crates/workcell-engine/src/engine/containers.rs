//! Container tasks: `do`, `for` and `try`, from entry to the end of their lists.

use serde_json::{Value, json};
use workcell_workflow::path::for_pass_path;

use super::failure::Failure;
use super::walk::{Frame, Next, RunCtx, apply_flow, next_attempt, task_input};
use super::{EngineError, LocalEngine, step_event};
use crate::events::{ForStarted, StepStarted};
use crate::executor::{StepError, StepExecutor};
use crate::expr::{self, Site};
use crate::model::{FlowDirective, ForTask, Task, TryTask};

/// A `try` task while one of its lists runs: the guarded body (attempt `attempt`) or `catch.do`.
/// A failure that reaches [`LocalEngine::settle`] unwinds the stack to the nearest body frame.
pub(super) struct TryState<'a> {
    /// The `try` task, its path and its transformed input (the input of every attempt and of
    /// `catch.do`).
    pub(super) container: Container<'a>,
    pub(super) spec: &'a TryTask,
    /// The number of the running attempt, 0 for the first try.
    pub(super) attempt: u32,
    /// True while the list on the frame is `catch.do`; a failure there is not caught by this try.
    pub(super) in_catch: bool,
    /// The loop variables in scope when the try began, restored when an attempt is abandoned.
    pub(super) saved: Vec<(String, Value)>,
}

/// A `for` loop between its passes. The walk keeps it on the frame of the running pass; when the
/// pass is over, [`LocalEngine::advance_loop`] starts the next one or ends the loop.
pub(super) struct LoopState<'a> {
    /// The `for` task, its path and its transformed input.
    container: Container<'a>,
    spec: &'a ForTask,
    /// The items of `for.in`, read once at loop entry.
    items: Vec<Value>,
    /// The index of the next item, that is the number of the next pass.
    next: usize,
    /// The loop variables in scope before the loop began, restored when it ends.
    saved: Vec<(String, Value)>,
}

/// A container task (`do`, or `for`) whose list the walk is inside.
pub(super) struct Container<'a> {
    pub(super) task: &'a Task,
    /// The container's own step path.
    pub(super) path: String,
    /// The container's transformed input (`input.from` applied): what its first inner task
    /// receives, and `$input` when its `output.as` and `export.as` run.
    pub(super) input: Value,
}

impl<X: StepExecutor> LocalEngine<X> {
    /// Enter a container task: apply its `input.from` to the raw input. The result is the raw
    /// input of its first inner task and its own `$input`. Nothing is recorded on success; a
    /// broken expression fails a step on the container's path, as a broken `if` does.
    pub(super) async fn enter_container<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        tasks: &'a [Task],
    ) -> Result<Next<'a>, EngineError> {
        match task_input(cx, task) {
            Ok(input) => {
                cx.flowing.clone_from(&input);
                Ok(Next::Descend { tasks, input })
            }
            Err(message) => Ok(Next::Failed(
                self.fail_container(cx, path, "input.from", &message)
                    .await?,
            )),
        }
    }

    /// Finish a container whose task list is done (it ran out, or `then: exit` left it): its
    /// `output.as` shapes the output of the last inner task that ran, or its own input when none
    /// ran, its `export.as` updates `$context`, and then its own `then` is the answer. Nothing is
    /// recorded on success. `Err` is the failure of a broken expression.
    pub(super) async fn finish_container(
        &self,
        cx: &mut RunCtx<'_>,
        container: &Container<'_>,
    ) -> Result<Result<FlowDirective, Failure>, EngineError> {
        cx.scope.task = json!({ "name": container.task.name, "reference": container.path });
        cx.scope.input.clone_from(&container.input);
        // The data that flows out of the list: the last inner output, or the container's input
        // when nothing ran, because the walk set `flowing` to that input on entry.
        let raw_output = cx.flowing.clone();
        match apply_flow(cx, container.task, &raw_output) {
            Ok(directive) => Ok(Ok(directive)),
            Err(message) => Ok(Err(self
                .fail_container(cx, &container.path, "output.as or export.as", &message)
                .await?)),
        }
    }

    /// Fail a container on its own path: a started step and a failed one.
    async fn fail_container(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        what: &str,
        message: &str,
    ) -> Result<Failure, EngineError> {
        let failure = StepError::expression(format!("{path}: {message}"));
        let started = StepStarted::Container { what };
        self.fail_with(cx, path, started, failure).await
    }

    /// Fail a container on its own path with the given started payload and failure. A failure a
    /// `try` caught in an earlier call has its events in the log already and writes none.
    async fn fail_with(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        started: StepStarted<'_>,
        failure: StepError,
    ) -> Result<Failure, EngineError> {
        let attempt = next_attempt(cx, path);
        if !cx.state.caught.contains_key(path) {
            self.append(step_event(cx.run_id, path, attempt, &started)?)
                .await?;
        }
        self.fail_step(cx, path, attempt, failure).await
    }

    /// Enter a `try` task: apply its `input.from`, which is the input of every attempt and of
    /// `catch.do`, and hand the guarded list to the walk as attempt 0. Nothing is recorded on
    /// success; a broken `input.from` fails a step on the `try`'s path.
    pub(super) async fn enter_try<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        spec: &'a TryTask,
    ) -> Result<Next<'a>, EngineError> {
        match task_input(cx, task) {
            Ok(input) => {
                cx.flowing.clone_from(&input);
                Ok(Next::Try(TryState {
                    container: Container {
                        task,
                        path: path.to_owned(),
                        input,
                    },
                    spec,
                    attempt: 0,
                    in_catch: false,
                    saved: cx.scope.loop_vars.clone(),
                }))
            }
            Err(message) => Ok(Next::Failed(
                self.fail_container(cx, path, "input.from", &message)
                    .await?,
            )),
        }
    }

    /// Enter a `for` task: apply its `input.from`, read `for.in` once, and hand the loop to the
    /// walk. Nothing is recorded on success; a broken `input.from` or `for.in` (or one that is not
    /// an array) fails a step on the loop's path.
    pub(super) async fn enter_loop<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        task: &'a Task,
        path: &str,
        spec: &'a ForTask,
    ) -> Result<Next<'a>, EngineError> {
        let input = match task_input(cx, task) {
            Ok(input) => input,
            Err(message) => {
                return Ok(Next::Failed(
                    self.fail_container(cx, path, "input.from", &message)
                        .await?,
                ));
            }
        };
        cx.flowing.clone_from(&input);
        let items = {
            let vars = cx.scope.vars(Site::TaskInput);
            expr::evaluate_whole(&spec.in_, &cx.flowing, &vars)
        };
        let items = match items {
            Ok(Value::Array(items)) => items,
            Ok(_) => {
                return self
                    .fail_loop(cx, path, spec, "`for.in` must yield an array")
                    .await;
            }
            Err(error) => {
                let message = format!("expression in `for.in`: {error}");
                return self.fail_loop(cx, path, spec, &message).await;
            }
        };
        Ok(Next::Loop(LoopState {
            container: Container {
                task,
                path: path.to_owned(),
                input,
            },
            spec,
            items,
            next: 0,
            saved: cx.scope.loop_vars.clone(),
        }))
    }

    /// Start the next pass of a loop, or end the loop. `state.next` is the number of the next pass
    /// and the index of its item. Before every pass, and once more when the items ran out, the
    /// loop's `while` is evaluated with the loop variables bound to that item (or the last one).
    pub(super) async fn advance_loop<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        stack: &mut Vec<Frame<'a>>,
        mut state: LoopState<'a>,
    ) -> Result<Next<'a>, EngineError> {
        let at = state.next;
        let ran_out = at >= state.items.len();
        // The last pass's item stays bound for the final `while` check.
        let bound = if ran_out { at.checked_sub(1) } else { Some(at) };
        if let Some(bound) = bound {
            cx.scope.loop_vars.clone_from(&state.saved);
            cx.scope
                .bind_loop(&state.spec.each, state.items[bound].clone());
            cx.scope.bind_loop(state.spec.at_name(), Value::from(bound));
        }
        let path = state.container.path.clone();
        cx.scope.task = json!({ "name": state.container.task.name, "reference": path });
        let truthy = match &state.spec.while_ {
            // Without `while` the pass runs, and the end of the items ends the loop.
            None => !ran_out,
            // An empty list never reaches the check: nothing is bound and nothing ran.
            Some(_) if bound.is_none() => false,
            Some(condition) => {
                let vars = cx.scope.vars(Site::LoopWhile);
                match expr::evaluate_condition(condition, &cx.flowing, &vars) {
                    Ok(value) => value,
                    Err(error) => {
                        let message = format!("{path}: `while` {error}");
                        return self.fail_loop(cx, &path, state.spec, &message).await;
                    }
                }
            }
        };
        if truthy && ran_out {
            // The list ran out while `while` still holds: the loop cap.
            let message =
                format!("loop cap reached: {path} ran {at} passes and `while` is still true");
            let failure = StepError::loop_cap_reached(message);
            let started = StepStarted::Loop {
                for_: ForStarted::from(state.spec),
            };
            let outcome = self.fail_with(cx, &path, started, failure).await?;
            return Ok(Next::Fatal(outcome));
        }
        if truthy {
            state.next = at + 1;
            let list = Frame {
                tasks: &state.spec.tasks,
                path: for_pass_path(&path, at),
                next: 0,
                owner: None,
                pass_of: Some(state),
                try_of: None,
            };
            stack.push(list);
            return Ok(Next::Directive(FlowDirective::Continue));
        }
        // The loop ends normally: its variables are gone, and its own data flow applies.
        cx.scope.loop_vars = state.saved;
        match self.finish_container(cx, &state.container).await? {
            Ok(directive) => Ok(Next::Directive(directive)),
            Err(outcome) => Ok(Next::Failed(outcome)),
        }
    }

    /// Fail a `for` task on its own path (a broken `in` or `while`), leaving no loop variables.
    async fn fail_loop<'a>(
        &self,
        cx: &mut RunCtx<'_>,
        path: &str,
        spec: &ForTask,
        message: &str,
    ) -> Result<Next<'a>, EngineError> {
        let failure = StepError::expression(if message.starts_with(path) {
            message.to_owned()
        } else {
            format!("{path}: {message}")
        });
        let started = StepStarted::Loop {
            for_: ForStarted::from(spec),
        };
        Ok(Next::Failed(
            self.fail_with(cx, path, started, failure).await?,
        ))
    }
}
