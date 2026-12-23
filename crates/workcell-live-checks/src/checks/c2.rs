//! Check 2: the token or API key is not readable or findable inside the sandbox.

use super::CheckContext;
use crate::verdict::Verdict;

pub(super) fn run(_context: &mut CheckContext<'_>) -> Verdict {
    Verdict::not_run("not ported yet")
}
