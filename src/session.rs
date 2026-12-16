//! Local session persistence (issue #13): the queue of local files,
//! the current selection, the volume and the extension toggles, as
//! JSON in the OS config directory.
//!
//! This file holds **no credential material by design**: there is no
//! token/grant/secret field in [`SessionState`] or in the saved JSON.
//! Playback grants stay in the credential store (`native::credentials`);
//! remote tracks never enter this file — only local paths are saved,
//! and the native/engine session is never persisted here.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::domain::{Queue, Track};

/// On-disk format version. Unknown versions are rejected on load so a
/// newer Rusfty's file never gets silently misread by this one.
pub const SESSION_VERSION: u32 = 1;

/// Serializable snapshot of the local player session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    pub version: u32,
    /// Local file paths, in queue order. Remote tracks are excluded.
    pub queue: Vec<PathBuf>,
    /// Index of the current selection *within `queue`* (the saved
    /// local list), or `None` when there is none / it was remote.
    pub current: Option<usize>,
    pub volume: Option<u8>,
    pub keyboard_shortcuts: bool,
    pub auto_skip_short: bool,
}

impl SessionState {
    /// Build a snapshot from the live queue + settings, keeping only
    /// local items. The current index is remapped into the filtered
    /// list: a local current keeps its relative position among the
    /// locals; a remote (or out-of-bounds) current becomes `None`.
    pub fn capture(
        queue: &Queue,
        volume: Option<u8>,
        keyboard_shortcuts: bool,
        auto_skip_short: bool,
    ) -> Self {
        let mut saved: Vec<PathBuf> = Vec::new();
        let mut current = None;
        for (index, track) in queue.items.iter().enumerate() {
            let Some(path) = &track.local_path else {
                continue;
            };
            if queue.current == Some(index) {
                current = Some(saved.len());
            }
            saved.push(path.clone());
        }
        Self {
            version: SESSION_VERSION,
            queue: saved,
            current,
            volume,
            keyboard_shortcuts,
            auto_skip_short,
        }
    }

    /// Rebuild a queue from this snapshot, keeping only paths that
    /// still exist as files.
    ///
    /// Current remapping (never panics on a stale index):
    /// - resulting queue empty → `None`;
    /// - saved current item survived → its new index;
    /// - saved current item is gone → the index that the surviving
    ///   items before it occupy, clamped to the last item (i.e. the
    ///   successor that slid into its place, or the new last item —
    ///   the same rule as `Queue::remove`);
    /// - no saved current → `None`.
    pub fn apply(&self) -> (Queue, Option<usize>) {
        let mut items: Vec<Track> = Vec::new();
        let mut remapped: Option<usize> = None;
        // Survivors strictly before the saved current position; used
        // as the clamp anchor when the saved current itself is gone.
        let saved_current = self.current;
        let mut survivors_before_current = 0usize;
        for (index, path) in self.queue.iter().enumerate() {
            if Some(index) == saved_current {
                if path.is_file() {
                    // Its slot in the rebuilt queue is the next push.
                    remapped = Some(items.len());
                } else {
                    survivors_before_current = items.len();
                }
            } else if saved_current.is_some_and(|current| index < current) && path.is_file() {
                survivors_before_current += 1;
            }
            if path.is_file() {
                items.push(Track::local(path.clone()));
            }
        }
        let current = if items.is_empty() {
            None
        } else if remapped.is_some() {
            remapped
        } else {
            saved_current.map(|_| survivors_before_current.min(items.len() - 1))
        };
        let queue = Queue { items, current };
        (queue, current)
    }
}

#[derive(Debug)]
pub enum SessionError {
    Io(std::io::Error),
    /// The file exists but is not a valid session snapshot (bad JSON,
    /// wrong shape, ...).
    Corrupt(String),
    /// The file was written by a different format version.
    UnsupportedVersion(u32),
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "erro de E/S ao acessar a sessão local: {error}"),
            Self::Corrupt(detail) => {
                write!(formatter, "sessão local salva está corrompida: {detail}")
            }
            Self::UnsupportedVersion(version) => write!(
                formatter,
                "versão {version} da sessão local não é suportada por este Rusfty"
            ),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Corrupt(_) | Self::UnsupportedVersion(_) => None,
        }
    }
}

impl From<std::io::Error> for SessionError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Default location of the session file, in the per-OS config dir
/// already used by the credential store / engine (`native::player`).
pub fn default_path() -> Option<PathBuf> {
    crate::native::player::config_dir().map(|dir| dir.join("session.json"))
}

/// Load a snapshot. A missing file is `Ok(None)` (first run); a
/// corrupt file or an unknown version is a typed `Err` — the caller
/// surfaces it and starts empty, never panicking.
pub fn load(path: &Path) -> Result<Option<SessionState>, SessionError> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(SessionError::Io(error)),
    };
    let state: SessionState =
        serde_json::from_str(&contents).map_err(|e| SessionError::Corrupt(e.to_string()))?;
    if state.version != SESSION_VERSION {
        return Err(SessionError::UnsupportedVersion(state.version));
    }
    Ok(Some(state))
}

/// Save a snapshot, creating parent directories. The write is atomic
/// enough for a crash mid-save: the JSON goes to a temporary file in
/// the same directory and is renamed over the target, so a torn write
/// never leaves a half-written `session.json` behind.
pub fn save(path: &Path, state: &SessionState) -> Result<(), SessionError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let contents = serde_json::to_string_pretty(state)
        .map_err(|e| SessionError::Corrupt(format!("serialização da sessão: {e}")))?;
    let temp = temp_path_for(path);
    if let Err(error) = fs::write(&temp, contents) {
        let _ = fs::remove_file(&temp);
        return Err(SessionError::Io(error));
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(SessionError::Io(error));
    }
    Ok(())
}

fn temp_path_for(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session.json".to_owned());
    let temp_name = format!(".{file_name}.tmp-{}", std::process::id());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Uri;

    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rusfty-session-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, b"sintetico").unwrap();
        path
    }

    fn remote_track() -> Track {
        Track {
            uri: Uri::parse("spotify:track:remota-sintetica"),
            title: "Remota sintética".into(),
            artists: Vec::new(),
            album: None,
            duration_ms: Some(180_000),
            local_path: None,
        }
    }

    #[test]
    fn save_load_roundtrip_and_missing_file() {
        let dir = test_dir("roundtrip");
        let path = dir.join("sub").join("session.json");
        // Absent (including absent parent dir) -> Ok(None).
        assert_eq!(load(&path).unwrap(), None);

        let state = SessionState {
            version: SESSION_VERSION,
            queue: vec![PathBuf::from("/tmp/a.mp3"), PathBuf::from("/tmp/b.mp3")],
            current: Some(1),
            volume: Some(42),
            keyboard_shortcuts: false,
            auto_skip_short: true,
        };
        save(&path, &state).unwrap();
        assert_eq!(load(&path).unwrap(), Some(state));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_json_and_unknown_version_are_typed_errors() {
        let dir = test_dir("corrupt");
        let path = dir.join("session.json");

        fs::write(&path, "{ isto não é json").unwrap();
        assert!(matches!(load(&path), Err(SessionError::Corrupt(_))));

        fs::write(
            &path,
            r#"{"version":999,"queue":[],"current":null,"volume":null,"keyboard_shortcuts":true,"auto_skip_short":false}"#,
        )
        .unwrap();
        assert!(matches!(
            load(&path),
            Err(SessionError::UnsupportedVersion(999))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_json_has_no_secret_shaped_keys() {
        let dir = test_dir("secret-keys");
        let path = dir.join("session.json");
        let state = SessionState {
            version: SESSION_VERSION,
            queue: vec![PathBuf::from("/tmp/a.mp3")],
            current: Some(0),
            volume: Some(10),
            keyboard_shortcuts: true,
            auto_skip_short: false,
        };
        save(&path, &state).unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&contents).unwrap();
        let object = value.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort();
        // Exactly the local-session fields, nothing credential-shaped.
        assert_eq!(
            keys,
            [
                "auto_skip_short",
                "current",
                "keyboard_shortcuts",
                "queue",
                "version",
                "volume"
            ]
        );
        for forbidden in [
            "token",
            "secret",
            "refresh",
            "grant",
            "credential",
            "password",
        ] {
            assert!(
                !contents.to_lowercase().contains(forbidden),
                "JSON da sessão não pode conter {forbidden:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_filters_remote_tracks_and_remaps_current() {
        let queue = Queue {
            items: vec![
                Track::local(PathBuf::from("/tmp/a.mp3")),
                remote_track(),
                Track::local(PathBuf::from("/tmp/b.mp3")),
                Track::local(PathBuf::from("/tmp/c.mp3")),
            ],
            current: Some(2),
        };
        let state = SessionState::capture(&queue, Some(70), true, false);
        assert_eq!(
            state.queue,
            [
                PathBuf::from("/tmp/a.mp3"),
                PathBuf::from("/tmp/b.mp3"),
                PathBuf::from("/tmp/c.mp3")
            ]
        );
        assert_eq!(state.current, Some(1)); // b.mp3 among the locals
        assert_eq!(state.version, SESSION_VERSION);

        // A remote current does not carry over into the local session.
        let queue = Queue {
            current: Some(1),
            ..queue
        };
        let state = SessionState::capture(&queue, None, false, true);
        assert_eq!(state.current, None);
        assert_eq!(state.volume, None);
        assert!(!state.keyboard_shortcuts && state.auto_skip_short);
    }

    #[test]
    fn apply_drops_missing_files_and_remaps_or_clamps_current() {
        let dir = test_dir("apply");
        let a = touch(&dir, "a.mp3");
        let b = touch(&dir, "b.mp3");
        let c = touch(&dir, "c.mp3");
        let gone = dir.join("sumiu.mp3");

        // Current survives, an earlier file is gone: index shifts down.
        let state = SessionState {
            version: SESSION_VERSION,
            queue: vec![gone.clone(), a.clone(), b.clone(), c.clone()],
            current: Some(2),
            volume: Some(50),
            keyboard_shortcuts: true,
            auto_skip_short: false,
        };
        let (queue, current) = state.apply();
        assert_eq!(queue.items.len(), 3);
        assert_eq!(current, Some(1));
        assert_eq!(queue.current, current);
        assert_eq!(queue.items[1].local_path.as_deref(), Some(b.as_path()));

        // Saved current itself is gone: clamp to the successor that
        // slid into its place.
        let state = SessionState {
            queue: vec![a.clone(), gone.clone(), b.clone()],
            current: Some(1),
            ..state
        };
        let (queue, current) = state.apply();
        assert_eq!(queue.items.len(), 2);
        assert_eq!(current, Some(1));
        assert_eq!(queue.items[1].local_path.as_deref(), Some(b.as_path()));

        // Saved current gone and it was last: clamp to the new last.
        let state = SessionState {
            queue: vec![a.clone(), b.clone(), gone.clone()],
            current: Some(2),
            ..state
        };
        let (queue, current) = state.apply();
        assert_eq!(current, Some(1));
        assert_eq!(queue.items[1].local_path.as_deref(), Some(b.as_path()));

        // Everything gone: empty queue, no current, no panic.
        let state = SessionState {
            queue: vec![gone.clone()],
            current: Some(0),
            ..state
        };
        let (queue, current) = state.apply();
        assert!(queue.items.is_empty());
        assert_eq!(current, None);
        assert_eq!(queue.current, None);

        // Out-of-range saved current clamps instead of panicking.
        let state = SessionState {
            queue: vec![a.clone(), b.clone()],
            current: Some(99),
            ..state
        };
        let (queue, current) = state.apply();
        assert_eq!(current, Some(1));
        assert_eq!(queue.items.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
