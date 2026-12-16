//! Synchronous HTTP layer over a dedicated ureq agent.
//!
//! Adapted from spotifast `src/http.rs` (MIT, (c) 2026 Carmine Paolino —
//! see THIRD_PARTY_LICENSES.md). Adaptations for the Rusfty host: the
//! original is an async reqwest client behind a replaceable
//! `Arc<RwLock<…>>` handle (so a proxy change takes effect without a
//! restart); this edition is blocking ureq with no tokio, like the rest
//! of `src/native/`, and a plain dedicated agent per [`Http`] value —
//! swapping the proxy means building a new `Http`, which the future
//! gateway (issue #4, part 3) can hold behind its own handle if needed.
//! The collection-mutation client variant (`build_collection_client`)
//! is not ported: nothing here issues mutating collection calls yet.
//!
//! Design notes inherited from the original:
//!
//! - An invalid proxy configuration blocks requests; it never silently
//!   falls back to a direct connection. See [`ProxyConfig::Invalid`].
//! - The ring TLS provider is installed as the process default before
//!   any agent is built ([`super::auth::ensure_crypto_provider`]),
//!   because ureq runs with `rustls-no-provider` (its `rustls` feature
//!   pins aws-lc, which does not link under MSVC `+crt-static`).
//! - User-Agent is `Rusfty/<version>`, the counterpart of the original's
//!   `Spotifast/<version>`, and the default timeout is 30 s, as there.
//!
//! Error hygiene: no [`HttpError`] message ever contains a response
//! body, a request URL, or proxy credentials. Bodies can carry usable
//! grants, URLs can embed credentials, and proxy URLs parse userinfo —
//! so transport/proxy/decode failures are reported with fixed,
//! delivered PT-BR messages (ureq error details are mapped by variant,
//! never echoed).
//!
//! Proxy support in ureq 3.6: HTTP(S) CONNECT proxies always work;
//! SOCKS4/4a/5/5h sit behind ureq's `socks-proxy` feature, which in
//! 3.6.0 is an empty feature (`socks-proxy = []` in its Cargo.toml) —
//! the SOCKS implementation is compiled into ureq itself, so enabling
//! it drags in no new crate and no TLS provider. The Rusfty build
//! enables it (see Cargo.toml), so both variants below are real.

use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

fn user_agent() -> String {
    format!("Rusfty/{}", env!("CARGO_PKG_VERSION"))
}

/// How outbound HTTP traffic reaches the network. Minimal counterpart
/// of spotifast's `settings::ProxyConfig`: no settings file, host/port
/// split or credential store here — the caller supplies a proxy URL
/// (userinfo, when present, is parsed by ureq) and this type only
/// decides which ureq proxy, if any, an agent is built with.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum ProxyConfig {
    /// An invalid saved configuration blocks requests until corrected;
    /// building an agent from it fails instead of going direct.
    Invalid(String),
    /// No proxy at all, ignoring environment and OS proxy settings.
    None,
    /// Proxy from the environment (`ALL_PROXY`/`HTTPS_PROXY`/…), as
    /// ureq's own default config resolution does.
    #[default]
    System,
    /// An HTTP CONNECT proxy, e.g. `http://127.0.0.1:3128` (an `https`
    /// URL builds an HTTPS CONNECT proxy through ureq).
    Http { url: String },
    /// A SOCKS5 proxy, e.g. `socks5h://127.0.0.1:1080`. The `h` form
    /// lets the proxy resolve hostnames, so DNS does not leak locally;
    /// a plain `socks5://` URL resolves locally first (ureq default).
    Socks5 { url: String },
}

impl ProxyConfig {
    /// The proxy URL with any userinfo removed, for `Debug` output the
    /// URL itself is never stored redacted — only printed redacted.
    fn redacted(url: &str) -> String {
        let (prefix, rest) = match url.split_once("://") {
            Some((scheme, rest)) => (format!("{scheme}://"), rest),
            None => (String::new(), url),
        };
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        format!("{prefix}{host}{}", &rest[authority_end..])
    }

    /// Resolve to the ureq proxy an agent should use.
    ///
    /// `Invalid` is an error, never a silent direct connection (the
    /// spotifast invariant). A URL whose scheme parses to a different
    /// protocol family than the variant promises is also an error:
    /// `Http` accepts `http`/`https`, `Socks5` accepts `socks5`/
    /// `socks5h`/`socks`. Error messages are fixed text — a malformed
    /// URL may embed a password, so none of it is echoed.
    pub fn to_ureq(&self) -> Result<Option<ureq::Proxy>, HttpError> {
        match self {
            Self::Invalid(message) => Err(HttpError::Proxy(message.clone())),
            Self::None => Ok(None),
            Self::System => Ok(ureq::Proxy::try_from_env()),
            Self::Http { url } => {
                let proxy = build_proxy(url)?;
                match proxy.protocol() {
                    ureq::ProxyProtocol::Http | ureq::ProxyProtocol::Https => Ok(Some(proxy)),
                    _ => Err(HttpError::Proxy(
                        "o esquema da URL não é de um proxy HTTP".into(),
                    )),
                }
            }
            Self::Socks5 { url } => {
                let proxy = build_proxy(url)?;
                match proxy.protocol() {
                    ureq::ProxyProtocol::Socks5 | ureq::ProxyProtocol::Socks5h => Ok(Some(proxy)),
                    _ => Err(HttpError::Proxy(
                        "o esquema da URL não é de um proxy SOCKS5".into(),
                    )),
                }
            }
        }
    }
}

fn build_proxy(url: &str) -> Result<ureq::Proxy, HttpError> {
    if url.trim().is_empty() {
        return Err(HttpError::Proxy("URL de proxy vazia".into()));
    }
    ureq::Proxy::new(url).map_err(|_| HttpError::Proxy("URL de proxy inválida".into()))
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => f.debug_tuple("Invalid").field(message).finish(),
            Self::None => write!(f, "None"),
            Self::System => write!(f, "System"),
            Self::Http { url } => f
                .debug_struct("Http")
                .field("url", &Self::redacted(url))
                .finish(),
            Self::Socks5 { url } => f
                .debug_struct("Socks5")
                .field("url", &Self::redacted(url))
                .finish(),
        }
    }
}

/// What an [`Http`] agent is built with: which proxy, and the total
/// timeout budget of one request (`timeout_global` in ureq terms, the
/// counterpart of reqwest's `.timeout()` in the original).
#[derive(Clone, Debug)]
pub struct HttpConfig {
    pub proxy: ProxyConfig,
    pub timeout: Duration,
}

impl HttpConfig {
    pub fn new(proxy: ProxyConfig) -> Self {
        Self {
            proxy,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self::new(ProxyConfig::System)
    }
}

/// A received HTTP response: status plus the full body as text.
/// Non-2xx statuses are data here, not errors — [`classify`] decides
/// what the caller (the future gateway) does with them. Transport
/// failures never become a `Response`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    /// The [`StatusClass`] of this response's status.
    pub fn class(&self) -> StatusClass {
        classify(self.status)
    }
}

/// Pure classification of an HTTP status code — the retry policy the
/// issue #4 gateway (part 3) reuses, testable without any network.
///
/// - `200..=299` → [`StatusClass::Success`]
/// - `300..=399` → [`StatusClass::Redirect`] (ureq follows redirects
///   before a status surfaces, so this means "a redirect we did not
///   follow", e.g. no `Location`; the caller decides terminally)
/// - `408`, `429`, `500..=599` → [`StatusClass::Retryable`]
/// - everything else → [`StatusClass::Terminal`], including 1xx and
///   out-of-range codes: unknown statuses are not retried blindly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusClass {
    Success,
    Redirect,
    Retryable,
    Terminal,
}

impl StatusClass {
    pub fn is_success(self) -> bool {
        matches!(self, Self::Success)
    }

    pub fn is_retryable(self) -> bool {
        matches!(self, Self::Retryable)
    }
}

/// Classify an HTTP status code. See [`StatusClass`] for the ranges.
pub fn classify(status: u16) -> StatusClass {
    match status {
        200..=299 => StatusClass::Success,
        300..=399 => StatusClass::Redirect,
        408 | 429 | 500..=599 => StatusClass::Retryable,
        _ => StatusClass::Terminal,
    }
}

/// Failures of the HTTP layer. Messages are fixed PT-BR text: no
/// variant echoes a response body, a request URL, or credentials, so
/// an `HttpError` is always safe to log or show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpError {
    /// The request never produced an HTTP response: DNS, connection,
    /// TLS, timeout, redirect or body-read failure (generic detail).
    Transport(String),
    /// The proxy configuration itself is invalid or unusable. An
    /// invalid configuration blocks instead of falling back to direct.
    Proxy(String),
    /// A non-2xx response where a 2xx was required (see [`parse_json`]).
    /// Carries no body.
    Status { status: u16, class: StatusClass },
    /// A 2xx body that is not the JSON the caller asked for. The body
    /// is never quoted in the message.
    Decode(String),
    /// The outgoing body could not be serialized to JSON.
    Encode(String),
}

impl HttpError {
    /// The [`StatusClass`] when this is a [`Status`](HttpError::Status)
    /// error, else `None`.
    pub fn class(&self) -> Option<StatusClass> {
        match self {
            Self::Status { class, .. } => Some(*class),
            _ => None,
        }
    }

    /// Whether retrying the same request could plausibly succeed: a
    /// retryable status, or a transport failure (the server may simply
    /// be unreachable for a while). Terminal statuses and local
    /// encoding/proxy/decode problems are never retryable. This is a
    /// hint for the future gateway's backoff policy, not the policy.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Status { class, .. } => class.is_retryable(),
            Self::Transport(_) => true,
            Self::Proxy(_) | Self::Decode(_) | Self::Encode(_) => false,
        }
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(message) | Self::Proxy(message) | Self::Decode(message) => {
                write!(f, "{message}")
            }
            Self::Status { status, class } => {
                let label = match class {
                    StatusClass::Success => "sucesso",
                    StatusClass::Redirect => "redirecionamento",
                    StatusClass::Retryable => "falha temporária",
                    StatusClass::Terminal => "falha definitiva",
                };
                write!(f, "resposta HTTP {status} ({label})")
            }
            Self::Encode(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for HttpError {}

/// Map a ureq failure to an [`HttpError`] by variant, discarding every
/// detail string ureq carries: several variants embed the request URI
/// or proxy text, which may contain credentials, and none embeds a
/// body — but the fixed messages keep that guarantee structural
/// instead of depending on ureq's formatting.
fn map_ureq_error(error: ureq::Error) -> HttpError {
    match error {
        ureq::Error::StatusCode(status) => HttpError::Status {
            status,
            class: classify(status),
        },
        ureq::Error::Timeout(_) => {
            HttpError::Transport("tempo esgotado aguardando a resposta".into())
        }
        ureq::Error::HostNotFound => HttpError::Transport("host não encontrado".into()),
        ureq::Error::InvalidProxyUrl => HttpError::Proxy("URL de proxy inválida".into()),
        ureq::Error::ConnectProxyFailed(_) => {
            HttpError::Proxy("falha ao conectar através do proxy".into())
        }
        ureq::Error::Io(io) => HttpError::Transport(format!("falha de rede ({:?})", io.kind())),
        ureq::Error::BadUri(_) => HttpError::Transport("URI da requisição inválida".into()),
        ureq::Error::TooManyRedirects => {
            HttpError::Transport("redirecionamentos excederam o limite".into())
        }
        ureq::Error::RedirectFailed => {
            HttpError::Transport("falha ao seguir redirecionamento".into())
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => {
            HttpError::Transport("falha na negociação TLS".into())
        }
        _ => HttpError::Transport("erro de transporte HTTP".into()),
    }
}

/// Parse a response body as JSON, given its status — the pure core of
/// [`Http::get_json`]/[`Http::post_json`], testable without network.
///
/// Non-2xx becomes [`HttpError::Status`] (body discarded unread);
/// a 2xx body that does not parse becomes [`HttpError::Decode`]
/// (body never quoted). An empty 2xx body (e.g. `204`) is a decode
/// failure for any `T`, including `()`: callers expecting no content
/// should use the raw [`Http::get`]/[`Http::post`] instead.
pub fn parse_json<T: DeserializeOwned>(status: u16, body: &str) -> Result<T, HttpError> {
    let class = classify(status);
    if !class.is_success() {
        return Err(HttpError::Status { status, class });
    }
    serde_json::from_str(body)
        .map_err(|_| HttpError::Decode("a resposta do servidor não era o JSON esperado".into()))
}

/// A dedicated synchronous HTTP agent. Cheap to clone (the inner ureq
/// agent is reference-counted); every clone shares the connection
/// pool. Not connected to the UI or the player yet — consumers arrive
/// with the client/gateway of issue #4 (parts 2 and 3).
#[derive(Clone)]
pub struct Http {
    agent: ureq::Agent,
}

impl Http {
    /// Build the agent for `config`. An invalid proxy configuration is
    /// an error here — never a silent direct agent.
    pub fn new(config: HttpConfig) -> Result<Self, HttpError> {
        super::auth::ensure_crypto_provider();
        let proxy = config.proxy.to_ureq()?;
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .http_status_as_error(false)
                .proxy(proxy)
                .timeout_global(Some(config.timeout))
                .user_agent(user_agent())
                .build(),
        );
        Ok(Self { agent })
    }

    /// Build an agent with the default 30 s timeout through `proxy`.
    pub fn from_proxy(proxy: &ProxyConfig) -> Result<Self, HttpError> {
        Self::new(HttpConfig::new(proxy.clone()))
    }

    /// GET `url`. Any received HTTP response is `Ok` — including
    /// non-2xx, which the caller classifies with [`classify`] or
    /// [`Response::class`]; only transport/proxy failures are `Err`.
    pub fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, HttpError> {
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request.call())
    }

    /// POST `url` with a text `body`. Same status contract as
    /// [`Http::get`]: a received response is `Ok` at any status.
    pub fn post(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Response, HttpError> {
        let mut request = self.agent.post(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request.send(body))
    }

    /// GET and parse the body as JSON `T`. Non-2xx →
    /// [`HttpError::Status`]; unparseable 2xx → [`HttpError::Decode`].
    pub fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<T, HttpError> {
        let response = self.get(url, headers)?;
        parse_json(response.status, &response.body)
    }

    /// POST `body` as JSON and parse the response as JSON `T`.
    /// Adds `Content-Type: application/json` unless the caller already
    /// supplied a content type (any case).
    pub fn post_json<T: DeserializeOwned, B: Serialize>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &B,
    ) -> Result<T, HttpError> {
        let body = serde_json::to_string(body).map_err(|_| {
            HttpError::Encode("não foi possível serializar o corpo da requisição".into())
        })?;
        let mut headers: Vec<(&str, &str)> = headers.to_vec();
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("Content-Type", "application/json"));
        }
        let response = self.post(url, &headers, &body)?;
        parse_json(response.status, &response.body)
    }

    fn finish(
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Response, HttpError> {
        let mut response = result.map_err(map_ureq_error)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(map_ureq_error)?;
        Ok(Response { status, body })
    }
}

impl Default for Http {
    /// The default config (system proxy from the environment, 30 s).
    /// Building it cannot fail: `System` resolves to whatever the
    /// environment says, or to no proxy.
    fn default() -> Self {
        Self::new(HttpConfig::default()).expect("a configuração padrão sempre constrói um agente")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    /// Synthetic secret-looking marker: errors must never contain it.
    const MARKER: &str = "SEGREDO-SINTETICO-NAO-VAZAR";

    fn assert_no_marker(error: &HttpError) {
        let shown = error.to_string();
        let debugged = format!("{error:?}");
        assert!(!shown.contains(MARKER), "Display vazou o corpo: {shown}");
        assert!(
            !debugged.contains(MARKER),
            "Debug vazou o corpo: {debugged}"
        );
    }

    #[test]
    fn classify_covers_the_status_table() {
        for status in [200, 201, 204, 299] {
            assert_eq!(classify(status), StatusClass::Success, "{status}");
        }
        for status in [301, 302, 307, 308] {
            assert_eq!(classify(status), StatusClass::Redirect, "{status}");
        }
        for status in [400, 401, 403, 404, 410, 422] {
            assert_eq!(classify(status), StatusClass::Terminal, "{status}");
            assert!(!classify(status).is_retryable(), "{status}");
        }
        for status in [408, 429, 500, 502, 503, 599] {
            assert_eq!(classify(status), StatusClass::Retryable, "{status}");
            assert!(classify(status).is_retryable(), "{status}");
        }
        // Unknown/out-of-range statuses are terminal: never retried blind.
        for status in [0, 99, 100, 199, 600, u16::MAX] {
            assert_eq!(classify(status), StatusClass::Terminal, "{status}");
        }
        assert!(StatusClass::Success.is_success());
        assert!(!StatusClass::Retryable.is_success());
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Payload {
        nome: String,
        #[serde(default)]
        numero: u32,
    }

    #[test]
    fn parse_json_accepts_a_valid_2xx_body() {
        let payload: Payload = parse_json(200, r#"{"nome":"catalogo","numero":7}"#).unwrap();
        assert_eq!(
            payload,
            Payload {
                nome: "catalogo".into(),
                numero: 7
            }
        );
        let payload: Payload = parse_json(201, r#"{"nome":"x"}"#).unwrap();
        assert_eq!(payload.nome, "x");
    }

    #[test]
    fn parse_json_rejects_invalid_json_without_echoing_the_body() {
        let body = format!(r#"{{"token":"{MARKER}""#);
        let error = parse_json::<Payload>(200, &body).unwrap_err();
        assert!(matches!(error, HttpError::Decode(_)), "{error:?}");
        assert_no_marker(&error);
        assert!(!error.is_retryable());
    }

    #[test]
    fn parse_json_rejects_an_empty_success_body_without_echoing() {
        let error = parse_json::<Payload>(204, "").unwrap_err();
        assert!(matches!(error, HttpError::Decode(_)), "{error:?}");
    }

    #[test]
    fn parse_json_maps_error_statuses_without_echoing_the_body() {
        let body = format!(r#"{{"detail":"{MARKER}"}}"#);
        for (status, class, retryable) in [
            (301, StatusClass::Redirect, false),
            (400, StatusClass::Terminal, false),
            (401, StatusClass::Terminal, false),
            (404, StatusClass::Terminal, false),
            (429, StatusClass::Retryable, true),
            (500, StatusClass::Retryable, true),
        ] {
            let error = parse_json::<Payload>(status, &body).unwrap_err();
            assert_eq!(error, HttpError::Status { status, class }, "{status}");
            assert_eq!(error.class(), Some(class), "{status}");
            assert_eq!(error.is_retryable(), retryable, "{status}");
            assert_no_marker(&error);
        }
    }

    #[test]
    fn invalid_proxy_configuration_never_falls_back_to_a_direct_agent() {
        // Adapted from the spotifast http.rs test of the same name.
        let invalid = ProxyConfig::Invalid("porta do proxy inválida".into());
        assert!(matches!(
            invalid.to_ureq(),
            Err(HttpError::Proxy(message)) if message == "porta do proxy inválida"
        ));
        assert!(Http::from_proxy(&invalid).is_err());
        assert!(Http::new(HttpConfig::new(invalid)).is_err());
    }

    #[test]
    fn none_system_http_and_socks5_each_build_an_agent() {
        // Adapted from the spotifast "off/system/socks5 each build a
        // client" test, over ureq instead of reqwest.
        // `None` builds a direct agent …
        let http = Http::from_proxy(&ProxyConfig::None).unwrap();
        assert!(http.agent.config().proxy().is_none());
        // … `System` builds whatever the environment says (or nothing);
        // only its construction is asserted, never the environment's.
        Http::from_proxy(&ProxyConfig::System).unwrap();
        // … and each manual scheme lands on the agent as itself.
        for (proxy, protocol) in [
            (
                ProxyConfig::Http {
                    url: "http://127.0.0.1:3128".into(),
                },
                ureq::ProxyProtocol::Http,
            ),
            (
                ProxyConfig::Socks5 {
                    url: "socks5h://127.0.0.1:1080".into(),
                },
                ureq::ProxyProtocol::Socks5h,
            ),
        ] {
            let http = Http::from_proxy(&proxy).unwrap();
            assert_eq!(
                http.agent.config().proxy().map(|p| p.protocol()),
                Some(protocol),
                "{proxy:?}"
            );
        }
    }

    #[test]
    fn proxy_urls_parse_and_credentials_stay_out_of_debug() {
        let http = ProxyConfig::Http {
            url: format!("http://user:{MARKER}@127.0.0.1:3128"),
        };
        let proxy = http.to_ureq().unwrap().unwrap();
        assert_eq!(proxy.protocol(), ureq::ProxyProtocol::Http);
        assert_eq!(proxy.username(), Some("user"));
        assert_eq!(proxy.password(), Some(MARKER));
        let debugged = format!("{http:?}");
        assert!(
            !debugged.contains(MARKER),
            "Debug vazou a senha: {debugged}"
        );
        assert!(debugged.contains("127.0.0.1:3128"), "{debugged}");

        let socks = ProxyConfig::Socks5 {
            url: format!("socks5://user:{MARKER}@127.0.0.1:1080"),
        };
        let proxy = socks.to_ureq().unwrap().unwrap();
        assert_eq!(proxy.protocol(), ureq::ProxyProtocol::Socks5);
        assert!(!format!("{socks:?}").contains(MARKER));
    }

    #[test]
    fn proxy_scheme_must_match_the_variant_and_errors_never_echo_the_url() {
        for proxy in [
            ProxyConfig::Http {
                url: format!("socks5h://user:{MARKER}@127.0.0.1:1080"),
            },
            ProxyConfig::Socks5 {
                url: format!("http://user:{MARKER}@127.0.0.1:3128"),
            },
            ProxyConfig::Http {
                url: format!("http://user:{MARKER}@"),
            },
            ProxyConfig::Socks5 { url: String::new() },
            ProxyConfig::Http {
                url: "esquema-inexistente://127.0.0.1:3128".into(),
            },
        ] {
            let error = proxy.to_ureq().unwrap_err();
            assert!(matches!(error, HttpError::Proxy(_)), "{proxy:?}: {error:?}");
            assert_no_marker(&error);
            assert!(!error.is_retryable());
        }
    }

    #[test]
    fn redacted_proxy_urls_drop_userinfo() {
        assert_eq!(
            ProxyConfig::redacted("http://user:pass@host:8080/path"),
            "http://host:8080/path"
        );
        assert_eq!(
            ProxyConfig::redacted("socks5h://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(ProxyConfig::redacted("host:8080"), "host:8080");
    }

    #[test]
    fn configured_timeout_lands_on_the_agent() {
        let http =
            Http::new(HttpConfig::new(ProxyConfig::None).with_timeout(Duration::from_secs(7)))
                .unwrap();
        assert_eq!(
            http.agent.config().timeouts().global,
            Some(Duration::from_secs(7))
        );
        let http = Http::default();
        assert_eq!(http.agent.config().timeouts().global, Some(DEFAULT_TIMEOUT));
        assert_eq!(HttpConfig::default().timeout, Duration::from_secs(30));
    }

    #[test]
    fn transport_errors_are_retryable_and_proxy_errors_are_not() {
        let transport = HttpError::Transport("tempo esgotado aguardando a resposta".into());
        assert!(transport.is_retryable());
        assert_eq!(transport.class(), None);
        let proxy = HttpError::Proxy("URL de proxy inválida".into());
        assert!(!proxy.is_retryable());
        assert_eq!(proxy.class(), None);
    }

    #[test]
    fn response_class_delegates_to_classify() {
        let response = Response {
            status: 429,
            body: format!(r#"{{"detail":"{MARKER}"}}"#),
        };
        assert_eq!(response.class(), StatusClass::Retryable);
        assert!(response.class().is_retryable());
    }

    #[test]
    fn ureq_status_errors_map_to_the_typed_status_variant() {
        // With http_status_as_error(false) this does not occur in
        // practice; the mapping keeps the contract complete.
        let error = map_ureq_error(ureq::Error::StatusCode(503));
        assert_eq!(
            error,
            HttpError::Status {
                status: 503,
                class: StatusClass::Retryable
            }
        );
        let error = map_ureq_error(ureq::Error::HostNotFound);
        assert!(matches!(error, HttpError::Transport(_)));
        assert!(error.is_retryable());
    }
}
