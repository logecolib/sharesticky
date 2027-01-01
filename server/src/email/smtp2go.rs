//! Sending through SMTP2GO's HTTP API (`POST /v3/email/send`).
//!
//! SMTP2GO can answer 200 and still report failed recipients, so success
//! means a 2xx *and* no failures. Errors carry what SMTP2GO said, never the
//! key or the email's body (which holds sign-in codes).

use std::{fmt, time::Duration};

use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{Email, EmailError, EmailSender};

pub const ENDPOINT: &str = "https://api.smtp2go.com/v3";
pub const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Smtp2Go {
    api_key: String,
    from: String,
    endpoint: String,
    timeout: Duration,
    client: reqwest::Client,
}

impl Smtp2Go {
    pub fn new(api_key: String, from: String) -> Self {
        Self { api_key, from, endpoint: ENDPOINT.into(), timeout: TIMEOUT, client: reqwest::Client::new() }
    }

    /// Send somewhere else, e.g. a regional endpoint or a test stand-in.
    pub fn with_endpoint(mut self, endpoint: String) -> Self {
        self.endpoint = endpoint;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl fmt::Debug for Smtp2Go {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Smtp2Go")
            .field("from", &self.from)
            .field("endpoint", &self.endpoint)
            .field("api_key", &"<hidden>")
            .finish()
    }
}

#[async_trait]
impl EmailSender for Smtp2Go {
    async fn send(&self, email: Email) -> Result<(), EmailError> {
        let response = self
            .client
            .post(format!("{}/email/send", self.endpoint))
            .timeout(self.timeout)
            .header("X-Smtp2go-Api-Key", &self.api_key)
            .json(&json!({
                "sender": self.from,
                "to": [email.to],
                "subject": email.subject,
                "text_body": email.text,
            }))
            .send()
            .await
            .map_err(|e| {
                let why = if e.is_timeout() { "timed out" } else { "unreachable" };
                EmailError(format!("SMTP2GO {why}"))
            })?;

        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);

        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(EmailError("SMTP2GO rate limit reached".into()));
        }
        if !status.is_success() {
            return Err(EmailError(format!("SMTP2GO answered {}: {}", status.as_u16(), api_error(&body))));
        }
        let failed = body["data"]["failed"].as_u64().unwrap_or(0);
        if failed > 0 {
            return Err(EmailError(format!("SMTP2GO did not send: {}", failures(&body))));
        }
        // The id finds the message in SMTP2GO's activity log; nothing else
        // about the email is logged.
        tracing::info!(email_id = body["data"]["email_id"].as_str().unwrap_or("?"), "SMTP2GO accepted the email");
        Ok(())
    }
}

/// SMTP2GO puts `error` under `data` or at the top level, depending on the error.
fn api_error(body: &Value) -> String {
    body["data"]["error"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .unwrap_or("no error message")
        .to_string()
}

fn failures(body: &Value) -> String {
    match body["data"]["failures"].as_array() {
        Some(list) if !list.is_empty() => {
            list.iter().map(|f| f.as_str().map(str::to_string).unwrap_or_else(|| f.to_string())).collect::<Vec<_>>().join("; ")
        }
        _ => "a recipient failed".into(),
    }
}
