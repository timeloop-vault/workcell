//! Waiting without a deadline.

use std::thread;
use std::time::Duration;

/// How often a condition is looked at. It is not a limit on anything.
const POLL: Duration = Duration::from_millis(100);

/// Polls until `condition` holds (`true`) or the watched process is gone (`false`). There is no
/// deadline: a real hang is the parent's [`crate::guard::HANG_GUARD`] to end.
pub fn wait_until(condition: impl FnMut() -> bool, still_alive: impl FnMut() -> bool) -> bool {
    wait_with(condition, still_alive, || thread::sleep(POLL))
}

fn wait_with(
    mut condition: impl FnMut() -> bool,
    mut still_alive: impl FnMut() -> bool,
    mut pause: impl FnMut(),
) -> bool {
    loop {
        if condition() {
            return true;
        }
        if !still_alive() {
            // It may have done what was awaited just before it ended.
            return condition();
        }
        pause();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_gone_and_last_look() {
        let mut looks = 0;
        assert!(wait_with(
            || {
                looks += 1;
                looks == 1000
            },
            || true,
            || {}
        ));
        assert!(!wait_with(|| false, || false, || {}));
        let mut looks = 0;
        assert!(wait_with(
            || {
                looks += 1;
                looks == 2
            },
            || false,
            || {}
        ));
    }
}
