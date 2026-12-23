//! Check 6: `SESSION_KEY` and the read-only config directory.

use super::CheckContext;
use crate::verdict::Verdict;

pub(super) fn run(_context: &mut CheckContext<'_>) -> Verdict {
    Verdict::not_run("not ported yet")
}
