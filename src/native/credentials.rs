//! Protected storage for durable Spotify grants.
//!
//! Adapted from spotifast `src/credentials.rs` (MIT, (c) 2026 Carmine
//! Paolino — see THIRD_PARTY_LICENSES.md). The rule preserved from the
//! original: durable grants never go into ordinary state JSON; they live
//! behind a credential-store boundary. Improvements for the Rusfty host:
//! synchronous trait (no dedicated thread/channel machinery), only the
//! two slots the Rusfty actually uses, and a generation counter that
//! rejects writes made against a pre-sign-out generation.
//!
//! `FileStore` (0600 JSON) is a documented fallback for development and
//! fixtures only. Production persistence belongs in the OS credential
//! store (keyring/DPAPI/Keychain) behind the same trait — see issue #3.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use super::auth::StoredToken;

/// Where a grant lives. Names match the spotifast slot vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// Playback grant (desktop identity, `streaming` scope).
    Playback,
    /// Personal Web API grant (listener's own app).
    Personal,
}

impl Slot {
    pub fn name(self) -> &'static str {
        match self {
            Self::Playback => "playback",
            Self::Personal => "personal-web",
        }
    }
}

/// A stored grant plus the store generation it was read under. A save
/// carrying a stale generation is rejected after sign-out/sign-in churn,
/// so work from before the change cannot resurrect the old grant.
pub struct Lease {
    pub token: StoredToken,
    pub generation: u64,
}

#[derive(Debug)]
pub enum StoreError {
    StaleGeneration { expected: u64, got: u64 },
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleGeneration { expected, got } => write!(
                f,
                "credential store generation changed (expected {expected}, got {got}); re-read before saving"
            ),
            Self::Io(msg) => write!(f, "credential store I/O: {msg}"),
        }
    }
}

impl std::error::Error for StoreError {}

pub trait CredentialStore: Send + Sync {
    fn generation(&self) -> u64;
    fn load(&self, slot: Slot) -> Option<Lease>;
    /// Save only if `expected_generation` is still current.
    fn save(
        &self,
        slot: Slot,
        token: StoredToken,
        expected_generation: u64,
    ) -> Result<(), StoreError>;
    /// Remove the grant and bump the generation, invalidating leases.
    fn delete(&self, slot: Slot);
}

fn check_generation(current: u64, expected: u64) -> Result<(), StoreError> {
    if current != expected {
        return Err(StoreError::StaleGeneration {
            expected: current,
            got: expected,
        });
    }
    Ok(())
}

/// In-memory store for tests and ephemeral sessions (tokens never touch disk).
#[derive(Default)]
pub struct MemoryStore {
    tokens: Mutex<HashMap<Slot, StoredToken>>,
    generation: AtomicU64,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryStore {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn load(&self, slot: Slot) -> Option<Lease> {
        self.tokens
            .lock()
            .ok()?
            .get(&slot)
            .cloned()
            .map(|token| Lease {
                token,
                generation: self.generation(),
            })
    }

    fn save(
        &self,
        slot: Slot,
        token: StoredToken,
        expected_generation: u64,
    ) -> Result<(), StoreError> {
        check_generation(self.generation(), expected_generation)?;
        self.tokens
            .lock()
            .map_err(|_| StoreError::Io("store lock poisoned".into()))?
            .insert(slot, token);
        Ok(())
    }

    fn delete(&self, slot: Slot) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(&slot);
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

/// File-backed fallback: one JSON file per slot, owner-only on Unix.
/// Development/fixture use only — production belongs in the OS keystore.
pub struct FileStore {
    dir: PathBuf,
    generation: AtomicU64,
}

impl FileStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            generation: AtomicU64::new(0),
        }
    }

    fn path(&self, slot: Slot) -> PathBuf {
        self.dir.join(format!("{}.json", slot.name()))
    }
}

impl CredentialStore for FileStore {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn load(&self, slot: Slot) -> Option<Lease> {
        let text = std::fs::read_to_string(self.path(slot)).ok()?;
        let token: StoredToken = serde_json::from_str(&text).ok()?;
        Some(Lease {
            token,
            generation: self.generation(),
        })
    }

    fn save(
        &self,
        slot: Slot,
        token: StoredToken,
        expected_generation: u64,
    ) -> Result<(), StoreError> {
        check_generation(self.generation(), expected_generation)?;
        std::fs::create_dir_all(&self.dir).map_err(|e| StoreError::Io(e.to_string()))?;
        let text = serde_json::to_string(&token).map_err(|e| StoreError::Io(e.to_string()))?;
        let path = self.path(slot);
        write_private(&path, text.as_bytes()).map_err(|e| StoreError::Io(e.to_string()))
    }

    fn delete(&self, slot: Slot) {
        let _ = std::fs::remove_file(self.path(slot));
        self.generation.fetch_add(1, Ordering::SeqCst);
    }
}

fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    file.write_all(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_token() -> StoredToken {
        StoredToken {
            client_id: "sintetico".into(),
            access_token: "access-sintetico".into(),
            refresh_token: "refresh-sintetico".into(),
            expires_at: 9_999_999_999,
            scope: "streaming".into(),
        }
    }

    #[test]
    fn memory_store_roundtrips_and_rejects_stale_writes() {
        let store = MemoryStore::new();
        let generation = store.generation();
        store
            .save(Slot::Playback, synthetic_token(), generation)
            .unwrap();
        let lease = store.load(Slot::Playback).expect("grant stored");
        assert_eq!(lease.token.access_token, "access-sintetico");
        assert_eq!(lease.generation, generation);

        store.delete(Slot::Playback);
        assert!(store.load(Slot::Playback).is_none());
        let stale = store.save(Slot::Playback, synthetic_token(), generation);
        assert!(matches!(stale, Err(StoreError::StaleGeneration { .. })));
    }

    #[test]
    fn file_store_roundtrips_with_owner_only_permissions() {
        let dir =
            std::env::temp_dir().join(format!("rusfty-credentials-test-{}", std::process::id()));
        let store = FileStore::new(dir.clone());
        let generation = store.generation();
        store
            .save(Slot::Personal, synthetic_token(), generation)
            .unwrap();
        let lease = store.load(Slot::Personal).expect("grant stored");
        assert_eq!(lease.token.refresh_token, "refresh-sintetico");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("personal-web.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        store.delete(Slot::Personal);
        assert!(store.load(Slot::Personal).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
