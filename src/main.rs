use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use clap::{Args, Parser, Subcommand};
use deliver_email::{Auth, Server, api, imap, oauth, smtp};

/// Check mail over IMAP, send it over SMTP, or serve both to your tailnet.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with OAuth and store the refresh token (once per account)
    Login {
        #[command(flatten)]
        oauth: OAuthArgs,
    },
    /// List INBOX messages, newest first
    Check {
        #[command(flatten)]
        imap: Imap,
        #[command(flatten)]
        account: Account,
        /// Only unread messages
        #[arg(long)]
        unread: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Print one message
    Read {
        #[command(flatten)]
        imap: Imap,
        #[command(flatten)]
        account: Account,
        uid: u32,
    },
    /// Send a plain text message
    Send {
        #[command(flatten)]
        smtp: Smtp,
        #[command(flatten)]
        account: Account,
        #[arg(long, required = true)]
        to: Vec<String>,
        #[arg(long)]
        cc: Vec<String>,
        #[arg(long)]
        bcc: Vec<String>,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        body: String,
    },
    /// Run the REST API on loopback, for use behind `tailscale serve`
    Serve {
        #[command(flatten)]
        imap: Imap,
        #[command(flatten)]
        smtp: Smtp,
        #[command(flatten)]
        account: Account,
        #[arg(long, env = "LISTEN", default_value = "127.0.0.1:8000")]
        listen: SocketAddr,
        /// Tailscale logins allowed to use the mail routes (comma separated)
        #[arg(long, env = "TS_ALLOWED_USERS", value_delimiter = ',')]
        allow: Vec<String>,
    },
}

#[derive(Args)]
#[allow(clippy::struct_field_names)] // the names become the flags
struct Imap {
    #[arg(long, env = "IMAP_HOST")]
    imap_host: String,
    #[arg(long, env = "IMAP_PORT", default_value_t = 993)]
    imap_port: u16,
}

#[derive(Args)]
#[allow(clippy::struct_field_names)] // the names become the flags
struct Smtp {
    #[arg(long, env = "SMTP_HOST")]
    smtp_host: String,
    #[arg(long, env = "SMTP_PORT", default_value_t = 465)]
    smtp_port: u16,
    /// Sender address; defaults to the username
    #[arg(long, env = "MAIL_FROM")]
    from: Option<String>,
}

#[derive(Args)]
struct Account {
    #[arg(long, env = "MAIL_USERNAME")]
    username: String,
    #[command(flatten)]
    oauth: OAuthArgs,
}

#[derive(Args)]
#[allow(clippy::struct_field_names)] // the names become the flags
struct OAuthArgs {
    /// Use OAuth for this provider instead of `MAIL_PASSWORD`
    #[arg(long, env = "OAUTH_PROVIDER")]
    oauth_provider: Option<oauth::Provider>,
    #[arg(long, env = "OAUTH_CLIENT_ID")]
    oauth_client_id: Option<String>,
    /// Where the refresh token is kept
    #[arg(long, env = "OAUTH_TOKEN_FILE")]
    oauth_token_file: Option<PathBuf>,
}

impl OAuthArgs {
    /// `None` when no provider is chosen. The client secret comes only from the environment.
    fn client(&self) -> anyhow::Result<Option<oauth::OAuth>> {
        let Some(provider) = self.oauth_provider else {
            return Ok(None);
        };
        let id = self.oauth_client_id.clone();
        let file = self.oauth_token_file.clone();
        Ok(Some(oauth::OAuth::new(
            provider,
            id.ok_or_else(|| anyhow::anyhow!("OAUTH_CLIENT_ID is not set"))?,
            std::env::var("OAUTH_CLIENT_SECRET")
                .ok()
                .filter(|s| !s.is_empty()),
            file.ok_or_else(|| anyhow::anyhow!("OAUTH_TOKEN_FILE is not set"))?,
        )?))
    }
}

impl Account {
    /// The password comes only from the environment, never from the command line.
    fn auth(&self) -> anyhow::Result<Auth> {
        if let Some(client) = self.oauth.client()? {
            return Ok(Auth::OAuth(Arc::new(client)));
        }
        let password = std::env::var("MAIL_PASSWORD")
            .map_err(|_| anyhow::anyhow!("set MAIL_PASSWORD or OAUTH_PROVIDER"))?;
        Ok(Auth::Password(password))
    }

    fn server(&self, host: String, port: u16, auth: Auth) -> Server {
        Server {
            host,
            port,
            username: self.username.clone(),
            auth,
        }
    }
}

#[tokio::main] // multi-threaded runtime, one worker per CPU
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Login { oauth } => {
            let client = oauth
                .client()?
                .ok_or_else(|| anyhow::anyhow!("set OAUTH_PROVIDER"))?;
            let login = client.start_login();
            eprintln!("Open this address and sign in:\n\n{}\n", login.url);
            eprintln!("The browser then fails to load a http://localhost page. Paste its address:");
            let mut redirected = String::new();
            std::io::stdin().read_line(&mut redirected)?;
            client.finish_login(login, &redirected).await?;
            eprintln!("signed in");
        }
        Command::Check {
            imap: i,
            account,
            unread,
            limit,
        } => {
            let server = account.server(i.imap_host, i.imap_port, account.auth()?);
            print_json(&imap::list(&server, unread, limit).await?)?;
        }
        Command::Read {
            imap: i,
            account,
            uid,
        } => {
            let server = account.server(i.imap_host, i.imap_port, account.auth()?);
            print_json(&imap::read(&server, uid).await?)?;
        }
        Command::Send {
            smtp: s,
            account,
            to,
            cc,
            bcc,
            subject,
            body,
        } => {
            let server = account.server(s.smtp_host, s.smtp_port, account.auth()?);
            let from = s.from.unwrap_or_else(|| account.username.clone());
            let mail = smtp::Outgoing {
                to,
                cc,
                bcc,
                subject,
                body,
            };
            smtp::send(&server, &from, &mail).await?;
            eprintln!("sent");
        }
        Command::Serve {
            imap: i,
            smtp: s,
            account,
            listen,
            allow,
        } => {
            let auth = account.auth()?;
            let app = api::App {
                imap: account.server(i.imap_host, i.imap_port, auth.clone()),
                smtp: account.server(s.smtp_host, s.smtp_port, auth),
                from: s.from.unwrap_or_else(|| account.username.clone()),
                allowed_users: allow,
            };
            api::serve(app, listen).await?;
        }
    }
    Ok(())
}

fn print_json(value: &impl serde::Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
