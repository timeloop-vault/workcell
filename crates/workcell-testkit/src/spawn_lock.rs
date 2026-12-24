//! Keeps process spawns apart from brief listens.
//!
//! On Unix, a child process forked by another thread holds copies of all this process's sockets
//! until it execs. If a test listens on an address for a moment and drops the listener while such
//! a child is between fork and exec, the address stays in use until the exec: the next bind
//! fails, or a connect is still answered. So a spawn holds the lock shared and a brief listen
//! holds it exclusively.
//!
//! The lock covers one process, and that is enough: a child inherits sockets only from its own
//! parent, so other processes never carry our listeners. Every test in a binary that claims ports
//! must spawn under the guard.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

static SPAWN_OR_LISTEN: RwLock<()> = RwLock::new(());

/// Held while a process is spawned. `Command::spawn` returns only after the exec, so the guard
/// may go once spawn returns.
#[must_use = "the lock is released as soon as the guard is dropped"]
pub struct SpawnGuard {
    _shared: RwLockReadGuard<'static, ()>,
}

/// Waits until no brief listen is under way and keeps the next one out.
///
/// While the thread holds the guard, it must not take a second one, claim a port or call
/// [`listen_briefly`](crate::PortClaim::listen_briefly): that can deadlock.
pub fn spawning() -> SpawnGuard {
    // The lock guards no data, so a panic while it was held leaves nothing broken.
    SpawnGuard {
        _shared: SPAWN_OR_LISTEN
            .read()
            .unwrap_or_else(PoisonError::into_inner),
    }
}

/// The exclusive side, to be held for as long as a brief listener exists.
pub(crate) fn listening() -> RwLockWriteGuard<'static, ()> {
    SPAWN_OR_LISTEN
        .write()
        .unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::TryLockError;

    use super::*;

    #[test]
    fn a_spawn_guard_keeps_a_brief_listen_out() {
        let _guard = spawning();
        assert!(matches!(
            SPAWN_OR_LISTEN.try_write(),
            Err(TryLockError::WouldBlock)
        ));
    }
}
