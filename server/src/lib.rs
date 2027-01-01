//! The ShareSticky sharing server: accounts, devices and who may sync what.
//! Note content never passes through here (ADR 0001).

pub mod auth;
pub mod clock;
pub mod devices;
pub mod error;
pub mod email;
pub mod secrets;

use std::sync::Arc;

use axum::{
    Router,
    routing::{delete, get, post},
};
use sqlx::PgPool;

use crate::{clock::Clock, email::EmailSender};

/// Everything a request handler needs. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub clock: Arc<dyn Clock>,
    pub email: Arc<dyn EmailSender>,
    /// Server secret mixed into code hashes, so a leaked table of 6-digit code
    /// hashes can't be reversed by trying all million codes.
    pub pepper: Arc<[u8]>,
}

/// The HTTP API.
pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/v1/auth/start", post(auth::start))
        .route("/v1/auth/verify", post(auth::verify))
        .route("/v1/me", get(auth::me))
        .route("/v1/devices/challenge", post(devices::challenge))
        .route("/v1/devices", post(devices::link).get(devices::list))
        .route("/v1/devices/{id}", delete(devices::remove))
        .with_state(state)
}
