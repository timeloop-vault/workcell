//! Check 3: loopback reach from inside the sandbox.

use super::CheckContext;
use crate::verdict::Verdict;

pub(super) fn run(_context: &mut CheckContext<'_>) -> Verdict {
    Verdict::not_run("not ported yet")
}
