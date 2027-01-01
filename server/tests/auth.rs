//! Sign-in by emailed code, driven through the HTTP API against a real
//! Postgres (each test gets a fresh database from `sqlx::test`).

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use chrono::{Duration, TimeZone, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sharesticky_server::{AppState, app, clock::FakeClock, email::FakeEmail};
use sqlx::PgPool;
use tower::ServiceExt;

struct Server {
    app: Router,
    email: Arc<FakeEmail>,
    clock: Arc<FakeClock>,
    db: PgPool,
}

impl Server {
    fn new(db: PgPool) -> Self {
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

    async fn call(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn me(&self, token: &str) -> (StatusCode, Value) {
        self.call(
            Request::get("/v1/me")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn start(&self, email: &str) -> StatusCode {
        self.post("/v1/auth/start", json!({ "email": email })).await.0
    }

    async fn verify(&self, email: &str, code: &str) -> (StatusCode, Value) {
        self.post("/v1/auth/verify", json!({ "email": email, "code": code })).await
    }

    /// The code in the most recent email to `to`.
    fn code_sent_to(&self, to: &str) -> String {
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

    async fn sign_in(&self, email: &str) -> Value {
        assert_eq!(self.start(email).await, StatusCode::ACCEPTED);
        // The server writes to the normalized address.
        let code = self.code_sent_to(&email.trim().to_lowercase());
        let (status, body) = self.verify(email, &code).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn wrong(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

#[sqlx::test]
async fn health_answers(db: PgPool) {
    let server = Server::new(db);
    let response = server
        .app
        .clone()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

mod asking_for_a_code {
    use super::*;

    #[sqlx::test]
    async fn emails_a_six_digit_code(db: PgPool) {
        let server = Server::new(db);

        assert_eq!(server.start("ana@example.com").await, StatusCode::ACCEPTED);

        assert_eq!(server.code_sent_to("ana@example.com").len(), 6);
    }

    #[sqlx::test]
    async fn answers_the_same_whether_or_not_the_account_exists(db: PgPool) {
        let server = Server::new(db);
        server.sign_in("known@example.com").await;

        let known = server.post("/v1/auth/start", json!({ "email": "known@example.com" })).await;
        let new = server.post("/v1/auth/start", json!({ "email": "new@example.com" })).await;

        assert_eq!(known, new);
    }

    #[sqlx::test]
    async fn ignores_case_and_surrounding_spaces_in_the_address(db: PgPool) {
        let server = Server::new(db);

        server.start("  Ana@Example.COM ").await;

        assert_eq!(server.email.sent()[0].to, "ana@example.com");
    }

    #[sqlx::test]
    async fn refuses_something_that_is_not_an_address(db: PgPool) {
        let server = Server::new(db);

        for bad in ["", "ana", "@example.com", "ana@", "ana @example.com", "a@b@c"] {
            assert_eq!(server.start(bad).await, StatusCode::BAD_REQUEST, "{bad:?}");
        }
        assert!(server.email.sent().is_empty());
    }

    #[sqlx::test]
    async fn refuses_a_sixth_code_within_an_hour(db: PgPool) {
        let server = Server::new(db);
        for _ in 0..5 {
            assert_eq!(server.start("ana@example.com").await, StatusCode::ACCEPTED);
        }

        assert_eq!(server.start("ana@example.com").await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(server.email.sent().len(), 5);
    }

    #[sqlx::test]
    async fn allows_codes_again_after_the_hour(db: PgPool) {
        let server = Server::new(db);
        for _ in 0..5 {
            server.start("ana@example.com").await;
        }

        server.clock.advance(Duration::minutes(61));

        assert_eq!(server.start("ana@example.com").await, StatusCode::ACCEPTED);
    }

    #[sqlx::test]
    async fn the_limit_is_per_address(db: PgPool) {
        let server = Server::new(db);
        for _ in 0..5 {
            server.start("ana@example.com").await;
        }

        assert_eq!(server.start("bo@example.com").await, StatusCode::ACCEPTED);
    }

    #[sqlx::test]
    async fn says_so_when_the_email_cannot_be_sent(db: PgPool) {
        let server = Server::new(db);
        server.email.set_failing(true);

        assert_eq!(server.start("ana@example.com").await, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[sqlx::test]
    async fn stores_only_a_hash_of_the_code(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let code = server.code_sent_to("ana@example.com");

        let stored: String = sqlx::query_scalar("SELECT code_hash FROM login_codes")
            .fetch_one(&server.db)
            .await
            .unwrap();

        assert!(!stored.contains(&code));
        assert_eq!(stored.len(), 64);
    }
}

mod signing_in_with_the_code {
    use super::*;

    #[sqlx::test]
    async fn gives_a_token_that_identifies_the_account(db: PgPool) {
        let server = Server::new(db);
        let signed_in = server.sign_in("ana@example.com").await;

        let (status, me) = server.me(signed_in["token"].as_str().unwrap()).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(me["email"], "ana@example.com");
        assert_eq!(me["account_id"], signed_in["account_id"]);
    }

    #[sqlx::test]
    async fn signing_in_again_reaches_the_same_account(db: PgPool) {
        let server = Server::new(db);
        let first = server.sign_in("ana@example.com").await;

        let second = server.sign_in("ANA@example.com").await;

        assert_eq!(first["account_id"], second["account_id"]);
        assert_ne!(first["token"], second["token"]);
    }

    #[sqlx::test]
    async fn refuses_a_wrong_code(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let code = server.code_sent_to("ana@example.com");

        let (status, body) = server.verify("ana@example.com", &wrong(&code)).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.get("token").is_none());
    }

    #[sqlx::test]
    async fn refuses_a_code_sent_to_another_address(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let code = server.code_sent_to("ana@example.com");

        assert_eq!(server.verify("bo@example.com", &code).await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn refuses_a_code_after_ten_minutes(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let code = server.code_sent_to("ana@example.com");

        server.clock.advance(Duration::minutes(10) + Duration::seconds(1));

        assert_eq!(server.verify("ana@example.com", &code).await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn a_code_works_only_once(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let code = server.code_sent_to("ana@example.com");
        assert_eq!(server.verify("ana@example.com", &code).await.0, StatusCode::OK);

        assert_eq!(server.verify("ana@example.com", &code).await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn five_wrong_tries_end_the_code(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let code = server.code_sent_to("ana@example.com");
        for _ in 0..5 {
            server.verify("ana@example.com", &wrong(&code)).await;
        }

        assert_eq!(server.verify("ana@example.com", &code).await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn a_newer_code_replaces_the_older_one(db: PgPool) {
        let server = Server::new(db);
        server.start("ana@example.com").await;
        let older = server.code_sent_to("ana@example.com");
        server.start("ana@example.com").await;
        let newer = server.code_sent_to("ana@example.com");

        if older != newer {
            assert_eq!(server.verify("ana@example.com", &older).await.0, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(server.verify("ana@example.com", &newer).await.0, StatusCode::OK);
    }

    #[sqlx::test]
    async fn stores_only_a_hash_of_the_token(db: PgPool) {
        let server = Server::new(db);
        let token = server.sign_in("ana@example.com").await["token"].as_str().unwrap().to_string();

        let stored: String = sqlx::query_scalar("SELECT token_hash FROM sessions")
            .fetch_one(&server.db)
            .await
            .unwrap();

        assert_ne!(stored, token);
        assert!(!stored.contains(&token));
    }
}

mod sessions {
    use super::*;

    async fn token(server: &Server) -> String {
        server.sign_in("ana@example.com").await["token"].as_str().unwrap().to_string()
    }

    #[sqlx::test]
    async fn no_token_is_refused(db: PgPool) {
        let server = Server::new(db);

        let (status, _) = server
            .call(Request::get("/v1/me").body(Body::empty()).unwrap())
            .await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn an_unknown_token_is_refused(db: PgPool) {
        let server = Server::new(db);
        token(&server).await;

        assert_eq!(server.me("not-a-real-token").await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn expires_after_ninety_days_unused(db: PgPool) {
        let server = Server::new(db);
        let token = token(&server).await;

        server.clock.advance(Duration::days(90) + Duration::seconds(1));

        assert_eq!(server.me(&token).await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test]
    async fn using_it_keeps_it_alive(db: PgPool) {
        let server = Server::new(db);
        let token = token(&server).await;

        server.clock.advance(Duration::days(60));
        assert_eq!(server.me(&token).await.0, StatusCode::OK);
        server.clock.advance(Duration::days(60));

        assert_eq!(server.me(&token).await.0, StatusCode::OK);
    }
}
