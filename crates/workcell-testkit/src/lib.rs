//! Test support for the crates to share: temporary directories, port claims and the lock that
//! keeps a spawn apart from a brief listen. It is for tests only, so it panics where a test
//! could do nothing but fail.

mod port;
mod spawn_lock;
mod temp_dir;

pub use port::{PortClaim, claim_port};
pub use spawn_lock::{SpawnGuard, spawning};
pub use temp_dir::TempDir;
