//! Spotify sign-in: Authorization Code + PKCE, blocking edition.
//!
//! Adapted from spotifast `src/auth.rs` (MIT, (c) 2026 Carmine Paolino —
//! see THIRD_PARTY_LICENSES.md). Improvements over the original for the
//! Rusfty host: no tokio (sync listener + ureq), clock injected into
//! `StoredToken::from_response` for deterministic tests, and no
//! `urlencoding` crate (small local percent codec).
//!
//! Two independent grants exist because Spotify treats them differently:
//! the **playback grant** uses Spotify's desktop client identity (the one
//! librespot streams with) and is exchanged for a reusable credential;
//! the **personal Web API grant** uses the listener's own Spotify app.
//! The browser does password entry; this process only sees the one-time
//! code returned to the loopback listener. Tokens are secrets: they are
//! never logged, never `Debug`-printed, and persisted only through
//! `crate::native::credentials`.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Spotify's own desktop client identity, the one librespot streams with.
pub const PLAYBACK_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";
pub const PLAYBACK_REDIRECT_PORT: u16 = 8898;

/// The port a personal app must register, exactly as
/// [`personal_redirect_uri`] spells it.
pub const WEB_REDIRECT_PORT: u16 = 8989;

pub const REDIRECT_PATH: &str = "/login";

/// Playback: what librespot needs to stream and join Spotify Connect.
pub const PLAYBACK_SCOPES: &[&str] = &["streaming"];

/// Personal Web API scopes: visible features plus `user-read-private`
/// for the plan; no email.
pub const WEB_SCOPES: &[&str] = &[
    "ugc-image-upload",
    "playlist-modify-private",
    "playlist-modify-public",
    "playlist-read-collaborative",
    "playlist-read-private",
    "user-follow-modify",
    "user-follow-read",
    "user-library-modify",
    "user-library-read",
    "user-modify-playback-state",
    "user-read-playback-position",
    "user-read-playback-state",
    "user-read-private",
    "user-read-recently-played",
    "user-top-read",
];

const AUTHORIZE_URL: &str = "https://accounts.spotify.com/authorize";
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_LINE_LIMIT: usize = 8 * 1024;
/// Refresh this long before the access token expires.
const REFRESH_MARGIN_SECS: u64 = 90;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    Message(String),
    TokenEndpoint(TokenEndpointError),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(msg) => write!(f, "{msg}"),
            Self::TokenEndpoint(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<TokenEndpointError> for AuthError {
    fn from(error: TokenEndpointError) -> Self {
        Self::TokenEndpoint(error)
    }
}

fn message(text: impl Into<String>) -> AuthError {
    AuthError::Message(text.into())
}

/// One OAuth application identity and what it is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub client_id: String,
    pub redirect_port: u16,
    pub scopes: &'static [&'static str],
}

impl Grant {
    pub fn playback() -> Self {
        Self {
            client_id: PLAYBACK_CLIENT_ID.to_string(),
            redirect_port: PLAYBACK_REDIRECT_PORT,
            scopes: PLAYBACK_SCOPES,
        }
    }

    pub fn personal_web_api(client_id: &str) -> Result<Self, AuthError> {
        let client_id = client_id.trim();
        if client_id.is_empty() {
            return Err(message("a Spotify Client ID is required"));
        }
        Ok(Self {
            client_id: client_id.to_string(),
            redirect_port: WEB_REDIRECT_PORT,
            scopes: WEB_SCOPES,
        })
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{REDIRECT_PATH}", self.redirect_port)
    }
}

/// The redirect URI a personal app must list, to the character.
pub fn personal_redirect_uri() -> String {
    format!("http://127.0.0.1:{WEB_REDIRECT_PORT}{REDIRECT_PATH}")
}

/// Whether `id` has the shape of a Spotify Client ID: 32 hexadecimal
/// digits. Anything else cannot be one, so it is caught before the browser.
pub fn looks_like_client_id(id: &str) -> bool {
    let id = id.trim();
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A started sign-in: the URL to open and the secrets needed to finish it.
#[derive(Clone, Debug)]
pub struct Flow {
    pub verifier: String,
    pub state: String,
    pub url: String,
}

fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn begin(grant: Grant) -> Flow {
    let verifier = random_token(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token(18);
    let show_dialog = if grant.client_id == PLAYBACK_CLIENT_ID {
        "&show_dialog=true"
    } else {
        ""
    };
    let url = format!(
        "{AUTHORIZE_URL}?client_id={}&response_type=code&redirect_uri={}&code_challenge_method=S256&code_challenge={challenge}&state={state}&scope={}{show_dialog}",
        grant.client_id,
        percent_encode(&grant.redirect_uri()),
        percent_encode(&grant.scopes.join(" ")),
    );
    Flow {
        verifier,
        state,
        url,
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub scope: Option<String>,
}

/// Reserve the callback port before opening browser sign-in.
pub fn listen_for_redirect(port: u16) -> Result<TcpListener, AuthError> {
    TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).map_err(|_| {
        message(format!(
            "Cannot start Spotify sign-in: port {port} is in use or unavailable. \
             Close the app using this port, then try again."
        ))
    })
}

/// Listen on a reserved port for Spotify's redirect and return the code.
/// Ends early when `cancel` flips to true or after ten minutes. A
/// favicon/stale-tab request is answered and ignored, never fatal.
pub fn wait_for_code(
    listener: &TcpListener,
    expected_state: &str,
    cancel: &AtomicBool,
) -> Result<String, AuthError> {
    listener
        .set_nonblocking(true)
        .map_err(|e| message(e.to_string()))?;
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(message("sign-in cancelled"));
        }
        if Instant::now() >= deadline {
            return Err(message("sign-in timed out; try again"));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let outcome = handle_connection(stream, expected_state);
                match outcome {
                    Ok(code) => return Ok(code),
                    Err(_) => continue,
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(message(format!("redirect listener failed: {error}"))),
        }
    }
}

fn handle_connection(mut stream: TcpStream, expected_state: &str) -> Result<String, AuthError> {
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    let _ = stream.set_nonblocking(false);
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| message(e.to_string()))?);
    let mut request_line = String::new();
    let read = reader
        .by_ref()
        .take(REQUEST_LINE_LIMIT as u64)
        .read_line(&mut request_line);
    if read.is_err() || !request_line.ends_with('\n') {
        return Err(message("malformed request"));
    }
    let outcome = parse_request_line(&request_line, expected_state);
    let (status, body) = match &outcome {
        Ok(_) => ("200 OK", success_page()),
        Err(error) => ("400 Bad Request", failure_page(&error.to_string())),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Cache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
    outcome
}

fn success_page() -> String {
    "<!doctype html><title>Rusfty</title><body style=\"font-family:sans-serif\">\
     <h1>Sign-in complete</h1><p>You can close this tab and return to Rusfty.</p></body>"
        .to_string()
}

fn failure_page(error: &str) -> String {
    format!(
        "<!doctype html><title>Rusfty</title><body style=\"font-family:sans-serif\">\
         <h1>Sign-in failed</h1><p>{error}</p><p>Return to Rusfty and try again.</p></body>",
        error = error.replace('&', "&amp;").replace('<', "&lt;")
    )
}

/// Parse the browser's request line; the code is returned only when the
/// path, state, and absence of `error` all check out.
pub fn parse_request_line(line: &str, expected_state: &str) -> Result<String, AuthError> {
    let target = line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| message("malformed request"))?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != REDIRECT_PATH {
        return Err(message("unexpected redirect path"));
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(value);
        match key {
            "code" => code = Some(value),
            "state" => state = Some(value),
            "error" => error = Some(value),
            _ => {}
        }
    }
    if error.is_some() {
        return Err(message("Spotify refused the sign-in. Try again."));
    }
    if state.as_deref() != Some(expected_state) {
        return Err(message("state mismatch"));
    }
    code.ok_or_else(|| message("Spotify did not return an authorization code"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenEndpointError {
    /// Spotify refused the grant itself; only the browser can mint a new one.
    Rejected { status: u16, detail: String },
    /// The endpoint could not answer; the grant may still be valid.
    Unreachable(String),
}

impl std::fmt::Display for TokenEndpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected { status, detail } => {
                write!(f, "Spotify rejected the token request ({status}): {detail}")
            }
            Self::Unreachable(msg) => write!(f, "token request failed: {msg}"),
        }
    }
}

impl std::error::Error for TokenEndpointError {}

/// Install the ring CryptoProvider as the process default, once.
/// ureq runs with `rustls-no-provider` (its `rustls` feature pins the
/// aws-lc provider, which does not link under MSVC `+crt-static` on
/// Windows), and the librespot stack likewise relies on a process
/// default provider. Call before any TLS use; safe to repeat.
pub fn ensure_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // `default_provider` is deprecated upstream only because ring
        // lacks post-quantum key exchange; the endpoints spoken here
        // do not require it, and ring is the provider that links
        // under MSVC `+crt-static` (aws-lc does not). Deliberate.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn token_agent() -> ureq::Agent {
    ensure_crypto_provider();
    ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .build(),
    )
}

fn token_request(form: &[(&str, &str)]) -> Result<TokenResponse, TokenEndpointError> {
    let body = form
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut response = token_agent()
        .post(TOKEN_URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(body)
        .map_err(|error| TokenEndpointError::Unreachable(error.to_string()))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    decode_token_response(status, &text)
}

pub fn exchange_code(
    grant: &Grant,
    code: &str,
    verifier: &str,
) -> Result<TokenResponse, TokenEndpointError> {
    token_request(&[
        ("client_id", grant.client_id.as_str()),
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", grant.redirect_uri().as_str()),
        ("code_verifier", verifier),
    ])
}

pub fn refresh(client_id: &str, refresh_token: &str) -> Result<TokenResponse, TokenEndpointError> {
    token_request(&[
        ("client_id", client_id),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ])
}

/// Classify a token-endpoint answer without echoing response text, which
/// may contain usable grants in malformed bodies.
pub fn decode_token_response(status: u16, text: &str) -> Result<TokenResponse, TokenEndpointError> {
    if (400..500).contains(&status) {
        let value = serde_json::from_str::<serde_json::Value>(text).ok();
        let detail = match value.as_ref().and_then(|v| v["error"].as_str()) {
            Some("invalid_grant") => "The grant expired or was revoked. Sign in again.",
            Some("invalid_client") => "Check the Spotify application's Client ID.",
            Some("invalid_scope") => "Spotify did not accept the requested permissions.",
            Some("access_denied") => "Spotify authorization was declined.",
            _ => "Sign in again and check the Spotify application settings.",
        };
        return Err(TokenEndpointError::Rejected {
            status,
            detail: detail.into(),
        });
    }
    if !(200..300).contains(&status) {
        return Err(TokenEndpointError::Unreachable(format!(
            "Spotify answered {status}"
        )));
    }
    serde_json::from_str(text).map_err(|_| {
        TokenEndpointError::Unreachable("Spotify returned an unreadable token response".into())
    })
}

/// Asks Spotify whether it knows a Client ID without a sign-in.
/// `None` when the answer says neither, or Spotify cannot be reached.
pub fn client_known(client_id: &str) -> Option<bool> {
    let mut response = token_agent()
        .post(TOKEN_URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(format!(
            "client_id={}&grant_type=authorization_code&code=spotifast-client-check\
             &redirect_uri={}&code_verifier={}",
            percent_encode(client_id),
            percent_encode(&personal_redirect_uri()),
            percent_encode(&random_token(48)),
        ))
        .ok()?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().ok()?;
    client_known_from(status, &text)
}

pub fn client_known_from(status: u16, text: &str) -> Option<bool> {
    if !(400..500).contains(&status) {
        return None;
    }
    let value = serde_json::from_str::<serde_json::Value>(text).ok()?;
    match value["error"].as_str()? {
        "invalid_client" => Some(false),
        "invalid_grant" => Some(true),
        _ => None,
    }
}

/// The grant, serialized only inside protected credential storage.
/// Deliberately has no Debug implementation: it contains usable secrets.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoredToken {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
    #[serde(default)]
    pub scope: String,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl StoredToken {
    pub fn from_response(
        client_id: &str,
        response: TokenResponse,
        previous_refresh: Option<&str>,
        now: u64,
    ) -> Result<Self, AuthError> {
        let refresh_token = response
            .refresh_token
            .or_else(|| previous_refresh.map(str::to_string))
            .ok_or_else(|| message("Spotify did not return a refresh token"))?;
        Ok(Self {
            client_id: client_id.to_string(),
            access_token: response.access_token,
            refresh_token,
            expires_at: now + response.expires_in.unwrap_or(3600),
            scope: response.scope.unwrap_or_default(),
        })
    }

    pub fn needs_refresh(&self, now: u64) -> bool {
        now + REFRESH_MARGIN_SECS >= self.expires_at
    }

    pub fn expired(&self, now: u64) -> bool {
        now >= self.expires_at
    }

    /// Whether the grant covers every scope in `scopes`. A grant cannot be
    /// widened by a refresh, only by the browser.
    pub fn has_scopes(&self, scopes: &[&str]) -> bool {
        let granted: Vec<&str> = self.scope.split_whitespace().collect();
        scopes.iter().all(|scope| granted.contains(scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_builds_pkce_url_for_playback_grant() {
        let flow = begin(Grant::playback());
        assert!(
            flow.url
                .contains("client_id=65b708073fc0480ea92a077233ca87bd")
        );
        assert!(flow.url.contains("code_challenge_method=S256"));
        assert!(flow.url.contains("scope=streaming"));
        assert!(flow.url.contains("&show_dialog=true"));
        assert!(!flow.state.is_empty() && !flow.verifier.is_empty());
        // Challenge must be S256(verifier), base64url without padding.
        let expect = URL_SAFE_NO_PAD.encode(Sha256::digest(flow.verifier.as_bytes()));
        assert!(flow.url.contains(&expect));
    }

    #[test]
    fn begin_omits_show_dialog_for_personal_grant() {
        let grant = Grant::personal_web_api("0123456789abcdef0123456789abcdef").unwrap();
        let flow = begin(grant);
        assert!(!flow.url.contains("show_dialog"));
        assert!(
            flow.url
                .contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8989%2Flogin")
        );
    }

    #[test]
    fn personal_grant_requires_client_id_and_shape_check_works() {
        assert!(Grant::personal_web_api("  ").is_err());
        assert!(looks_like_client_id("0123456789abcdef0123456789ABCDEF"));
        assert!(!looks_like_client_id("xyz"));
        assert_eq!(personal_redirect_uri(), "http://127.0.0.1:8989/login");
    }

    #[test]
    fn parse_request_line_accepts_only_matching_state() {
        let line = "GET /login?code=abc123&state=s1 HTTP/1.1";
        assert_eq!(parse_request_line(line, "s1").unwrap(), "abc123");
        assert!(parse_request_line(line, "other").is_err());
        assert!(
            parse_request_line("GET /login?error=access_denied&state=s1 HTTP/1.1", "s1").is_err()
        );
        assert!(parse_request_line("GET /favicon.ico HTTP/1.1", "s1").is_err());
        assert!(parse_request_line("GET /login?state=s1 HTTP/1.1", "s1").is_err());
    }

    #[test]
    fn decode_classifies_errors_without_echoing_body() {
        let err =
            decode_token_response(400, r#"{"error":"invalid_grant","secret":"x"}"#).unwrap_err();
        match err {
            TokenEndpointError::Rejected { status, detail } => {
                assert_eq!(status, 400);
                assert!(detail.contains("expired or was revoked"));
                assert!(!detail.contains("x\"}"));
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(matches!(
            decode_token_response(503, "oops"),
            Err(TokenEndpointError::Unreachable(_))
        ));
        let ok = decode_token_response(200, r#"{"access_token":"a","expires_in":10}"#).unwrap();
        assert_eq!(ok.access_token, "a");
        assert!(decode_token_response(200, "not json").is_err());
    }

    #[test]
    fn stored_token_preserves_refresh_and_checks_scopes() {
        let response = TokenResponse {
            access_token: "new-access".into(),
            refresh_token: None,
            expires_in: Some(3600),
            scope: Some("streaming".into()),
        };
        let token =
            StoredToken::from_response("cid", response, Some("old-refresh"), 1_000).unwrap();
        assert_eq!(token.refresh_token, "old-refresh");
        assert_eq!(token.expires_at, 4_600);
        assert!(token.has_scopes(&["streaming"]));
        assert!(!token.has_scopes(&["streaming", "user-read-email"]));
        assert!(!token.needs_refresh(4_000));
        assert!(token.needs_refresh(4_520));
        assert!(token.expired(4_600));
    }

    #[test]
    fn client_known_from_distinguishes_unknown_client() {
        assert_eq!(
            client_known_from(400, r#"{"error":"invalid_client"}"#),
            Some(false)
        );
        assert_eq!(
            client_known_from(400, r#"{"error":"invalid_grant"}"#),
            Some(true)
        );
        assert_eq!(client_known_from(200, "{}"), None);
    }
}
