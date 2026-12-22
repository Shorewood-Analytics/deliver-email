//! OAuth 2.0 sign-in for providers that accept XOAUTH2, built on the `oauth2` crate.
//!
//! [`OAuth::start_login`] and [`OAuth::finish_login`] store a refresh token in a file
//! once; [`OAuth::access_token`] then gets short-lived access tokens as needed.

use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};

use oauth2::{
    AsyncHttpClient, AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    EndpointNotSet, EndpointSet, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, RefreshToken,
    Scope, TokenResponse, TokenUrl,
    basic::{BasicClient, BasicTokenResponse},
    reqwest,
    url::Url,
};
use tokio::sync::Mutex;

use crate::Error;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Provider {
    Google,
    Microsoft,
}

impl Provider {
    fn endpoints(self) -> (&'static str, &'static str, &'static [&'static str]) {
        match self {
            Self::Google => (
                "https://accounts.google.com/o/oauth2/v2/auth",
                "https://oauth2.googleapis.com/token",
                &["https://mail.google.com/"],
            ),
            Self::Microsoft => (
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                "https://login.microsoftonline.com/common/oauth2/v2.0/token",
                &[
                    "https://outlook.office.com/IMAP.AccessAsUser.All",
                    "https://outlook.office.com/SMTP.Send",
                    "offline_access",
                ],
            ),
        }
    }
}

type Client = BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

/// What [`OAuth::finish_login`] needs to check the redirect.
pub struct Login {
    /// Open this in a browser.
    pub url: Url,
    state: CsrfToken,
    verifier: PkceCodeVerifier,
}

pub struct OAuth {
    provider: Provider,
    client: Client,
    token_file: PathBuf,
    cached: Mutex<Option<(String, Instant)>>,
}

impl OAuth {
    /// # Errors
    /// Never for the built-in providers, unless their URLs are malformed.
    pub fn new(
        provider: Provider,
        client_id: String,
        client_secret: Option<String>,
        token_file: PathBuf,
    ) -> Result<Self, Error> {
        let (auth_url, token_url, _) = provider.endpoints();
        let mut client = BasicClient::new(ClientId::new(client_id))
            .set_auth_uri(AuthUrl::new(auth_url.into()).map_err(failed)?)
            .set_token_uri(TokenUrl::new(token_url.into()).map_err(failed)?)
            .set_redirect_uri(RedirectUrl::new("http://localhost".into()).map_err(failed)?)
            .set_auth_type(AuthType::RequestBody);
        if let Some(secret) = client_secret {
            client = client.set_client_secret(ClientSecret::new(secret));
        }
        Ok(Self {
            provider,
            client,
            token_file,
            cached: Mutex::new(None),
        })
    }

    #[must_use]
    pub fn start_login(&self) -> Login {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let scopes = self.provider.endpoints().2;
        let mut request = self
            .client
            .authorize_url(CsrfToken::new_random)
            .add_scopes(scopes.iter().map(|s| Scope::new((*s).into())))
            .set_pkce_challenge(challenge);
        // Without these Google does not return a refresh token.
        if matches!(self.provider, Provider::Google) {
            request = request
                .add_extra_param("access_type", "offline")
                .add_extra_param("prompt", "consent");
        }
        let (url, state) = request.url();
        Login {
            url,
            state,
            verifier,
        }
    }

    /// Takes the `http://localhost/?code=...` address the browser ended up on.
    ///
    /// # Errors
    /// Fails if the address belongs to another login or the provider rejects the code.
    pub async fn finish_login(&self, login: Login, redirected: &str) -> Result<(), Error> {
        let code = code_from(redirected, login.state.secret())?;
        let token = self
            .client
            .exchange_code(AuthorizationCode::new(code))
            .set_pkce_verifier(login.verifier)
            .request_async(&http()?)
            .await
            .map_err(failed)?;
        let refresh = token
            .refresh_token()
            .ok_or_else(|| Error::OAuth("no refresh token was returned".into()))?;
        self.save(refresh)
    }

    /// A current access token, refreshed when the cached one is about to expire.
    ///
    /// # Errors
    /// Fails if you have not logged in or the refresh token is no longer accepted.
    pub async fn access_token(&self) -> Result<String, Error> {
        Box::pin(self.access_token_with(&http()?)).await
    }

    async fn access_token_with<C>(&self, http: &C) -> Result<String, Error>
    where
        C: for<'c> AsyncHttpClient<'c>,
    {
        // Held across the refresh so parallel requests share one.
        let mut cached = self.cached.lock().await;
        if let Some((token, expires)) = cached.as_ref()
            && Instant::now() < *expires
        {
            return Ok(token.clone());
        }
        let stored = std::fs::read_to_string(&self.token_file).map_err(|error| {
            Error::OAuth(format!(
                "cannot read {} ({error}); run `deliver-email login`",
                self.token_file.display()
            ))
        })?;
        let refresh = RefreshToken::new(stored.trim().into());
        let response: BasicTokenResponse = self
            .client
            .exchange_refresh_token(&refresh)
            .request_async(http)
            .await
            .map_err(failed)?;
        // Microsoft replaces the refresh token on each use.
        if let Some(refresh) = response.refresh_token() {
            self.save(refresh)?;
        }
        let lifetime = response.expires_in().unwrap_or(Duration::from_secs(300));
        let expires = Instant::now() + lifetime.saturating_sub(Duration::from_secs(60));
        let token = response.access_token().secret().clone();
        *cached = Some((token.clone(), expires));
        Ok(token)
    }

    /// Replaces the token file atomically, readable only by its owner.
    fn save(&self, token: &RefreshToken) -> Result<(), Error> {
        let mut temporary = self.token_file.clone().into_os_string();
        temporary.push(format!(".{}.tmp", std::process::id()));
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?
            .write_all(token.secret().as_bytes())?;
        std::fs::rename(&temporary, &self.token_file)?;
        Ok(())
    }
}

fn failed(error: impl std::error::Error) -> Error {
    // The source says why, e.g. `invalid_grant`.
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message = format!("{message}: {cause}");
        source = cause.source();
    }
    Error::OAuth(message)
}

fn http() -> Result<reqwest::Client, Error> {
    // Fails only if a provider is already installed, which is fine.
    tokio_rustls::rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .ok();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(crate::TIMEOUT)
        .build()
        .map_err(failed)
}

fn code_from(redirected: &str, state: &str) -> Result<String, Error> {
    let url = Url::parse(redirected.trim())
        .map_err(|_| Error::Invalid("paste the whole http://localhost/... address".into()))?;
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if param("state").as_deref() != Some(state) {
        return Err(Error::Invalid("that address is from another login".into()));
    }
    param("code").ok_or_else(|| {
        Error::OAuth(param("error").unwrap_or_else(|| "no code in the address".into()))
    })
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicUsize, sync::atomic::Ordering};

    use oauth2::{HttpRequest, HttpResponse};

    use super::*;

    #[tokio::test]
    async fn refreshes_once_and_keeps_the_rotated_token() {
        let file = std::env::temp_dir().join(format!("deliver-email-{}", std::process::id()));
        let oauth = OAuth::new(Provider::Microsoft, "id".into(), None, file.clone()).unwrap();
        oauth
            .save(&RefreshToken::new("old-refresh".into()))
            .unwrap();

        let calls = AtomicUsize::new(0);
        let fake = |request: HttpRequest| {
            calls.fetch_add(1, Ordering::SeqCst);
            let body = String::from_utf8(request.into_body()).unwrap();
            assert!(body.contains("refresh_token=old-refresh"), "{body}");
            async {
                let json = r#"{"access_token":"access","token_type":"Bearer",
                               "expires_in":3600,"refresh_token":"new-refresh"}"#;
                Ok::<_, std::io::Error>(HttpResponse::new(json.as_bytes().to_vec()))
            }
        };
        assert_eq!(oauth.access_token_with(&fake).await.unwrap(), "access");
        assert_eq!(oauth.access_token_with(&fake).await.unwrap(), "access");

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new-refresh");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn accepts_only_the_redirect_for_this_login() {
        let code = code_from("http://localhost/?state=s&code=c%2F1", "s").unwrap();
        assert_eq!(code, "c/1");
        assert!(code_from("http://localhost/?state=x&code=c", "s").is_err());
        assert!(code_from("http://localhost/?state=s&error=access_denied", "s").is_err());
    }
}
