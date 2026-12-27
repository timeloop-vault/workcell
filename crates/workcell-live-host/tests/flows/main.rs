//! Tests of the program as a whole.
#![cfg(unix)]

mod aa_kernel;
mod apparmor;
mod check_run;
mod cli;
mod container;
mod container_bed;
mod container_rest;
mod docker;
mod fake;
mod image_run;
mod import;
mod kube;
mod manifest;
mod pod;
mod pod_bed;
mod pod_check;
mod pod_opencode;
mod pod_purge;
mod pod_rest;
mod seccomp;
mod secrets;
mod signals;
mod stage;
mod stop_check;
mod teardown;
mod token_copy;
