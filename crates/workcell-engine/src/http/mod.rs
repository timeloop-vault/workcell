//! The checks, the request and the client of a `call: http` step (docs/adr/0040-http-step.md,
//! sections 1, 2, 4, 5 and 6). The engine runs the step in `engine/http_step.rs`.

mod check;
mod client;
mod request;

pub(crate) use check::no_route;
pub use check::{CallRefused, HttpCheckError, check_http_calls};
pub use client::{BodyProblem, HttpResponse, Outcome, SendError, send};
pub use request::{HttpRequest, RequestError};

/// The largest body, in bytes: of a request as serialised, and of a response as received.
pub const MAX_BODY_BYTES: usize = 1_048_576;
