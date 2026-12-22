//! Read-only access to the INBOX. Messages are never marked as read or changed.

use std::{fmt::Debug, sync::Arc};

use async_imap::{Authenticator, Client, Session, types::Fetch, types::Flag};
use futures_util::TryStreamExt;
use mail_parser::{AddressList, Message, MessageParser};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, rustls};

use crate::{Auth, Error, Server, timed};

/// The largest message [`read`] will download.
const MAX_MESSAGE_BYTES: u32 = 10 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct Summary {
    pub uid: u32,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: String,
    pub date: Option<String>,
    pub seen: bool,
}

#[derive(Debug, Serialize)]
pub struct Email {
    #[serde(flatten)]
    pub summary: Summary,
    /// Plain text body. HTML-only messages are converted to text.
    pub body: String,
}

/// Newest messages first.
///
/// # Errors
/// Fails if the server cannot be reached, rejects the login or times out.
pub async fn list(server: &Server, unread_only: bool, limit: usize) -> Result<Vec<Summary>, Error> {
    Box::pin(timed(async {
        let mut session = connect(server).await?;
        let found = list_in(&mut session, unread_only, limit).await?;
        session.logout().await.ok();
        Ok(found)
    }))
    .await
}

/// One message with its body.
///
/// # Errors
/// As [`list`], plus [`Error::NotFound`] and [`Error::TooLarge`].
pub async fn read(server: &Server, uid: u32) -> Result<Email, Error> {
    Box::pin(timed(async {
        let mut session = connect(server).await?;
        let email = read_in(&mut session, uid).await?;
        session.logout().await.ok();
        Ok(email)
    }))
    .await
}

async fn connect(
    server: &Server,
) -> Result<Session<tokio_rustls::client::TlsStream<TcpStream>>, Error> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(std::io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(server.host.clone())
        .map_err(|_| Error::Invalid("IMAP host name".into()))?;
    let tcp = TcpStream::connect((server.host.as_str(), server.port)).await?;
    let tls = TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await?;

    let mut client = Client::new(tls);
    client
        .read_response()
        .await?
        .ok_or_else(|| std::io::Error::other("no greeting from IMAP server"))?;
    match &server.auth {
        Auth::Password(password) => Ok(client
            .login(&server.username, password)
            .await
            .map_err(|(error, _)| error)?),
        Auth::OAuth(oauth) => {
            let token = oauth.access_token().await?;
            xoauth2(client, &server.username, &token).await
        }
    }
}

struct XOauth2(Option<String>);

impl Authenticator for XOauth2 {
    type Response = String;

    // A second challenge carries the error; an empty reply lets the server finish.
    fn process(&mut self, _challenge: &[u8]) -> String {
        self.0.take().unwrap_or_default()
    }
}

async fn xoauth2<S>(client: Client<S>, user: &str, token: &str) -> Result<Session<S>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Debug + Send,
{
    let response = XOauth2(Some(format!("user={user}\x01auth=Bearer {token}\x01\x01")));
    Ok(client
        .authenticate("XOAUTH2", response)
        .await
        .map_err(|(error, _)| error)?)
}

async fn list_in<S>(
    session: &mut Session<S>,
    unread_only: bool,
    limit: usize,
) -> Result<Vec<Summary>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Debug + Send,
{
    session.examine("INBOX").await?;
    let query = if unread_only { "UNSEEN" } else { "ALL" };
    let mut uids: Vec<u32> = session.uid_search(query).await?.into_iter().collect();
    uids.sort_unstable_by_key(|&uid| std::cmp::Reverse(uid));
    uids.truncate(limit);
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let fetches: Vec<Fetch> = session
        .uid_fetch(set, "(UID FLAGS BODY.PEEK[HEADER])")
        .await?
        .try_collect()
        .await?;
    let mut found: Vec<Summary> = fetches
        .iter()
        .filter_map(|fetch| {
            let message = MessageParser::default().parse(fetch.header()?)?;
            summarize(fetch, &message)
        })
        .collect();
    found.sort_unstable_by_key(|s| std::cmp::Reverse(s.uid));
    Ok(found)
}

async fn read_in<S>(session: &mut Session<S>, uid: u32) -> Result<Email, Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Debug + Send,
{
    session.examine("INBOX").await?;
    let sizes: Vec<Fetch> = session
        .uid_fetch(uid.to_string(), "(UID RFC822.SIZE)")
        .await?
        .try_collect()
        .await?;
    let size = sizes.iter().find(|f| f.uid == Some(uid));
    if size.ok_or(Error::NotFound)?.size.unwrap_or(0) > MAX_MESSAGE_BYTES {
        return Err(Error::TooLarge);
    }
    let fetches: Vec<Fetch> = session
        .uid_fetch(uid.to_string(), "(UID FLAGS BODY.PEEK[])")
        .await?
        .try_collect()
        .await?;
    let fetch = fetches
        .iter()
        .find(|f| f.uid == Some(uid) && f.body().is_some())
        .ok_or(Error::NotFound)?;
    let message = MessageParser::default()
        .parse(fetch.body().ok_or(Error::NotFound)?)
        .ok_or_else(|| Error::Invalid("unreadable message".into()))?;
    Ok(Email {
        summary: summarize(fetch, &message).ok_or(Error::NotFound)?,
        body: message.body_text(0).unwrap_or_default().into_owned(),
    })
}

fn summarize(fetch: &Fetch, message: &Message<'_>) -> Option<Summary> {
    Some(Summary {
        uid: fetch.uid?,
        from: addresses(message.from()),
        to: addresses(message.to()),
        subject: message.subject().unwrap_or_default().to_owned(),
        date: message.date().map(|date| date.to_rfc3339()),
        seen: fetch.flags().any(|flag| flag == Flag::Seen),
    })
}

fn addresses(header: Option<AddressList<'_>>) -> Vec<String> {
    header
        .into_iter()
        .flat_map(|list| list.mailboxes())
        .filter_map(|a| match (a.name(), a.address()) {
            (Some(name), Some(address)) => Some(format!("{name} <{address}>")),
            (None, Some(address)) => Some(address.to_owned()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    use super::*;

    const HEADER: &str = "From: Ann <ann@example.com>\r\nTo: bob@example.com\r\n\
                          Subject: =?utf-8?q?H=C3=A9llo?=\r\n\r\n";

    /// A scripted IMAP server holding one unread message with UID 7.
    async fn fake(stream: DuplexStream) {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let (tag, command) = line.split_once(' ').unwrap();
            assert!(
                !command.contains("BODY["),
                "fetch would mark as read: {command}"
            );
            let literal = |item: &str, text: &str| {
                format!(
                    "* 1 FETCH (UID 7 FLAGS () {item} {{{}}}\r\n{text})\r\n",
                    text.len()
                )
            };
            let data = if command.starts_with("UID SEARCH") {
                "* SEARCH 7\r\n".to_owned()
            } else if command.contains("RFC822.SIZE") {
                if command.contains(" 7 ") {
                    "* 1 FETCH (UID 7 RFC822.SIZE 100)\r\n".to_owned()
                } else {
                    String::new()
                }
            } else if command.contains("BODY.PEEK[HEADER]") {
                literal("BODY[HEADER]", HEADER)
            } else if command.contains("BODY.PEEK[]") {
                literal("BODY[]", &format!("{HEADER}Hi there\r\n"))
            } else {
                String::new()
            };
            let reply = format!("{data}{tag} OK done\r\n");
            lines.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
    }

    async fn session() -> Session<DuplexStream> {
        let (near, far) = tokio::io::duplex(4096);
        tokio::spawn(fake(far));
        Client::new(near)
            .login("u", "p")
            .await
            .map_err(|(e, _)| e)
            .unwrap()
    }

    #[tokio::test]
    async fn lists_and_decodes_headers() {
        let found = list_in(&mut session().await, true, 10).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].uid, 7);
        assert_eq!(found[0].subject, "Héllo");
        assert_eq!(found[0].from, ["Ann <ann@example.com>"]);
        assert!(!found[0].seen);
    }

    #[tokio::test]
    async fn reads_a_body_and_reports_missing_messages() {
        let mut session = session().await;
        let email = read_in(&mut session, 7).await.unwrap();
        assert_eq!(email.body.trim(), "Hi there");
        assert!(matches!(
            read_in(&mut session, 8).await,
            Err(Error::NotFound)
        ));
    }

    /// Answers one XOAUTH2 exchange, rejecting any token but `good`.
    async fn fake_auth(stream: DuplexStream) {
        let mut lines = BufReader::new(stream).lines();
        let line = lines.next_line().await.unwrap().unwrap();
        let (tag, command) = line.split_once(' ').unwrap();
        assert_eq!(command, "AUTHENTICATE XOAUTH2");
        lines.get_mut().write_all(b"+ \r\n").await.unwrap();
        let sent = lines.next_line().await.unwrap().unwrap();
        // base64 of "user=u\x01auth=Bearer good\x01\x01"
        let reply = if sent == "dXNlcj11AWF1dGg9QmVhcmVyIGdvb2QBAQ==" {
            format!("{tag} OK done\r\n")
        } else {
            lines.get_mut().write_all(b"+ e30=\r\n").await.unwrap();
            assert_eq!(lines.next_line().await.unwrap().unwrap(), "");
            format!("{tag} NO bad token\r\n")
        };
        lines.get_mut().write_all(reply.as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn signs_in_with_xoauth2() {
        for (token, accepted) in [("good", true), ("bad", false)] {
            let (near, far) = tokio::io::duplex(4096);
            tokio::spawn(fake_auth(far));
            let result = xoauth2(Client::new(near), "u", token).await;
            assert_eq!(result.is_ok(), accepted);
        }
    }
}
