//! Shared core of the live end-to-end checks (`scripts/live-e2e/`).
//!
//! `workcell-live-checks run` runs as root inside the unit. It starts each check as a child
//! process (`check <n>`) under the uid that check needs, redacts every line before it leaves,
//! takes one verdict per check and prints the summary.
//!
//! Time is never judged here: there are no deadlines and no fixed sleeps in judging code. The one
//! time limit is [`guard::HANG_GUARD`].

pub mod api;
#[cfg(unix)]
pub mod check_record;
pub mod checks;
pub mod cli;
mod forge;
pub mod gate;
pub mod guard;
pub mod http;
pub mod identity;
pub mod items;
pub mod procs;
pub mod redact;
mod remove;
pub mod run;
pub mod sandbox;
pub mod secrets;
pub mod settings;
pub mod setup;
pub mod summary;
pub mod verdict;
pub mod wait;

#[cfg(unix)]
mod exec;
