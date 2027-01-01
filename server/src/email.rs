//! Outgoing email. The server talks to an [`EmailSender`]; the provider
//! adapter is chosen at startup, and tests use [`FakeEmail`].

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use std::sync::Arc;

use async_trait::async_trait;

pub mod smtp2go;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    pub to: String,
    pub subject: String,
    pub text: String,
}

#[derive(Debug, thiserror::Error)]
#[error("email not sent: {0}")]
pub struct EmailError(pub String);

#[async_trait]
pub trait EmailSender: Send + Sync {
    async fn send(&self, email: Email) -> Result<(), EmailError>;
}

/// Records what would have been sent. Can be told to fail.
#[derive(Default)]
pub struct FakeEmail {
    sent: Mutex<Vec<Email>>,
    failing: AtomicBool,
}

impl FakeEmail {
    pub fn sent(&self) -> Vec<Email> {
        self.sent.lock().unwrap().clone()
    }

    pub fn set_failing(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }
}

#[async_trait]
impl EmailSender for FakeEmail {
    async fn send(&self, email: Email) -> Result<(), EmailError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(EmailError("provider unavailable".into()));
        }
        self.sent.lock().unwrap().push(email);
        Ok(())
    }
}

/// Development stand-in: writes emails, codes included, to the log. Never
/// use it where real people sign in.
pub struct LogEmail;

#[async_trait]
impl EmailSender for LogEmail {
    async fn send(&self, email: Email) -> Result<(), EmailError> {
        tracing::warn!(to = %email.to, subject = %email.subject, text = %email.text, "email (not sent: log mode)");
        Ok(())
    }
}

/// The sender this deployment uses, chosen by `SHARESTICKY_EMAIL`:
///
/// - `smtp2go` sends through SMTP2GO; needs `SMTP2GO_API_KEY`, and takes the
///   From address from `SHARESTICKY_EMAIL_FROM` (default [`DEFAULT_FROM`]).
/// - `log` writes emails to the log (development only).
///
/// `var` reads the environment; tests pass their own.
pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Arc<dyn EmailSender>, String> {
    let set = |name: &str| var(name).filter(|v| !v.trim().is_empty());
    match set("SHARESTICKY_EMAIL").as_deref() {
        Some("smtp2go") => {
            let key = set("SMTP2GO_API_KEY")
                .ok_or("SHARESTICKY_EMAIL=smtp2go needs SMTP2GO_API_KEY (a send-only SMTP2GO API key)")?;
            let from = set("SHARESTICKY_EMAIL_FROM").unwrap_or_else(|| DEFAULT_FROM.into());
            Ok(Arc::new(smtp2go::Smtp2Go::new(key.trim().into(), from)))
        }
        Some("log") => Ok(Arc::new(LogEmail)),
        Some(other) => Err(format!("SHARESTICKY_EMAIL={other} is not known; use smtp2go or log")),
        None => Err("SHARESTICKY_EMAIL must be set to smtp2go or log".into()),
    }
}

/// The From address when `SHARESTICKY_EMAIL_FROM` isn't set.
pub const DEFAULT_FROM: &str = "ShareSticky <noreply@sharesticky.com>";
