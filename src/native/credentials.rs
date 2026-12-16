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
//! `OsKeyringStore` (issue #3) is the production store: the OS credential
//! store via the `keyring` crate (Secret Service on Linux, Credential
//! Manager on Windows, Keychain on macOS), service `rusfty`, account =
//! [`Slot::name`], value = the same JSON the `FileStore` writes.
//! `FileStore` (0600 JSON) remains the documented fallback for development
//! and fixtures, and for the runtime path where creating the OS-keyring
//! store fails (`player::playback_store`). The generation counter of
//! every store here is in-process only (`AtomicU64`): it rejects writes
//! made against a pre-sign-out generation within this process; it does
//! not coordinate separate processes or store instances.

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
/// Development/fixture use, and the runtime fallback when creating
/// [`OsKeyringStore`] fails — production persistence is the OS keystore.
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

/// OS credential store via the `keyring` crate (issue #3): service
/// `rusfty`, account = [`Slot::name`], value = the JSON serialization of
/// [`StoredToken`] (the same format `FileStore` writes).
///
/// Entries are created lazily per slot and cached, and every operation
/// runs under a mutex: the `keyring` crate warns that concurrent access
/// to the same credential from several threads can fail on some
/// platform stores (Windows, Linux secret-service), and this store is
/// shared between the UI, login and player threads. Platform errors
/// become [`StoreError::Io`] on save (and a creation error from
/// [`OsKeyringStore::new`]); `load` has no `Result` in the trait, so it
/// reports any failure — missing entry, locked store, undecodable
/// JSON — as `None`, exactly like `FileStore` treats an unreadable file.
/// The generation counter is in-process only, like `MemoryStore`'s.
pub struct OsKeyringStore {
    entries: Mutex<HashMap<Slot, keyring::Entry>>,
    generation: AtomicU64,
    make_entry: fn(Slot) -> Result<keyring::Entry, keyring::Error>,
}

/// Service name under which every slot is stored in the OS keyring.
const OS_KEYRING_SERVICE: &str = "rusfty";

impl OsKeyringStore {
    /// Create the store, probing entry creation for the playback slot.
    /// `keyring::Entry::new` validates the service/account identity
    /// against the platform store builder; a failure here is the
    /// runtime signal `player::playback_store` uses to fall back to
    /// `FileStore`. Later platform failures (e.g. a locked or absent
    /// secret-service) surface on `save` as [`StoreError::Io`].
    pub fn new() -> Result<Self, StoreError> {
        Self::with_entry_factory(|slot| keyring::Entry::new(OS_KEYRING_SERVICE, slot.name()))
    }

    fn with_entry_factory(
        make_entry: fn(Slot) -> Result<keyring::Entry, keyring::Error>,
    ) -> Result<Self, StoreError> {
        let probe = make_entry(Slot::Playback).map_err(|error| {
            StoreError::Io(format!(
                "failed to create entry in the OS keyring (service '{OS_KEYRING_SERVICE}'): {error}"
            ))
        })?;
        let mut entries = HashMap::new();
        entries.insert(Slot::Playback, probe);
        Ok(Self {
            entries: Mutex::new(entries),
            generation: AtomicU64::new(0),
            make_entry,
        })
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, HashMap<Slot, keyring::Entry>> {
        // Recover a poisoned lock instead of panicking: the map may be
        // inconsistent only if a thread panicked mid-insert, and losing
        // the cached entries just recreates them on next use.
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn cached_entry(
    entries: &mut HashMap<Slot, keyring::Entry>,
    make_entry: fn(Slot) -> Result<keyring::Entry, keyring::Error>,
    slot: Slot,
) -> Result<&keyring::Entry, StoreError> {
    use std::collections::hash_map::Entry;
    match entries.entry(slot) {
        Entry::Occupied(occupied) => Ok(occupied.into_mut()),
        Entry::Vacant(vacant) => {
            let entry = make_entry(slot).map_err(|error| {
                StoreError::Io(format!(
                    "failed to create entry for slot '{}' in the OS keyring (service '{OS_KEYRING_SERVICE}'): {error}",
                    slot.name()
                ))
            })?;
            Ok(vacant.insert(entry))
        }
    }
}

impl CredentialStore for OsKeyringStore {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn load(&self, slot: Slot) -> Option<Lease> {
        let mut entries = self.lock_entries();
        let entry = cached_entry(&mut entries, self.make_entry, slot).ok()?;
        let text = entry.get_password().ok()?;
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
        let text = serde_json::to_string(&token).map_err(|e| StoreError::Io(e.to_string()))?;
        let mut entries = self.lock_entries();
        let entry = cached_entry(&mut entries, self.make_entry, slot)?;
        entry.set_password(&text).map_err(|error| {
            StoreError::Io(format!(
                "failed to save slot '{}' in the OS keyring (service '{OS_KEYRING_SERVICE}'): {error}",
                slot.name()
            ))
        })
    }

    fn delete(&self, slot: Slot) {
        let mut entries = self.lock_entries();
        // Create the entry when absent so sign-out on a fresh instance
        // still deletes a grant written by an earlier process.
        if let Ok(entry) = cached_entry(&mut entries, self.make_entry, slot) {
            let _ = entry.delete_credential();
        }
        entries.remove(&slot);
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

    /// Store over the `keyring` crate's mock credential store (checked in
    /// the keyring 3.6.3 source: `keyring::mock::MockCredential`, always
    /// available, no feature flag). Each entry the factory builds is a
    /// fresh empty mock; `OsKeyringStore` caches one per slot, which is
    /// what makes the save/load round-trip work against the mock.
    fn mock_os_store() -> OsKeyringStore {
        OsKeyringStore::with_entry_factory(|_| {
            Ok(keyring::Entry::new_with_credential(Box::new(
                keyring::mock::MockCredential::default(),
            )))
        })
        .expect("mock entry creation")
    }

    #[test]
    fn os_keyring_store_roundtrips_and_rejects_stale_writes() {
        let store = mock_os_store();
        let generation = store.generation();
        store
            .save(Slot::Playback, synthetic_token(), generation)
            .unwrap();
        let mut personal = synthetic_token();
        personal.access_token = "access-pessoal".into();
        store.save(Slot::Personal, personal, generation).unwrap();

        let lease = store.load(Slot::Playback).expect("grant stored");
        assert_eq!(lease.token.access_token, "access-sintetico");
        assert_eq!(lease.generation, generation);
        // Slots are distinct accounts: the personal grant is independent.
        let lease = store.load(Slot::Personal).expect("personal grant stored");
        assert_eq!(lease.token.access_token, "access-pessoal");

        store.delete(Slot::Playback);
        assert!(store.load(Slot::Playback).is_none());
        assert!(store.load(Slot::Personal).is_some());
        let stale = store.save(Slot::Playback, synthetic_token(), generation);
        assert!(matches!(stale, Err(StoreError::StaleGeneration { .. })));
    }

    #[test]
    fn os_keyring_store_maps_platform_errors_to_io_without_panicking() {
        let store = mock_os_store();
        let generation = store.generation();
        {
            let entries = store.lock_entries();
            let entry = entries.get(&Slot::Playback).expect("probe entry cached");
            let mock: &keyring::mock::MockCredential = entry
                .get_credential()
                .downcast_ref()
                .expect("mock credential");
            mock.set_error(keyring::Error::Invalid(
                "mock".into(),
                "falha simulada".into(),
            ));
        }
        match store.save(Slot::Playback, synthetic_token(), generation) {
            Err(StoreError::Io(message)) => {
                assert!(message.contains("falha simulada"), "{message}");
            }
            other => panic!("expected Io error, got {other:?}"),
        }
        // The mock clears the injected error after one call: a retry
        // goes through and the grant loads back.
        store
            .save(Slot::Playback, synthetic_token(), generation)
            .unwrap();
        assert!(store.load(Slot::Playback).is_some());
    }

    #[test]
    fn os_keyring_store_creation_failure_is_an_io_error() {
        // The failure `player::playback_store` falls back to FileStore on.
        match OsKeyringStore::with_entry_factory(|_| {
            Err(keyring::Error::Invalid(
                "service".into(),
                "criação simulada".into(),
            ))
        }) {
            Err(StoreError::Io(message)) => {
                assert!(message.contains("criação simulada"), "{message}");
            }
            Err(other) => panic!("expected Io error, got {other:?}"),
            Ok(_) => panic!("expected Io error, got a created store"),
        }
    }
}
