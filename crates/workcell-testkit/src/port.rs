//! Ports for a program under test that must listen on them itself.
//!
//! A port that is only tried and dropped is not reserved, and a concurrent test run would pick it
//! too. So ports go in pairs on `127.0.0.1`, the even port below and the odd one above. Whoever
//! listens on the even port owns the pair until it drops that listener, and the program under
//! test gets the odd port. The kernel gives a listening port to one process only, so this holds
//! across processes with no files or shared state.
//!
//! The pairs lie below the default ephemeral ranges of Linux (32768 and up), Windows and macOS
//! (49152 and up), so a bind to port 0 or an outgoing connection never takes one.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};

use crate::spawn_lock;

/// A port that belongs to one test until this is dropped.
pub struct PortClaim {
    addr: SocketAddr,
    /// Listens on the port below `addr`.
    _claim: TcpListener,
}

impl PortClaim {
    /// The claimed address, free for the program under test to listen on.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The port of [`addr`](Self::addr).
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Listens on the address and stops again. A test uses it to wait until a server is gone.
    ///
    /// # Errors
    ///
    /// When some process still has the address.
    pub fn listen_briefly(&self) -> io::Result<()> {
        listen_briefly(self.addr)
    }
}

/// Claims a port that no other claim has and that nothing listens on.
///
/// # Panics
///
/// When no pair of ports is free.
#[must_use]
pub fn claim_port() -> PortClaim {
    let at = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    (10_000..30_000)
        .step_by(2)
        .find_map(|port| {
            let claim = TcpListener::bind(at(port)).ok()?;
            // Skip a pair whose odd port some other program uses, for example a stray server.
            // Windows lets a test listen beside a program on 0.0.0.0, so look for an answer too.
            // The connect has no time limit: on Windows a refused loopback connect takes about
            // 2 s, which is slow, not wrong.
            let addr = at(port + 1);
            listen_briefly(addr).ok()?;
            TcpStream::connect(addr).is_err().then_some(PortClaim {
                addr,
                _claim: claim,
            })
        })
        .expect("a free pair of ports")
}

fn listen_briefly(addr: SocketAddr) -> io::Result<()> {
    let _no_spawn = spawn_lock::listening();
    TcpListener::bind(addr).map(drop)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn claims_made_at_once_have_different_ports() {
        const THREADS: usize = 16;
        let start = Barrier::new(THREADS);
        let claims: Vec<PortClaim> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        claim_port()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let ports: HashSet<u16> = claims.iter().map(PortClaim::port).collect();
        assert_eq!(ports.len(), THREADS);
    }

    #[test]
    fn a_held_claim_keeps_the_port_below_taken() {
        let claim = claim_port();
        let below = SocketAddr::new(claim.addr().ip(), claim.port() - 1);
        // A plain bind is what another process does.
        let error = TcpListener::bind(below).expect_err("the port below is claimed");
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    }

    #[test]
    fn listen_briefly_fails_only_while_the_address_has_a_listener() {
        let claim = claim_port();
        claim.listen_briefly().expect("a fresh claim is free");
        let listener = TcpListener::bind(claim.addr()).unwrap();
        let error = claim.listen_briefly().expect_err("a listener has it");
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        drop(listener);
    }
}
