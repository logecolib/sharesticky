//! Linking devices to accounts (ADR 0001, decision 2).
//!
//! A device is an iroh endpoint, whose id is its Ed25519 public key. To link
//! it, the signed-in app asks for a challenge and signs
//! [`proof_message`]`(account, nonce)` with the endpoint's key. The server
//! checks the signature against the endpoint id, so it never sees a private
//! key, and a proof made for one account or challenge is useless elsewhere.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{AppState, auth::Account, error::ApiError, secrets::new_token};

/// How long a challenge can be answered.
pub const CHALLENGE_LIFETIME: Duration = Duration::minutes(5);
/// Longest device name, in characters.
pub const MAX_NAME: usize = 100;

/// The exact bytes a device signs: `sharesticky-device-v1\n<account id>\n<nonce>`,
/// with the account id in lowercase hyphenated form.
pub fn proof_message(account_id: Uuid, nonce: &str) -> String {
    format!("sharesticky-device-v1\n{account_id}\n{nonce}")
}

/// A fresh challenge for this account.
pub async fn challenge(
    State(state): State<AppState>,
    account: Account,
) -> Result<impl IntoResponse, ApiError> {
    let now = state.clock.now();
    let nonce = new_token();
    sqlx::query(
        "INSERT INTO device_challenges (nonce, account_id, created_at, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(&nonce)
    .bind(account.id)
    .bind(now)
    .bind(now + CHALLENGE_LIFETIME)
    .execute(&state.db)
    .await?;
    Ok(Json(json!({ "nonce": nonce })))
}

#[derive(Deserialize)]
pub struct LinkRequest {
    pub endpoint_id: String,
    pub name: String,
    pub nonce: String,
    pub signature: String,
}

#[derive(sqlx::FromRow)]
struct Challenge {
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct Existing {
    id: Uuid,
    account_id: Uuid,
    revoked_at: Option<DateTime<Utc>>,
}

/// Link the device that signed the challenge. 201 when newly linked, 200 when
/// it was already this account's (the name is updated).
pub async fn link(
    State(state): State<AppState>,
    account: Account,
    Json(req): Json<LinkRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let endpoint_id = req.endpoint_id.trim().to_lowercase();
    let key = parse_endpoint_id(&endpoint_id).ok_or(ApiError::BadRequest("endpoint_id must be 64 hex characters (an Ed25519 public key)"))?;
    let signature = parse_signature(&req.signature).ok_or(ApiError::BadRequest("signature must be 128 hex characters"))?;
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(ApiError::BadRequest("name must be 1 to 100 characters"));
    }
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;

    let challenge: Option<Challenge> = sqlx::query_as(
        "SELECT expires_at, used_at FROM device_challenges
         WHERE nonce = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(&req.nonce)
    .bind(account.id)
    .fetch_optional(&mut *tx)
    .await?;
    let usable = challenge.is_some_and(|c| c.used_at.is_none() && now <= c.expires_at);
    if !usable {
        return Err(ApiError::Forbidden("challenge is unknown, used or expired"));
    }
    // Any answer, right or wrong, uses the challenge up.
    sqlx::query("UPDATE device_challenges SET used_at = $2 WHERE nonce = $1")
        .bind(&req.nonce)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    if key
        .verify_strict(proof_message(account.id, &req.nonce).as_bytes(), &signature)
        .is_err()
    {
        tx.commit().await?;
        return Err(ApiError::Forbidden("signature does not prove this endpoint"));
    }

    let existing: Option<Existing> =
        sqlx::query_as("SELECT id, account_id, revoked_at FROM devices WHERE endpoint_id = $1 FOR UPDATE")
            .bind(&endpoint_id)
            .fetch_optional(&mut *tx)
            .await?;
    let (status, device_id) = match existing {
        Some(d) if d.revoked_at.is_none() && d.account_id != account.id => {
            return Err(ApiError::Conflict("this device is linked to another account"));
        }
        Some(d) if d.revoked_at.is_none() => {
            sqlx::query("UPDATE devices SET name = $2 WHERE id = $1")
                .bind(d.id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            (StatusCode::OK, d.id)
        }
        Some(d) => {
            sqlx::query(
                "UPDATE devices SET account_id = $2, name = $3, created_at = $4, revoked_at = NULL
                 WHERE id = $1",
            )
            .bind(d.id)
            .bind(account.id)
            .bind(name)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            (StatusCode::CREATED, d.id)
        }
        None => {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO devices (id, account_id, endpoint_id, name, created_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(account.id)
            .bind(&endpoint_id)
            .bind(name)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            (StatusCode::CREATED, id)
        }
    };
    tx.commit().await?;
    Ok((status, Json(json!({ "device_id": device_id }))))
}

#[derive(sqlx::FromRow, serde::Serialize)]
struct Device {
    id: Uuid,
    endpoint_id: String,
    name: String,
    created_at: DateTime<Utc>,
}

/// This account's linked devices.
pub async fn list(
    State(state): State<AppState>,
    account: Account,
) -> Result<impl IntoResponse, ApiError> {
    let devices: Vec<Device> = sqlx::query_as(
        "SELECT id, endpoint_id, name, created_at FROM devices
         WHERE account_id = $1 AND revoked_at IS NULL ORDER BY created_at, id",
    )
    .bind(account.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(json!({ "devices": devices })))
}

/// Remove one of this account's devices. Anything else is "not found".
pub async fn remove(
    State(state): State<AppState>,
    account: Account,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let id: Uuid = id.parse().map_err(|_| ApiError::NotFound)?;
    let removed = sqlx::query(
        "UPDATE devices SET revoked_at = $3
         WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(account.id)
    .bind(state.clock.now())
    .execute(&state.db)
    .await?;
    if removed.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

fn parse_endpoint_id(hex_id: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = hex::decode(hex_id).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

fn parse_signature(hex_sig: &str) -> Option<Signature> {
    let bytes: [u8; 64] = hex::decode(hex_sig.trim()).ok()?.try_into().ok()?;
    Some(Signature::from_bytes(&bytes))
}
