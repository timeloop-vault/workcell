//! The hang guard: the one limit on a whole check. A probe of a port that may be silent has its own
//! limit, and its outcome is then "no answer".

use std::time::Duration;

/// The hang guard of one check. It is not a performance bound and no verdict depends on how long a
/// whole check takes: it is only there so that a real hang does not block a shared host.
pub const HANG_GUARD: Duration = Duration::from_mins(30);

/// What the parent does next with a running check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The child ended: read what is left of its output.
    Finish,
    /// The hang guard fired: kill the child's process group.
    Kill,
    Wait,
}

/// A child that has ended is never a hang, however long it took.
#[must_use]
pub fn next_step(exited: bool, elapsed: Duration) -> Step {
    if exited {
        Step::Finish
    } else if elapsed >= HANG_GUARD {
        Step::Kill
    } else {
        Step::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions() {
        let almost = HANG_GUARD.saturating_sub(Duration::from_nanos(1));
        assert_eq!(next_step(false, Duration::ZERO), Step::Wait);
        assert_eq!(next_step(false, almost), Step::Wait);
        assert_eq!(next_step(false, HANG_GUARD), Step::Kill);
        assert_eq!(next_step(true, HANG_GUARD * 2), Step::Finish);
    }
}
