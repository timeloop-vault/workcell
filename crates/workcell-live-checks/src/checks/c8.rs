//! Check 8: the command step (run: shell).

use super::CheckContext;
use crate::verdict::Verdict;

pub(super) fn run(_context: &mut CheckContext<'_>) -> Verdict {
    Verdict::not_run("not ported yet")
}
