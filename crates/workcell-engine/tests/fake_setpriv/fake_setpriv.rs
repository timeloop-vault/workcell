//! A stand-in for `setpriv` in the integration tests.
//!
//! A test puts a link to it, named `setpriv`, in its own directory and puts that directory first on
//! `PATH`. It appends its arguments, on one line, to `argv.log` in that directory, then runs what
//! follows `--` as the caller's own uid and exits with its exit code.

use std::io::Write;
use std::process::{Command, exit};

fn die(message: &str) -> ! {
    eprintln!("fake-setpriv: {message}");
    exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The first `setpriv` on `PATH` is the link this was started through.
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(dir) = std::env::split_paths(&path).find(|dir| dir.join("setpriv").is_file()) else {
        die("no `setpriv` on PATH");
    };
    let appended = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("argv.log"))
        .and_then(|mut log| writeln!(log, "{}", args.join(" ")));
    if let Err(e) = appended {
        die(&format!("cannot record the call: {e}"));
    }
    let mut wrapped = args.iter().skip_while(|arg| *arg != "--").skip(1);
    let Some(command) = wrapped.next() else {
        die("expected `-- <command...>`");
    };
    match Command::new(command).args(wrapped).status() {
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(e) => die(&format!("cannot run {command}: {e}")),
    }
}
