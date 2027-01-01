//! A test server over a fresh database, with faked email and clock.
#![allow(dead_code)] // each test file uses a different part

use std::sync::Arc;

pub use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
pub use chrono::{Duration, TimeZone, Utc};
use http_body_util::BodyExt;
pub use serde_json::{Value, json};
use sharesticky_server::{AppState, app, clock::FakeClock, email::FakeEmail};
pub use sqlx::PgPool;
pub use tower::ServiceExt;

pub struct Server {
    pub app: Router,
    pub email: Arc<FakeEmail>,
    pub clock: Arc<FakeClock>,
    pub db: PgPool,
}

impl Server {
    pub fn new(db: PgPool) -> Self {
        let email = Arc::new(FakeEmail::default());
        let clock = Arc::new(FakeClock::at(Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap()));
        let state = AppState {
            db: db.clone(),
            clock: clock.clone(),
            email: email.clone(),
            pepper: b"test pepper, at least thirty-two chars".to_vec().into(),
        };
        Self { app: app(state), email, clock, db }
    }

    pub async fn call(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    pub async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    /// A request as a signed-in user (`token`), with an optional JSON body.
    pub async fn as_user(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        };
        self.call(request.unwrap()).await
    }

    pub async fn me(&self, token: &str) -> (StatusCode, Value) {
        self.call(
            Request::get("/v1/me")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    pub async fn start(&self, email: &str) -> StatusCode {
        self.post("/v1/auth/start", json!({ "email": email })).await.0
    }

    pub async fn verify(&self, email: &str, code: &str) -> (StatusCode, Value) {
        self.post("/v1/auth/verify", json!({ "email": email, "code": code })).await
    }

    /// The code in the most recent email to `to`.
    pub fn code_sent_to(&self, to: &str) -> String {
        let email = self
            .email
            .sent()
            .into_iter()
            .rev()
            .find(|e| e.to == to)
            .unwrap_or_else(|| panic!("no email to {to}"));
        email
            .text
            .split(|c: char| !c.is_ascii_digit())
            .find(|w| w.len() == 6)
            .expect("a 6-digit code in the email")
            .to_string()
    }

    pub async fn sign_in(&self, email: &str) -> Value {
        assert_eq!(self.start(email).await, StatusCode::ACCEPTED);
        // The server writes to the normalized address.
        let code = self.code_sent_to(&email.trim().to_lowercase());
        let (status, body) = self.verify(email, &code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

pub fn wrong(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}
