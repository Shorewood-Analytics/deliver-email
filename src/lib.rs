//! Check mail over IMAP and send it over SMTP. TLS is always used.

pub mod api;
pub mod imap;
pub mod oauth;
pub mod smtp;

/// How long one IMAP or SMTP operation may take in total.
pub const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A mail server account. It has no `Debug` impl so the password cannot be logged by accident.
#[derive(Clone)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: Auth,
}

#[derive(Clone)]
pub enum Auth {
    /// A password or app password.
    Password(String),
    /// XOAUTH2. Share one between IMAP and SMTP so they share the token cache.
    OAuth(std::sync::Arc<oauth::OAuth>),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("message not found")]
    NotFound,
    #[error("message is too large")]
    TooLarge,
    #[error("mail server timed out")]
    Timeout,
    #[error("OAuth: {0}")]
    OAuth(String),
    #[error("IMAP: {0}")]
    Imap(#[from] async_imap::error::Error),
    #[error("SMTP: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    #[error("connection: {0}")]
    Io(#[from] std::io::Error),
}

pub(crate) async fn timed<T>(f: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(TIMEOUT, f)
        .await
        .map_err(|_| Error::Timeout)?
}
