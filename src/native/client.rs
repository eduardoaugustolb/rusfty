//! Personal-app Spotify Web API client: read-only, synchronous.
//!
//! Adapted from spotifast `src/api/client.rs` (MIT, (c) 2026 Carmine
//! Paolino — see THIRD_PARTY_LICENSES.md). The original is an async
//! reqwest client with concurrency limits, `Retry-After` cooldowns,
//! quota detection and 401-invalidate-retry; this edition keeps only
//! the read operations the Rusfty needs over the synchronous
//! [`super::http`] layer, on the listener's own personal-app grant
//! ([`Slot::Personal`]). Refresh-near-expiry semantics mirror
//! spotifast's `WebTokens`: renew before expiry (the margin inside
//! [`StoredToken::needs_refresh`]), persist the rotation under the
//! lease generation, treat a rejected grant as signed-out, and fall
//! back to the still-valid token when the token endpoint is merely
//! unreachable.
//!
//! Scope (issue #10, part 2/3 of #4): [`Client::current_user`],
//! [`Client::search_tracks`], [`Client::playlist_tracks`] and
//! [`Client::liked_tracks`] (paginated). Everything else the original
//! does stays out: playback commands and transfers, collection
//! mutations (save/follow/create/upload), the partner/Pathfinder
//! endpoint, images, rate-limit retries/cooldowns and the
//! shared-vs-personal source split — those belong to the gateway of
//! issue #11 or later. Not wired to the UI yet.
//!
//! Transport and token refresh are injected traits so tests run with
//! fakes and no network. Production uses [`super::http::Http`] as the
//! transport and [`super::auth::refresh`] behind [`TokenRefresher`];
//! note `auth::refresh` talks to the token endpoint through its own
//! ureq agent in [`super::auth`], not through the injected transport
//! — the refresher trait is the seam, exactly as the login flow
//! injects its exchange function.
//!
//! Error hygiene: no [`ClientError`] ever contains an access token or
//! a response body. Tokens live only in local variables between the
//! store load and the `Authorization` header; the client itself holds
//! no tokenCopy and derives no `Debug` that could print one.

use std::sync::Arc;

use serde::de::DeserializeOwned;

use super::{
    auth::{self, StoredToken, TokenEndpointError, TokenResponse},
    credentials::{CredentialStore, Slot, StoreError},
    http::{self, Http, HttpError, Response},
    models,
};
use crate::domain::{Track as DomainTrack, Uri, UriKind};

/// Spotify Web API root, as in the spotifast original.
const BASE_URL: &str = "https://api.spotify.com/v1";

/// Liked-tracks page size (the Web API maximum), and the playlist
/// page size used for the first playlist-items request.
const LIKED_PAGE_SIZE: u32 = 50;
const PLAYLIST_PAGE_SIZE: u32 = 100;

/// Default ceiling for [`Client::liked_tracks`] pagination: at most
/// this many pages are fetched, even if `next` keeps coming.
pub const DEFAULT_MAX_PAGES: usize = 20;

/// Minimal percent-encoding for query values and path segments: RFC
/// 3986 unreserved bytes pass through, everything else becomes
/// `%XX` (uppercase hex). Mirrors the small local codec in
/// [`super::auth`] — std-only, no new dependency.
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

/// Build `{base}{path}` plus an encoded query string from ordered
/// key/value pairs. Keys are literals at every call site and values
/// are encoded here, so user input (`q`, ids) can never break out
/// into extra parameters.
fn build_url(path: &str, query: &[(&str, String)]) -> String {
    if query.is_empty() {
        return format!("{BASE_URL}{path}");
    }
    let pairs: Vec<String> = query
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect();
    format!("{BASE_URL}{path}?{}", pairs.join("&"))
}

/// The playlist id inside a bare id or a `spotify:playlist:` URI.
fn playlist_id_of(value: &str) -> &str {
    value.strip_prefix("spotify:playlist:").unwrap_or(value)
}

/// Failures of the Web API client. Messages are fixed PT-BR text: no
/// variant carries an access token, a response body or a request
/// URL, so a `ClientError` is always safe to log or show. Token
/// endpoint details are mapped by variant, never echoed (see
/// [`super::auth::decode_token_response`] for the same rule).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    /// No personal grant is stored, or Spotify rejected its refresh:
    /// only the browser sign-in can mint a new one. Raised before any
    /// HTTP request is issued.
    Unauthenticated,
    /// The transport itself failed (DNS, connection, TLS, timeout,
    /// proxy). See [`HttpError`].
    Http(HttpError),
    /// Spotify answered a non-2xx status (classified by
    /// [`http::classify`] through [`http::parse_json`]). The body is
    /// discarded unread; retry policy belongs to the future gateway.
    Status(u16),
    /// A 2xx body that is not the JSON the endpoint promised. The
    /// message is fixed text; the body is never quoted.
    Decode(String),
    /// The access token could not be renewed (unusable refresh
    /// response, or the token endpoint unreachable past expiry).
    /// Carries a fixed message, never endpoint detail text.
    Refresh(String),
    /// The renewed grant could not be persisted.
    Store(String),
    /// The credential store generation changed between loading the
    /// grant and saving its rotation (sign-out/sign-in churn): the
    /// write was refused so a stale refresh cannot resurrect it.
    StaleGeneration,
}

impl ClientError {
    /// The HTTP status when this is a [`Status`](ClientError::Status)
    /// error, else `None`.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status(status) => Some(*status),
            _ => None,
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthenticated => {
                write!(f, "sem acesso pessoal ao Spotify; faça login antes")
            }
            Self::Http(error) => write!(f, "{error}"),
            Self::Status(status) => write!(f, "o Spotify respondeu HTTP {status}"),
            Self::Decode(message) | Self::Refresh(message) | Self::Store(message) => {
                write!(f, "{message}")
            }
            Self::StaleGeneration => {
                write!(f, "o acesso salvo mudou durante a renovação; tente de novo")
            }
        }
    }
}

impl std::error::Error for ClientError {}

impl From<HttpError> for ClientError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

/// Map a credential-store failure without echoing its message: store
/// errors may carry platform text (paths, keyring details) that this
/// layer never surfaces.
fn map_store_error(error: StoreError) -> ClientError {
    match error {
        StoreError::StaleGeneration { .. } => ClientError::StaleGeneration,
        StoreError::Io(_) => ClientError::Store("falha ao persistir o acesso renovado".into()),
    }
}

/// Injectable synchronous GET transport: one URL plus headers in, one
/// raw [`Response`] out (non-2xx is data, not an error — see
/// [`http::Response`]). The production implementation is
/// [`super::http::Http`]; tests route synthetic responses by URL.
/// Kept non-generic (unlike `Http::get_json`) so it stays
/// object-safe behind `Arc<dyn Transport>`; JSON parsing reuses the
/// pure [`http::parse_json`] core.
pub trait Transport: Send + Sync {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, HttpError>;
}

impl Transport for Http {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, HttpError> {
        Http::get(self, url, headers)
    }
}

/// Injectable token refresh: the seam between the client and
/// [`super::auth::refresh`]. A blanket implementation for closures
/// keeps tests (and the future gateway) free of boilerplate types.
pub trait TokenRefresher: Send + Sync {
    fn refresh(
        &self,
        client_id: &str,
        refresh_token: &str,
    ) -> Result<TokenResponse, TokenEndpointError>;
}

impl<F> TokenRefresher for F
where
    F: Fn(&str, &str) -> Result<TokenResponse, TokenEndpointError> + Send + Sync,
{
    fn refresh(
        &self,
        client_id: &str,
        refresh_token: &str,
    ) -> Result<TokenResponse, TokenEndpointError> {
        self(client_id, refresh_token)
    }
}

/// Production refresher: the real Spotify token endpoint via
/// [`super::auth::refresh`].
struct AuthRefresher;

impl TokenRefresher for AuthRefresher {
    fn refresh(
        &self,
        client_id: &str,
        refresh_token: &str,
    ) -> Result<TokenResponse, TokenEndpointError> {
        auth::refresh(client_id, refresh_token)
    }
}

/// Whether `token` should be renewed at `now` (Unix seconds): the
/// pure decision behind every request, delegating to
/// [`StoredToken::needs_refresh`] so the 90 s margin stays defined
/// in exactly one place ([`super::auth`]). Testable without clocks
/// or network.
pub fn should_refresh(token: &StoredToken, now: u64) -> bool {
    token.needs_refresh(now)
}

/// Map a Web API track to the domain track, or discard it (`None`):
///
/// - `is_local` tracks are never playable remotely;
/// - the URI must parse ([`Uri::parse`]: empty or malformed URIs are
///   dropped) and name a track — an album/episode URI inside a track
///   payload does not belong in the playback queue;
/// - artists map by name, `album` maps its name (a missing album or
///   an empty name becomes `None`), `duration_ms` of 0 becomes
///   `None` (unknown, not zero-length), and `local_path` is always
///   `None` for remote tracks.
///
/// Pure and total: playlist/search/liked listings filter-map through
/// it, so one bad entry never fails a whole page.
pub fn to_domain_track(track: &models::Track) -> Option<DomainTrack> {
    if track.is_local {
        return None;
    }
    let uri = Uri::parse(&track.uri)?;
    if uri.kind() != UriKind::Track {
        return None;
    }
    Some(DomainTrack {
        uri: Some(uri),
        title: track.name.clone(),
        artists: track
            .artists
            .iter()
            .map(|artist| artist.name.clone())
            .collect(),
        album: track
            .album
            .as_ref()
            .map(|album| album.name.clone())
            .filter(|name| !name.is_empty()),
        duration_ms: (track.duration_ms > 0).then_some(u64::from(track.duration_ms)),
        local_path: None,
    })
}

/// Read-only personal Web API client. Holds the credential store and
/// the injected seams; the access token itself is loaded per request
/// (see the module docs), so sign-out and rotations made elsewhere
/// are honored immediately and no secret rests in the client value.
pub struct Client {
    store: Arc<dyn CredentialStore>,
    transport: Arc<dyn Transport>,
    refresher: Arc<dyn TokenRefresher>,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    max_pages: usize,
}

impl Client {
    /// Production client: [`Http::default`] transport (system proxy,
    /// 30 s timeout), real refresh through [`super::auth::refresh`],
    /// system clock, [`DEFAULT_MAX_PAGES`] ceiling for liked tracks.
    pub fn new(store: Arc<dyn CredentialStore>) -> Self {
        Self::with_parts(
            store,
            Arc::new(Http::default()),
            Arc::new(AuthRefresher),
            Arc::new(auth::now_secs),
        )
    }

    /// Production refresh and clock, caller-supplied transport (the
    /// test and gateway entry point).
    pub fn with_transport(store: Arc<dyn CredentialStore>, transport: Arc<dyn Transport>) -> Self {
        Self::with_parts(
            store,
            transport,
            Arc::new(AuthRefresher),
            Arc::new(auth::now_secs),
        )
    }

    /// Fully injected client: transport, refresher and clock are
    /// seams for tests; the pagination ceiling defaults to
    /// [`DEFAULT_MAX_PAGES`] (see [`Client::with_max_pages`]).
    pub fn with_parts(
        store: Arc<dyn CredentialStore>,
        transport: Arc<dyn Transport>,
        refresher: Arc<dyn TokenRefresher>,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            store,
            transport,
            refresher,
            clock,
            max_pages: DEFAULT_MAX_PAGES,
        }
    }

    /// Cap liked/playlist pagination at `max_pages` fetched pages
    /// (at least 1), however long Spotify's `next` chain runs.
    #[must_use]
    pub fn with_max_pages(mut self, max_pages: usize) -> Self {
        self.max_pages = max_pages.max(1);
        self
    }

    /// `Authorization` header value for one request: load the
    /// personal grant, renew it first when [`should_refresh`] says
    /// so (persisting the rotation under the lease generation), and
    /// format the bearer header. The token exists only inside this
    /// call and the header value it returns.
    fn authorization_header(&self) -> Result<String, ClientError> {
        let lease = self
            .store
            .load(Slot::Personal)
            .ok_or(ClientError::Unauthenticated)?;
        let mut token = lease.token;
        let now = (self.clock)();
        if should_refresh(&token, now) {
            match self
                .refresher
                .refresh(&token.client_id, &token.refresh_token)
            {
                Ok(response) => {
                    let updated = StoredToken::from_response(
                        &token.client_id,
                        response,
                        Some(&token.refresh_token),
                        now,
                    )
                    .map_err(|_| {
                        ClientError::Refresh(
                            "a renovação do acesso não retornou um token utilizável".into(),
                        )
                    })?;
                    self.store
                        .save(Slot::Personal, updated.clone(), lease.generation)
                        .map_err(map_store_error)?;
                    token = updated;
                }
                // The grant is dead; only a new browser sign-in helps.
                Err(TokenEndpointError::Rejected { .. }) => {
                    return Err(ClientError::Unauthenticated);
                }
                Err(TokenEndpointError::Unreachable(_)) => {
                    if token.expired(now) {
                        return Err(ClientError::Refresh(
                            "não foi possível renovar o acesso expirado".into(),
                        ));
                    }
                    // Still valid, only near expiry: use it as-is,
                    // like spotifast's WebTokens fallback.
                }
            }
        }
        Ok(format!("Bearer {}", token.access_token))
    }

    /// GET `url` with the bearer header and parse the JSON body.
    /// Non-2xx surfaces as [`ClientError::Status`] via
    /// [`http::parse_json`]'s classification; an unparseable 2xx
    /// body as [`ClientError::Decode`] — neither echoes the body.
    fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, ClientError> {
        let authorization = self.authorization_header()?;
        let response = self
            .transport
            .get(url, &[("Authorization", &authorization)])
            .map_err(ClientError::Http)?;
        match http::parse_json(response.status, &response.body) {
            Ok(value) => Ok(value),
            Err(HttpError::Status { status, .. }) => Err(ClientError::Status(status)),
            Err(HttpError::Decode(message)) => Err(ClientError::Decode(message)),
            Err(error) => Err(ClientError::Http(error)),
        }
    }

    /// Fetch up to `max_pages` pages starting at `first_url`,
    /// following each page's absolute `next` URL verbatim (over the
    /// TLS transport, as the spotifast original follows them) until
    /// `next` is absent or the ceiling is reached.
    fn fetch_pages<T: DeserializeOwned>(
        &self,
        first_url: &str,
    ) -> Result<Vec<models::Page<T>>, ClientError> {
        let mut pages = Vec::new();
        let mut url = Some(first_url.to_string());
        while let Some(current) = url {
            if pages.len() >= self.max_pages {
                break;
            }
            let page: models::Page<T> = self.get_json(&current)?;
            url = page.next.clone();
            pages.push(page);
        }
        Ok(pages)
    }

    /// The signed-in user (`GET /me`).
    pub fn current_user(&self) -> Result<models::User, ClientError> {
        self.get_json(&build_url("/me", &[]))
    }

    /// One page of track search (`GET /search?type=track`), mapped
    /// to domain tracks (unplayable entries discarded — see
    /// [`to_domain_track`]). `limit` is clamped to the Web API range
    /// 1..=50; `offset` passes through.
    pub fn search_tracks(
        &self,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<DomainTrack>, ClientError> {
        let url = build_url(
            "/search",
            &[
                ("q", query.to_string()),
                ("type", "track".to_string()),
                ("limit", limit.clamp(1, 50).to_string()),
                ("offset", offset.to_string()),
            ],
        );
        let results: models::SearchResults = self.get_json(&url)?;
        Ok(results
            .tracks
            .map(|page| page.items.iter().filter_map(to_domain_track).collect())
            .unwrap_or_default())
    }

    /// Every playable track of a playlist (`GET
    /// /playlists/{id}/items`, following `next` up to the page
    /// ceiling), accepting both the classic `track` entry shape and
    /// the 2026 `item` shape through the vendored
    /// [`models::PlaylistItem`]. Episodes and null entries are
    /// skipped. `playlist_id` may be a bare id or a
    /// `spotify:playlist:` URI.
    pub fn playlist_tracks(&self, playlist_id: &str) -> Result<Vec<DomainTrack>, ClientError> {
        let path = format!(
            "/playlists/{}/items",
            percent_encode(playlist_id_of(playlist_id))
        );
        let url = build_url(
            &path,
            &[
                ("limit", PLAYLIST_PAGE_SIZE.to_string()),
                ("offset", "0".to_string()),
                // Episodes come back too and are filtered out by the
                // mapping; asking only for tracks would make the
                // mixed-shape handling untestable against the API.
                ("additional_types", "track,episode".to_string()),
            ],
        );
        let pages = self.fetch_pages::<models::PlaylistItem>(&url)?;
        let mut tracks = Vec::new();
        for page in &pages {
            for item in &page.items {
                if let Some(models::PlayableItem::Track(track)) = item.playable()
                    && let Some(track) = to_domain_track(track)
                {
                    tracks.push(track);
                }
            }
        }
        Ok(tracks)
    }

    /// The user's liked tracks (`GET /me/tracks`), paginated by
    /// following `Page.next` until it is absent or [`Client::with_max_pages`]
    /// ceiling is reached (default [`DEFAULT_MAX_PAGES`] pages of
    /// [`LIKED_PAGE_SIZE`]).
    pub fn liked_tracks(&self) -> Result<Vec<DomainTrack>, ClientError> {
        let url = build_url(
            "/me/tracks",
            &[
                ("limit", LIKED_PAGE_SIZE.to_string()),
                ("offset", "0".to_string()),
            ],
        );
        let pages = self.fetch_pages::<models::SavedTrack>(&url)?;
        Ok(pages
            .iter()
            .flat_map(|page| page.items.iter())
            .filter_map(|saved| to_domain_track(&saved.track))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::credentials::MemoryStore;
    use std::{collections::VecDeque, sync::Mutex};

    /// Fixed "now" for every clock-sensitive test.
    const NOW: u64 = 1_700_000_000;
    /// Synthetic secret-looking marker: errors/Debug must never contain it.
    const MARKER: &str = "SEGREDO-SINTETICO-NAO-VAZAR";

    fn assert_no_marker(error: &ClientError) {
        let shown = error.to_string();
        let debugged = format!("{error:?}");
        assert!(!shown.contains(MARKER), "Display vazou segredo: {shown}");
        assert!(
            !debugged.contains(MARKER),
            "Debug vazou segredo: {debugged}"
        );
    }

    fn synthetic_token(expires_at: u64) -> StoredToken {
        StoredToken {
            client_id: "cliente-sintetico".into(),
            access_token: "access-sintetico".into(),
            refresh_token: "refresh-sintetico".into(),
            expires_at,
            scope: "user-library-read user-read-private".into(),
        }
    }

    fn store_with(token: StoredToken) -> Arc<MemoryStore> {
        let store = MemoryStore::new();
        store
            .save(Slot::Personal, token, store.generation())
            .unwrap();
        Arc::new(store)
    }

    fn dyn_store(token: StoredToken) -> Arc<dyn CredentialStore> {
        store_with(token)
    }

    fn fixed_clock() -> Arc<dyn Fn() -> u64 + Send + Sync> {
        Arc::new(|| NOW)
    }

    struct FakeRoute {
        needle: String,
        responses: VecDeque<Response>,
    }

    struct FakeCall {
        url: String,
        headers: Vec<(String, String)>,
    }

    /// URL-routed fake transport: a route matches when the request
    /// path (query stripped) ends with its needle, and each match
    /// pops the next queued response — enough for multi-page routes.
    struct FakeTransport {
        routes: Mutex<Vec<FakeRoute>>,
        calls: Mutex<Vec<FakeCall>>,
    }

    impl FakeTransport {
        fn new(routes: Vec<(&str, Vec<Response>)>) -> Self {
            Self {
                routes: Mutex::new(
                    routes
                        .into_iter()
                        .map(|(needle, responses)| FakeRoute {
                            needle: needle.to_string(),
                            responses: responses.into_iter().collect(),
                        })
                        .collect(),
                ),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn urls(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|call| call.url.clone())
                .collect()
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn authorization(&self, index: usize) -> Option<String> {
            self.calls.lock().unwrap()[index]
                .headers
                .iter()
                .find(|(name, _)| name == "Authorization")
                .map(|(_, value)| value.clone())
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, HttpError> {
            self.calls.lock().unwrap().push(FakeCall {
                url: url.to_string(),
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
            });
            let path = url.split('?').next().unwrap_or(url);
            let mut routes = self.routes.lock().unwrap();
            for route in routes.iter_mut() {
                if path.ends_with(route.needle.as_str()) {
                    return route
                        .responses
                        .pop_front()
                        .ok_or_else(|| HttpError::Transport("resposta falsa esgotada".into()));
                }
            }
            Err(HttpError::Transport("rota falsa não registrada".into()))
        }
    }

    fn ok_json(body: &str) -> Response {
        Response {
            status: 200,
            body: body.to_string(),
        }
    }

    fn status_response(status: u16, body: &str) -> Response {
        Response {
            status,
            body: body.to_string(),
        }
    }

    #[test]
    fn should_refresh_respects_the_auth_margin() {
        let token = synthetic_token(2_000);
        // 90 s margin: refresh from 1910 on (1910 + 90 >= 2000).
        assert!(!should_refresh(&token, 1_909));
        assert!(should_refresh(&token, 1_910));
        assert!(should_refresh(&token, 2_000));
        assert!(should_refresh(&token, 5_000));
        let far_future = synthetic_token(u64::MAX - 1_000);
        assert!(!should_refresh(&far_future, NOW));
    }

    #[test]
    fn percent_encode_leaves_unreserved_and_escapes_the_rest() {
        assert_eq!(percent_encode("AZaz09-_.~"), "AZaz09-_.~");
        assert_eq!(percent_encode("a b&c=d/e?f"), "a%20b%26c%3Dd%2Fe%3Ff");
        assert_eq!(percent_encode("track,episode"), "track%2Cepisode");
        // Non-ASCII goes out per UTF-8 byte: ç = 0xC3 0xA7.
        assert_eq!(percent_encode("ç"), "%C3%A7");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn to_domain_track_maps_fields_and_discards_unplayable() {
        let track: models::Track = serde_json::from_str(
            r#"{"id":"t1","name":"Faixa Um","uri":"spotify:track:t1","duration_ms":123000,"artists":[{"name":"Artista A"},{"name":"Artista B"}],"album":{"name":"Álbum X"}}"#,
        )
        .unwrap();
        let mapped = to_domain_track(&track).unwrap();
        assert_eq!(mapped.uri.as_ref().unwrap().as_str(), "spotify:track:t1");
        assert_eq!(mapped.title, "Faixa Um");
        assert_eq!(mapped.artists, vec!["Artista A", "Artista B"]);
        assert_eq!(mapped.album.as_deref(), Some("Álbum X"));
        assert_eq!(mapped.duration_ms, Some(123_000));
        assert_eq!(mapped.local_path, None);

        // duration 0 means unknown; a missing/blank album means none.
        let bare: models::Track = serde_json::from_str(
            r#"{"name":"Bare","uri":"spotify:track:t2","duration_ms":0,"album":{"name":""}}"#,
        )
        .unwrap();
        let mapped = to_domain_track(&bare).unwrap();
        assert_eq!(mapped.duration_ms, None);
        assert_eq!(mapped.album, None);
        assert!(mapped.artists.is_empty());

        // Discarded: local file, empty URI, non-track URI kind.
        for json in [
            r#"{"name":"L","uri":"spotify:track:t3","is_local":true}"#,
            r#"{"name":"E","uri":""}"#,
            r#"{"name":"A","uri":"spotify:album:t4"}"#,
            r#"{"name":"W","uri":"https://open.spotify.com/track/t5"}"#,
        ] {
            let track: models::Track = serde_json::from_str(json).unwrap();
            assert_eq!(to_domain_track(&track), None, "{json}");
        }
    }

    #[test]
    fn current_user_reads_me_with_the_bearer_header() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(
                r#"{"id":"user-sintetico","display_name":"Completa Sintética","product":"premium"}"#,
            )],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone());
        let user = client.current_user().unwrap();
        assert_eq!(user.id, "user-sintetico");
        assert_eq!(user.display_name.as_deref(), Some("Completa Sintética"));
        assert_eq!(transport.urls(), ["https://api.spotify.com/v1/me"]);
        assert_eq!(
            transport.authorization(0).as_deref(),
            Some("Bearer access-sintetico")
        );
    }

    #[test]
    fn search_maps_tracks_and_builds_an_escaped_query() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/search",
            vec![ok_json(
                r#"{"tracks":{"items":[
                    {"id":"t1","name":"Faixa Um","uri":"spotify:track:t1","duration_ms":123000,"artists":[{"name":"Artista A"}],"album":{"name":"Álbum X"}},
                    {"id":"t2","name":"Local","uri":"spotify:local:t2","duration_ms":1000,"is_local":true},
                    {"id":"t3","name":"Sem Uri","uri":"","duration_ms":1000}
                ],"total":3,"limit":5,"offset":10,"next":null}}"#,
            )],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone());
        let tracks = client.search_tracks("a b&c=d", 5, 10).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Faixa Um");
        assert_eq!(
            transport.urls(),
            ["https://api.spotify.com/v1/search?q=a%20b%26c%3Dd&type=track&limit=5&offset=10"]
        );
    }

    #[test]
    fn search_limit_is_clamped_to_the_api_range() {
        let empty = r#"{"tracks":{"items":[],"total":0,"limit":1,"offset":0,"next":null}}"#;
        let transport = Arc::new(FakeTransport::new(vec![(
            "/search",
            vec![ok_json(empty), ok_json(empty)],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone());
        client.search_tracks("x", 500, 0).unwrap();
        client.search_tracks("x", 0, 0).unwrap();
        let urls = transport.urls();
        assert!(urls[0].contains("limit=50"), "{}", urls[0]);
        assert!(urls[1].contains("limit=1"), "{}", urls[1]);
    }

    #[test]
    fn playlist_accepts_the_classic_track_shape() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/items",
            vec![ok_json(
                r#"{"items":[{"added_at":"2024-01-01T00:00:00Z","track":{"type":"track","id":"t1","name":"Clássica","uri":"spotify:track:t1","duration_ms":1000,"artists":[{"name":"Artista"}]}}],"total":1,"limit":100,"offset":0,"next":null}"#,
            )],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone());
        let tracks = client.playlist_tracks("playlist-1").unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Clássica");
        let url = &transport.urls()[0];
        assert!(
            url.starts_with("https://api.spotify.com/v1/playlists/playlist-1/items?"),
            "{url}"
        );
        assert!(url.contains("additional_types=track%2Cepisode"), "{url}");
    }

    #[test]
    fn playlist_accepts_the_new_item_shape_and_skips_episodes() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/items",
            vec![ok_json(
                r#"{"items":[
                    {"item":{"type":"track","id":"t2","name":"Nova","uri":"spotify:track:t2","duration_ms":2000,"artists":[{"name":"Artista"}]}},
                    {"item":{"type":"episode","id":"e1","name":"Episódio","uri":"spotify:episode:e1","duration_ms":3000}},
                    null
                ],"total":3,"limit":100,"offset":0,"next":null}"#,
            )],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone());
        // A full playlist URI is accepted as well as a bare id.
        let tracks = client.playlist_tracks("spotify:playlist:p2").unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Nova");
        assert!(transport.urls()[0].contains("/playlists/p2/items?"));
    }

    fn liked_page(title: &str, id: &str, next: Option<&str>) -> Response {
        let next_json = next.map_or("null".to_string(), |url| format!(r#""{url}""#));
        ok_json(&format!(
            r#"{{"items":[{{"added_at":"2024-01-01T00:00:00Z","track":{{"id":"{id}","name":"{title}","uri":"spotify:track:{id}","duration_ms":1000,"artists":[{{"name":"Artista"}}]}}}}],"total":2,"limit":50,"offset":0,"next":{next_json}}}"#
        ))
    }

    #[test]
    fn liked_tracks_follows_next_until_it_is_absent() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me/tracks",
            vec![
                liked_page(
                    "Um",
                    "t1",
                    Some("https://api.spotify.com/v1/me/tracks?limit=50&offset=50"),
                ),
                liked_page("Dois", "t2", None),
            ],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone());
        let tracks = client.liked_tracks().unwrap();
        assert_eq!(
            tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            ["Um", "Dois"]
        );
        assert_eq!(transport.call_count(), 2);
        // The second request goes to the absolute `next` URL verbatim.
        assert_eq!(
            transport.urls()[1],
            "https://api.spotify.com/v1/me/tracks?limit=50&offset=50"
        );
    }

    #[test]
    fn liked_tracks_respects_the_page_ceiling() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me/tracks",
            vec![
                liked_page(
                    "Um",
                    "t1",
                    Some("https://api.spotify.com/v1/me/tracks?offset=x"),
                ),
                liked_page(
                    "Dois",
                    "t2",
                    Some("https://api.spotify.com/v1/me/tracks?offset=y"),
                ),
                liked_page(
                    "Três",
                    "t3",
                    Some("https://api.spotify.com/v1/me/tracks?offset=z"),
                ),
            ],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone())
                .with_max_pages(2);
        let tracks = client.liked_tracks().unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(transport.call_count(), 2);

        // A ceiling of 0 clamps to a single page.
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me/tracks",
            vec![
                liked_page(
                    "Um",
                    "t1",
                    Some("https://api.spotify.com/v1/me/tracks?offset=x"),
                ),
                liked_page("Dois", "t2", None),
            ],
        )]));
        let client =
            Client::with_transport(dyn_store(synthetic_token(9_999_999_999)), transport.clone())
                .with_max_pages(0);
        assert_eq!(client.liked_tracks().unwrap().len(), 1);
        assert_eq!(transport.call_count(), 1);
    }

    #[test]
    fn missing_grant_is_unauthenticated_without_any_call() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(r#"{"id":"user-sintetico"}"#)],
        )]));
        let client = Client::with_transport(Arc::new(MemoryStore::new()), transport.clone());
        for error in [
            client.current_user().unwrap_err(),
            client.search_tracks("x", 5, 0).unwrap_err(),
            client.liked_tracks().unwrap_err(),
        ] {
            assert_eq!(error, ClientError::Unauthenticated);
            assert_no_marker(&error);
        }
        assert_eq!(transport.call_count(), 0);
    }

    fn refreshed_response() -> TokenResponse {
        TokenResponse {
            access_token: "access-novo-sintetico".into(),
            refresh_token: Some("refresh-novo-sintetico".into()),
            expires_in: Some(3600),
            scope: Some("user-library-read".into()),
        }
    }

    #[test]
    fn near_expiry_refreshes_with_the_fake_and_persists_the_rotation() {
        // Expires 10 s after NOW: inside the 90 s margin, so the
        // client must renew before the first request.
        let store = store_with(synthetic_token(NOW + 10));
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(r#"{"id":"user-sintetico"}"#)],
        )]));
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_by_refresher = Arc::clone(&seen);
        let refresher: Arc<dyn TokenRefresher> = Arc::new(move |client_id: &str, refresh: &str| {
            seen_by_refresher
                .lock()
                .unwrap()
                .push((client_id.to_string(), refresh.to_string()));
            Ok(refreshed_response())
        });
        let dyn_store: Arc<dyn CredentialStore> = store.clone();
        let client = Client::with_parts(dyn_store, transport.clone(), refresher, fixed_clock());
        client.current_user().unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            [("cliente-sintetico".into(), "refresh-sintetico".into())]
        );
        assert_eq!(
            transport.authorization(0).as_deref(),
            Some("Bearer access-novo-sintetico")
        );
        let lease = store.load(Slot::Personal).unwrap();
        assert_eq!(lease.token.access_token, "access-novo-sintetico");
        assert_eq!(lease.token.refresh_token, "refresh-novo-sintetico");
        assert_eq!(lease.token.expires_at, NOW + 3600);
    }

    #[test]
    fn rejected_refresh_is_unauthenticated_and_leaks_nothing() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(r#"{"id":"user-sintetico"}"#)],
        )]));
        let refresher: Arc<dyn TokenRefresher> = Arc::new(|_: &str, _: &str| {
            Err(TokenEndpointError::Rejected {
                status: 400,
                detail: MARKER.into(),
            })
        });
        let client = Client::with_parts(
            dyn_store(synthetic_token(NOW - 10)),
            transport.clone(),
            refresher,
            fixed_clock(),
        );
        let error = client.current_user().unwrap_err();
        assert_eq!(error, ClientError::Unauthenticated);
        assert_no_marker(&error);
        assert_eq!(transport.call_count(), 0);
    }

    #[test]
    fn unreachable_refresh_past_expiry_is_a_refresh_error() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(r#"{"id":"user-sintetico"}"#)],
        )]));
        let refresher: Arc<dyn TokenRefresher> =
            Arc::new(|_: &str, _: &str| Err(TokenEndpointError::Unreachable(MARKER.into())));
        let client = Client::with_parts(
            dyn_store(synthetic_token(NOW - 10)),
            transport.clone(),
            refresher,
            fixed_clock(),
        );
        let error = client.current_user().unwrap_err();
        assert!(matches!(error, ClientError::Refresh(_)), "{error:?}");
        assert_no_marker(&error);
        assert_eq!(transport.call_count(), 0);
    }

    #[test]
    fn unreachable_refresh_while_still_valid_falls_back_to_the_token() {
        // Expires in 30 s: inside the margin (refresh attempted) but
        // not expired, so an unreachable token endpoint does not
        // block the request — the spotifast fallback.
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(r#"{"id":"user-sintetico"}"#)],
        )]));
        let refresher: Arc<dyn TokenRefresher> =
            Arc::new(|_: &str, _: &str| Err(TokenEndpointError::Unreachable(MARKER.into())));
        let client = Client::with_parts(
            dyn_store(synthetic_token(NOW + 30)),
            transport.clone(),
            refresher,
            fixed_clock(),
        );
        client.current_user().unwrap();
        assert_eq!(
            transport.authorization(0).as_deref(),
            Some("Bearer access-sintetico")
        );
    }

    #[test]
    fn stale_generation_when_saving_the_rotation_is_typed() {
        let store = store_with(synthetic_token(NOW + 10));
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(r#"{"id":"user-sintetico"}"#)],
        )]));
        // The refresher simulates sign-out churn racing the refresh:
        // deleting bumps the generation, so the save must be refused.
        let churned = Arc::clone(&store);
        let refresher: Arc<dyn TokenRefresher> = Arc::new(move |_: &str, _: &str| {
            churned.delete(Slot::Personal);
            Ok(refreshed_response())
        });
        let dyn_store: Arc<dyn CredentialStore> = store.clone();
        let client = Client::with_parts(dyn_store, transport.clone(), refresher, fixed_clock());
        let error = client.current_user().unwrap_err();
        assert_eq!(error, ClientError::StaleGeneration);
        assert_no_marker(&error);
        assert_eq!(transport.call_count(), 0);
    }

    #[test]
    fn non_2xx_maps_to_status_without_leaking_body_or_token() {
        // The stored access token itself is the marker, and the
        // error body carries it too: neither may surface.
        let mut token = synthetic_token(9_999_999_999);
        token.access_token = MARKER.into();
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![
                status_response(401, &format!(r#"{{"error":{{"message":"{MARKER}"}}}}"#)),
                status_response(503, &format!(r#"{{"error":{{"message":"{MARKER}"}}}}"#)),
            ],
        )]));
        let client = Client::with_transport(dyn_store(token), transport);
        for status in [401, 503] {
            let error = client.current_user().unwrap_err();
            assert_eq!(error, ClientError::Status(status));
            assert_eq!(error.status(), Some(status));
            assert_no_marker(&error);
        }
    }

    #[test]
    fn unparseable_success_body_is_decode_without_leaking() {
        let mut token = synthetic_token(9_999_999_999);
        token.access_token = MARKER.into();
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(&format!("não-json {MARKER}"))],
        )]));
        let client = Client::with_transport(dyn_store(token), transport);
        let error = client.current_user().unwrap_err();
        assert!(matches!(error, ClientError::Decode(_)), "{error:?}");
        assert_no_marker(&error);
    }

    #[test]
    fn error_display_is_pt_br_and_status_helper_only_reads_status() {
        assert!(
            ClientError::Unauthenticated
                .to_string()
                .contains("sem acesso pessoal")
        );
        assert_eq!(
            ClientError::Status(429).to_string(),
            "o Spotify respondeu HTTP 429"
        );
        assert_eq!(ClientError::Status(429).status(), Some(429));
        assert_eq!(ClientError::Unauthenticated.status(), None);
        assert_eq!(ClientError::StaleGeneration.status(), None);
    }
}
