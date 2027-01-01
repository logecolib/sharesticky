//! Sign-in by emailed one-time code, and sessions (ADR 0001, decision 1).

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{
    AppState,
    email::Email,
    secrets::{hash_code, hash_token, new_code, new_token},
};

/// How long an emailed code can be used.
pub const CODE_LIFETIME: Duration = Duration::minutes(10);
/// Wrong tries after which a code stops working.
pub const MAX_ATTEMPTS: i32 = 5;
/// Codes one address can be sent per [`CODE_WINDOW`].
pub const MAX_CODES_PER_WINDOW: i64 = 5;
pub const CODE_WINDOW: Duration = Duration::hours(1);
/// A session ends after this long without use.
pub const SESSION_IDLE_LIMIT: Duration = Duration::days(90);

#[derive(Deserialize)]
pub struct StartRequest {
    pub email: String,
}

#[derive(Deserialize)]
pub struct VerifyRequest {
    pub email: String,
    pub code: String,
}

#[derive(Debug)]
pub enum ApiError {
    BadRequest(&'static str),
    Unauthorized,
    TooManyRequests,
    EmailUnavailable,
    Internal,
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!("database: {e}");
        ApiError::Internal
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "not signed in"),
            ApiError::TooManyRequests => (StatusCode::TOO_MANY_REQUESTS, "too many codes; try again later"),
            ApiError::EmailUnavailable => (StatusCode::SERVICE_UNAVAILABLE, "email cannot be sent right now"),
            ApiError::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

/// Lower-case, trimmed, and shaped like an address; `None` otherwise.
pub fn normalize_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_lowercase();
    let (local, domain) = email.split_once('@')?;
    let well_formed = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains('@')
        && !email.chars().any(char::is_whitespace)
        && email.len() <= 254;
    well_formed.then_some(email)
}

/// Email a fresh code. Answers the same whether or not an account exists.
pub async fn start(
    State(state): State<AppState>,
    Json(req): Json<StartRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let email = normalize_email(&req.email).ok_or(ApiError::BadRequest("not an email address"))?;
    let now = state.clock.now();

    let recent: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM login_codes WHERE email = $1 AND created_at > $2")
            .bind(&email)
            .bind(now - CODE_WINDOW)
            .fetch_one(&state.db)
            .await?;
    if recent >= MAX_CODES_PER_WINDOW {
        return Err(ApiError::TooManyRequests);
    }

    let code = new_code();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO login_codes (email, code_hash, created_at, expires_at)
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(&email)
    .bind(hash_code(&state.pepper, &email, &code))
    .bind(now)
    .bind(now + CODE_LIFETIME)
    .fetch_one(&state.db)
    .await?;

    let sent = state
        .email
        .send(Email {
            to: email.clone(),
            subject: format!("Your ShareSticky sign-in code: {code}"),
            text: format!(
                "Your ShareSticky sign-in code is {code}.\n\nIt expires in 10 minutes. \
                 If you didn't ask for it, you can ignore this email."
            ),
        })
        .await;
    if let Err(e) = sent {
        tracing::warn!("{e}");
        // Nobody received it, so it shouldn't count against the limit.
        sqlx::query("DELETE FROM login_codes WHERE id = $1").bind(id).execute(&state.db).await?;
        return Err(ApiError::EmailUnavailable);
    }

    Ok((StatusCode::ACCEPTED, Json(json!({}))))
}

#[derive(sqlx::FromRow)]
struct LoginCode {
    id: i64,
    code_hash: String,
    expires_at: DateTime<Utc>,
    attempts: i32,
    used_at: Option<DateTime<Utc>>,
}

/// Trade the latest code for a session; the first sign-in creates the account.
pub async fn verify(
    State(state): State<AppState>,
    Json(req): Json<VerifyRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let email = normalize_email(&req.email).ok_or(ApiError::Unauthorized)?;
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;

    let latest: Option<LoginCode> = sqlx::query_as(
        "SELECT id, code_hash, expires_at, attempts, used_at FROM login_codes
         WHERE email = $1 ORDER BY id DESC LIMIT 1 FOR UPDATE",
    )
    .bind(&email)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(code) = latest else {
        return Err(ApiError::Unauthorized);
    };
    let id = code.id;
    if code.used_at.is_some() || now > code.expires_at || code.attempts >= MAX_ATTEMPTS {
        return Err(ApiError::Unauthorized);
    }
    if !same(&code.code_hash, &hash_code(&state.pepper, &email, req.code.trim())) {
        sqlx::query("UPDATE login_codes SET attempts = attempts + 1 WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Err(ApiError::Unauthorized);
    }

    sqlx::query("UPDATE login_codes SET used_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO accounts (id, email, created_at) VALUES ($1, $2, $3)
         ON CONFLICT (email) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(&email)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let account_id: Uuid = sqlx::query_scalar("SELECT id FROM accounts WHERE email = $1")
        .bind(&email)
        .fetch_one(&mut *tx)
        .await?;
    let token = new_token();
    sqlx::query(
        "INSERT INTO sessions (token_hash, account_id, created_at, last_used_at)
         VALUES ($1, $2, $3, $3)",
    )
    .bind(hash_token(&token))
    .bind(account_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(json!({ "token": token, "account_id": account_id })))
}

/// The signed-in account. Using a session keeps it alive.
pub async fn me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let account = authenticate(&state, &headers).await?;
    Ok(Json(json!({ "account_id": account.id, "email": account.email })))
}

pub struct Account {
    pub id: Uuid,
    pub email: String,
}

/// The account behind the request's bearer token, if the session is live.
pub async fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<Account, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiError::Unauthorized)?;
    let now = state.clock.now();
    let hash = hash_token(token);

    let session: Option<(Uuid, String)> = sqlx::query_as(
        "UPDATE sessions s SET last_used_at = $2
         FROM accounts a
         WHERE s.token_hash = $1 AND s.account_id = a.id
           AND s.revoked_at IS NULL AND s.last_used_at >= $3
         RETURNING a.id, a.email",
    )
    .bind(&hash)
    .bind(now)
    .bind(now - SESSION_IDLE_LIMIT)
    .fetch_optional(&state.db)
    .await?;
    let (id, email) = session.ok_or(ApiError::Unauthorized)?;
    Ok(Account { id, email })
}

/// Equal strings, compared without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
