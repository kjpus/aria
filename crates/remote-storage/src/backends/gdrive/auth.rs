use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use crate::error::RemoteStorageError;

const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_DRIVE_FILE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
const GOOGLE_DRIVE_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly";

/// OAuth scope for Google Drive access.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum GoogleDriveScope {
    /// `https://www.googleapis.com/auth/drive.file`: read/write only files and folders created by Aria.
    #[default]
    DriveFile,
    /// `https://www.googleapis.com/auth/drive.readonly`: read-only access to all existing Drive folders,
    /// shortcuts, and `Computers -> ...` synced folders (for streaming `_aria_index/` libraries).
    DriveReadonly,
}

impl GoogleDriveScope {
    pub fn as_oauth_scope(self) -> &'static str {
        match self {
            Self::DriveFile => GOOGLE_DRIVE_FILE_SCOPE,
            Self::DriveReadonly => GOOGLE_DRIVE_READONLY_SCOPE,
        }
    }

    pub fn from_str_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "drivereadonly"
            | "drive_readonly"
            | "drive-readonly"
            | "readonly"
            | "read_only"
            | "https://www.googleapis.com/auth/drive.readonly" => Self::DriveReadonly,
            _ => Self::DriveFile,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleAuthConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    #[serde(default)]
    pub scope: GoogleDriveScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
}

impl GoogleTokens {
    pub fn is_expired(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        // Expired or will expire within 60 seconds
        self.expires_at <= now + 60
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    #[allow(dead_code)]
    token_type: Option<String>,
}

/// Generates a high-entropy cryptographically random PKCE code verifier.
pub fn generate_pkce_verifier() -> Result<String, RemoteStorageError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        RemoteStorageError::auth_failed(format!("CSPRNG error generating PKCE verifier: {e}"))
    })?;
    Ok(base64url_encode(&bytes))
}

/// Generates a cryptographically random OAuth state token for CSRF protection.
pub fn generate_oauth_state() -> Result<String, RemoteStorageError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        RemoteStorageError::auth_failed(format!("CSPRNG error generating OAuth state: {e}"))
    })?;
    Ok(base64url_encode(&bytes))
}

/// Generates the S256 code challenge for a given PKCE verifier.
pub fn generate_pkce_challenge(verifier: &str) -> String {
    let hash = Sha256::digest(verifier.as_bytes());
    base64url_encode(&hash)
}

pub fn base64url_encode(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };

        out.push(CHARS[(b0 >> 2) as usize] as char);
        out.push(CHARS[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(CHARS[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(CHARS[(b2 & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

pub const DEFAULT_GOOGLE_CLIENT_ID: &str =
    "349985468666-tpsqh0ncm5h114o22js1aoor6kog9536.apps.googleusercontent.com";

pub fn resolve_google_client_id(provided: Option<&str>) -> String {
    if let Some(id) = provided {
        let trimmed = id.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("ARIA_GOOGLE_CLIENT_ID")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GOOGLE_CLIENT_ID.to_string())
}

pub fn resolve_google_client_secret(provided: Option<&str>) -> Option<String> {
    // 1. Explicit user input from UI or settings
    if let Some(secret) = provided {
        let trimmed = secret.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    // 2. Runtime environment variable override
    if let Ok(secret) = std::env::var("ARIA_GOOGLE_CLIENT_SECRET") {
        let trimmed = secret.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    // 3. Build-time injected secret via option_env!
    if let Some(secret) = option_env!("ARIA_BUILD_CLIENT_SECRET") {
        let trimmed = secret.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub struct PendingAuthFlow {
    pub authorization_url: String,
    pub redirect_uri: String,
    config: GoogleAuthConfig,
    status_rx: tokio::sync::watch::Receiver<Option<Result<GoogleTokens, String>>>,
    status_tx: tokio::sync::watch::Sender<Option<Result<GoogleTokens, String>>>,
    received_code: std::sync::Arc<tokio::sync::Mutex<Option<(String, String)>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for PendingAuthFlow {
    fn drop(&mut self) {
        if let Some(ref task) = self.task {
            task.abort();
        }
    }
}

impl PendingAuthFlow {
    pub fn config(&self) -> &GoogleAuthConfig {
        &self.config
    }

    pub fn subscribe_status(&self) -> tokio::sync::watch::Receiver<Option<Result<GoogleTokens, String>>> {
        self.status_rx.clone()
    }

    pub fn current_status(&self) -> Option<Result<GoogleTokens, String>> {
        self.status_rx.borrow().clone()
    }

    /// Starts a local loopback HTTP listener on a random port and builds the OAuth authorization URL.
    /// The listener immediately begins accepting incoming requests in a background task.
    pub async fn start(mut config: GoogleAuthConfig) -> Result<Self, RemoteStorageError> {
        config.client_id = resolve_google_client_id(Some(&config.client_id));
        config.client_secret = resolve_google_client_secret(config.client_secret.as_deref());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(RemoteStorageError::Io)?;
        let local_addr = listener.local_addr().map_err(RemoteStorageError::Io)?;
        let redirect_uri = format!("http://127.0.0.1:{}/callback", local_addr.port());

        let verifier = generate_pkce_verifier()?;
        let challenge = generate_pkce_challenge(&verifier);
        let state = generate_oauth_state()?;

        let mut auth_url = Url::parse(GOOGLE_AUTH_URL)
            .map_err(|e| RemoteStorageError::auth_failed(e.to_string()))?;
        auth_url
            .query_pairs_mut()
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", config.scope.as_oauth_scope())
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");

        // Wrap the OAuth authorization URL with Google's AccountChooser endpoint.
        // On mobile browsers (like Android Chrome with an active Google account), navigating
        // directly to the OAuth endpoint causes Chrome's built-in Identity Services to silently
        // auto-select the device's primary synced account and skip account selection.
        // Routing through AccountChooser forces Google to present the account picker UI
        // ("Choose an account" / "Use another account") so users can select an alternative account.
        let mut chooser_url = Url::parse("https://accounts.google.com/AccountChooser")
            .map_err(|e| RemoteStorageError::auth_failed(e.to_string()))?;
        chooser_url
            .query_pairs_mut()
            .append_pair("continue", auth_url.as_str());

        let (status_tx, status_rx) = tokio::sync::watch::channel(None);
        let received_code = std::sync::Arc::new(tokio::sync::Mutex::new(None));
        let config_clone = config.clone();
        let redirect_uri_clone = redirect_uri.clone();
        let expected_state = state.clone();
        let code_store = received_code.clone();
        let status_tx_bg = status_tx.clone();

        let task = tokio::spawn(async move {
            let res = listen_for_callback(
                listener,
                config_clone,
                redirect_uri_clone,
                verifier,
                expected_state,
                code_store.clone(),
            )
            .await;
            match res {
                Ok(tokens) => {
                    let _ = status_tx_bg.send(Some(Ok(tokens)));
                }
                Err(err) => {
                    let err_str = err.to_string();
                    let has_code = code_store.lock().await.is_some();
                    let is_transport_err = err_str.contains("reqwest error")
                        || err_str.contains("error sending request")
                        || err_str.contains("os error")
                        || err_str.contains("dns error")
                        || err_str.contains("Connect")
                        || err_str.contains("timed out");
                    if has_code && is_transport_err {
                        tracing::warn!(
                            "Background token exchange encountered network error (app likely backgrounded/paused on Android): {err_str}. Preserving authorization code to exchange upon foreground resumption."
                        );
                    } else {
                        let _ = status_tx_bg.send(Some(Err(err_str)));
                    }
                }
            }
        });

        Ok(Self {
            authorization_url: chooser_url.to_string(),
            redirect_uri,
            config,
            status_rx,
            status_tx,
            received_code,
            task: Some(task),
        })
    }

    /// Listens for the callback from Google in the browser and exchanges the code for OAuth tokens.
    /// If tokens were already acquired by the background task, this returns immediately.
    /// If the background task was interrupted or deferred by mobile OS network throttling,
    /// this completes the token exchange in the foreground.
    pub async fn wait_for_tokens(mut self) -> Result<GoogleTokens, RemoteStorageError> {
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(300);

        loop {
            // 1. If tokens have already been acquired, return them immediately
            let current_status = self.status_rx.borrow().clone();
            if let Some(res) = current_status {
                match res {
                    Ok(tokens) => return Ok(tokens),
                    Err(err) => {
                        // Only treat as fatal if there is no pending authorization code we can exchange in foreground
                        let has_code = self.received_code.lock().await.is_some();
                        if !has_code {
                            return Err(RemoteStorageError::auth_failed(err));
                        }
                    }
                }
            }

            // 2. If we have the authorization code, exchange it now in the foreground!
            let stored = {
                let guard = self.received_code.lock().await;
                guard.clone()
            };
            if let Some((code, verifier)) = stored {
                tracing::info!("Exchanging stored authorization code for tokens in foreground...");
                match exchange_code_for_tokens_with_retry(&self.config, &code, &self.redirect_uri, &verifier, 5).await {
                    Ok(tokens) => {
                        let _ = self.status_tx.send(Some(Ok(tokens.clone())));
                        return Ok(tokens);
                    }
                    Err(e) => {
                        let err_str = e.to_string();
                        let _ = self.status_tx.send(Some(Err(err_str.clone())));
                        return Err(RemoteStorageError::auth_failed(err_str));
                    }
                }
            }

            // 3. Otherwise wait for updates or timeout
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(RemoteStorageError::auth_failed("OAuth authorization timed out after 5 minutes"));
            }

            tokio::select! {
                res = self.status_rx.changed() => {
                    if res.is_err() {
                        return Err(RemoteStorageError::auth_failed("OAuth authorization flow cancelled"));
                    }
                }
                _ = tokio::time::sleep(tokio::time::Duration::from_millis(250)) => {}
            }
        }
    }
}

fn create_http_client() -> Client {
    Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| Client::new())
}

fn format_reqwest_error(e: reqwest::Error) -> String {
    let mut details = format!("reqwest error: {e}");
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        details.push_str(&format!(" -> {s}"));
        source = std::error::Error::source(s);
    }
    details
}

async fn listen_for_callback(
    listener: TcpListener,
    config: GoogleAuthConfig,
    redirect_uri: String,
    verifier: String,
    expected_state: String,
    code_store: std::sync::Arc<tokio::sync::Mutex<Option<(String, String)>>>,
) -> Result<GoogleTokens, RemoteStorageError> {
    tokio::time::timeout(tokio::time::Duration::from_secs(300), async {
        loop {
            let (mut socket, _) = listener.accept().await.map_err(RemoteStorageError::Io)?;

            let mut buf = [0u8; 8192];
            let n = match socket.read(&mut buf).await {
                Ok(n) if n > 0 => n,
                _ => continue,
            };

            let req_str = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_str.lines().next().unwrap_or_default();
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or_default();
            let path = parts.next().unwrap_or_default();

            if path.starts_with("/favicon.ico") {
                let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(not_found.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
                continue;
            }

            if !path.starts_with("/callback") {
                let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(not_found.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
                continue;
            }

            if method != "GET" {
                let not_allowed = "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(not_allowed.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
                continue;
            }

            let url = Url::parse(&format!("http://127.0.0.1{}", path))
                .map_err(|e| RemoteStorageError::auth_failed(e.to_string()))?;
            let params: HashMap<_, _> = url.query_pairs().into_owned().collect();

            // Validate state parameter to protect against CSRF attacks (RFC 6749 §10.12)
            let received_state = params.get("state").map(|s| s.as_str());
            if received_state != Some(&expected_state) {
                let body = "<!DOCTYPE html><html><body>Invalid or missing OAuth state parameter (CSRF detected)</body></html>";
                let response = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
                tracing::warn!("Ignored OAuth callback request with invalid state parameter (possible CSRF)");
                continue;
            }

            if let Some(error) = params.get("error") {
                let escaped_error = escape_html(error);
                let body = format!(
                    "<!DOCTYPE html><html><body style='font-family:-apple-system,BlinkMacSystemFont,sans-serif;padding:40px;background:#18181b;color:#f4f4f5;'>\
                    <h2 style='color:#ef4444;'>Google Authentication Failed</h2>\
                    <p>Error: {}</p>\
                    <p style='color:#a1a1aa;'>You can close this window and try again in Aria.</p>\
                    </body></html>",
                    escaped_error
                );
                let response = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
                return Err(RemoteStorageError::auth_failed(format!("Google returned error: {error}")));
            }

            let code = match params.get("code") {
                Some(c) => c.clone(),
                None => {
                    let body = "<!DOCTYPE html><html><body>Missing authorization code</body></html>";
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                    let _ = socket.shutdown().await;
                    return Err(RemoteStorageError::auth_failed("No code in callback request"));
                }
            };

            // Store authorization code and verifier so foreground resumption can exchange if background fails
            *code_store.lock().await = Some((code.clone(), verifier.clone()));

            let body = r#"<!DOCTYPE html>
<html>
<head>
  <meta charset="utf-8">
  <title>Aria - Connected to Google Drive</title>
  <style>
    body {
      font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif;
      background: #121214;
      color: #f0f0f0;
      display: flex;
      align-items: center;
      justify-content: center;
      height: 100vh;
      margin: 0;
    }
    .card {
      background: #1a1a1f;
      border: 1px solid #2e2e38;
      padding: 2.5rem;
      border-radius: 12px;
      text-align: center;
      max-width: 440px;
      box-shadow: 0 12px 40px rgba(0, 0, 0, 0.6);
    }
    .badge {
      display: inline-block;
      background: rgba(96, 165, 250, 0.15);
      color: #60a5fa;
      font-weight: 600;
      padding: 0.35rem 0.9rem;
      border-radius: 20px;
      font-size: 0.85rem;
      margin-bottom: 1.2rem;
      letter-spacing: 0.03em;
    }
    h2 {
      color: #ffffff;
      font-size: 1.4rem;
      margin: 0 0 0.8rem 0;
      font-weight: 600;
    }
    p {
      color: #a1a1aa;
      font-size: 0.95rem;
      line-height: 1.55;
      margin: 0 0 1.5rem 0;
    }
    .hint {
      font-size: 0.8rem;
      color: #71717a;
    }
  </style>
</head>
<body>
  <div class="card">
    <div class="badge">Aria Classical Player</div>
    <h2>Successfully Connected</h2>
    <p>Google Drive authorization was granted.<br>You can safely close this browser window and return to Aria.</p>
    <div class="hint">Window will attempt to close automatically...</div>
  </div>
  <script>
    setTimeout(() => {
      window.open('', '_self', '');
      window.close();
    }, 2000);
  </script>
</body>
</html>"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
            let _ = socket.shutdown().await;

            return exchange_code_for_tokens_with_retry(&config, &code, &redirect_uri, &verifier, 2).await;
        }
    })
    .await
    .map_err(|_| RemoteStorageError::auth_failed("OAuth authorization timed out after 5 minutes"))?
}

async fn exchange_code_for_tokens_with_retry(
    config: &GoogleAuthConfig,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    max_retries: usize,
) -> Result<GoogleTokens, RemoteStorageError> {
    let mut last_err = RemoteStorageError::auth_failed("Unknown exchange failure");
    for attempt in 1..=max_retries {
        match exchange_code_for_tokens(config, code, redirect_uri, verifier).await {
            Ok(tokens) => return Ok(tokens),
            Err(e) => {
                let err_msg = e.to_string();
                // If it's a 4xx error from Google (e.g. invalid grant or client id), retrying won't help
                if err_msg.contains("Failed to exchange code for tokens:") {
                    return Err(e);
                }
                last_err = e;
                if attempt < max_retries {
                    tokio::time::sleep(tokio::time::Duration::from_millis(500 * attempt as u64)).await;
                }
            }
        }
    }
    Err(last_err)
}

async fn exchange_code_for_tokens(
    config: &GoogleAuthConfig,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<GoogleTokens, RemoteStorageError> {
    let client = create_http_client();
    let mut form: HashMap<&str, &str> = HashMap::new();
    form.insert("code", code);
    form.insert("client_id", config.client_id.as_str());
    if let Some(ref secret) = config.client_secret {
        form.insert("client_secret", secret.as_str());
    }
    form.insert("redirect_uri", redirect_uri);
    form.insert("grant_type", "authorization_code");
    form.insert("code_verifier", verifier);

    let res = client
        .post(GOOGLE_TOKEN_URL)
        .form(&form)
        .send()
        .await
        .map_err(|e| RemoteStorageError::auth_failed(format_reqwest_error(e)))?;

    if !res.status().is_success() {
        let err_text = res.text().await.unwrap_or_default();
        return Err(RemoteStorageError::auth_failed(format!(
            "Failed to exchange code for tokens: {err_text}"
        )));
    }

    let token_data: TokenResponse = res
        .json()
        .await
        .map_err(|e| RemoteStorageError::Serialization(e.to_string()))?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    Ok(GoogleTokens {
        access_token: token_data.access_token,
        refresh_token: token_data.refresh_token,
        expires_at: now + token_data.expires_in as i64,
    })
}

/// Refreshes an expired access token using the stored refresh token.
pub async fn refresh_access_token(
    config: &GoogleAuthConfig,
    refresh_token: &str,
) -> Result<GoogleTokens, RemoteStorageError> {
    let client = create_http_client();
    let mut form: HashMap<&str, &str> = HashMap::new();
    form.insert("client_id", config.client_id.as_str());
    if let Some(ref secret) = config.client_secret {
        form.insert("client_secret", secret.as_str());
    }
    form.insert("refresh_token", refresh_token);
    form.insert("grant_type", "refresh_token");

    let res = client
        .post(GOOGLE_TOKEN_URL)
        .form(&form)
        .send()
        .await
        .map_err(|e| RemoteStorageError::auth_failed(format_reqwest_error(e)))?;

    if !res.status().is_success() {
        let err_text = res.text().await.unwrap_or_default();
        return Err(RemoteStorageError::auth_failed(format!(
            "Failed to refresh access token: {err_text}"
        )));
    }

    let token_data: TokenResponse = res
        .json()
        .await
        .map_err(|e| RemoteStorageError::Serialization(e.to_string()))?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    Ok(GoogleTokens {
        access_token: token_data.access_token,
        refresh_token: token_data
            .refresh_token
            .or_else(|| Some(refresh_token.to_string())),
        expires_at: now + token_data.expires_in as i64,
    })
}

fn escape_html(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pkce_generation() {
        let verifier = generate_pkce_verifier().expect("pkce verifier");
        assert!(!verifier.is_empty());
        let challenge = generate_pkce_challenge(&verifier);
        assert!(!challenge.is_empty());
        assert_ne!(verifier, challenge);
        let state = generate_oauth_state().expect("oauth state");
        assert!(!state.is_empty());
        assert_ne!(verifier, state);
    }

    #[test]
    fn test_escape_html_prevents_xss() {
        assert_eq!(
            escape_html("<script>alert(\"x\" & 'y')</script>"),
            "&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;"
        );
    }

    #[test]
    fn test_token_expiration() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let expired_token = GoogleTokens {
            access_token: "xyz".to_string(),
            refresh_token: None,
            expires_at: now - 10,
        };
        assert!(expired_token.is_expired());

        let valid_token = GoogleTokens {
            access_token: "xyz".to_string(),
            refresh_token: None,
            expires_at: now + 3600,
        };
        assert!(!valid_token.is_expired());
    }

    #[test]
    fn test_resolve_google_client_id() {
        // Fallback to default when None or empty
        assert_eq!(resolve_google_client_id(None), DEFAULT_GOOGLE_CLIENT_ID);
        assert_eq!(resolve_google_client_id(Some("")), DEFAULT_GOOGLE_CLIENT_ID);
        assert_eq!(
            resolve_google_client_id(Some("   ")),
            DEFAULT_GOOGLE_CLIENT_ID
        );

        // Custom client id preserved and trailing slashes stripped
        let custom = "custom-client-id-123.apps.googleusercontent.com";
        assert_eq!(resolve_google_client_id(Some(custom)), custom);
        assert_eq!(
            resolve_google_client_id(Some("custom-client-id-123.apps.googleusercontent.com/")),
            custom
        );
    }

    #[test]
    fn test_resolve_google_client_secret() {
        // Explicit secret overrides everything
        assert_eq!(
            resolve_google_client_secret(Some("explicit-secret")),
            Some("explicit-secret".to_string())
        );
        assert_eq!(
            resolve_google_client_secret(Some("  explicit-secret  ")),
            Some("explicit-secret".to_string())
        );

        // When provided is empty string, falls back to env or build-time secret
        let resolved = resolve_google_client_secret(Some("   "));
        if let Some(expected) = option_env!("ARIA_BUILD_CLIENT_SECRET").filter(|s| !s.trim().is_empty()) {
            assert_eq!(resolved, Some(expected.trim().to_string()));
        }
    }

    #[tokio::test]
    async fn test_pending_auth_flow_loopback_handling() {
        let config = GoogleAuthConfig {
            client_id: "test-client-id".to_string(),
            client_secret: None,
            scope: GoogleDriveScope::DriveFile,
        };
        let flow = PendingAuthFlow::start(config).await.expect("start flow");
        let redirect_uri = flow.redirect_uri.clone();
        let mut status_rx = flow.subscribe_status();

        // 1. Sending request to /favicon.ico should return 404 and not break loop
        let client = Client::new();
        let favicon_url = redirect_uri.replace("/callback", "/favicon.ico");
        let res = client.get(&favicon_url).send().await.expect("send favicon");
        assert_eq!(res.status(), reqwest::StatusCode::NOT_FOUND);

        let auth_url_parsed = Url::parse(&flow.authorization_url).expect("parse auth url");
        let state = if let Some((_, continue_val)) = auth_url_parsed.query_pairs().find(|(k, _)| k == "continue") {
            let inner_url = Url::parse(&continue_val).expect("parse inner oauth url");
            inner_url
                .query_pairs()
                .find(|(k, _)| k == "state")
                .expect("state present in inner url")
                .1
                .to_string()
        } else {
            auth_url_parsed
                .query_pairs()
                .find(|(k, _)| k == "state")
                .expect("state present")
                .1
                .to_string()
        };

        // 2. Sending request with missing or incorrect state should return 400 and trigger CSRF detection
        let bad_state_url = format!("{redirect_uri}?error=access_denied&state=tampered");
        let res = client.get(&bad_state_url).send().await.expect("send bad state");
        assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);

        // 3. Sending error callback with valid state should update status to Google returned error
        let error_url = format!("{redirect_uri}?error=access_denied&state={state}");
        let res = client.get(&error_url).send().await.expect("send error callback");
        assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);

        // Verify status_rx receives error
        status_rx.changed().await.expect("status changed");
        let current = status_rx.borrow().clone();
        assert!(current.is_some());
        let err_result = current.unwrap();
        assert!(err_result.is_err());
        let err_msg = err_result.unwrap_err();
        assert!(err_msg.contains("access_denied"));
    }

    #[tokio::test]
    async fn test_pending_auth_flow_uses_requested_drive_readonly_scope() {
        assert_eq!(
            GoogleDriveScope::from_str_loose("driveReadonly"),
            GoogleDriveScope::DriveReadonly
        );
        assert_eq!(
            GoogleDriveScope::from_str_loose("drive_readonly"),
            GoogleDriveScope::DriveReadonly
        );
        assert_eq!(
            GoogleDriveScope::from_str_loose("driveFile"),
            GoogleDriveScope::DriveFile
        );

        let config = GoogleAuthConfig {
            client_id: "test-client-id".to_string(),
            client_secret: None,
            scope: GoogleDriveScope::DriveReadonly,
        };
        let flow = PendingAuthFlow::start(config).await.expect("start readonly flow");
        let parsed = Url::parse(&flow.authorization_url).expect("parse chooser url");
        let continue_url = parsed
            .query_pairs()
            .find(|(k, _)| k == "continue")
            .map(|(_, v)| v.into_owned())
            .expect("continue query param");
        let inner = Url::parse(&continue_url).expect("parse inner oauth url");
        let scope = inner
            .query_pairs()
            .find(|(k, _)| k == "scope")
            .map(|(_, v)| v.into_owned())
            .expect("scope query param");
        assert_eq!(scope, GOOGLE_DRIVE_READONLY_SCOPE);
    }
}
