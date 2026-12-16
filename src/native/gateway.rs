//! Synchronous operation gateway over the personal read-only client.
//!
//! Adapted in concept from spotifast `src/api/gateway.rs` (MIT,
//! (c) 2026 Carmine Paolino — see THIRD_PARTY_LICENSES.md). The
//! original is an async dual-session router (shared + personal
//! `ApiSource`s) built on tokio watch channels, a verification flow
//! (`install`/`begin_verification`/`verification_client`) and a
//! `NetActivity` signal threaded through the client. This edition
//! keeps only what has an honest synchronous counterpart over the
//! Rusfty [`Client`](super::client::Client) of issue #10:
//!
//! - [`SessionState`] derived from the credential store alone: no
//!   `Slot::Personal` grant means [`SessionState::Absent`]; a stored
//!   grant means [`SessionState::Ready`] carrying the grant's
//!   `client_id`. Presence is not verification — the Spotify account
//!   id is only known after a successful
//!   [`Client::current_user`](super::client::Client::current_user),
//!   so this type deliberately does not claim one (the original's
//!   `AccountId` came from its verification flow, not ported here).
//! - [`Operation`] classification ([`classify`]): every read the
//!   client exposes is cacheable with a suggested per-operation TTL;
//!   [`OperationClass::Volatile`] is reserved for future mutating
//!   operations, of which the read-only client has none.
//! - [`ApiGateway`]: a thin, synchronous cache/coalescing layer over
//!   [`Client`](super::client::Client) — no HTTP of its own. A
//!   cacheable success is served from cache within its TTL, errors
//!   are never cached, and [`clear`](ApiGateway::clear) /
//!   [`clear_all`](ApiGateway::clear_all) empty the cache (the
//!   sign-out path). Because calls are synchronous and sequential,
//!   duplicate calls inside the TTL coalesce onto the same cached
//!   result; concurrent single-flight (many threads sharing one
//!   in-flight request) has no consumer yet and is not claimed.
//! - [`should_retry`]: the original client's post-401-once and
//!   bounded retryable-status policy as a *pure* decision over
//!   [`ClientError`](super::client::ClientError) +
//!   [`http::classify`](super::http::classify). The gateway runs no
//!   retry loop and no cooldown: honoring `Retry-After` needs a
//!   sleep/cooldown the client does not surface (its `Status` error
//!   carries only the code), and an effective post-401 retry needs
//!   a force-refresh seam the client does not have yet (it refreshes
//!   near expiry, per request — see `client.rs`). Errors are never
//!   cached, so a future consuming thread can retry through the
//!   gateway after its own backoff and always re-read fresh state.
//!
//! Cut on purpose, with no honest equivalent here: the shared/
//! personal source split and routing `plan`, the verification flow
//! and its `Authorizing` state, `home_context_token` /
//! prerelease-client reuse, playlist-access observation
//! (`PlaylistAccess` classification needs a playlist-metadata read
//! the client does not expose), `NetActivity`, and the async
//! sign-out generation machinery (`client_for` waiting). Not wired
//! to the UI yet (issue #11, part 3/3 of #4).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use super::{
    auth,
    client::{Client, ClientError},
    credentials::{CredentialStore, Slot},
    http, models,
};
use crate::domain::Track as DomainTrack;

/// Suggested TTL for [`Operation::CurrentUser`]: identity/profile
/// data changes rarely, so a cached `/me` stays useful for minutes.
pub const DEFAULT_TTL_CURRENT_USER: Duration = Duration::from_secs(300);
/// Suggested TTL for [`Operation::SearchTracks`]: short enough not
/// to hide catalog changes, long enough to coalesce repeat queries
/// (e.g. typing back and forth over the same terms).
pub const DEFAULT_TTL_SEARCH_TRACKS: Duration = Duration::from_secs(60);
/// Suggested TTL for [`Operation::PlaylistTracks`]: playlists are
/// mutable (including collaboratively), so the window stays short.
pub const DEFAULT_TTL_PLAYLIST_TRACKS: Duration = Duration::from_secs(60);
/// Suggested TTL for [`Operation::LikedTracks`]: the liked set
/// changes only when the listener likes/unlikes, but reads stay on
/// the same short window as playlists.
pub const DEFAULT_TTL_LIKED_TRACKS: Duration = Duration::from_secs(60);

/// Total attempts (first try plus retries) behind
/// [`should_retry`]'s bound for retryable failures.
pub const MAX_ATTEMPTS: u32 = 3;

/// A playlist id, bare (no `spotify:playlist:` prefix). The gateway
/// normalizes URIs to bare ids when building an [`Operation`], so an
/// id and its URI form share one cache entry; the client also
/// accepts both, so normalization is dedup-only.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PlaylistId(String);

impl PlaylistId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the personal session can serve operations right now.
///
/// Derived from the credential store by
/// [`SessionState::from_store`]: a stored `Slot::Personal` grant is
/// [`Ready`](SessionState::Ready) — presence only, *not* a verified
/// account (no network call is involved and none is claimed). The
/// original's intermediate `Authorizing` state belonged to its
/// verification flow and has no counterpart here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// No personal grant is stored: no operation is served.
    Absent,
    /// A personal grant is stored; `client_id` is the app id the
    /// grant was minted for, not the Spotify account id.
    Ready { client_id: String },
}

impl SessionState {
    /// Derive the state from `store` without any network call: the
    /// personal grant's presence, plus its `client_id` when present.
    /// The token itself is dropped unread beyond that field.
    pub fn from_store(store: &dyn CredentialStore) -> Self {
        match store.load(Slot::Personal) {
            Some(lease) => Self::Ready {
                client_id: lease.token.client_id,
            },
            None => Self::Absent,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn client_id(&self) -> Option<&str> {
        match self {
            Self::Ready { client_id } => Some(client_id),
            Self::Absent => None,
        }
    }
}

/// One read operation the [`Client`] exposes, as a cache key:
/// equality is over exactly the parameters that change the answer
/// (search limit is normalized to the client's 1..=50 clamp when
/// the operation is built — see
/// [`ApiGateway::search_tracks`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Operation {
    CurrentUser,
    SearchTracks {
        query: String,
        limit: u32,
        offset: u32,
    },
    PlaylistTracks {
        playlist_id: PlaylistId,
    },
    LikedTracks,
}

/// Cacheability class of an [`Operation`], from [`classify`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationClass {
    /// The result may be served from cache for `ttl` (the suggested
    /// default; a gateway [`CachePolicy`] may override it). A zero
    /// TTL effectively disables caching for that operation.
    Cacheable { ttl: Duration },
    /// Never cache: every call goes to the client. Reserved for
    /// future mutating operations — the read-only client exposes
    /// none today, so no current operation classifies volatile.
    Volatile,
}

impl OperationClass {
    pub fn is_cacheable(self) -> bool {
        matches!(self, Self::Cacheable { .. })
    }

    /// The suggested TTL when cacheable, `None` when volatile.
    pub fn ttl(self) -> Option<Duration> {
        match self {
            Self::Cacheable { ttl } => Some(ttl),
            Self::Volatile => None,
        }
    }
}

/// Per-operation cache TTLs for an [`ApiGateway`]. Defaults are the
/// `DEFAULT_TTL_*` constants documented at the top of this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachePolicy {
    pub current_user: Duration,
    pub search_tracks: Duration,
    pub playlist_tracks: Duration,
    pub liked_tracks: Duration,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            current_user: DEFAULT_TTL_CURRENT_USER,
            search_tracks: DEFAULT_TTL_SEARCH_TRACKS,
            playlist_tracks: DEFAULT_TTL_PLAYLIST_TRACKS,
            liked_tracks: DEFAULT_TTL_LIKED_TRACKS,
        }
    }
}

impl CachePolicy {
    /// The TTL this policy grants `operation`, or `None` for a
    /// volatile operation (never cached, whatever the policy).
    pub fn ttl_for(&self, operation: &Operation) -> Option<Duration> {
        match operation {
            Operation::CurrentUser => Some(self.current_user),
            Operation::SearchTracks { .. } => Some(self.search_tracks),
            Operation::PlaylistTracks { .. } => Some(self.playlist_tracks),
            Operation::LikedTracks => Some(self.liked_tracks),
        }
    }
}

/// Classify an operation against the default [`CachePolicy`]:
/// every read the client exposes today is cacheable with its
/// suggested TTL. Pure and total.
pub fn classify(operation: &Operation) -> OperationClass {
    CachePolicy::default()
        .ttl_for(operation)
        .map_or(OperationClass::Volatile, |ttl| OperationClass::Cacheable {
            ttl,
        })
}

/// Whether the session in `state` should serve `operation`:
/// without a ready session nothing is served; with one, every read
/// operation is served (there is no second source to route to —
/// the original's shared/personal split is not ported).
pub fn session_serves(state: &SessionState, _operation: &Operation) -> bool {
    // Cacheability is orthogonal: a volatile operation would still
    // be served by a ready session, just never cached.
    state.is_ready()
}

/// Pure retry decision ported from the spotifast client's policy,
/// over [`ClientError`] + [`http::classify`]:
///
/// - `401` (terminal per [`http::classify`], special-cased):
///   retryable exactly once — on the first attempt only. In the
///   original this paired with invalidating the rejected token so
///   the retry forced a refresh; our client has no force-refresh
///   seam yet, so this decision alone does not make a 401 retry
///   succeed (see the module docs).
/// - Retryable statuses (`408`/`429`/`5xx` per
///   [`http::classify`]) and transport failures: retryable while
///   `attempt < MAX_ATTEMPTS`.
/// - Everything else (other statuses, unauthenticated, decode,
///   refresh/store failures): never.
///
/// `attempt` is the 1-based number of the attempt that just failed
/// (1 = first try). The gateway itself runs no retry loop — this is
/// the decision a future consuming thread applies between calls,
/// with its own backoff/cooldown.
pub fn should_retry(error: &ClientError, attempt: u32) -> bool {
    match error {
        ClientError::Status(401) => attempt == 1,
        ClientError::Status(status) => {
            attempt < MAX_ATTEMPTS && http::classify(*status).is_retryable()
        }
        ClientError::Http(http_error) => attempt < MAX_ATTEMPTS && http_error.is_retryable(),
        _ => false,
    }
}

/// A cached success plus its (fake-clock) expiry in Unix seconds.
/// Only successes are ever inserted — see the module docs.
#[derive(Clone)]
enum CacheEntry {
    User {
        value: models::User,
        expires_at: u64,
    },
    Tracks {
        value: Vec<DomainTrack>,
        expires_at: u64,
    },
}

/// Thin synchronous gateway over [`Client`]: mirrors the client's
/// four reads, serving cacheable successes from a short-TTL cache
/// keyed by [`Operation`]. Holds no token and issues no HTTP of its
/// own — the client loads the personal grant per request and
/// refreshes near expiry, unchanged through the gateway.
pub struct ApiGateway {
    client: Client,
    store: Arc<dyn CredentialStore>,
    cache: Mutex<HashMap<Operation, CacheEntry>>,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    policy: CachePolicy,
}

impl ApiGateway {
    /// Production gateway: system clock, default [`CachePolicy`].
    pub fn new(client: Client, store: Arc<dyn CredentialStore>) -> Self {
        Self::with_parts(
            client,
            store,
            Arc::new(auth::now_secs),
            CachePolicy::default(),
        )
    }

    /// Fully injected gateway: `clock` (Unix seconds, the same seam
    /// shape as the client's) and `policy` are the test seams.
    pub fn with_parts(
        client: Client,
        store: Arc<dyn CredentialStore>,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
        policy: CachePolicy,
    ) -> Self {
        Self {
            client,
            store,
            cache: Mutex::new(HashMap::new()),
            clock,
            policy,
        }
    }

    /// Override the per-operation TTLs (zero disables caching for
    /// an operation). Builder-style, like the client's page cap.
    #[must_use]
    pub fn with_cache_policy(mut self, policy: CachePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Current session state, derived live from the store (no
    /// network). Sign-out/sign-in made elsewhere is honored on the
    /// next call because nothing about the session is cached here —
    /// only operation results are, and sign-out paths call
    /// [`clear`](ApiGateway::clear).
    pub fn session_state(&self) -> SessionState {
        SessionState::from_store(self.store.as_ref())
    }

    /// Whether a personal grant is present. Presence is not
    /// verification; the client still fails explicitly per request
    /// when the grant is missing, rejected or unrefreshable.
    pub fn personal_ready(&self) -> bool {
        self.session_state().is_ready()
    }

    /// Whether the current session serves `operation` — with the
    /// live [`session_state`](ApiGateway::session_state), so an
    /// absent grant serves nothing even before any client call.
    pub fn session_serves(&self, operation: &Operation) -> bool {
        session_serves(&self.session_state(), operation)
    }

    /// Empty the cache (the sign-out path in the original cleared
    /// its sessions; here there is one session and one cache).
    /// Already-returned results are unaffected; the next call of
    /// any operation refetches.
    pub fn clear(&self) {
        self.lock_cache().clear();
    }

    /// Alias of [`clear`](ApiGateway::clear): with a single
    /// personal source there is nothing else to clear. Kept under
    /// the original's name so sign-out call sites port directly.
    pub fn clear_all(&self) {
        self.clear();
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, HashMap<Operation, CacheEntry>> {
        self.cache.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Expiry (Unix seconds) for an entry stored at `now` under
    /// `ttl`; `None` for volatile operations, which never cache.
    /// Sub-second TTLs truncate to zero and thus never cache.
    fn expiry(&self, operation: &Operation, now: u64) -> Option<u64> {
        self.policy
            .ttl_for(operation)
            .map(|ttl| now.saturating_add(ttl.as_secs()))
    }

    /// Cached user for `operation` when present and fresh. A stale
    /// entry is dropped here so the refetch that follows replaces
    /// it (a failed refetch leaves nothing cached — by design).
    fn cached_user(&self, operation: &Operation) -> Option<models::User> {
        let now = self.now();
        let mut cache = self.lock_cache();
        match cache.get(operation) {
            Some(CacheEntry::User { value, expires_at }) if *expires_at > now => {
                Some(value.clone())
            }
            Some(_) => {
                cache.remove(operation);
                None
            }
            None => None,
        }
    }

    fn cached_tracks(&self, operation: &Operation) -> Option<Vec<DomainTrack>> {
        let now = self.now();
        let mut cache = self.lock_cache();
        match cache.get(operation) {
            Some(CacheEntry::Tracks { value, expires_at }) if *expires_at > now => {
                Some(value.clone())
            }
            Some(_) => {
                cache.remove(operation);
                None
            }
            None => None,
        }
    }

    fn store_user(&self, operation: &Operation, value: models::User) {
        if let Some(expires_at) = self.expiry(operation, self.now()) {
            self.lock_cache()
                .insert(operation.clone(), CacheEntry::User { value, expires_at });
        }
    }

    fn store_tracks(&self, operation: &Operation, value: Vec<DomainTrack>) {
        if let Some(expires_at) = self.expiry(operation, self.now()) {
            self.lock_cache()
                .insert(operation.clone(), CacheEntry::Tracks { value, expires_at });
        }
    }

    /// The signed-in user: cached within the policy TTL.
    pub fn current_user(&self) -> Result<models::User, ClientError> {
        let operation = Operation::CurrentUser;
        if let Some(cached) = self.cached_user(&operation) {
            return Ok(cached);
        }
        let user = self.client.current_user()?;
        self.store_user(&operation, user.clone());
        Ok(user)
    }

    /// One page of track search: cached by (query, clamped limit,
    /// offset) within the policy TTL. The limit is clamped here to
    /// the client's 1..=50 range so `500` and `50` coalesce onto
    /// the same entry (the client clamps again, idempotently).
    pub fn search_tracks(
        &self,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<DomainTrack>, ClientError> {
        let operation = Operation::SearchTracks {
            query: query.to_string(),
            limit: limit.clamp(1, 50),
            offset,
        };
        if let Some(cached) = self.cached_tracks(&operation) {
            return Ok(cached);
        }
        let tracks = self.client.search_tracks(query, limit, offset)?;
        self.store_tracks(&operation, tracks.clone());
        Ok(tracks)
    }

    /// Every playable track of a playlist: cached by bare playlist
    /// id (a `spotify:playlist:` URI and its bare id coalesce).
    pub fn playlist_tracks(&self, playlist_id: &str) -> Result<Vec<DomainTrack>, ClientError> {
        let bare = playlist_id
            .strip_prefix("spotify:playlist:")
            .unwrap_or(playlist_id);
        let operation = Operation::PlaylistTracks {
            playlist_id: PlaylistId::new(bare),
        };
        if let Some(cached) = self.cached_tracks(&operation) {
            return Ok(cached);
        }
        let tracks = self.client.playlist_tracks(playlist_id)?;
        self.store_tracks(&operation, tracks.clone());
        Ok(tracks)
    }

    /// The user's liked tracks: cached within the policy TTL.
    pub fn liked_tracks(&self) -> Result<Vec<DomainTrack>, ClientError> {
        let operation = Operation::LikedTracks;
        if let Some(cached) = self.cached_tracks(&operation) {
            return Ok(cached);
        }
        let tracks = self.client.liked_tracks()?;
        self.store_tracks(&operation, tracks.clone());
        Ok(tracks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{
        auth::StoredToken,
        client::Transport,
        credentials::MemoryStore,
        http::{HttpError, Response},
    };
    use std::collections::VecDeque;

    /// Fixed starting "now" for the fake clock.
    const NOW: u64 = 1_700_000_000;

    fn synthetic_token() -> StoredToken {
        StoredToken {
            client_id: "cliente-sintetico".into(),
            access_token: "access-sintetico".into(),
            refresh_token: "refresh-sintetico".into(),
            expires_at: 9_999_999_999,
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

    /// URL-routed fake transport, same pattern as the client tests:
    /// a route matches when the request path ends with its needle,
    /// and each match pops the next queued response.
    struct FakeTransport {
        routes: Mutex<Vec<(String, VecDeque<Response>)>>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        fn new(routes: Vec<(&str, Vec<Response>)>) -> Self {
            Self {
                routes: Mutex::new(
                    routes
                        .into_iter()
                        .map(|(needle, responses)| {
                            (needle.to_string(), responses.into_iter().collect())
                        })
                        .collect(),
                ),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, HttpError> {
            let _ = headers;
            self.calls.lock().unwrap().push(url.to_string());
            let path = url.split('?').next().unwrap_or(url);
            let mut routes = self.routes.lock().unwrap();
            for (needle, responses) in routes.iter_mut() {
                if path.ends_with(needle.as_str()) {
                    return responses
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

    const USER_JSON: &str = r#"{"id":"user-sintetico","display_name":"Completa Sintética"}"#;
    const SEARCH_JSON: &str = r#"{"tracks":{"items":[{"id":"t1","name":"Faixa Um","uri":"spotify:track:t1","duration_ms":123000,"artists":[{"name":"Artista A"}],"album":{"name":"Álbum X"}}],"total":1,"limit":5,"offset":0,"next":null}}"#;
    const PLAYLIST_JSON: &str = r#"{"items":[{"track":{"type":"track","id":"t1","name":"Clássica","uri":"spotify:track:t1","duration_ms":1000,"artists":[{"name":"Artista"}]}}],"total":1,"limit":100,"offset":0,"next":null}"#;

    /// Gateway wired to a fake transport, a synthetic-grant store
    /// and a controllable fake clock starting at `NOW`.
    fn fixture(
        routes: Vec<(&str, Vec<Response>)>,
    ) -> (
        ApiGateway,
        Arc<FakeTransport>,
        Arc<Mutex<u64>>,
        Arc<MemoryStore>,
    ) {
        let transport = Arc::new(FakeTransport::new(routes));
        let store = store_with(synthetic_token());
        let dyn_store: Arc<dyn CredentialStore> = store.clone();
        let client = Client::with_transport(dyn_store.clone(), transport.clone());
        let now = Arc::new(Mutex::new(NOW));
        let clock_now = Arc::clone(&now);
        let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || *clock_now.lock().unwrap());
        let gateway = ApiGateway::with_parts(client, dyn_store, clock, CachePolicy::default());
        (gateway, transport, now, store)
    }

    fn advance(now: &Arc<Mutex<u64>>, seconds: u64) {
        *now.lock().unwrap() += seconds;
    }

    #[test]
    fn classify_gives_each_read_its_default_ttl() {
        for (operation, ttl) in [
            (
                Operation::CurrentUser,
                OperationClass::Cacheable {
                    ttl: DEFAULT_TTL_CURRENT_USER,
                },
            ),
            (
                Operation::SearchTracks {
                    query: "x".into(),
                    limit: 5,
                    offset: 0,
                },
                OperationClass::Cacheable {
                    ttl: DEFAULT_TTL_SEARCH_TRACKS,
                },
            ),
            (
                Operation::PlaylistTracks {
                    playlist_id: PlaylistId::new("p1"),
                },
                OperationClass::Cacheable {
                    ttl: DEFAULT_TTL_PLAYLIST_TRACKS,
                },
            ),
            (
                Operation::LikedTracks,
                OperationClass::Cacheable {
                    ttl: DEFAULT_TTL_LIKED_TRACKS,
                },
            ),
        ] {
            let class = classify(&operation);
            assert_eq!(class, ttl, "{operation:?}");
            assert!(class.is_cacheable(), "{operation:?}");
            assert_eq!(class.ttl(), ttl.ttl());
            // The default policy agrees with the pure classification.
            assert_eq!(CachePolicy::default().ttl_for(&operation), class.ttl());
        }
        assert_eq!(OperationClass::Volatile.ttl(), None);
        assert!(!OperationClass::Volatile.is_cacheable());
    }

    #[test]
    fn session_state_from_store_absent_without_grant_and_serves_nothing() {
        let store = MemoryStore::new();
        let state = SessionState::from_store(&store);
        assert_eq!(state, SessionState::Absent);
        assert!(!state.is_ready());
        assert_eq!(state.client_id(), None);
        for operation in [
            Operation::CurrentUser,
            Operation::SearchTracks {
                query: "x".into(),
                limit: 5,
                offset: 0,
            },
            Operation::PlaylistTracks {
                playlist_id: PlaylistId::new("p1"),
            },
            Operation::LikedTracks,
        ] {
            assert!(!session_serves(&state, &operation), "{operation:?}");
        }

        // Through a gateway over the same empty store: live state
        // says absent before any client call is made.
        let transport = Arc::new(FakeTransport::new(vec![]));
        let dyn_store: Arc<dyn CredentialStore> = Arc::new(MemoryStore::new());
        let client = Client::with_transport(dyn_store.clone(), transport);
        let gateway = ApiGateway::new(client, dyn_store);
        assert_eq!(gateway.session_state(), SessionState::Absent);
        assert!(!gateway.personal_ready());
        assert!(!gateway.session_serves(&Operation::CurrentUser));
        assert!(!gateway.session_serves(&Operation::LikedTracks));
    }

    #[test]
    fn session_state_from_store_ready_with_synthetic_grant() {
        let store = store_with(synthetic_token());
        let state = SessionState::from_store(store.as_ref());
        assert_eq!(
            state,
            SessionState::Ready {
                client_id: "cliente-sintetico".into()
            }
        );
        assert!(state.is_ready());
        assert_eq!(state.client_id(), Some("cliente-sintetico"));
        for operation in [
            Operation::CurrentUser,
            Operation::SearchTracks {
                query: "x".into(),
                limit: 5,
                offset: 0,
            },
            Operation::PlaylistTracks {
                playlist_id: PlaylistId::new("p1"),
            },
            Operation::LikedTracks,
        ] {
            assert!(session_serves(&state, &operation), "{operation:?}");
        }

        // The gateway derives the same state live from its store.
        let (gateway, _transport, _now, _store) = fixture(vec![("/me", vec![ok_json(USER_JSON)])]);
        assert!(gateway.personal_ready());
        assert_eq!(
            gateway.session_state(),
            SessionState::Ready {
                client_id: "cliente-sintetico".into()
            }
        );
        assert!(gateway.session_serves(&Operation::CurrentUser));
    }

    #[test]
    fn second_identical_call_within_ttl_does_not_hit_the_transport() {
        let (gateway, transport, _now, _store) = fixture(vec![
            ("/me", vec![ok_json(USER_JSON)]),
            ("/search", vec![ok_json(SEARCH_JSON)]),
            ("/items", vec![ok_json(PLAYLIST_JSON)]),
        ]);
        let first = gateway.current_user().unwrap();
        let second = gateway.current_user().unwrap();
        assert_eq!(first, second);
        assert_eq!(transport.call_count(), 1);

        let a = gateway.search_tracks("faixa", 5, 0).unwrap();
        let b = gateway.search_tracks("faixa", 5, 0).unwrap();
        assert_eq!(a, b);
        assert_eq!(transport.call_count(), 2);

        gateway.playlist_tracks("p1").unwrap();
        gateway.playlist_tracks("p1").unwrap();
        assert_eq!(transport.call_count(), 3);
        // URI form coalesces onto the bare-id entry.
        gateway.playlist_tracks("spotify:playlist:p1").unwrap();
        assert_eq!(transport.call_count(), 3);
        // Different parameters are different operations.
        gateway.search_tracks("outra", 5, 0).unwrap_err();
        gateway.playlist_tracks("p2").unwrap_err();
        assert_eq!(transport.call_count(), 5);
    }

    #[test]
    fn search_limit_is_clamped_into_the_cache_key() {
        // 500 and 50 clamp to the same client request (limit=50):
        // the gateway normalizes before keying, so they coalesce.
        let (gateway, transport, _now, _store) =
            fixture(vec![("/search", vec![ok_json(SEARCH_JSON)])]);
        gateway.search_tracks("x", 500, 0).unwrap();
        gateway.search_tracks("x", 50, 0).unwrap();
        assert_eq!(transport.call_count(), 1);
    }

    #[test]
    fn advancing_the_clock_past_the_ttl_forces_a_refetch() {
        let (gateway, transport, now, _store) =
            fixture(vec![("/me", vec![ok_json(USER_JSON), ok_json(USER_JSON)])]);
        gateway.current_user().unwrap();
        // Inside the 300 s TTL: still cached.
        advance(&now, 299);
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 1);
        // Past it: refetch.
        advance(&now, 2);
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 2);
    }

    #[test]
    fn errors_are_never_cached() {
        let (gateway, transport, _now, _store) = fixture(vec![(
            "/me",
            vec![
                Response {
                    status: 503,
                    body: "segredo-sintetico".into(),
                },
                ok_json(USER_JSON),
            ],
        )]);
        let error = gateway.current_user().unwrap_err();
        assert_eq!(error, ClientError::Status(503));
        // The next call — well within any TTL — retries the client
        // instead of replaying the error.
        let user = gateway.current_user().unwrap();
        assert_eq!(user.id, "user-sintetico");
        assert_eq!(transport.call_count(), 2);
        // And the success is now cached.
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 2);
    }

    #[test]
    fn clear_and_clear_all_force_a_refetch() {
        let (gateway, transport, _now, _store) = fixture(vec![(
            "/me",
            vec![ok_json(USER_JSON), ok_json(USER_JSON), ok_json(USER_JSON)],
        )]);
        gateway.current_user().unwrap();
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 1);
        gateway.clear();
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 2);
        gateway.clear_all();
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 3);
    }

    #[test]
    fn a_zero_ttl_policy_disables_caching() {
        let transport = Arc::new(FakeTransport::new(vec![(
            "/me",
            vec![ok_json(USER_JSON), ok_json(USER_JSON)],
        )]));
        let store = store_with(synthetic_token());
        let dyn_store: Arc<dyn CredentialStore> = store.clone();
        let client = Client::with_transport(dyn_store.clone(), transport.clone());
        let gateway = ApiGateway::new(client, dyn_store).with_cache_policy(CachePolicy {
            current_user: Duration::ZERO,
            ..CachePolicy::default()
        });
        gateway.current_user().unwrap();
        gateway.current_user().unwrap();
        assert_eq!(transport.call_count(), 2);
    }

    #[test]
    fn should_retry_implements_the_pure_bounded_policy() {
        // 401: exactly once, on the first attempt.
        assert!(should_retry(&ClientError::Status(401), 1));
        assert!(!should_retry(&ClientError::Status(401), 2));
        assert!(!should_retry(&ClientError::Status(401), 3));
        // Retryable statuses (429/408/5xx per http::classify):
        // attempts 1 and 2 retry, attempt MAX_ATTEMPTS does not.
        for status in [408, 429, 500, 503] {
            let error = ClientError::Status(status);
            assert!(should_retry(&error, 1), "{status}");
            assert!(should_retry(&error, 2), "{status}");
            assert!(!should_retry(&error, MAX_ATTEMPTS), "{status}");
            assert!(!should_retry(&error, MAX_ATTEMPTS + 1), "{status}");
        }
        // Terminal statuses never retry.
        for status in [301, 400, 403, 404, 422] {
            assert!(!should_retry(&ClientError::Status(status), 1), "{status}");
        }
        // Transport failures retry like retryable statuses; proxy
        // failures (local misconfiguration) do not.
        let transport = ClientError::Http(HttpError::Transport("falha".into()));
        assert!(should_retry(&transport, 1));
        assert!(should_retry(&transport, 2));
        assert!(!should_retry(&transport, MAX_ATTEMPTS));
        let proxy = ClientError::Http(HttpError::Proxy("inválida".into()));
        assert!(!should_retry(&proxy, 1));
        // Non-status failures never retry through this policy.
        for error in [
            ClientError::Unauthenticated,
            ClientError::Decode("x".into()),
            ClientError::Refresh("x".into()),
            ClientError::Store("x".into()),
            ClientError::StaleGeneration,
        ] {
            assert!(!should_retry(&error, 1), "{error:?}");
        }
    }
}
