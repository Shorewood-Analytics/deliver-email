//! Send plain text mail. Port 587 uses STARTTLS; other ports use TLS from the start.

use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::Mailbox,
    message::header::ContentType,
    transport::smtp::authentication::{Credentials, Mechanism},
};
use serde::Deserialize;

use crate::{Auth, Error, Server, timed};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outgoing {
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
}

/// # Errors
/// Fails on a bad address or a server error. After [`Error::Timeout`] the message may
/// or may not have been sent, so check before retrying.
pub async fn send(server: &Server, from: &str, mail: &Outgoing) -> Result<(), Error> {
    let message = build(from, mail)?;
    let builder = if server.port == 587 {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&server.host)?
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::relay(&server.host)?
    };
    timed(async {
        let (secret, builder) = match &server.auth {
            Auth::Password(password) => (password.clone(), builder),
            Auth::OAuth(oauth) => (
                oauth.access_token().await?,
                builder.authentication(vec![Mechanism::Xoauth2]),
            ),
        };
        let transport = builder
            .port(server.port)
            .credentials(Credentials::new(server.username.clone(), secret))
            .build();
        transport.send(message).await?;
        Ok(())
    })
    .await
}

fn mailbox(address: &str) -> Result<Mailbox, Error> {
    address
        .parse()
        .map_err(|_| Error::Invalid(format!("email address {address:?}")))
}

fn build(from: &str, mail: &Outgoing) -> Result<Message, Error> {
    let mut builder = Message::builder()
        .from(mailbox(from)?)
        .subject(&mail.subject)
        .header(ContentType::TEXT_PLAIN);
    for address in &mail.to {
        builder = builder.to(mailbox(address)?);
    }
    for address in &mail.cc {
        builder = builder.cc(mailbox(address)?);
    }
    for address in &mail.bcc {
        builder = builder.bcc(mailbox(address)?);
    }
    builder
        .body(mail.body.clone())
        .map_err(|error| Error::Invalid(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(to: &[&str], subject: &str) -> Outgoing {
        Outgoing {
            to: to.iter().map(ToString::to_string).collect(),
            cc: vec![],
            bcc: vec!["hidden@example.com".into()],
            subject: subject.into(),
            body: "hi".into(),
        }
    }

    #[test]
    fn hides_bcc_and_blocks_header_injection() {
        let message = build(
            "me@example.com",
            &mail(&["you@example.com"], "a\r\nX-Evil: 1"),
        )
        .unwrap();
        assert_eq!(message.envelope().to().len(), 2);
        let text = String::from_utf8(message.formatted()).unwrap();
        assert!(!text.contains("hidden@example.com"));
        assert!(!text.contains("\r\nX-Evil"));
    }

    #[test]
    fn rejects_a_bad_address() {
        let result = build("me@example.com", &mail(&["nope"], "s"));
        assert!(matches!(result, Err(Error::Invalid(_))));
    }
}
