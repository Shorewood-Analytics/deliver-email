//! REST API meant to sit behind `tailscale serve`, which sets `Tailscale-User-Login`
//! to the caller's identity. That header is only trustworthy because the listener is
//! restricted to loopback.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use tower::limit::GlobalConcurrencyLimitLayer;

use crate::{Error, Server, imap, smtp};

/// Mail servers limit parallel logins, so requests beyond this wait their turn.
const MAX_PARALLEL: usize = 4;

pub struct App {
    pub imap: Server,
    pub smtp: Server,
    pub from: String,
    /// Tailscale logins allowed to use the mail routes. Empty means nobody.
    pub allowed_users: Vec<String>,
}

pub fn router(app: App) -> Router {
    let app = Arc::new(app);
    Router::new()
        .route("/messages", get(list))
        .route("/messages/{uid}", get(read))
        .route("/send", post(send))
        .layer(GlobalConcurrencyLimitLayer::new(MAX_PARALLEL))
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize))
        .route(
            "/health",
            get(|| async { Json(serde_json::json!({"status": "ok"})) }),
        )
        .with_state(app)
}

/// Serve until Ctrl-C.
///
/// # Errors
/// Fails if `listen` is not a loopback address or cannot be bound.
pub async fn serve(app: App, listen: SocketAddr) -> anyhow::Result<()> {
    anyhow::ensure!(
        listen.ip().is_loopback(),
        "refusing to listen on {listen}: use a loopback address and expose it with `tailscale serve`"
    );
    let listener = tokio::net::TcpListener::bind(listen).await?;
    eprintln!("listening on http://{listen}");
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c().await.ok();
        })
        .await?;
    Ok(())
}

async fn authorize(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let login = request
        .headers()
        .get("tailscale-user-login")
        .and_then(|value| value.to_str().ok());
    match login {
        Some(login) if app.allowed_users.iter().any(|user| user == login) => {
            next.run(request).await
        }
        _ => failure(StatusCode::FORBIDDEN, "not an allowed Tailscale user"),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    unread: bool,
    limit: Option<usize>,
}

async fn list(
    State(app): State<Arc<App>>,
    Query(query): Query<ListQuery>,
) -> Result<Response, Error> {
    let limit = query.limit.unwrap_or(20).min(100);
    Ok(Json(imap::list(&app.imap, query.unread, limit).await?).into_response())
}

async fn read(State(app): State<Arc<App>>, Path(uid): Path<u32>) -> Result<Response, Error> {
    Ok(Json(imap::read(&app.imap, uid).await?).into_response())
}

// `Json` requires `Content-Type: application/json`, so another website cannot
// make an allowed user's browser send mail without a CORS preflight, which fails.
async fn send(
    State(app): State<Arc<App>>,
    Json(mail): Json<smtp::Outgoing>,
) -> Result<StatusCode, Error> {
    smtp::send(&app.smtp, &app.from, &mail).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({"error": message}))).into_response()
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::OAuth(_) | Self::Imap(_) | Self::Smtp(_) | Self::Io(_) => {
                // Details go to the log, not to the caller.
                eprintln!("{self}");
                return failure(StatusCode::BAD_GATEWAY, "mail server error");
            }
        };
        failure(status, &self.to_string())
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use tower::ServiceExt;

    use super::*;

    async fn status(uri: &str, login: Option<&str>) -> StatusCode {
        // Port 1 on loopback: nothing here ever reaches a real mail server.
        let server = Server {
            host: "127.0.0.1".into(),
            port: 1,
            username: "u".into(),
            auth: crate::Auth::Password("p".into()),
        };
        let app = App {
            imap: server.clone(),
            smtp: server,
            from: "me@example.com".into(),
            allowed_users: vec!["me@example.com".into()],
        };
        let mut request = Request::builder().uri(uri);
        if let Some(login) = login {
            request = request.header("Tailscale-User-Login", login);
        }
        let request = request.body(Body::empty()).unwrap();
        router(app).oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn only_allowed_users_reach_mail() {
        assert_eq!(status("/health", None).await, StatusCode::OK);
        assert_eq!(status("/messages", None).await, StatusCode::FORBIDDEN);
        assert_eq!(
            status("/messages", Some("eve@example.com")).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status("/messages", Some("me@example.com")).await,
            StatusCode::BAD_GATEWAY
        );
    }
}
