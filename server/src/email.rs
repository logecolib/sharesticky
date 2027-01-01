//! Outgoing email. The server talks to an [`EmailSender`]; the provider
//! adapter is chosen at startup, and tests use [`FakeEmail`].

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;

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
