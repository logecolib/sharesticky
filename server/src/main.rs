//! Starts the server. Configuration comes from the environment:
//!
//! - `DATABASE_URL`          Postgres connection string
//! - `SHARESTICKY_PEPPER`    secret for code hashes, at least 32 characters
//! - `SHARESTICKY_BIND`      listen address (default `127.0.0.1:8080`)
//! - `SHARESTICKY_EMAIL`     `log` prints emails instead of sending them;
//!   development only, as there is no provider adapter yet

use std::{net::SocketAddr, sync::Arc};

use async_trait::async_trait;
use sharesticky_server::{
    AppState, app,
    clock::SystemClock,
    email::{Email, EmailError, EmailSender},
};
use sqlx::postgres::PgPoolOptions;

/// Development stand-in: writes emails, codes included, to the log.
struct LogEmail;

#[async_trait]
impl EmailSender for LogEmail {
    async fn send(&self, email: Email) -> Result<(), EmailError> {
        tracing::warn!(to = %email.to, subject = %email.subject, text = %email.text, "email (not sent: log mode)");
        Ok(())
    }
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"))
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let pepper = required("SHARESTICKY_PEPPER");
    assert!(pepper.len() >= 32, "SHARESTICKY_PEPPER must be at least 32 characters");
    let email: Arc<dyn EmailSender> = match std::env::var("SHARESTICKY_EMAIL").as_deref() {
        Ok("log") => Arc::new(LogEmail),
        _ => panic!("no email provider adapter yet; set SHARESTICKY_EMAIL=log for development"),
    };
    let bind: SocketAddr = std::env::var("SHARESTICKY_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()
        .expect("SHARESTICKY_BIND must be host:port");

    let db = PgPoolOptions::new()
        .max_connections(10)
        .connect(&required("DATABASE_URL"))
        .await
        .expect("cannot connect to the database");
    sqlx::migrate!().run(&db).await.expect("migrations failed");

    let state = AppState {
        db,
        clock: Arc::new(SystemClock),
        email,
        pepper: pepper.into_bytes().into(),
    };
    let listener = tokio::net::TcpListener::bind(bind).await.expect("cannot bind");
    tracing::info!("listening on {bind}");
    axum::serve(listener, app(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("server error");
}
