//! Linking a device to an account: the app proves it owns its iroh identity
//! (an Ed25519 key) by signing a server challenge (ADR 0001, decision 2).

mod common;

use common::*;
use ed25519_dalek::{Signer, SigningKey};

/// A device's iroh identity, as the app holds it.
struct Identity(SigningKey);

impl Identity {
    fn new() -> Self {
        Self(SigningKey::from_bytes(&rand::random::<[u8; 32]>()))
    }

    /// What iroh shows as the endpoint id: the public key, lowercase hex.
    fn endpoint_id(&self) -> String {
        hex::encode(self.0.verifying_key().as_bytes())
    }

    /// The proof, over the exact message the server documents.
    fn sign(&self, account_id: &str, nonce: &str) -> String {
        let message = format!("sharesticky-device-v1\n{account_id}\n{nonce}");
        hex::encode(self.0.sign(message.as_bytes()).to_bytes())
    }
}

struct User {
    token: String,
    account_id: String,
}

async fn user(server: &Server, email: &str) -> User {
    let signed_in = server.sign_in(email).await;
    User {
        token: signed_in["token"].as_str().unwrap().into(),
        account_id: signed_in["account_id"].as_str().unwrap().into(),
    }
}

async fn challenge(server: &Server, user: &User) -> String {
    let (status, body) = server.as_user("POST", "/v1/devices/challenge", &user.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["nonce"].as_str().unwrap().into()
}

async fn link_with(server: &Server, user: &User, body: Value) -> (StatusCode, Value) {
    server.as_user("POST", "/v1/devices", &user.token, Some(body)).await
}

/// Ask for a challenge and answer it properly.
async fn link(server: &Server, user: &User, device: &Identity, name: &str) -> (StatusCode, Value) {
    let nonce = challenge(server, user).await;
    link_with(
        server,
        user,
        json!({
            "endpoint_id": device.endpoint_id(),
            "name": name,
            "nonce": nonce,
            "signature": device.sign(&user.account_id, &nonce),
        }),
    )
    .await
}

async fn devices(server: &Server, user: &User) -> Vec<Value> {
    let (status, body) = server.as_user("GET", "/v1/devices", &user.token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["devices"].as_array().unwrap().clone()
}

mod linking {
    use super::*;

    #[sqlx::test]
    async fn a_device_that_signs_the_challenge_is_linked(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let laptop = Identity::new();

        let (status, body) = link(&server, &ana, &laptop, "Ana's laptop").await;

        assert_eq!(status, StatusCode::CREATED, "{body}");
        let listed = devices(&server, &ana).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], body["device_id"]);
        assert_eq!(listed[0]["endpoint_id"], laptop.endpoint_id());
        assert_eq!(listed[0]["name"], "Ana's laptop");
    }

    #[sqlx::test]
    async fn a_signature_by_another_key_is_refused(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let claimed = Identity::new();
        let actual = Identity::new();
        let nonce = challenge(&server, &ana).await;

        let (status, _) = link_with(
            &server,
            &ana,
            json!({
                "endpoint_id": claimed.endpoint_id(),
                "name": "not mine",
                "nonce": nonce,
                "signature": actual.sign(&ana.account_id, &nonce),
            }),
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(devices(&server, &ana).await.is_empty());
    }

    #[sqlx::test]
    async fn a_signature_made_for_another_account_is_refused(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let bo = user(&server, "bo@example.com").await;
        let device = Identity::new();
        let nonce = challenge(&server, &ana).await;

        let (status, _) = link_with(
            &server,
            &ana,
            json!({
                "endpoint_id": device.endpoint_id(),
                "name": "laptop",
                "nonce": nonce,
                "signature": device.sign(&bo.account_id, &nonce),
            }),
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[sqlx::test]
    async fn a_challenge_works_once(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let device = Identity::new();
        let nonce = challenge(&server, &ana).await;
        let body = json!({
            "endpoint_id": device.endpoint_id(),
            "name": "laptop",
            "nonce": nonce,
            "signature": device.sign(&ana.account_id, &nonce),
        });
        assert_eq!(link_with(&server, &ana, body.clone()).await.0, StatusCode::CREATED);

        assert_eq!(link_with(&server, &ana, body).await.0, StatusCode::FORBIDDEN);
    }

    #[sqlx::test]
    async fn a_challenge_expires_after_five_minutes(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let device = Identity::new();
        let nonce = challenge(&server, &ana).await;

        server.clock.advance(Duration::minutes(5) + Duration::seconds(1));

        let (status, _) = link_with(
            &server,
            &ana,
            json!({
                "endpoint_id": device.endpoint_id(),
                "name": "laptop",
                "nonce": nonce,
                "signature": device.sign(&ana.account_id, &nonce),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[sqlx::test]
    async fn a_challenge_given_to_someone_else_cannot_be_used(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let bo = user(&server, "bo@example.com").await;
        let device = Identity::new();
        let bos_nonce = challenge(&server, &bo).await;

        let (status, _) = link_with(
            &server,
            &ana,
            json!({
                "endpoint_id": device.endpoint_id(),
                "name": "laptop",
                "nonce": bos_nonce,
                "signature": device.sign(&ana.account_id, &bos_nonce),
            }),
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[sqlx::test]
    async fn malformed_ids_signatures_and_names_are_refused(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let device = Identity::new();

        for (endpoint_id, signature, name) in [
            ("not-hex".to_string(), None, "laptop"),
            ("ab".repeat(31), None, "laptop"),
            (device.endpoint_id(), Some("zz".repeat(64)), "laptop"),
            (device.endpoint_id(), Some("ab".repeat(10)), "laptop"),
            (device.endpoint_id(), None, "   "),
            (device.endpoint_id(), None, &"x".repeat(101)),
        ] {
            let nonce = challenge(&server, &ana).await;
            let signature = signature.unwrap_or_else(|| device.sign(&ana.account_id, &nonce));
            let (status, _) = link_with(
                &server,
                &ana,
                json!({ "endpoint_id": endpoint_id, "name": name, "nonce": nonce, "signature": signature }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{endpoint_id} {signature} {name:?}");
        }
    }

    #[sqlx::test]
    async fn linking_the_same_device_again_keeps_one_entry_with_the_new_name(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let laptop = Identity::new();
        let (_, first) = link(&server, &ana, &laptop, "laptop").await;

        let (status, again) = link(&server, &ana, &laptop, "work laptop").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(again["device_id"], first["device_id"]);
        let listed = devices(&server, &ana).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["name"], "work laptop");
    }

    #[sqlx::test]
    async fn a_device_linked_to_one_account_cannot_join_another(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let bo = user(&server, "bo@example.com").await;
        let laptop = Identity::new();
        link(&server, &ana, &laptop, "laptop").await;

        let (status, _) = link(&server, &bo, &laptop, "laptop").await;

        assert_eq!(status, StatusCode::CONFLICT);
        assert!(devices(&server, &bo).await.is_empty());
    }

    #[sqlx::test]
    async fn needs_a_signed_in_user(db: PgPool) {
        let server = Server::new(db);

        assert_eq!(
            server.as_user("POST", "/v1/devices/challenge", "nope", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            server.as_user("POST", "/v1/devices", "nope", Some(json!({}))).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(server.as_user("GET", "/v1/devices", "nope", None).await.0, StatusCode::UNAUTHORIZED);
    }
}

mod listing_and_removing {
    use super::*;

    #[sqlx::test]
    async fn lists_only_my_devices(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let bo = user(&server, "bo@example.com").await;
        link(&server, &ana, &Identity::new(), "laptop").await;
        link(&server, &ana, &Identity::new(), "desktop").await;
        link(&server, &bo, &Identity::new(), "bo's").await;

        let mut names: Vec<_> = devices(&server, &ana).await.iter().map(|d| d["name"].clone()).collect();
        names.sort_by_key(|n| n.to_string());

        assert_eq!(names, [json!("desktop"), json!("laptop")]);
    }

    #[sqlx::test]
    async fn a_removed_device_is_no_longer_listed(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let (_, linked) = link(&server, &ana, &Identity::new(), "old laptop").await;
        let path = format!("/v1/devices/{}", linked["device_id"].as_str().unwrap());

        let (status, _) = server.as_user("DELETE", &path, &ana.token, None).await;

        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(devices(&server, &ana).await.is_empty());
    }

    #[sqlx::test]
    async fn someone_elses_device_cannot_be_removed(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let bo = user(&server, "bo@example.com").await;
        let (_, linked) = link(&server, &ana, &Identity::new(), "laptop").await;
        let path = format!("/v1/devices/{}", linked["device_id"].as_str().unwrap());

        let (status, _) = server.as_user("DELETE", &path, &bo.token, None).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(devices(&server, &ana).await.len(), 1);
    }

    #[sqlx::test]
    async fn an_unknown_device_id_is_not_found(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;

        for id in ["00000000-0000-0000-0000-000000000000", "not-a-uuid"] {
            let (status, _) = server.as_user("DELETE", &format!("/v1/devices/{id}"), &ana.token, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        }
    }

    #[sqlx::test]
    async fn a_removed_device_can_be_linked_again_even_by_another_account(db: PgPool) {
        let server = Server::new(db);
        let ana = user(&server, "ana@example.com").await;
        let bo = user(&server, "bo@example.com").await;
        let laptop = Identity::new();
        let (_, linked) = link(&server, &ana, &laptop, "laptop").await;
        let path = format!("/v1/devices/{}", linked["device_id"].as_str().unwrap());
        server.as_user("DELETE", &path, &ana.token, None).await;

        let (status, _) = link(&server, &bo, &laptop, "now bo's").await;

        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(devices(&server, &bo).await.len(), 1);
        assert!(devices(&server, &ana).await.is_empty());
    }
}
