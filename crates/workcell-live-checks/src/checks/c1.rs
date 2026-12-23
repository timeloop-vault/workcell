//! Check 1: token or key injection and a real upstream answer.

use super::CheckContext;
use crate::verdict::Verdict;

pub(super) fn run(_context: &mut CheckContext<'_>) -> Verdict {
    Verdict::not_run("not ported yet")
}
