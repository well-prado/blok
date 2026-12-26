//! Framework-agnostic HTTP protocol layer for Blok (Clean Architecture Ring 3).
//!
//! Shared across Axum (`blok-server`), Fastify/Hono/Express (`blok-napi`), and `FastAPI` (`blok-pyo3`).

mod cors;
pub mod credential;
pub mod form;
mod form_page;
pub mod frames;
pub mod guard_metrics;
pub mod handler;
pub mod idempotency;
pub mod inertia;
pub mod jwt;
pub mod limits;
mod lines;
pub mod live;
pub mod multipart;
pub mod openapi;
pub mod rate_limit;
pub mod revocation;
mod shared_count;
mod sign_in;
pub mod signature;
pub mod streamed;
mod webhook_once;

pub use cors::preflight;
pub use credential::{CredentialError, credential_of, header_credential, verify_credential};
pub use form::FormBinding;
pub use frames::{FrameSlot, FrameStream, framed, join_frames, split_frames};
pub use handler::{
    AnswerOptions, Authenticator, HeaderValue, HttpAnswer, HttpBinding, HttpRequest, answer,
    build_request_payload, check_fields, cross_site, cross_site_cookie_use,
    cross_site_cookie_write, finish, http_binding, parse_cookie_header, validate_auth_bindings,
};
pub use idempotency::{
    IdempotencyKeys, IdempotencyPolicy, KeySlot, REPLAYED_HEADER, validate_idempotency_bindings,
};
pub use inertia::{Inertia, PageRenderer, Rendered};
pub use jwt::{JwtHs256Authenticator, sign_jwt_hs256};
pub use limits::NamedLimits;
pub use lines::{BodySource, CODE_PAYLOAD_TOO_LARGE, too_large};
pub use multipart::{insert_or_append, parse_multipart_form_data};
pub use openapi::openapi_document;
pub use rate_limit::{RateLimiter, client_addr, client_ip, join_forwarded_for, rate_limit_key};
pub use revocation::RevocationCheck;
pub use sign_in::CODE_SIGN_IN_LOOP;
pub use signature::{sign_hmac_hex, verify_signature};
