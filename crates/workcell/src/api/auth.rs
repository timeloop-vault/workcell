//! Bearer-token authentication of the REST API: the token, its loader and the middleware.

use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use subtle::ConstantTimeEq;

use super::ApiError;

/// The shortest token accepted, in bytes.
const MIN_LEN: usize = 32;
/// The longest token accepted, in bytes.
const MAX_LEN: usize = 512;
/// How much of a token file is read at most: the longest token, a `\r\n` and one byte more, so
/// that a longer file is always seen to be too long.
const READ_LIMIT: u64 = MAX_LEN as u64 + 3;

/// Opens the token file for reading. On Unix the open never blocks (a FIFO with no writer opens at
/// once) and a terminal does not become the controlling one, so the type can be checked afterwards.
#[cfg(unix)]
fn open_token_file(path: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    Ok(rustix::fs::open(path, flags, Mode::empty())?.into())
}

#[cfg(not(unix))]
fn open_token_file(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

/// Why a token file was refused. The messages name the path and the rule, never the content.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    /// The file could not be inspected or read.
    #[error("cannot read auth token file {}", path.display())]
    Read {
        /// The token file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The path is not a regular file.
    #[cfg(unix)]
    #[error("auth token file {} must be a regular file", path.display())]
    NotRegular {
        /// The token file.
        path: PathBuf,
    },
    /// Group or others have access to the file.
    #[cfg(unix)]
    #[error(
        "auth token file {} must not be accessible by group or others (for example mode 0600)",
        path.display()
    )]
    Permissions {
        /// The token file.
        path: PathBuf,
    },
    /// The token is too short or too long.
    #[error("auth token file {} must hold {MIN_LEN} to {MAX_LEN} bytes", path.display())]
    Length {
        /// The token file.
        path: PathBuf,
    },
    /// The token holds a byte that is not visible ASCII.
    #[error(
        "auth token file {} must hold only visible ASCII characters (no spaces or control \
         characters)",
        path.display()
    )]
    Characters {
        /// The token file.
        path: PathBuf,
    },
}

/// The API token. It has no `Display`, and its `Debug` never shows the secret.
pub struct ApiToken(Vec<u8>);

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiToken(<redacted>)")
    }
}

impl ApiToken {
    /// Reads the token from a file. At most one trailing `\n` or `\r\n` is stripped; what is left
    /// must be 32 to 512 bytes of visible ASCII. On Unix the file must be a regular file (symlinks
    /// are followed) that group and others cannot access.
    pub fn from_file(path: &Path) -> Result<Self, TokenError> {
        let read_error = |source| TokenError::Read {
            path: path.to_owned(),
            source,
        };
        // One open: what is checked is what is read.
        let file = open_token_file(path).map_err(read_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = file.metadata().map_err(read_error)?;
            if !metadata.is_file() {
                return Err(TokenError::NotRegular {
                    path: path.to_owned(),
                });
            }
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(TokenError::Permissions {
                    path: path.to_owned(),
                });
            }
        }
        let mut bytes = Vec::new();
        file.take(READ_LIMIT)
            .read_to_end(&mut bytes)
            .map_err(read_error)?;
        if bytes.ends_with(b"\n") {
            bytes.pop();
            if bytes.ends_with(b"\r") {
                bytes.pop();
            }
        }
        if !(MIN_LEN..=MAX_LEN).contains(&bytes.len()) {
            return Err(TokenError::Length {
                path: path.to_owned(),
            });
        }
        if !bytes.iter().all(u8::is_ascii_graphic) {
            return Err(TokenError::Characters {
                path: path.to_owned(),
            });
        }
        Ok(Self(bytes))
    }

    /// A token for tests of the router, without a file.
    #[cfg(test)]
    pub(crate) fn for_test(token: &str) -> Self {
        Self(token.as_bytes().to_vec())
    }

    /// True when `candidate` is the token. The comparison takes the same time wherever equal-length
    /// values differ.
    pub fn matches(&self, candidate: &[u8]) -> bool {
        self.0.as_slice().ct_eq(candidate).into()
    }
}

/// True when the headers hold exactly one `Authorization: Bearer <token>` with the right token.
fn is_authorized(headers: &HeaderMap, token: &ApiToken) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    value
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .is_some_and(|(scheme, candidate)| {
            scheme.eq_ignore_ascii_case("Bearer") && token.matches(candidate.as_bytes())
        })
}

/// The middleware: passes an authorized request on and answers every other one with the same 401.
pub(super) async fn require_bearer(
    State(token): State<Arc<ApiToken>>,
    request: Request,
    next: Next,
) -> Response {
    if is_authorized(request.headers(), &token) {
        return next.run(request).await;
    }
    let mut response = ApiError::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "missing or invalid credentials",
    )
    .into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "test-token-not-a-real-secret-0123456789abcdef";

    /// A directory of one test, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("workcell-auth-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// Writes a token file that only the owner can access.
        fn write(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, content).unwrap();
            #[cfg(unix)]
            set_mode(&path, 0o600);
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Writes `content` to a file only the owner can access, loads it and removes it.
    fn load(tag: &str, content: &[u8]) -> Result<ApiToken, TokenError> {
        let dir = TempDir::new(tag);
        ApiToken::from_file(&dir.write("token", content))
    }

    /// A recognisable fake token of `len` characters.
    fn fake(len: usize) -> String {
        TOKEN.chars().cycle().take(len).collect()
    }

    /// Neither text of the error, nor of its sources, shows the content of the fake tokens.
    fn assert_hides_content(error: &TokenError) {
        let mut texts = vec![error.to_string(), format!("{error:?}")];
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            texts.push(cause.to_string());
            source = cause.source();
        }
        for text in texts {
            assert!(!text.contains("not-a-real"), "{text}");
        }
    }

    #[test]
    fn a_trailing_newline_is_stripped_and_debug_is_redacted() {
        let token = load("newline", format!("{TOKEN}\r\n").as_bytes()).unwrap();
        assert!(token.matches(TOKEN.as_bytes()));
        assert!(!token.matches(&TOKEN.as_bytes()[1..]));
        assert_eq!(format!("{token:?}"), "ApiToken(<redacted>)");
    }

    #[test]
    fn a_short_token_and_a_space_are_refused_without_showing_the_content() {
        let short = load("short", b"test-token").unwrap_err();
        assert!(matches!(short, TokenError::Length { .. }));
        assert!(!short.to_string().contains("test-token"));
        let spaced = load("spaced", format!("{TOKEN} x").as_bytes()).unwrap_err();
        assert!(matches!(spaced, TokenError::Characters { .. }));
        assert!(!spaced.to_string().contains(TOKEN));
    }

    #[test]
    fn the_length_limits_and_one_trailing_newline_are_accepted() {
        for (tag, len) in [("min", 32), ("max", 512)] {
            let token = fake(len);
            for ending in ["", "\n", "\r\n"] {
                let loaded = load(tag, format!("{token}{ending}").as_bytes()).unwrap();
                assert!(loaded.matches(token.as_bytes()), "{len} {ending:?}");
                for text in [format!("{loaded:?}"), format!("{loaded:#?}")] {
                    assert!(!text.contains("not-a-real"), "{text}");
                }
            }
        }
    }

    #[test]
    fn a_wrong_length_is_refused_without_showing_the_content() {
        for (tag, content) in [
            ("empty", String::new()),
            ("only-newlines", "\r\n\n".to_owned()),
            ("too-short", fake(31)),
            ("too-short-newline", format!("{}\n", fake(31))),
            ("too-long", fake(513)),
            ("too-long-newline", format!("{}\r\n", fake(513))),
            ("max-and-two-newlines", format!("{}\n\n", fake(512))),
            ("max-newline-and-more", format!("{}\r\nx", fake(512))),
            ("far-too-long", fake(1 << 20)),
        ] {
            let error = load(tag, content.as_bytes()).unwrap_err();
            assert!(matches!(error, TokenError::Length { .. }), "{tag}: {error}");
            assert_hides_content(&error);
        }
    }

    #[test]
    fn anything_but_visible_ascii_is_refused_without_showing_the_content() {
        for (tag, content) in [
            ("inner-space", format!("{TOKEN} {TOKEN}")),
            ("leading-space", format!(" {TOKEN}")),
            ("trailing-space", format!("{TOKEN} \n")),
            ("tab", format!("{TOKEN}\tx")),
            ("two-lines", format!("{TOKEN}\n{TOKEN}\n")),
            ("two-newlines", format!("{TOKEN}\n\n")),
            ("two-crlf", format!("{TOKEN}\r\n\r\n")),
            ("lone-cr", format!("{TOKEN}\r")),
            ("non-ascii", format!("{TOKEN}\u{e5}")),
            ("nul", format!("{TOKEN}\0")),
            ("delete", format!("{TOKEN}\u{7f}")),
        ] {
            let error = load(tag, content.as_bytes()).unwrap_err();
            assert!(
                matches!(error, TokenError::Characters { .. }),
                "{tag}: {error}"
            );
            assert_hides_content(&error);
        }
    }

    #[test]
    fn a_missing_file_is_refused_naming_the_path() {
        let dir = TempDir::new("missing");
        let path = dir.0.join("no-such-token");
        let error = ApiToken::from_file(&path).unwrap_err();
        assert!(matches!(error, TokenError::Read { .. }), "{error}");
        assert!(error.to_string().contains("no-such-token"), "{error}");
        assert_hides_content(&error);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_group_or_others_can_access_is_refused() {
        let dir = TempDir::new("modes");
        let path = dir.write("token", TOKEN.as_bytes());
        for mode in [0o644, 0o640, 0o604, 0o660, 0o601, 0o610] {
            set_mode(&path, mode);
            let error = ApiToken::from_file(&path).unwrap_err();
            assert!(
                matches!(error, TokenError::Permissions { .. }),
                "{mode:o}: {error}"
            );
            assert_hides_content(&error);
        }
        for mode in [0o600, 0o400] {
            set_mode(&path, mode);
            let token = ApiToken::from_file(&path).unwrap();
            assert!(token.matches(TOKEN.as_bytes()), "{mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_is_refused() {
        let dir = TempDir::new("directory");
        let path = dir.0.join("token");
        std::fs::create_dir(&path).unwrap();
        set_mode(&path, 0o700);
        let error = ApiToken::from_file(&path).unwrap_err();
        assert!(matches!(error, TokenError::NotRegular { .. }), "{error}");
        assert_hides_content(&error);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let dir = TempDir::new("fifo");
        let path = dir.0.join("token");
        let made = {
            // No spawn while another test listens briefly on a readiness address.
            let _no_listener = crate::SPAWN_OR_LISTEN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::process::Command::new("mkfifo")
                .args(["-m", "600"])
                .arg(&path)
                .status()
                .unwrap()
        };
        assert!(made.success(), "mkfifo failed");
        // No writer ever opens the FIFO, so returning at all shows that the loader did not wait
        // for one. A blocking open would hang here, and `cargo test` names the hanging test.
        let error = ApiToken::from_file(&path).unwrap_err();
        assert!(matches!(error, TokenError::NotRegular { .. }), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_judged_by_the_file_it_points_to() {
        let dir = TempDir::new("symlink");
        let target = dir.write("target", TOKEN.as_bytes());
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            ApiToken::from_file(&link)
                .unwrap()
                .matches(TOKEN.as_bytes())
        );
        set_mode(&target, 0o644);
        let error = ApiToken::from_file(&link).unwrap_err();
        assert!(matches!(error, TokenError::Permissions { .. }), "{error}");
        assert_hides_content(&error);
    }
}
