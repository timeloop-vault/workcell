//! Tests of the program as a whole.
#![cfg(unix)]

mod aa_kernel;
mod apparmor;
mod cli;
mod docker;
mod fake;
mod image_run;
mod kube;
mod manifest;
mod secrets;
mod signals;
mod stage;
mod teardown;
