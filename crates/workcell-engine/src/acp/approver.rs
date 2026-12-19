//! The approver seam for `ask` (docs/adr/0013-harness-permission-policy.md, Decision 5). The
//! engine has no approval API yet. Without an approver, `ask` becomes `deny` at once.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use crate::model::PermissionKind;

/// What an approver is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// The run.
    pub run_id: String,
    /// The step path.
    pub step_path: String,
    /// The policy kind of the tool call, if it had one.
    pub kind: Option<PermissionKind>,
    /// The tool call title.
    pub title: String,
}

/// An approver's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// Whether the tool call may go ahead.
    pub approved: bool,
    /// Who decided, for the event log.
    pub approver: String,
}

/// The boxed future an [`Approver`] returns.
pub type ApprovalFuture = Pin<Box<dyn Future<Output = Approval> + Send>>;

/// Decides `ask` requests. The executor holds the ACP request open while it waits.
pub trait Approver: Send + Sync {
    /// Decide one request.
    fn approve(&self, request: ApprovalRequest) -> ApprovalFuture;
}

/// How an `ask` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AskResult {
    pub approved: bool,
    /// The approver's name; `None` when there was no approver or it timed out.
    pub approver: Option<String>,
    pub waited_ms: u64,
    pub timed_out: bool,
}

/// Resolve an `ask`: deny at once with no approver, deny when the approver is too slow.
pub(crate) async fn resolve_ask(
    approver: Option<&dyn Approver>,
    request: ApprovalRequest,
    timeout: Duration,
) -> AskResult {
    let Some(approver) = approver else {
        return AskResult {
            approved: false,
            approver: None,
            waited_ms: 0,
            timed_out: false,
        };
    };
    let started = Instant::now();
    let answer = tokio::time::timeout(timeout, approver.approve(request)).await;
    let waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match answer {
        Ok(Approval { approved, approver }) => AskResult {
            approved,
            approver: Some(approver),
            waited_ms,
            timed_out: false,
        },
        Err(_) => AskResult {
            approved: false,
            approver: None,
            waited_ms,
            timed_out: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(bool);

    impl Approver for Fixed {
        fn approve(&self, _request: ApprovalRequest) -> ApprovalFuture {
            let approved = self.0;
            Box::pin(async move {
                Approval {
                    approved,
                    approver: "tester".to_owned(),
                }
            })
        }
    }

    struct Never;

    impl Approver for Never {
        fn approve(&self, _request: ApprovalRequest) -> ApprovalFuture {
            Box::pin(std::future::pending())
        }
    }

    fn request() -> ApprovalRequest {
        ApprovalRequest {
            run_id: "r".to_owned(),
            step_path: "/do/0/a".to_owned(),
            kind: Some(PermissionKind::Edit),
            title: "Edit a".to_owned(),
        }
    }

    #[tokio::test]
    async fn no_approver_denies_at_once() {
        let result = resolve_ask(None, request(), Duration::from_secs(60)).await;
        assert!(!result.approved && !result.timed_out);
        assert_eq!((result.approver, result.waited_ms), (None, 0));
    }

    #[tokio::test]
    async fn approver_answer_is_used() {
        for approved in [true, false] {
            let result =
                resolve_ask(Some(&Fixed(approved)), request(), Duration::from_secs(60)).await;
            assert_eq!(result.approved, approved);
            assert_eq!(result.approver.as_deref(), Some("tester"));
            assert!(!result.timed_out);
        }
    }

    #[tokio::test]
    async fn slow_approver_times_out_as_deny() {
        let result = resolve_ask(Some(&Never), request(), Duration::from_millis(20)).await;
        assert!(!result.approved);
        assert!(result.timed_out);
        assert_eq!(result.approver, None);
        assert!(result.waited_ms >= 15);
    }
}
