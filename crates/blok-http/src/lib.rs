//! Framework-agnostic HTTP protocol layer for Blok (Clean Architecture Ring 3).
//!
//! Shared across Axum (`blok-server`), Fastify/Hono/Express (`blok-napi`), and `FastAPI` (`blok-pyo3`).

pub mod handler;
pub mod jwt;
pub mod multipart;
pub mod openapi;
pub mod signature;

pub use handler::{
    AnswerOptions, Authenticator, HeaderValue, HttpAnswer, HttpBinding, HttpRequest, answer,
    http_binding, validate_auth_bindings,
};
pub use jwt::{JwtHs256Authenticator, sign_jwt_hs256};
pub use multipart::parse_multipart_form_data;
pub use openapi::openapi_document;
pub use signature::{sign_hmac_hex, verify_signature};
