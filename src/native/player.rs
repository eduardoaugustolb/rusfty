//! Native playback engine: one librespot session owned by a dedicated
//! worker thread, with the egui UI talking to it over channels only.
//!
//! Core extracted/adapted from spotifast `src/player.rs` (MIT, (c) 2026
//! Carmine Paolino — see THIRD_PARTY_LICENSES.md): session setup, the
//! command set, folding `PlayerEvent`s into a state snapshot, and the
//! Connect cluster watcher. Deliberately left behind (issue #5):
//! spotifast's own fastframe `sink`, the `vis` tap/EQ/limiter, the
//! stall watchdog and kept-player session carry-over, rootlist/lyrics
//! reads, and the fork-only librespot APIs (queue editing, playback
//! snapshots, normalisation reporting). The audio sink here is a thin
//! adapter over the rodio 0.22 the local pipeline already uses, so no
//! second rodio/cpal stack enters the tree. Base is the published
//! crates.io `librespot-* 0.8.0`, not the `crmne/librespot` git fork:
//! everything this minimal engine needs is in 0.8.0, and the fork's
//! extras are either out of scope (visualiser reporting) or wait until
//! queue editing / snapshot resume are actually wanted (see
//! `docs/native-client.md`).
//!
//! The worker thread owns a tokio runtime and the librespot `Engine`;
//! the UI thread only sends commands (`PlayerHandle`) and polls events
//! / snapshots, so it never blocks on the network or the audio device.
//! Local files stay on the rodio pipeline in `crate::playback` as the
//! offline fallback: [`LoadSpec::from_queue`] maps only the remote
//! (URI-bearing) rows of a `domain::Queue` into an engine load.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
    },
    time::{Duration, Instant},
};

use librespot_connect::{
    ConnectConfig, LoadContextOptions, LoadRequest, LoadRequestOptions, Options, PlayingTrack,
    Spirc,
};
use librespot_core::{
    SpotifyUri,
    authentication::Credentials as LibrespotCredentials,
    cache::Cache,
    config::{DeviceType, SessionConfig},
    dealer::{manager::BoxedStreamResult, protocol::Message},
    session::Session,
};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::{
    NUM_CHANNELS, SAMPLE_RATE,
    audio_backend::{Sink, SinkError},
    config::{Bitrate, NormalisationType, PlayerConfig, VolumeCtrl},
    convert::Converter,
    decoder::AudioPacket,
    mixer::{self, Mixer, MixerConfig},
    player::{Player, PlayerEvent},
};
use librespot_protocol::connect::{Cluster, ClusterUpdate};
use sha1::{Digest, Sha1};

use crate::domain::{self, UriKind};

use super::{
    auth::{StoredToken, now_secs},
    credentials::{CredentialStore, FileStore, OsKeyringStore, Slot},
};

/// How long [`PlayerHandle::connect`] waits for the engine handshake
/// before reporting failure. A slow or hung connect must never wedge
/// the worker (or, through it, the UI's view of playback).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub normalisation: bool,
    pub initial_volume: u16,
    /// librespot volume/cache directory.
    pub volume_dir: PathBuf,
    /// librespot audio cache directory, when enabled.
    pub audio_cache_dir: Option<PathBuf>,
    /// Folder whose local files librespot may play via `spotify:local:`.
    pub local_files: Option<PathBuf>,
}

impl EngineConfig {
    /// Defaults rooted at `cache_base` (e.g. `<config>/rusfty/cache`).
    pub fn new(cache_base: PathBuf) -> Self {
        Self {
            device_name: "Rusfty".to_string(),
            bitrate_kbps: 320,
            normalisation: false,
            initial_volume: 50,
            volume_dir: cache_base,
            audio_cache_dir: None,
            local_files: None,
        }
    }

    /// A stable Connect device id derived from the name, so Spotify
    /// keeps recognising this computer across restarts.
    pub fn device_id(&self) -> String {
        hex(&Sha1::digest(self.device_name.as_bytes()))
    }

    pub fn open_cache(&self) -> Result<Cache, String> {
        Cache::new(
            None::<&std::path::Path>,
            Some(self.volume_dir.as_path()),
            self.audio_cache_dir.as_deref(),
            None,
        )
        .map_err(|e| format!("unable to open the playback cache: {e}"))
    }

    fn bitrate(&self) -> Bitrate {
        match self.bitrate_kbps {
            96 => Bitrate::Bitrate96,
            160 => Bitrate::Bitrate160,
            _ => Bitrate::Bitrate320,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Playback {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepeatMode {
    #[default]
    Off,
    Context,
    Track,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Context,
            Self::Context => Self::Track,
            Self::Track => Self::Off,
        }
    }

    pub fn api_name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Context => "context",
            Self::Track => "track",
        }
    }

    pub fn from_api(name: &str) -> Self {
        match name {
            "context" => Self::Context,
            "track" => Self::Track,
            _ => Self::Off,
        }
    }
}

impl From<RepeatMode> for domain::RepeatMode {
    fn from(mode: RepeatMode) -> Self {
        match mode {
            RepeatMode::Off => Self::Off,
            RepeatMode::Context => Self::All,
            RepeatMode::Track => Self::One,
        }
    }
}

impl From<domain::RepeatMode> for RepeatMode {
    fn from(mode: domain::RepeatMode) -> Self {
        match mode {
            domain::RepeatMode::Off => Self::Off,
            domain::RepeatMode::All => Self::Context,
            domain::RepeatMode::One => Self::Track,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineTrack {
    pub uri: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub art_url: Option<String>,
    pub art_small_url: Option<String>,
    pub duration_ms: u32,
    pub is_episode: bool,
}

impl EngineTrack {
    pub fn artist_names(&self) -> String {
        self.artists.join(", ")
    }

    pub fn to_domain(&self) -> domain::Track {
        domain::Track {
            uri: domain::Uri::parse(&self.uri),
            title: self.title.clone(),
            artists: self.artists.clone(),
            album: (!self.album.is_empty()).then(|| self.album.clone()),
            duration_ms: (self.duration_ms > 0).then(|| u64::from(self.duration_ms)),
            local_path: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineState {
    pub playback: Playback,
    pub track: Option<EngineTrack>,
    pub position_ms: u32,
    /// When `position_ms` was observed; `None` while not advancing.
    pub position_at: Option<Instant>,
    pub volume: u16,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// The librespot session is alive. Connect device activity is a
    /// separate matter: another device may hold the cluster while this
    /// session stays ready to be activated by the next load.
    pub connected: bool,
    pub username: String,
    pub active_client: String,
    pub error: Option<String>,
    pub seek_sequence: u64,
    pub loading: bool,
    pub loading_uri: Option<String>,
    pub track_sequence: u64,
    pub replay_pending: bool,
}

/// What was playing when the session ended, to pick up after a reconnect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interrupted {
    pub uri: String,
    pub position_ms: u32,
    pub playing: bool,
}

impl EngineState {
    pub fn interrupted(&self) -> Option<Interrupted> {
        let track = self.track.as_ref()?;
        if self.playback == Playback::Stopped {
            return None;
        }
        Some(Interrupted {
            uri: track.uri.clone(),
            position_ms: self.position_now(),
            playing: matches!(self.playback, Playback::Playing | Playback::Loading),
        })
    }

    /// The position now, interpolated from the last report while playing.
    pub fn position_now(&self) -> u32 {
        match (self.playback, self.position_at) {
            (Playback::Playing, Some(at)) => {
                let elapsed = at.elapsed().as_millis() as u32;
                let limit = self
                    .track
                    .as_ref()
                    .map_or(u32::MAX, |track| track.duration_ms.max(self.position_ms));
                self.position_ms.saturating_add(elapsed).min(limit)
            }
            _ => self.position_ms,
        }
    }

    pub fn is_active(&self) -> bool {
        self.track.is_some() && self.playback != Playback::Stopped
    }

    pub fn to_domain(&self) -> domain::PlaybackState {
        domain::PlaybackState {
            current: self
                .track
                .as_ref()
                .and_then(|track| domain::Uri::parse(&track.uri)),
            position_ms: u64::from(self.position_now()),
            paused: self.playback != Playback::Playing,
            shuffle: self.shuffle,
            repeat: self.repeat.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadSpec {
    pub context_uri: Option<String>,
    pub uris: Vec<String>,
    pub offset_uri: Option<String>,
    pub offset_index: Option<u32>,
    pub position_ms: u32,
    pub play: bool,
    pub shuffle: Option<bool>,
    /// Explicit repeat preference for a new load. Otherwise the
    /// engine's current preference is retained (a load resets
    /// librespot's options, including repeat).
    pub repeat: Option<RepeatMode>,
    /// Play what Spotify would follow `context_uri` with (its autoplay
    /// station) rather than the context itself.
    pub autoplay: bool,
}

impl LoadSpec {
    fn context_options(&self, current_repeat: RepeatMode) -> LoadContextOptions {
        if self.autoplay {
            LoadContextOptions::Autoplay
        } else {
            let repeat = self.repeat.unwrap_or(current_repeat);
            LoadContextOptions::Options(Options {
                shuffle: self.shuffle.unwrap_or(false),
                repeat: repeat == RepeatMode::Context,
                repeat_track: repeat == RepeatMode::Track,
            })
        }
    }

    /// Map a `domain::Queue` onto an engine load: the remote
    /// (URI-bearing track/episode) rows in queue order, starting at
    /// `index`. Local rows have no engine URI and stay on the rodio
    /// fallback, so selecting one yields `None`.
    pub fn from_queue(queue: &domain::Queue, index: usize, play: bool) -> Option<Self> {
        let selected = queue.items.get(index)?;
        let selected_uri = selected.uri.as_ref()?;
        if !matches!(selected_uri.kind(), UriKind::Track | UriKind::Episode) {
            return None;
        }
        let mut uris = Vec::new();
        let mut offset_index = None;
        for (position, item) in queue.items.iter().enumerate() {
            let Some(uri) = item.uri.as_ref() else {
                continue;
            };
            if !matches!(uri.kind(), UriKind::Track | UriKind::Episode) {
                continue;
            }
            if position == index {
                offset_index = Some(u32::try_from(uris.len()).ok()?);
            }
            uris.push(uri.as_str().to_string());
        }
        // `selected` is itself a remote row, so an offset was recorded.
        let offset_index = offset_index?;
        Some(Self {
            uris,
            offset_index: Some(offset_index),
            play,
            ..Self::default()
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlayerCommand {
    Toggle,
    Next,
    Previous,
    Seek(u32),
    /// The volume to keep: applied at once and told to Spotify Connect.
    Volume(u16),
    /// The slider mid-drag: applied at once, nothing sent to Connect.
    /// Every Connect update costs a round trip, so dragging through
    /// fifty values would lag seconds behind.
    VolumePreview(u16),
    Shuffle(bool),
    Repeat(RepeatMode),
    Load(LoadSpec),
    /// Take over the active Connect session, with its queue and position.
    Transfer,
}

#[derive(Clone)]
pub enum EngineEvent {
    /// Boxed: snapshots are produced every player event (position
    /// ticks included), and the enum travels over channels.
    State(Box<EngineState>),
    SessionEnded,
    /// Spotify pushed a change to playback on another device.
    RemoteChanged,
    /// Spotify pushed a new volume for the device playing elsewhere.
    RemoteVolume {
        device_id: String,
        volume: u16,
    },
    /// A worker-side failure (connect, command): carries the message
    /// the UI should show. Never produced by the engine itself.
    Failed(String),
}

pub type Notify = Arc<dyn Fn(EngineEvent) + Send + Sync>;

/// `SpotifyUri::to_uri` is fallible in the published 0.8.0 (it is not
/// in the fork spotifast builds against); player track ids are
/// track/episode URIs, so the fallback only needs those shapes.
fn uri_string(uri: &SpotifyUri) -> String {
    if let Ok(value) = uri.to_uri() {
        return value;
    }
    match uri {
        SpotifyUri::Track { id } => {
            format!("spotify:track:{}", id.to_base62().unwrap_or_default())
        }
        SpotifyUri::Episode { id } => {
            format!("spotify:episode:{}", id.to_base62().unwrap_or_default())
        }
        _ => String::new(),
    }
}

fn set<T: PartialEq>(target: &mut T, value: T) -> bool {
    if *target == value {
        false
    } else {
        *target = value;
        true
    }
}

fn start_replay(state: &mut EngineState) -> bool {
    if std::mem::take(&mut state.replay_pending) {
        state.seek_sequence = state.seek_sequence.wrapping_add(1);
        true
    } else {
        false
    }
}

/// Fold one librespot player event into the snapshot. Pure: unit
/// tests drive it with synthetic events, no session or device needed.
fn apply_event(state: &mut EngineState, event: PlayerEvent) -> bool {
    match event {
        PlayerEvent::Stopped { .. } => {
            let mut changed = set(&mut state.playback, Playback::Stopped);
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed |= set(&mut state.position_ms, 0);
            changed |= set(&mut state.position_at, None);
            changed
        }
        PlayerEvent::Loading {
            track_id,
            position_ms,
            ..
        } => {
            let mut changed = if state.playback == Playback::Stopped {
                set(&mut state.playback, Playback::Loading)
            } else {
                false
            };
            changed |= set(&mut state.loading, true);
            changed |= set(&mut state.loading_uri, Some(uri_string(&track_id)));
            changed |= set(&mut state.position_ms, position_ms);
            changed |= set(&mut state.position_at, None);
            changed |= set(&mut state.error, None);
            changed
        }
        PlayerEvent::Playing { position_ms, .. } => {
            set(&mut state.playback, Playback::Playing);
            set(&mut state.position_ms, position_ms);
            state.position_at = Some(Instant::now());
            state.loading = false;
            state.loading_uri = None;
            start_replay(state);
            true
        }
        PlayerEvent::Paused { position_ms, .. } => {
            let mut changed = set(&mut state.playback, Playback::Paused);
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed |= set(&mut state.position_ms, position_ms);
            changed |= set(&mut state.position_at, None);
            changed | start_replay(state)
        }
        PlayerEvent::PositionCorrection { position_ms, .. }
        | PlayerEvent::PositionChanged { position_ms, .. } => {
            state.position_ms = position_ms;
            if state.playback == Playback::Playing {
                state.position_at = Some(Instant::now());
            }
            true
        }
        PlayerEvent::Seeked { position_ms, .. } => {
            state.position_ms = position_ms;
            if state.playback == Playback::Playing {
                state.position_at = Some(Instant::now());
            }
            state.seek_sequence = state.seek_sequence.wrapping_add(1);
            true
        }
        PlayerEvent::TrackChanged { audio_item } => {
            let track = local_track(&audio_item);
            state.replay_pending = state
                .track
                .as_ref()
                .is_some_and(|previous| previous.uri == track.uri);
            state.track = Some(track);
            state.error = None;
            state.track_sequence = state.track_sequence.wrapping_add(1);
            true
        }
        PlayerEvent::Unavailable { track_id, .. } => {
            let mut changed = set(
                &mut state.error,
                Some(format!(
                    "This item isn't available: {}",
                    uri_string(&track_id)
                )),
            );
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed
        }
        PlayerEvent::VolumeChanged { volume } => set(&mut state.volume, volume),
        PlayerEvent::SessionConnected { user_name, .. } => {
            let mut changed = set(&mut state.connected, true);
            changed |= set(&mut state.username, user_name);
            changed
        }
        // In librespot this means the Connect device became inactive,
        // usually because another device took over. The session is
        // still alive; `Load` activates it again before starting.
        PlayerEvent::SessionDisconnected { .. } => set(&mut state.active_client, String::new()),
        PlayerEvent::SessionClientChanged { client_name, .. } => {
            set(&mut state.active_client, client_name)
        }
        PlayerEvent::ShuffleChanged { shuffle } => set(&mut state.shuffle, shuffle),
        PlayerEvent::RepeatChanged { context, track } => {
            let mode = if track {
                RepeatMode::Track
            } else if context {
                RepeatMode::Context
            } else {
                RepeatMode::Off
            };
            set(&mut state.repeat, mode)
        }
        _ => false,
    }
}

/// Largest cover plus the small one (widest ≥ 64px, else the smallest),
/// over `(url, width)` pairs so the choice is testable without
/// constructing librespot metadata types.
fn cover_urls(mut covers: Vec<(String, i32)>) -> (Option<String>, Option<String>) {
    covers.sort_by_key(|cover| std::cmp::Reverse(cover.1));
    let art_url = covers.first().map(|cover| cover.0.clone());
    let art_small_url = covers
        .iter()
        .rev()
        .find(|cover| cover.1 >= 64)
        .or(covers.last())
        .map(|cover| cover.0.clone());
    (art_url, art_small_url)
}

fn local_track(item: &AudioItem) -> EngineTrack {
    let (artists, album, is_episode) = match &item.unique_fields {
        UniqueFields::Track { artists, album, .. } => (
            artists.iter().map(|artist| artist.name.clone()).collect(),
            album.clone(),
            false,
        ),
        UniqueFields::Episode { show_name, .. } => {
            (vec![show_name.clone()], show_name.clone(), true)
        }
        UniqueFields::Local { artists, album, .. } => (
            // One string, not assumed comma-separated; kept whole.
            artists.clone().into_iter().collect(),
            album.clone().unwrap_or_default(),
            false,
        ),
    };
    let covers: Vec<(String, i32)> = item
        .covers
        .iter()
        .map(|cover| (cover.url.clone(), cover.width))
        .collect();
    let (art_url, art_small_url) = cover_urls(covers);
    EngineTrack {
        uri: item.uri.clone(),
        title: item.name.clone(),
        artists,
        album,
        art_url,
        art_small_url,
        duration_ms: item.duration_ms,
        is_episode,
    }
}

/// The parts of a Connect cluster push that matter for another device.
/// Spotify pushes the whole cluster on every change anywhere, so only
/// a difference here (or a seek) is worth surfacing to the interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ClusterView {
    active_device: String,
    context: String,
    track: String,
    playing: bool,
    shuffle: bool,
    repeat_context: bool,
    repeat_track: bool,
    volume: Option<u32>,
}

impl ClusterView {
    fn of(cluster: &Cluster) -> Self {
        let state = &cluster.player_state;
        Self {
            active_device: cluster.active_device_id.clone(),
            context: state.context_uri.clone(),
            track: state.track.uri.clone(),
            playing: state.is_playing && !state.is_paused,
            shuffle: state.options.shuffling_context,
            repeat_context: state.options.repeating_context,
            repeat_track: state.options.repeating_track,
            volume: cluster
                .device
                .get(&cluster.active_device_id)
                .map(|device| device.volume),
        }
    }

    fn changed_elsewhere(&self, next: &Self, own_device: &str) -> bool {
        let ours = self.active_device == own_device && next.active_device == own_device;
        self != next && !ours
    }

    fn volume_only(&self, next: &Self) -> Option<u16> {
        let volume = next.volume?;
        let same_otherwise = Self {
            volume: next.volume,
            ..self.clone()
        } == *next;
        same_otherwise.then(|| u16::try_from(volume).unwrap_or(u16::MAX))
    }
}

/// How far another device's song may be from where the push before put
/// it before that counts as a seek (a seek lands further off than this;
/// a device reporting whole seconds, or a short stall, does not).
const SEEK_TOLERANCE_MS: f64 = 2_000.0;

#[derive(Clone, Copy, Debug)]
struct ClusterPosition {
    at_ms: f64,
    position_ms: f64,
    rate: f64,
}

impl ClusterPosition {
    fn of(cluster: &Cluster) -> Self {
        let state = &cluster.player_state;
        let rate = if !state.is_playing || state.is_paused {
            0.0
        } else if state.playback_speed > 0.0 {
            state.playback_speed
        } else {
            1.0
        };
        Self {
            at_ms: state.timestamp as f64,
            position_ms: state.position_as_of_timestamp as f64,
            rate,
        }
    }

    fn jumped_to(&self, next: &Self) -> bool {
        let expected = self.position_ms + (next.at_ms - self.at_ms) * self.rate;
        (next.position_ms - expected).abs() > SEEK_TOLERANCE_MS
    }
}

/// Forward cluster pushes that change another device's playback, so
/// the interface learns of them at once instead of on its next poll.
async fn watch_cluster(
    mut updates: BoxedStreamResult<ClusterUpdate>,
    own_device: String,
    notify: Notify,
) {
    use futures_util::StreamExt as _;
    let mut shown = ClusterView::default();
    let mut position: Option<ClusterPosition> = None;
    while let Some(update) = updates.next().await {
        let Some(cluster) = update.ok().and_then(|update| update.cluster.into_option()) else {
            continue;
        };
        let view = ClusterView::of(&cluster);
        let now = ClusterPosition::of(&cluster);
        let sought = view.active_device != own_device
            && position.is_some_and(|before| before.jumped_to(&now));
        if shown.changed_elsewhere(&view, &own_device) || sought {
            notify(match shown.volume_only(&view) {
                Some(volume) if !sought => EngineEvent::RemoteVolume {
                    device_id: view.active_device.clone(),
                    volume,
                },
                _ => EngineEvent::RemoteChanged,
            });
        }
        shown = view;
        position = Some(now);
    }
}

/// The session is gone. librespot's player does not stop with it, so a
/// playing or paused song stays as it is until the next session takes
/// it over or the player is stopped; a shutdown asked for stops it.
fn session_ended(state: &mut EngineState, shut_down: bool) {
    state.connected = false;
    let kept = matches!(state.playback, Playback::Playing | Playback::Paused);
    if shut_down || !kept {
        state.playback = Playback::Stopped;
        state.loading = false;
        state.loading_uri = None;
        state.position_at = None;
    }
}

async fn run_events(
    mut events: librespot_playback::player::PlayerEventChannel,
    state: Arc<Mutex<EngineState>>,
    notify: Notify,
) {
    let mut play_request_id = None;
    while let Some(event) = events.recv().await {
        if let PlayerEvent::PlayRequestIdChanged {
            play_request_id: next,
        } = &event
        {
            play_request_id = Some(*next);
            continue;
        }
        // Events from a superseded play request would rewind the shown
        // position/track; the current request's word is the only news.
        if let (Some(current), Some(incoming)) = (play_request_id, event.get_play_request_id())
            && current != incoming
        {
            continue;
        }
        let snapshot = {
            let mut current = lock(&state);
            apply_event(&mut current, event).then(|| current.clone())
        };
        if let Some(snapshot) = snapshot {
            notify(EngineEvent::State(Box::new(snapshot)));
        }
    }
}

/// Thin librespot sink over the rodio 0.22 the local pipeline uses.
/// Device failure surfaces as `Err` from `start`/`write` on the player
/// thread, never as a panic: the process and the UI keep running with
/// the error visible in engine state.
struct RodioSink {
    player: Option<rodio::Player>,
    output: Option<rodio::MixerDeviceSink>,
    open_error: Option<String>,
}

impl RodioSink {
    fn new() -> Self {
        Self {
            player: None,
            output: None,
            open_error: None,
        }
    }

    fn ensure_player(&mut self) -> Result<(), SinkError> {
        if self.player.is_some() {
            return Ok(());
        }
        if let Some(error) = &self.open_error {
            return Err(SinkError::ConnectionRefused(error.clone()));
        }
        match rodio::DeviceSinkBuilder::open_default_sink() {
            Ok(output) => {
                let player = rodio::Player::connect_new(output.mixer());
                player.set_volume(1.0);
                self.output = Some(output);
                self.player = Some(player);
                Ok(())
            }
            Err(error) => {
                let message = format!("no audio output device: {error}");
                self.open_error = Some(message.clone());
                Err(SinkError::ConnectionRefused(message))
            }
        }
    }
}

impl Sink for RodioSink {
    fn start(&mut self) -> Result<(), SinkError> {
        self.ensure_player()?;
        if let Some(player) = &self.player {
            player.play();
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SinkError> {
        if let Some(player) = &self.player {
            player.sleep_until_end();
            player.pause();
        }
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> Result<(), SinkError> {
        self.ensure_player()?;
        let samples = packet
            .samples()
            .map_err(|e| SinkError::OnWrite(e.to_string()))?;
        let samples_f32 = converter.f64_to_f32(samples);
        let channels = std::num::NonZero::new(u16::from(NUM_CHANNELS)).ok_or_else(|| {
            SinkError::InvalidParams("librespot reported zero channels".to_string())
        })?;
        let rate = std::num::NonZero::new(SAMPLE_RATE).ok_or_else(|| {
            SinkError::InvalidParams("librespot reported a zero sample rate".to_string())
        })?;
        let source = rodio::buffer::SamplesBuffer::new(channels, rate, samples_f32);
        let Some(player) = &self.player else {
            return Err(SinkError::NotConnected(
                "audio output was not started".to_string(),
            ));
        };
        player.append(source);
        // Backpressure: packets are a few hundred ms of audio; without
        // this the rodio queue (and memory) grows unbounded while the
        // device plays slower than the decoder produces.
        while player.len() > 26 {
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

/// One live librespot session (player + Spirc/Connect) on the worker
/// runtime. Cheap to clone-command; owned by the bridge worker.
pub struct Engine {
    player: Arc<Player>,
    spirc: Arc<Spirc>,
    #[allow(dead_code)] // kept for the session's lifetime and cache access
    session: Session,
    mixer: Arc<dyn Mixer>,
    #[allow(dead_code)]
    device_id: String,
    state: Arc<Mutex<EngineState>>,
    shutting_down: Arc<AtomicBool>,
    #[allow(dead_code)]
    notify: Notify,
}

type EngineResult<T> = Result<T, String>;

fn engine_err(context: &str, error: impl std::fmt::Display) -> String {
    format!("{context}: {error}")
}

impl Engine {
    /// Connect to Spotify and announce this device on Connect.
    pub async fn connect(
        config: &EngineConfig,
        credentials: LibrespotCredentials,
        cache: Cache,
        notify: Notify,
    ) -> EngineResult<Self> {
        let session_config = SessionConfig {
            device_id: config.device_id(),
            autoplay: None,
            proxy: None,
            ..SessionConfig::default()
        };
        let session = Session::new(session_config, Some(cache));

        let player_config = PlayerConfig {
            bitrate: config.bitrate(),
            gapless: true,
            normalisation: config.normalisation,
            normalisation_type: NormalisationType::Auto,
            position_update_interval: Some(Duration::from_secs(1)),
            local_file_directories: config.local_files.iter().cloned().collect(),
            ..PlayerConfig::default()
        };

        // Cubic curve: the default 60 dB log curve puts half the
        // slider below -30 dB; cubic spreads the useful range out.
        let mixer_builder =
            mixer::find(Some("softvol")).ok_or_else(|| "soft volume mixer missing".to_string())?;
        let mixer = mixer_builder(MixerConfig {
            volume_ctrl: VolumeCtrl::Cubic(VolumeCtrl::DEFAULT_DB_RANGE),
            ..MixerConfig::default()
        })
        .map_err(|e| engine_err("unable to create the mixer", e))?;
        mixer.set_volume(config.initial_volume);

        let state = Arc::new(Mutex::new(EngineState {
            volume: config.initial_volume,
            ..EngineState::default()
        }));
        let player = Player::new(
            player_config,
            session.clone(),
            mixer.get_soft_volume(),
            || -> Box<dyn Sink> { Box::new(RodioSink::new()) },
        );
        let events = player.get_player_event_channel();
        tokio::spawn(run_events(events, Arc::clone(&state), Arc::clone(&notify)));

        let connect_config = ConnectConfig {
            name: config.device_name.clone(),
            device_type: DeviceType::Computer,
            initial_volume: config.initial_volume,
            disable_volume: false,
            volume_steps: 64,
            ..ConnectConfig::default()
        };
        let (spirc, spirc_task) = Spirc::new(
            connect_config,
            session.clone(),
            credentials,
            Arc::clone(&player),
            Arc::clone(&mixer),
        )
        .await
        .map_err(|e| engine_err("unable to connect to Spotify", e))?;

        // Subscribed before the Spirc task runs, while its builder
        // still takes subscriptions. Optional: without it the UI
        // still polls snapshots; it only learns of other devices'
        // changes later.
        if let Ok(updates) = session
            .dealer()
            .listen_for("hm://connect-state/v1/cluster", Message::from_raw)
        {
            tokio::spawn(watch_cluster(
                updates,
                config.device_id(),
                Arc::clone(&notify),
            ));
        }

        {
            let mut current = lock(&state);
            current.connected = true;
            current.username = session.username();
            notify(EngineEvent::State(Box::new(current.clone())));
        }

        let shutting_down = Arc::new(AtomicBool::new(false));
        let ended_flag = Arc::clone(&shutting_down);
        let ended_notify = Arc::clone(&notify);
        let ended_state = Arc::clone(&state);
        tokio::spawn(async move {
            spirc_task.await;
            let shut_down = ended_flag.load(Ordering::SeqCst);
            {
                let mut current = lock(&ended_state);
                session_ended(&mut current, shut_down);
                ended_notify(EngineEvent::State(Box::new(current.clone())));
            }
            if !shut_down {
                ended_notify(EngineEvent::SessionEnded);
            }
        });

        Ok(Self {
            player,
            spirc: Arc::new(spirc),
            session,
            mixer,
            device_id: config.device_id(),
            state,
            shutting_down,
            notify,
        })
    }

    pub fn snapshot(&self) -> EngineState {
        lock(&self.state).clone()
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.spirc.shutdown();
        self.player.stop();
    }

    fn note_volume(&self, volume: u16, preview: bool) -> EngineResult<()> {
        self.mixer.set_volume(volume);
        lock(&self.state).volume = volume;
        if !preview {
            self.spirc
                .set_volume(volume)
                .map_err(|e| engine_err("unable to set volume", e))?;
        }
        Ok(())
    }

    pub fn command(&self, command: PlayerCommand) -> EngineResult<()> {
        let spirc = &self.spirc;
        match command {
            PlayerCommand::Toggle => spirc
                .play_pause()
                .map_err(|e| engine_err("play/pause failed", e)),
            PlayerCommand::Next => spirc.next().map_err(|e| engine_err("next failed", e)),
            PlayerCommand::Previous => spirc.prev().map_err(|e| engine_err("previous failed", e)),
            PlayerCommand::Seek(position_ms) => spirc
                .set_position_ms(position_ms)
                .map_err(|e| engine_err("seek failed", e)),
            PlayerCommand::Volume(volume) => self.note_volume(volume, false),
            PlayerCommand::VolumePreview(volume) => self.note_volume(volume, true),
            PlayerCommand::Shuffle(enabled) => spirc
                .shuffle(enabled)
                .map_err(|e| engine_err("shuffle failed", e)),
            PlayerCommand::Repeat(mode) => {
                let step = |r: Result<(), librespot_core::Error>| {
                    r.map_err(|e| engine_err("repeat failed", e))
                };
                match mode {
                    RepeatMode::Off => {
                        step(spirc.repeat_track(false))?;
                        step(spirc.repeat(false))
                    }
                    RepeatMode::Context => {
                        step(spirc.repeat_track(false))?;
                        step(spirc.repeat(true))
                    }
                    RepeatMode::Track => {
                        step(spirc.repeat(false))?;
                        step(spirc.repeat_track(true))
                    }
                }
            }
            PlayerCommand::Transfer => spirc
                .transfer(None)
                .map_err(|e| engine_err("transfer failed", e)),
            PlayerCommand::Load(spec) => {
                let playing_track = spec
                    .offset_uri
                    .clone()
                    .map(PlayingTrack::Uri)
                    .or_else(|| spec.offset_index.map(PlayingTrack::Index));
                // A load resets librespot's options, including repeat:
                // pass the user's preference even when shuffle is off.
                let repeat = lock(&self.state).repeat;
                let options = LoadRequestOptions {
                    start_playing: spec.play,
                    seek_to: spec.position_ms,
                    playing_track,
                    context_options: Some(spec.context_options(repeat)),
                };
                let request = if let Some(context) = spec.context_uri {
                    LoadRequest::from_context_uri(context, options)
                } else if !spec.uris.is_empty() {
                    LoadRequest::from_tracks(spec.uris, options)
                } else {
                    return Err("nothing to play".to_string());
                };
                spirc
                    .activate()
                    .map_err(|e| engine_err("unable to activate playback", e))?;
                spirc
                    .load(request)
                    .map_err(|e| engine_err("unable to load playback", e))
            }
        }
    }
}

/// librespot credentials for a stored playback grant. Token-only: the
/// access point answers with the account name, so unlike spotifast no
/// Web-API account binding is needed first. The grant expires in
/// about an hour; the bridge refreshes it before connecting (below).
pub fn librespot_credentials(token: &StoredToken) -> LibrespotCredentials {
    LibrespotCredentials::with_access_token(token.access_token.clone())
}

/// Commands crossing from the UI thread to the engine worker. The
/// channel is unbounded, so sending never blocks the UI.
enum BridgeCommand {
    Connect {
        token: StoredToken,
        store: Option<Arc<dyn CredentialStore>>,
        generation: u64,
    },
    Command(PlayerCommand),
    /// Internal: forwarded by the engine notify closure.
    SessionEnded,
    Shutdown,
}

/// UI-side handle to the engine worker thread. Every method is
/// non-blocking; results arrive as events / snapshots.
pub struct PlayerHandle {
    commands: tokio::sync::mpsc::UnboundedSender<BridgeCommand>,
    events: Receiver<EngineEvent>,
    state: Arc<Mutex<EngineState>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PlayerHandle {
    /// Start the dedicated worker thread (own tokio runtime). Does not
    /// connect yet; call [`PlayerHandle::connect`].
    pub fn spawn(config: EngineConfig) -> Self {
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let state = Arc::new(Mutex::new(EngineState {
            volume: config.initial_volume,
            ..EngineState::default()
        }));
        let worker_state = Arc::clone(&state);
        let handle_tx = command_tx.clone();
        let thread = std::thread::Builder::new()
            .name("rusfty-player".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = event_tx.send(EngineEvent::Failed(format!(
                            "unable to start the playback runtime: {error}"
                        )));
                        return;
                    }
                };
                runtime.block_on(worker_loop(
                    command_rx,
                    command_tx.clone(),
                    config,
                    event_tx,
                    worker_state,
                ));
            })
            .expect("spawn rusfty-player thread");
        Self {
            commands: handle_tx,
            events: event_rx,
            state,
            thread: Some(thread),
        }
    }

    pub fn connect(
        &self,
        token: StoredToken,
        store: Option<Arc<dyn CredentialStore>>,
        generation: u64,
    ) {
        let _ = self.commands.send(BridgeCommand::Connect {
            token,
            store,
            generation,
        });
    }

    pub fn command(&self, command: PlayerCommand) {
        let _ = self.commands.send(BridgeCommand::Command(command));
    }

    pub fn load(&self, spec: LoadSpec) {
        self.command(PlayerCommand::Load(spec));
    }

    /// Load the remote rows of `queue` starting at `index`.
    pub fn load_queue(&self, queue: &domain::Queue, index: usize) -> EngineResult<()> {
        let spec = LoadSpec::from_queue(queue, index, true)
            .ok_or_else(|| "faixa sem URI remoto tocável pelo engine".to_string())?;
        self.load(spec);
        Ok(())
    }

    pub fn toggle(&self) {
        self.command(PlayerCommand::Toggle);
    }

    pub fn next(&self) {
        self.command(PlayerCommand::Next);
    }

    pub fn previous(&self) {
        self.command(PlayerCommand::Previous);
    }

    pub fn seek_ms(&self, position_ms: u32) {
        self.command(PlayerCommand::Seek(position_ms));
    }

    pub fn set_volume(&self, percent: u8) {
        self.command(PlayerCommand::Volume(u16::from(percent.min(100))));
    }

    pub fn preview_volume(&self, percent: u8) {
        self.command(PlayerCommand::VolumePreview(u16::from(percent.min(100))));
    }

    pub fn shuffle(&self, enabled: bool) {
        self.command(PlayerCommand::Shuffle(enabled));
    }

    pub fn repeat(&self, mode: RepeatMode) {
        self.command(PlayerCommand::Repeat(mode));
    }

    pub fn transfer(&self) {
        self.command(PlayerCommand::Transfer);
    }

    /// Drain queued events without blocking. Only the UI thread
    /// polls; `try_recv` takes `&self`, so no lock is needed here.
    pub fn poll_events(&self) -> Vec<EngineEvent> {
        let mut drained = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            drained.push(event);
        }
        drained
    }

    pub fn snapshot(&self) -> EngineState {
        lock(&self.state).clone()
    }

    pub fn shutdown(&mut self) {
        let _ = self.commands.send(BridgeCommand::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for PlayerHandle {
    fn drop(&mut self) {
        let _ = self.commands.send(BridgeCommand::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn notify_bridge(
    events: Sender<EngineEvent>,
    internal: tokio::sync::mpsc::UnboundedSender<BridgeCommand>,
    state: Arc<Mutex<EngineState>>,
) -> Notify {
    Arc::new(move |event| match event {
        EngineEvent::State(snapshot) => {
            *lock(&state) = (*snapshot).clone();
            let _ = events.send(EngineEvent::State(snapshot));
        }
        EngineEvent::SessionEnded => {
            let _ = events.send(EngineEvent::SessionEnded);
            let _ = internal.send(BridgeCommand::SessionEnded);
        }
        other => {
            let _ = events.send(other);
        }
    })
}

fn fail(events: &Sender<EngineEvent>, state: &Arc<Mutex<EngineState>>, message: String) {
    {
        let mut current = lock(state);
        current.connected = false;
        current.error = Some(message.clone());
    }
    let _ = events.send(EngineEvent::Failed(message));
}

/// Refresh an expired/near-expiry grant (blocking HTTP on a blocking
/// task, never the UI), persisting any rotation through the store
/// under the caller's generation lease. A stale-generation refusal is
/// ignored: another writer already rotated the grant.
async fn fresh_token(
    mut token: StoredToken,
    store: &Option<Arc<dyn CredentialStore>>,
    generation: u64,
) -> EngineResult<StoredToken> {
    if !token.needs_refresh(now_secs()) {
        return Ok(token);
    }
    let refreshed = tokio::task::spawn_blocking(move || {
        let response = super::auth::refresh(&token.client_id, &token.refresh_token)
            .map_err(|e| e.to_string())?;
        StoredToken::from_response(
            &token.client_id,
            response,
            Some(&token.refresh_token.clone()),
            now_secs(),
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("token refresh task failed: {e}"))??;
    token = refreshed;
    if let Some(store) = store {
        let _ = store.save(Slot::Playback, token.clone(), generation);
    }
    Ok(token)
}

async fn connect_engine(
    config: &EngineConfig,
    token: &StoredToken,
    events: &Sender<EngineEvent>,
    internal: &tokio::sync::mpsc::UnboundedSender<BridgeCommand>,
    state: &Arc<Mutex<EngineState>>,
) -> EngineResult<Engine> {
    let cache = config.open_cache()?;
    let notify = notify_bridge(events.clone(), internal.clone(), Arc::clone(state));
    let credentials = librespot_credentials(token);
    match tokio::time::timeout(
        CONNECT_TIMEOUT,
        Engine::connect(config, credentials, cache, notify),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err("Connecting to Spotify timed out".to_string()),
    }
}

async fn worker_loop(
    mut commands: tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>,
    internal: tokio::sync::mpsc::UnboundedSender<BridgeCommand>,
    config: EngineConfig,
    events: Sender<EngineEvent>,
    state: Arc<Mutex<EngineState>>,
) {
    let mut engine: Option<Engine> = None;
    let mut token: Option<StoredToken> = None;
    let mut store: Option<Arc<dyn CredentialStore>> = None;
    let mut generation: u64 = 0;
    while let Some(command) = commands.recv().await {
        match command {
            BridgeCommand::Shutdown => {
                if let Some(engine) = engine.take() {
                    engine.shutdown();
                }
                break;
            }
            BridgeCommand::Connect {
                token: new_token,
                store: new_store,
                generation: new_generation,
            } => {
                if let Some(old) = engine.take() {
                    old.shutdown();
                }
                token = Some(new_token);
                store = new_store;
                generation = new_generation;
                match fresh_token(token.clone().expect("just set"), &store, generation).await {
                    Ok(fresh) => {
                        token = Some(fresh.clone());
                        match connect_engine(&config, &fresh, &events, &internal, &state).await {
                            Ok(connected) => engine = Some(connected),
                            Err(message) => fail(&events, &state, message),
                        }
                    }
                    Err(message) => fail(&events, &state, message),
                }
            }
            BridgeCommand::Command(player_command) => match &engine {
                Some(engine) => {
                    if let Err(message) = engine.command(player_command) {
                        fail(&events, &state, message);
                    }
                }
                None => fail(
                    &events,
                    &state,
                    "engine de playback não conectado".to_string(),
                ),
            },
            BridgeCommand::SessionEnded => {
                // One reconnect attempt with the interrupted track, if
                // any. No backoff loop: a failure surfaces as `Failed`
                // and the session can be restored by connecting again.
                let interrupted = engine.as_ref().and_then(|e| e.snapshot().interrupted());
                if let Some(old) = engine.take() {
                    old.shutdown();
                }
                let Some(current) = token.clone() else {
                    continue;
                };
                match fresh_token(current, &store, generation).await {
                    Ok(fresh) => {
                        token = Some(fresh.clone());
                        match connect_engine(&config, &fresh, &events, &internal, &state).await {
                            Ok(connected) => {
                                engine = Some(connected);
                                if let Some(pickup) = interrupted {
                                    let spec = LoadSpec {
                                        uris: vec![pickup.uri],
                                        position_ms: pickup.position_ms,
                                        play: pickup.playing,
                                        ..LoadSpec::default()
                                    };
                                    if let Err(message) = engine
                                        .as_ref()
                                        .expect("just connected")
                                        .command(PlayerCommand::Load(spec))
                                    {
                                        fail(&events, &state, message);
                                    }
                                }
                            }
                            Err(message) => fail(&events, &state, message),
                        }
                    }
                    Err(message) => fail(&events, &state, message),
                }
            }
        }
    }
}

/// Per-OS config directory for Rusfty (`credentials/`, `cache/`).
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(base).join("rusfty"))
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/rusfty"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("rusfty"));
        }
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join(".config/rusfty"))
    }
}

/// The credential store for durable grants (issue #3; see
/// `credentials.rs`): the OS keyring (`OsKeyringStore`) is preferred.
/// Fall back to the 0600 `FileStore` under the Rusfty config dir ONLY
/// when creating the OS-keyring store fails at runtime — so boot does
/// not break on a machine without a usable system keyring, and grants
/// already saved in the file during the transition stay reachable in
/// exactly that case. When the keyring opens, an older grant that
/// exists only in the file is NOT migrated silently: `load` misses it
/// and the user signs in again (documented limit in
/// `docs/native-client.md`).
pub fn playback_store() -> Option<Arc<dyn CredentialStore>> {
    match OsKeyringStore::new() {
        Ok(store) => Some(Arc::new(store)),
        Err(_) => {
            let dir = config_dir()?;
            Some(Arc::new(FileStore::new(dir.join("credentials"))))
        }
    }
}

/// Spawn the engine worker and connect it with `token`, persisting
/// refreshes through `store` under `generation`.
pub fn spawn_connected(
    token: StoredToken,
    store: Arc<dyn CredentialStore>,
    generation: u64,
) -> Option<PlayerHandle> {
    let dir = config_dir()?;
    let handle = PlayerHandle::spawn(EngineConfig::new(dir.join("cache")));
    handle.connect(token, Some(store), generation);
    Some(handle)
}

/// Restore a saved playback grant from the credential store (OS
/// keyring, with the file fallback of [`playback_store`]) and start
/// the engine on its worker thread. `None` when there is no saved
/// grant: the app then stays fully local, as before.
pub fn restore_handle() -> Option<PlayerHandle> {
    let store = playback_store()?;
    let lease = store.load(Slot::Playback)?;
    spawn_connected(lease.token, store, lease.generation)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn synthetic_token(expires_at: u64) -> StoredToken {
        StoredToken {
            client_id: "sintetico".into(),
            access_token: "access-sintetico".into(),
            refresh_token: "refresh-sintetico".into(),
            expires_at,
            scope: "streaming".into(),
        }
    }

    fn remote_track(id: &str) -> domain::Track {
        let mut track = domain::Track::local(PathBuf::from(format!("{id}.mp3")));
        track.local_path = None;
        track.uri = domain::Uri::parse(&format!("spotify:track:{id}"));
        track
    }

    #[test]
    fn from_queue_maps_remote_rows_and_rejects_local_selection() {
        let queue = domain::Queue {
            items: vec![
                domain::Track::local(PathBuf::from("local.mp3")),
                remote_track("aaaaaaaaaaaaaaaaaaaaaa"),
                remote_track("bbbbbbbbbbbbbbbbbbbbbb"),
            ],
            current: Some(2),
        };
        let spec = LoadSpec::from_queue(&queue, 2, true).expect("remote selection loads");
        assert_eq!(
            spec.uris,
            vec![
                "spotify:track:aaaaaaaaaaaaaaaaaaaaaa",
                "spotify:track:bbbbbbbbbbbbbbbbbbbbbb",
            ]
        );
        assert_eq!(spec.offset_index, Some(1));
        assert!(spec.play);
        assert!(LoadSpec::from_queue(&queue, 0, true).is_none());
        assert!(LoadSpec::from_queue(&queue, 9, true).is_none());
    }

    #[test]
    fn context_options_retain_current_repeat_unless_overridden() {
        fn options_of(spec: &LoadSpec, current: RepeatMode) -> (bool, bool, bool) {
            match spec.context_options(current) {
                LoadContextOptions::Options(options) => {
                    (options.shuffle, options.repeat, options.repeat_track)
                }
                LoadContextOptions::Autoplay => panic!("expected explicit options"),
            }
        }
        let mut spec = LoadSpec::default();
        assert_eq!(options_of(&spec, RepeatMode::Track), (false, false, true));
        spec.repeat = Some(RepeatMode::Context);
        spec.shuffle = Some(true);
        assert_eq!(options_of(&spec, RepeatMode::Track), (true, true, false));
        spec.autoplay = true;
        assert!(matches!(
            spec.context_options(RepeatMode::Track),
            LoadContextOptions::Autoplay
        ));
    }

    fn spotify_track_uri() -> SpotifyUri {
        SpotifyUri::Track {
            id: librespot_core::SpotifyId::from_base62("4uLU6hMCjMI75M1A2tKUQC").unwrap(),
        }
    }

    #[test]
    fn apply_event_folds_transport_and_position() {
        let mut state = EngineState {
            track: Some(EngineTrack {
                uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
                duration_ms: 200_000,
                ..EngineTrack::default()
            }),
            ..EngineState::default()
        };
        assert!(apply_event(
            &mut state,
            PlayerEvent::Playing {
                play_request_id: 1,
                track_id: spotify_track_uri(),
                position_ms: 5_000,
            }
        ));
        assert_eq!(state.playback, Playback::Playing);
        // Interpolated from wall-clock elapsed while playing, so the
        // exact millisecond is racy; the position only advances.
        assert!((5_000..5_100).contains(&state.position_now()));
        assert!(state.position_at.is_some());

        assert!(apply_event(
            &mut state,
            PlayerEvent::Paused {
                play_request_id: 1,
                track_id: spotify_track_uri(),
                position_ms: 7_500,
            }
        ));
        assert_eq!(state.playback, Playback::Paused);
        assert_eq!(state.position_now(), 7_500);
        assert!(state.position_at.is_none());

        assert!(apply_event(
            &mut state,
            PlayerEvent::Seeked {
                play_request_id: 1,
                track_id: spotify_track_uri(),
                position_ms: 9_000,
            }
        ));
        assert_eq!(state.position_ms, 9_000);
        assert_eq!(state.seek_sequence, 1);

        assert!(apply_event(
            &mut state,
            PlayerEvent::Unavailable {
                play_request_id: 1,
                track_id: spotify_track_uri(),
            }
        ));
        assert!(
            state
                .error
                .as_deref()
                .unwrap()
                .contains("spotify:track:4uLU6hMCjMI75M1A2tKUQC")
        );
    }

    #[test]
    fn position_now_interpolates_and_caps_at_duration() {
        let mut state = EngineState {
            track: Some(EngineTrack {
                duration_ms: 10_000,
                ..EngineTrack::default()
            }),
            playback: Playback::Playing,
            position_ms: 9_500,
            position_at: Some(Instant::now() - Duration::from_secs(2)),
            ..EngineState::default()
        };
        assert_eq!(state.position_now(), 10_000);
        state.position_at = Some(Instant::now() - Duration::from_millis(100));
        state.position_ms = 1_000;
        assert!((1_050..=1_200).contains(&state.position_now()));
    }

    #[test]
    fn to_domain_maps_current_pause_and_repeat() {
        let state = EngineState {
            track: Some(EngineTrack {
                uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
                duration_ms: 60_000,
                ..EngineTrack::default()
            }),
            playback: Playback::Paused,
            position_ms: 12_000,
            shuffle: true,
            repeat: RepeatMode::Track,
            ..EngineState::default()
        };
        let domain = state.to_domain();
        assert_eq!(
            domain.current.as_ref().map(|u| u.as_str()),
            Some("spotify:track:4uLU6hMCjMI75M1A2tKUQC")
        );
        assert_eq!(domain.position_ms, 12_000);
        assert!(domain.paused);
        assert!(domain.shuffle);
        assert_eq!(domain.repeat, domain::RepeatMode::One);
        assert_eq!(
            RepeatMode::from(domain::RepeatMode::All),
            RepeatMode::Context
        );
    }

    #[test]
    fn interrupted_only_when_active() {
        let playing = EngineState {
            track: Some(EngineTrack {
                uri: "spotify:track:x".into(),
                ..EngineTrack::default()
            }),
            playback: Playback::Playing,
            position_ms: 42,
            ..EngineState::default()
        };
        assert_eq!(
            playing.interrupted(),
            Some(Interrupted {
                uri: "spotify:track:x".into(),
                position_ms: 42,
                playing: true,
            })
        );
        let stopped = EngineState {
            playback: Playback::Stopped,
            ..playing.clone()
        };
        assert_eq!(stopped.interrupted(), None);
        assert!(!stopped.is_active());
        assert!(playing.is_active());
    }

    #[test]
    fn session_ended_keeps_playing_song_unless_shutting_down() {
        let mut state = EngineState {
            playback: Playback::Playing,
            connected: true,
            ..EngineState::default()
        };
        session_ended(&mut state, false);
        assert!(!state.connected);
        assert_eq!(state.playback, Playback::Playing);
        session_ended(&mut state, true);
        assert_eq!(state.playback, Playback::Stopped);
    }

    #[test]
    fn cover_urls_pick_largest_and_small() {
        let covers = vec![
            ("big".to_string(), 640),
            ("small".to_string(), 64),
            ("tiny".to_string(), 32),
        ];
        assert_eq!(
            cover_urls(covers),
            (Some("big".into()), Some("small".into()))
        );
        assert_eq!(cover_urls(Vec::new()), (None, None));
        // No cover ≥64px: the smallest stands in for the small slot.
        assert_eq!(
            cover_urls(vec![("only".to_string(), 32)]),
            (Some("only".into()), Some("only".into()))
        );
    }

    #[test]
    fn local_track_maps_metadata_fields() {
        let item = AudioItem {
            track_id: spotify_track_uri(),
            uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
            files: librespot_metadata::audio::AudioFiles(HashMap::new()),
            name: "Sintética".into(),
            covers: vec![librespot_metadata::audio::item::CoverImage {
                url: "https://img/big".into(),
                size: librespot_metadata::image::ImageSize::LARGE,
                width: 640,
                height: 640,
            }],
            language: Vec::new(),
            duration_ms: 123_456,
            is_explicit: false,
            availability: Ok(()),
            alternatives: None,
            unique_fields: UniqueFields::Track {
                artists: librespot_metadata::artist::ArtistsWithRole(Vec::new()),
                album: "Álbum Sintético".into(),
                album_artists: Vec::new(),
                popularity: 0,
                number: 0,
                disc_number: 0,
            },
        };
        let track = local_track(&item);
        assert_eq!(track.title, "Sintética");
        assert_eq!(track.album, "Álbum Sintético");
        assert_eq!(track.duration_ms, 123_456);
        assert_eq!(track.art_url.as_deref(), Some("https://img/big"));
        assert!(!track.is_episode);
        let domain_track = track.to_domain();
        assert_eq!(domain_track.duration_ms, Some(123_456));
        assert_eq!(domain_track.album.as_deref(), Some("Álbum Sintético"));
    }

    #[test]
    fn librespot_credentials_carry_only_the_access_token() {
        let token = synthetic_token(9_999_999_999);
        let credentials = librespot_credentials(&token);
        assert_eq!(credentials.username, None);
        assert_eq!(credentials.auth_data, b"access-sintetico");
        assert_eq!(
            credentials.auth_type,
            librespot_protocol::authentication::AuthenticationType::AUTHENTICATION_SPOTIFY_TOKEN
        );
    }

    #[test]
    fn device_id_is_stable_sha1_of_name() {
        let mut config = EngineConfig::new(PathBuf::from("/tmp/rusfty-cache"));
        let first = config.device_id();
        assert_eq!(first.len(), 40);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(first, config.device_id());
        config.device_name = "Other".into();
        assert_ne!(first, config.device_id());
    }

    #[test]
    fn cluster_position_detects_seeks_only() {
        let before = ClusterPosition {
            at_ms: 1_000.0,
            position_ms: 10_000.0,
            rate: 1.0,
        };
        // Played on 2s: in place, no seek.
        assert!(!before.jumped_to(&ClusterPosition {
            at_ms: 3_000.0,
            position_ms: 12_000.0,
            rate: 1.0,
        }));
        // Jumped 30s ahead of where playing would have put it: a seek.
        assert!(before.jumped_to(&ClusterPosition {
            at_ms: 3_000.0,
            position_ms: 42_000.0,
            rate: 1.0,
        }));
        // Paused (rate 0): same position later is no jump.
        let paused = ClusterPosition {
            at_ms: 1_000.0,
            position_ms: 10_000.0,
            rate: 0.0,
        };
        assert!(!paused.jumped_to(&ClusterPosition {
            at_ms: 9_000.0,
            position_ms: 10_000.0,
            rate: 0.0,
        }));
    }

    #[test]
    fn unavailable_before_connect_fails_fast_without_network() {
        // The bridge wiring (thread + channels) is exercised with no
        // credentials: a transport command must come back as a Failed
        // event, and shutdown must join the worker promptly.
        let dir = std::env::temp_dir().join(format!("rusfty-player-test-{}", std::process::id()));
        let mut handle = PlayerHandle::spawn(EngineConfig::new(dir.clone()));
        handle.toggle();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut failed = None;
        while Instant::now() < deadline {
            for event in handle.poll_events() {
                if let EngineEvent::Failed(message) = event {
                    failed = Some(message);
                }
            }
            if failed.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let message = failed.expect("command before connect must fail explicitly");
        assert!(message.contains("não conectado"), "got: {message}");
        assert!(handle.snapshot().error.is_some());
        handle.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
