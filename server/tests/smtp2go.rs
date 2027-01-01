//! The SMTP2GO adapter, against a local stand-in for SMTP2GO's HTTP API.
//! Nothing here touches the real network.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use sharesticky_server::email::{Email, EmailSender, from_env, smtp2go::Smtp2Go};

const KEY: &str = "api-TESTKEY0123456789ABCDEFGHIJKLM";

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    body: Value,
    delay: Duration,
}

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(HeaderMap, Value)>>>);

/// A stand-in SMTP2GO that answers every send with `reply`.
async fn stand_in(reply: Reply) -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/v3/email/send",
            post(
                |State((reply, seen)): State<(Reply, Seen)>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    seen.0.lock().unwrap().push((headers, body));
                    tokio::time::sleep(reply.delay).await;
                    (reply.status, Json(reply.body))
                },
            ),
        )
        .with_state((reply, seen.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v3", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, seen)
}

fn ok() -> Reply {
    Reply {
        status: StatusCode::OK,
        body: json!({
            "request_id": "aa253464-0bd0-467a-b24b-6159dcd7be60",
            "data": { "succeeded": 1, "failed": 0, "failures": [], "email_id": "1u0SwL-B9zBpi9ffUq-JAB2" }
        }),
        delay: Duration::ZERO,
    }
}

fn replying(status: StatusCode, body: Value) -> Reply {
    Reply { status, body, delay: Duration::ZERO }
}

fn code_email() -> Email {
    Email {
        to: "ana@example.com".into(),
        subject: "Your ShareSticky sign-in code: 123456".into(),
        text: "Your ShareSticky sign-in code is 123456.".into(),
    }
}

fn adapter(url: &str) -> Smtp2Go {
    Smtp2Go::new(KEY.into(), "ShareSticky <noreply@sharesticky.com>".into()).with_endpoint(url.into())
}

mod sending {
    use super::*;

    #[tokio::test]
    async fn posts_the_email_to_smtp2go() {
        let (url, seen) = stand_in(ok()).await;

        adapter(&url).send(code_email()).await.unwrap();

        let (_, body) = seen.0.lock().unwrap()[0].clone();
        assert_eq!(body["sender"], "ShareSticky <noreply@sharesticky.com>");
        assert_eq!(body["to"], json!(["ana@example.com"]));
        assert_eq!(body["subject"], "Your ShareSticky sign-in code: 123456");
        assert_eq!(body["text_body"], "Your ShareSticky sign-in code is 123456.");
    }

    #[tokio::test]
    async fn sends_the_key_in_a_header_and_not_in_the_body() {
        let (url, seen) = stand_in(ok()).await;

        adapter(&url).send(code_email()).await.unwrap();

        let (headers, body) = seen.0.lock().unwrap()[0].clone();
        assert_eq!(headers["x-smtp2go-api-key"], KEY);
        assert!(!body.to_string().contains(KEY));
    }
}

mod failures {
    use super::*;

    async fn error_for(reply: Reply) -> String {
        let (url, _) = stand_in(reply).await;
        adapter(&url).send(code_email()).await.unwrap_err().to_string()
    }

    #[tokio::test]
    async fn a_200_that_reports_a_failed_recipient_is_a_failure() {
        let reply = replying(
            StatusCode::OK,
            json!({ "request_id": "x", "data": { "succeeded": 0, "failed": 1, "failures": ["ana@example.com: rejected"] } }),
        );

        assert!(error_for(reply).await.contains("rejected"));
    }

    #[tokio::test]
    async fn an_api_error_says_what_smtp2go_said() {
        let reply = replying(
            StatusCode::BAD_REQUEST,
            json!({ "request_id": "x", "data": {
                "error_code": "E_ApiResponseCodes.ENDPOINT_PERMISSION_DENIED",
                "error": "You do not have permission to access this API endpoint" } }),
        );

        let error = error_for(reply).await;

        assert!(error.contains("400"), "{error}");
        assert!(error.contains("You do not have permission"), "{error}");
    }

    #[tokio::test]
    async fn an_error_at_the_top_level_is_read_too() {
        let reply = replying(
            StatusCode::BAD_REQUEST,
            json!({ "error": "sender is not verified", "error_code": "E_ApiResponseCodes.NON_VALIDATING_IN_PAYLOAD" }),
        );

        assert!(error_for(reply).await.contains("sender is not verified"));
    }

    #[tokio::test]
    async fn a_bad_key_is_reported_without_the_key() {
        let reply = replying(StatusCode::UNAUTHORIZED, json!({ "data": { "error": "Invalid API key" } }));

        let error = error_for(reply).await;

        assert!(error.contains("401"), "{error}");
        assert!(!error.contains(KEY), "{error}");
    }

    #[tokio::test]
    async fn being_rate_limited_is_a_failure() {
        let reply = replying(StatusCode::TOO_MANY_REQUESTS, Value::Null);

        assert!(error_for(reply).await.contains("rate limit"));
    }

    #[tokio::test]
    async fn gives_up_when_smtp2go_is_too_slow() {
        let (url, _) = stand_in(Reply { delay: Duration::from_secs(5), ..ok() }).await;

        let started = std::time::Instant::now();
        let result = adapter(&url).with_timeout(Duration::from_millis(200)).send(code_email()).await;

        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn an_unreachable_smtp2go_is_a_failure() {
        // Nothing listens on this port once the listener is dropped.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v3", listener.local_addr().unwrap());
        drop(listener);

        assert!(adapter(&url).send(code_email()).await.is_err());
    }
}

mod hiding_the_key {
    use super::*;

    #[test]
    fn debug_output_does_not_show_it() {
        let shown = format!("{:?}", adapter("http://localhost/v3"));

        assert!(!shown.contains(KEY), "{shown}");
    }
}

mod configuration {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
    }

    #[test]
    fn smtp2go_with_a_key_is_accepted() {
        let chosen = from_env(env(&[("SHARESTICKY_EMAIL", "smtp2go"), ("SMTP2GO_API_KEY", KEY)]));

        assert!(chosen.is_ok());
    }

    #[test]
    fn smtp2go_without_a_key_is_refused_with_a_clear_message() {
        let Err(message) = from_env(env(&[("SHARESTICKY_EMAIL", "smtp2go")])) else {
            panic!("accepted smtp2go without a key");
        };

        assert!(message.contains("SMTP2GO_API_KEY"), "{message}");
    }

    #[test]
    fn an_empty_key_is_the_same_as_none() {
        assert!(from_env(env(&[("SHARESTICKY_EMAIL", "smtp2go"), ("SMTP2GO_API_KEY", "  ")])).is_err());
    }

    #[test]
    fn log_mode_is_accepted() {
        assert!(from_env(env(&[("SHARESTICKY_EMAIL", "log")])).is_ok());
    }

    #[test]
    fn no_choice_or_an_unknown_one_is_refused() {
        assert!(from_env(env(&[])).is_err());
        assert!(from_env(env(&[("SHARESTICKY_EMAIL", "carrier-pigeon")])).is_err());
    }
}
