//! Sends one [`HttpRequest`] to the route of its endpoint on loopback (ADR-0040, sections 2, 5
//! and 6). One new connection per call, and no pool, TLS, proxy, redirect or retry, so a request
//! is never sent twice.

use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::net::Ipv4Addr;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use hyper::body::{Body, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use thiserror::Error;
use tokio::net::TcpStream;

use super::{HttpRequest, MAX_BODY_BYTES};
use crate::config::ForgeMethod;

/// The `user-agent` of every request.
const USER_AGENT: &str = "workcell";

/// How much of the body of a status outside 200 to 299 is kept for an error message.
const EXCERPT_BYTES: usize = 2048;

/// The response headers that are recorded.
const RECORDED_HEADERS: [&str; 5] = [
    "content-type",
    "etag",
    "last-modified",
    "link",
    "retry-after",
];

/// A response with a readable body, of any status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// The status code.
    pub status: u16,
    /// The recorded headers that the response has.
    pub headers: BTreeMap<String, String>,
    /// The parsed JSON, the text as a string, or null for an empty body.
    pub body: Value,
    excerpt: Option<String>,
}

impl HttpResponse {
    /// Whether the status is 200 to 299.
    #[must_use]
    pub fn is_success(&self) -> bool {
        is_success(self.status)
    }

    /// The start of the body as it came, at most 2 KiB, for an error message. `None` for a status
    /// from 200 to 299.
    #[must_use]
    pub fn error_excerpt(&self) -> Option<&str> {
        self.excerpt.as_deref()
    }
}

/// What is known about a call that gave no response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The request was not sent.
    NotSent,
    /// The request may or may not have been carried out.
    Unknown,
    /// This status outside 200 to 299 was received, without a usable body.
    Answered(u16),
}

/// Why the body of a response could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BodyProblem {
    /// Over [`MAX_BODY_BYTES`].
    #[error("is over the limit of {MAX_BODY_BYTES} bytes")]
    TooLarge,
    /// The content type is JSON and the body does not parse.
    #[error("is not the JSON its content type says")]
    NotJson,
    /// Not JSON by its content type, and not text.
    #[error("is not valid UTF-8")]
    NotUtf8,
    /// The connection ended or broke inside the body.
    #[error("was cut off")]
    Cut,
    /// The timeout expired inside the body.
    #[error("did not arrive within the timeout")]
    Timeout,
}

/// Why there is no response. No message holds response content.
#[derive(Debug, Error)]
pub enum SendError {
    /// The request is not one HTTP can carry, such as a target over 64 KiB.
    #[error("the request cannot be sent")]
    BadRequest,

    /// No connection to the route.
    #[error("cannot connect to the route of endpoint `{endpoint}`")]
    Connect {
        /// The endpoint name.
        endpoint: String,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The timeout expired before a status arrived.
    #[error("timed out {}", if *.sent { "waiting for the response" } else { "while connecting" })]
    Timeout {
        /// Whether sending had begun.
        sent: bool,
    },

    /// Sending began and the exchange failed before a status arrived.
    #[error("the connection failed before a response arrived")]
    NoResponse(#[source] hyper::Error),

    /// A status arrived and the body cannot be used.
    #[error("status {status}, and the response body {problem}")]
    Body {
        /// The status code.
        status: u16,
        /// What is wrong with the body.
        problem: BodyProblem,
    },
}

impl SendError {
    /// What is known about the call.
    #[must_use]
    pub fn outcome(&self) -> Outcome {
        match self {
            Self::BadRequest | Self::Connect { .. } | Self::Timeout { sent: false } => {
                Outcome::NotSent
            }
            Self::Timeout { sent: true } | Self::NoResponse(_) => Outcome::Unknown,
            Self::Body { status, .. } if is_success(*status) => Outcome::Unknown,
            Self::Body { status, .. } => Outcome::Answered(*status),
        }
    }

    /// Whether the timeout expired.
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Timeout { .. }
                | Self::Body {
                    problem: BodyProblem::Timeout,
                    ..
                }
        )
    }
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// How far a call got: connecting, sending, or the status that arrived. It lives outside the
/// future that the timeout drops.
#[derive(Default)]
struct Progress(AtomicU32);

impl Progress {
    // 0, the default, is connecting.
    const SENDING: u32 = 1;

    fn set(&self, reached: u32) {
        self.0.store(reached, Ordering::Relaxed);
    }

    fn reached(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }

    /// The error of a timeout that expires now. A status is at least 100.
    fn expired(&self) -> SendError {
        match u16::try_from(self.reached()) {
            Ok(status) if status >= 100 => SendError::Body {
                status,
                problem: BodyProblem::Timeout,
            },
            _ => SendError::Timeout {
                sent: self.reached() == Self::SENDING,
            },
        }
    }
}

/// Send `request` once, on a new connection to `127.0.0.1`. `timeout` covers everything from
/// connect to the last body byte. Dropping the future closes the connection.
///
/// An accepted limit: when the server answers early and closes while the request body is still
/// being written, the answer or its body can be lost. The call then ends as unknown, or as the
/// status without its body, never as a success or as not sent.
///
/// # Errors
///
/// Returns a [`SendError`] when no response with a readable body arrived in time;
/// [`SendError::outcome`] says whether the call may have been carried out.
pub async fn send(request: &HttpRequest, timeout: Duration) -> Result<HttpResponse, SendError> {
    send_until(request, &Progress::default(), tokio::time::sleep(timeout)).await
}

/// [`send`], with the expiry of the timeout as a future, so a test can choose when it happens.
async fn send_until(
    request: &HttpRequest,
    progress: &Progress,
    expiry: impl Future<Output = ()>,
) -> Result<HttpResponse, SendError> {
    // A timer takes tokio's cooperative budget. A peer that keeps the attempt busy, such as with
    // `100 Continue` without end, would use it all on every poll, and the timer would never fire.
    let expiry = tokio::task::coop::unconstrained(expiry);
    tokio::select! {
        biased;
        result = attempt(request, progress) => result,
        () = expiry => Err(progress.expired()),
    }
}

fn connect_error(
    request: &HttpRequest,
    error: impl std::error::Error + Send + Sync + 'static,
) -> SendError {
    SendError::Connect {
        endpoint: request.endpoint().to_owned(),
        source: error.into(),
    }
}

async fn attempt(request: &HttpRequest, progress: &Progress) -> Result<HttpResponse, SendError> {
    let message = message(request)?;
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, request.port()))
        .await
        .map_err(|error| connect_error(request, error))?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| connect_error(request, error))?;

    let exchange = async {
        progress.set(Progress::SENDING);
        let response = sender
            .send_request(message)
            .await
            .map_err(SendError::NoResponse)?;
        let status = response.status().as_u16();
        progress.set(u32::from(status));
        let (head, body) = response.into_parts();
        receive(status, &head.headers, body)
            .await
            .map_err(|problem| SendError::Body { status, problem })
    };
    // The connection does the I/O, so it is polled here, with no task of its own. Its error, if
    // any, also reaches the exchange.
    let mut exchange = pin!(exchange);
    tokio::select! {
        result = &mut exchange => result,
        _ = connection => exchange.await,
    }
}

/// The request as hyper sends it. The engine's headers go in last, so they win.
fn message(request: &HttpRequest) -> Result<Request<String>, SendError> {
    let method = match request.method() {
        ForgeMethod::Get => Method::GET,
        ForgeMethod::Post => Method::POST,
        ForgeMethod::Patch => Method::PATCH,
        ForgeMethod::Put => Method::PUT,
        ForgeMethod::Delete => Method::DELETE,
    };
    // A method that defines a body says so when it has none.
    let length = match request.body() {
        Some(body) => Some(body.len()),
        None => matches!(method, Method::POST | Method::PATCH | Method::PUT).then_some(0),
    };
    let mut message = Request::builder()
        .method(method)
        .uri(request.target())
        .body(request.body().unwrap_or_default().to_owned())
        .map_err(|_| SendError::BadRequest)?;

    let headers = message.headers_mut();
    for (name, value) in request.headers() {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| SendError::BadRequest)?;
        let value = HeaderValue::from_str(value).map_err(|_| SendError::BadRequest)?;
        headers.insert(name, value);
    }
    let host = format!("127.0.0.1:{}", request.port());
    let host = HeaderValue::try_from(host).map_err(|_| SendError::BadRequest)?;
    headers.insert(header::HOST, host);
    headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));
    if request.body().is_some() {
        let json = HeaderValue::from_static("application/json");
        headers.insert(header::CONTENT_TYPE, json);
    }
    // How the body is framed is the engine's alone.
    headers.remove(header::TRANSFER_ENCODING);
    headers.remove(header::CONTENT_LENGTH);
    if let Some(length) = length {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    Ok(message)
}

/// Read and parse the body of a response with this status and these headers.
async fn receive(
    status: u16,
    headers: &HeaderMap,
    body: Incoming,
) -> Result<HttpResponse, BodyProblem> {
    let bytes = read(body).await?;
    let text = std::str::from_utf8(&bytes);
    let parsed = if bytes.is_empty() {
        Value::Null
    } else if is_json(headers) {
        serde_json::from_slice(&bytes).map_err(|_| BodyProblem::NotJson)?
    } else {
        Value::String(text.map_err(|_| BodyProblem::NotUtf8)?.to_owned())
    };
    let excerpt = (!is_success(status)).then(|| {
        // A body that got here is UTF-8: JSON that parses is, too.
        let text = text.unwrap_or_default();
        text[..text.floor_char_boundary(EXCERPT_BYTES)].to_owned()
    });
    Ok(HttpResponse {
        status,
        headers: recorded(headers),
        body: parsed,
        excerpt,
    })
}

/// The whole body, read no further than the first frame that passes [`MAX_BODY_BYTES`].
async fn read(mut body: Incoming) -> Result<Vec<u8>, BodyProblem> {
    let mut bytes = Vec::new();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        // A frame that is not data holds trailers, which nothing reads.
        if let Ok(data) = frame.map_err(|_| BodyProblem::Cut)?.into_data() {
            if data.len() > MAX_BODY_BYTES - bytes.len() {
                return Err(BodyProblem::TooLarge);
            }
            bytes.extend_from_slice(&data);
        }
    }
    Ok(bytes)
}

/// Whether the media type is `application/json` or ends in `+json`.
fn is_json(headers: &HeaderMap) -> bool {
    headers.get(header::CONTENT_TYPE).is_some_and(|value| {
        let value = String::from_utf8_lossy(value.as_bytes());
        let media = value.split(';').next().unwrap_or_default().trim();
        let media = media.to_ascii_lowercase();
        media == "application/json" || media.ends_with("+json")
    })
}

/// The [`RECORDED_HEADERS`] that are present, repeated values joined.
fn recorded(headers: &HeaderMap) -> BTreeMap<String, String> {
    RECORDED_HEADERS
        .iter()
        .filter_map(|&name| {
            let values: Vec<_> = headers
                .get_all(name)
                .iter()
                .map(|value| String::from_utf8_lossy(value.as_bytes()))
                .collect();
            (!values.is_empty()).then(|| (name.to_owned(), values.join(", ")))
        })
        .collect()
}

#[cfg(test)]
mod tests;
