//! The hidden `c8-probe` subcommand: what check 8 does under another uid. It reads a file, lists
//! the variable names of a process or connects to a local port.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// The hidden subcommand: what this check does under another uid.
pub(crate) const PROBE: &str = "c8-probe";

/// The connect timeout of a port that may be silent. Its result is "no answer", never "refused".
const CONNECT: Duration = Duration::from_secs(5);

/// The names in an `environ` file; no value leaves this function.
pub(super) fn env_names(environ: &[u8]) -> Vec<String> {
    environ
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let name = entry.split(|b| *b == b'=').next().unwrap_or_default();
            String::from_utf8_lossy(name).into_owned()
        })
        .collect()
}

fn connect(port: u16) -> String {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&address, CONNECT) {
        Ok(_) => "open".into(),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => "refused".into(),
        Err(e) if e.kind() == ErrorKind::TimedOut => "no answer".into(),
        Err(e) => format!("error: {}", e.kind()),
    }
}

/// The body of the [`PROBE`] subcommand: what it prints.
///
/// # Errors
///
/// When the arguments are not a probe, or a file cannot be read.
// The subcommand exists on Linux only.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_main(args: &[String]) -> Result<String, String> {
    let [what, argument] = args else {
        return Err("c8-probe needs a probe and an argument".into());
    };
    let unreadable = |e: std::io::Error| format!("cannot read: {e}");
    match what.as_str() {
        "token" => std::fs::read_to_string(argument).map_err(unreadable),
        "env-names" => {
            let pid: u32 = argument.parse().map_err(|_| "not a pid")?;
            let environ = std::fs::read(format!("/proc/{pid}/environ")).map_err(unreadable)?;
            Ok(env_names(&environ).join("\n"))
        }
        "connect" => argument
            .parse()
            .map(connect)
            .map_err(|_| "not a port".into()),
        _ => Err("unknown probe".into()),
    }
}
