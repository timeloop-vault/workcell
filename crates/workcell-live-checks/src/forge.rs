//! A throwaway git forge for the live bed: git smart HTTP for the bare repositories under one
//! root, and the subcommand that makes them. The bed runs it as its own uid, on loopback, behind
//! `socat` for TLS (`setup/forge.rs`). Nothing here is a product component.
//!
//! The HTTP server is `axum`, the crate and version `serve`'s REST API already uses, taken from the
//! workspace, so the lock file gets no new third-party crate. It answers `Expect: 100-continue`
//! and reads chunked bodies itself. Each request with the expected `Authorization` header is one
//! `git http-backend` CGI child; the request and the response are held in memory, which is enough
//! for the small repositories of the bed.
//!
//! A path under `/api/` is a request to a small REST API instead (`api`), with a Bearer token of
//! its own. The paths of the CI repository there are a stub CI system (`ci`), with another one.
//! No credential is taken on the paths of another.
//!
//! All three credentials are fake constants of this program, not secrets. The log never holds the
//! value of an `Authorization` header, only whether the expected one was there, and never a body.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::hint::black_box;
use std::io::{self, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, request::Parts};
use axum::response::{IntoResponse as _, Response};

use crate::remove::{describe, remove_tree};

mod api;
mod ci;

pub(crate) use api::api_token;
pub(crate) use ci::ci_token;

/// Hidden: serves the repositories: `--listen <127.0.0.1:port> --root <dir> --log <file>`.
pub(crate) const SERVE: &str = "forge";
/// Hidden: makes the repositories and, with `--tls`, the certificates: `--root <dir> [--tls <dir>]`.
pub(crate) const INIT: &str = "forge-init";
/// Hidden: removes everything in a directory: `<dir>`.
pub(crate) const CLEAN: &str = "forge-clean";

/// The name the certificate is for.
pub(crate) const HOST: &str = "forge.workcell.internal";
/// The repositories: the one the git route is configured for, and one it must not reach.
const REPOSITORIES: [&str; 2] = ["acme/allowed.git", "acme/other.git"];
/// The one credential the forge takes for git. It is fake.
const CREDENTIAL: &str = "x-access-token:sk-test-not-a-real-key";

#[derive(Debug, thiserror::Error)]
pub(crate) enum ForgeError {
    #[error("{0}")]
    Arguments(&'static str),
    #[error("cannot {what}: {source}")]
    Io {
        what: &'static str,
        source: io::Error,
    },
    #[error("{program} {step} failed: {stderr}")]
    Command {
        program: &'static str,
        step: &'static str,
        stderr: String,
    },
}

fn io_error(what: &'static str) -> impl FnOnce(io::Error) -> ForgeError {
    move |source| ForgeError::Io { what, source }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let at = |i| u32::from(chunk.get(i).copied().unwrap_or(0));
        let group = (at(0) << 16) | (at(1) << 8) | at(2);
        for i in 0..4 {
            if i <= chunk.len() {
                let index = (group >> (18 - 6 * i)) & 63;
                text.push(char::from(ALPHABET[index as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// The token in [`CREDENTIAL`], for check 9's search of a step.
pub(crate) fn token() -> String {
    let credential = black_box(CREDENTIAL);
    credential
        .split_once(':')
        .map_or(credential, |(_, token)| token)
        .to_owned()
}

/// What the credential file holds (ADR-0026: the Basic value, pre-encoded). It is computed when
/// asked for: check 2 searches the unit's files for it, this program's among them.
pub(crate) fn basic_value() -> String {
    base64(black_box(CREDENTIAL).as_bytes())
}

/// The values of exactly these `--name value` pairs, in the order of `names`.
fn values<const N: usize>(args: &[String], names: [&str; N]) -> [Option<String>; N] {
    names.map(|name| {
        args.chunks(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair.get(1).cloned())
    })
}

// --- serving ---

struct Forge {
    root: PathBuf,
    expected: String,
    api_expected: String,
    ci_expected: String,
    ci: ci::Ci,
    log: Mutex<File>,
}

impl Forge {
    fn record(&self, parts: &Parts, authorized: bool, status: StatusCode) {
        let line = format!(
            "method={} path={} query={} auth={} status={}\n",
            parts.method,
            parts.uri.path(),
            parts.uri.query().unwrap_or(""),
            if authorized { "yes" } else { "no" },
            status.as_u16()
        );
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = log.write_all(line.as_bytes()) {
            eprintln!("forge: cannot write the log: {error}");
        }
    }
}

/// `git` with no configuration of the host or of a user.
fn git() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    command
}

/// The status, headers and body of a CGI response.
fn parse_cgi(output: &[u8]) -> Option<(StatusCode, HeaderMap, Vec<u8>)> {
    let mut status = StatusCode::OK;
    let mut headers = HeaderMap::new();
    let mut rest = output;
    loop {
        let end = rest.iter().position(|&b| b == b'\n')?;
        let line = std::str::from_utf8(&rest[..end])
            .ok()?
            .trim_end_matches('\r');
        rest = &rest[end + 1..];
        if line.is_empty() {
            return Some((status, headers, rest.to_vec()));
        }
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            status = StatusCode::from_bytes(value.split(' ').next()?.as_bytes()).ok()?;
        } else {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).ok()?,
                HeaderValue::from_str(value).ok()?,
            );
        }
    }
}

/// Runs `git http-backend` for one request.
fn backend(root: &Path, parts: &Parts, body: &[u8]) -> io::Result<Output> {
    let header = |name: &HeaderName| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let mut command = git();
    command
        .arg("http-backend")
        .current_dir(root)
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", parts.method.as_str())
        .env("PATH_INFO", parts.uri.path())
        .env("QUERY_STRING", parts.uri.query().unwrap_or(""))
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let protocol = HeaderName::from_static("git-protocol");
    for (variable, name) in [
        ("CONTENT_TYPE", &CONTENT_TYPE),
        ("HTTP_CONTENT_ENCODING", &CONTENT_ENCODING),
        ("GIT_PROTOCOL", &protocol),
    ] {
        match header(name) {
            Some(value) => command.env(variable, value),
            None => command.env_remove(variable),
        };
    }
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    thread::scope(|scope| {
        // A backend that does not read its input closes the pipe; its response says why.
        scope.spawn(|| stdin.map(|mut pipe| pipe.write_all(body)));
        child.wait_with_output()
    })
}

fn cgi_response(root: &Path, parts: &Parts, body: &[u8]) -> Response {
    let output = match backend(root, parts, body) {
        Ok(output) => output,
        Err(error) => {
            eprintln!("forge: cannot run git http-backend: {error}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if !output.stderr.is_empty() {
        eprintln!("{}", String::from_utf8_lossy(&output.stderr).trim_end());
    }
    match parse_cgi(&output.stdout) {
        Some((status, headers, body)) => (status, headers, Body::from(body)).into_response(),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn handle(State(forge): State<Arc<Forge>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let is_api = parts.uri.path().starts_with("/api/");
    let is_ci = ci::serves(parts.uri.path());
    let expected = if is_ci {
        &forge.ci_expected
    } else if is_api {
        &forge.api_expected
    } else {
        &forge.expected
    };
    // Exactly one value: a client's header forwarded beside the injected one is refused.
    let mut values = parts.headers.get_all(AUTHORIZATION).iter();
    let authorized = values
        .next()
        .is_some_and(|value| value.as_bytes() == expected.as_bytes())
        && values.next().is_none();
    let response = if is_api {
        let (forge, parts) = (Arc::clone(&forge), parts.clone());
        api::answer(authorized, body, move |body| {
            if is_ci {
                forge.ci.route(&parts, body)
            } else {
                api::route(&forge.root, &parts, body)
            }
        })
        .await
    } else if authorized {
        match axum::body::to_bytes(body, usize::MAX).await {
            Ok(body) => {
                let (forge, parts) = (Arc::clone(&forge), parts.clone());
                tokio::task::spawn_blocking(move || cgi_response(&forge.root, &parts, &body))
                    .await
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        }
    } else {
        let challenge = [(WWW_AUTHENTICATE, "Basic realm=\"forge\"")];
        (StatusCode::UNAUTHORIZED, challenge).into_response()
    };
    forge.record(&parts, authorized, response.status());
    response
}

fn open_log(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// [`SERVE`]. Returns only on failure.
pub(crate) fn serve(args: &[String]) -> Result<(), ForgeError> {
    const USAGE: &str = "forge needs --listen <127.0.0.1:port> --root <dir> --log <file>";
    let [Some(listen), Some(root), Some(log)] = values(args, ["--listen", "--root", "--log"])
    else {
        return Err(ForgeError::Arguments(USAGE));
    };
    let listen: SocketAddr = listen.parse().map_err(|_| ForgeError::Arguments(USAGE))?;
    if !listen.ip().is_loopback() {
        return Err(ForgeError::Arguments("the forge listens on loopback only"));
    }
    let forge = Arc::new(Forge {
        root: PathBuf::from(root),
        expected: format!("Basic {}", basic_value()),
        api_expected: format!("Bearer {}", api_token()),
        ci_expected: format!("Bearer {}", ci_token()),
        ci: ci::Ci::default(),
        log: Mutex::new(open_log(Path::new(&log)).map_err(io_error("open the log"))?),
    });
    let listener = TcpListener::bind(listen).map_err(io_error("listen"))?;
    listener.set_nonblocking(true).map_err(io_error("listen"))?;
    let bound = listener.local_addr().map_err(io_error("listen"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_io()
        .build()
        .map_err(io_error("start the runtime"))?;
    runtime
        .block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener)?;
            println!("listening on {bound}");
            axum::serve(listener, Router::new().fallback(handle).with_state(forge)).await
        })
        .map_err(io_error("serve"))
}

// --- making the repositories and the certificates ---

/// Runs a command to its end and gives its output without the last line break.
fn output_of(
    mut command: Command,
    program: &'static str,
    step: &'static str,
    input: &str,
) -> Result<String, ForgeError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(io_error("start a command"))?;
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(input.as_bytes())
            .map_err(io_error("write to a command"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(io_error("wait for a command"))?;
    if !out.status.success() {
        return Err(ForgeError::Command {
            program,
            step,
            stderr: String::from_utf8_lossy(&out.stderr).trim_end().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// A bare repository with one commit on `main`, which the forge accepts pushes to.
fn make_repository(dir: &Path, name: &str) -> Result<(), ForgeError> {
    std::fs::create_dir_all(dir).map_err(io_error("create a repository directory"))?;
    let run = |step: &'static str, args: &[&str], input: &str| {
        let mut command = git();
        command.current_dir(dir).args(args);
        for who in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{who}_NAME"), "Workcell Forge")
                .env(format!("GIT_{who}_EMAIL"), "forge@example.com");
        }
        output_of(command, "git", step, input)
    };
    run(
        "init",
        &["init", "--quiet", "--bare", "--initial-branch=main", "."],
        "",
    )?;
    let blob = run(
        "hash-object",
        &["hash-object", "-w", "--stdin"],
        &format!("{name}\n"),
    )?;
    let tree = run(
        "mktree",
        &["mktree"],
        &format!("100644 blob {blob}\tREADME\n"),
    )?;
    let commit = run("commit-tree", &["commit-tree", &tree, "-m", "initial"], "")?;
    run(
        "update-ref",
        &["update-ref", "refs/heads/main", &commit],
        "",
    )?;
    run("config", &["config", "http.receivepack", "true"], "")?;
    Ok(())
}

/// A private CA (`ca.crt`) and a leaf for [`HOST`] (`leaf.crt`, `leaf.key`) in `dir`. The CA's
/// key is removed once the leaf is signed.
fn make_certificates(dir: &Path) -> Result<(), ForgeError> {
    std::fs::create_dir_all(dir).map_err(io_error("create the certificate directory"))?;
    // A configuration of its own, so that each certificate has the extensions named here and
    // none from the host's file, whatever the version of openssl.
    std::fs::write(dir.join("req.cnf"), "[req]\ndistinguished_name=dn\n[dn]\n")
        .map_err(io_error("write the openssl configuration"))?;
    let request = |step: &'static str, args: &[&str]| {
        let mut command = Command::new("openssl");
        command
            .current_dir(dir)
            .args(["req", "-x509", "-config", "req.cnf", "-newkey", "rsa:2048"])
            .args(["-nodes", "-days", "30"])
            .args(args);
        output_of(command, "openssl", step, "")
    };
    request(
        "for the CA",
        &[
            "-subj",
            "/CN=workcell-live-checks forge CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign",
            "-keyout",
            "ca.key",
            "-out",
            "ca.crt",
        ],
    )?;
    request(
        "for the leaf",
        &[
            "-subj",
            &format!("/CN={HOST}"),
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-addext",
            &format!("subjectAltName=DNS:{HOST}"),
            "-keyout",
            "leaf.key",
            "-out",
            "leaf.crt",
        ],
    )?;
    std::fs::remove_file(dir.join("ca.key")).map_err(io_error("remove the CA key"))
}

/// [`INIT`].
pub(crate) fn init(args: &[String]) -> Result<(), ForgeError> {
    let [root, tls] = values(args, ["--root", "--tls"]);
    let Some(root) = root.map(PathBuf::from) else {
        return Err(ForgeError::Arguments("forge-init needs --root <dir>"));
    };
    for name in REPOSITORIES {
        make_repository(&root.join(name), name)?;
    }
    tls.map_or(Ok(()), |dir| make_certificates(Path::new(&dir)))
}

/// [`CLEAN`].
pub(crate) fn clean(args: &[String]) -> Result<(), String> {
    let [dir] = args else {
        return Err("forge-clean needs a directory".to_owned());
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot list {dir}: {error}")),
    };
    let paths = entries
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|error| format!("cannot list {dir}: {error}"))?;
    let left: Vec<_> = paths.iter().flat_map(|path| remove_tree(path)).collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(describe(&left))
    }
}

/// The arguments of [`SERVE`] as the bed gives them.
pub(crate) fn serve_args(listen: &str, root: &str, log: &str) -> Vec<OsString> {
    [SERVE, "--listen", listen, "--root", root, "--log", log]
        .iter()
        .map(OsString::from)
        .collect()
}

#[cfg(test)]
mod tests;
