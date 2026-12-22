use std::net::SocketAddr;

use clap::{Args, Parser, Subcommand};
use deliver_email::{Server, api, imap, smtp};

/// Check mail over IMAP, send it over SMTP, or serve both to your tailnet.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
}

impl Account {
    /// The password comes only from the environment, never from the command line.
    fn server(&self, host: String, port: u16) -> anyhow::Result<Server> {
        let password = std::env::var("MAIL_PASSWORD")
            .map_err(|_| anyhow::anyhow!("MAIL_PASSWORD is not set"))?;
        Ok(Server {
            host,
            port,
            username: self.username.clone(),
            password,
        })
    }
}

#[tokio::main] // multi-threaded runtime, one worker per CPU
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Check {
            imap: i,
            account,
            unread,
            limit,
        } => {
            let server = account.server(i.imap_host, i.imap_port)?;
            print_json(&imap::list(&server, unread, limit).await?)?;
        }
        Command::Read {
            imap: i,
            account,
            uid,
        } => {
            let server = account.server(i.imap_host, i.imap_port)?;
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
            let server = account.server(s.smtp_host, s.smtp_port)?;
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
            let app = api::App {
                imap: account.server(i.imap_host, i.imap_port)?,
                smtp: account.server(s.smtp_host, s.smtp_port)?,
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
