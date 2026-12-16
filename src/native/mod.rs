//! Native-client protocol layer.
//!
//! This is the Rust counterpart of the reference client's native core
//! (CEF host process): authentication, access-point resolution, the
//! Connect/dealer channel, `spclient` metadata and HLS audio delivery.
//! It is deliberately not the public Web API.
//!
//! Endpoint constants below were observed as static strings in the
//! reference ELF (see `docs/reference.md`). Payloads, protobuf schemas
//! and challenge algorithms are not yet established; calls therefore
//! fail with [`NativeError::NotImplemented`] instead of guessing.

use crate::domain::{PlaybackState, Track, Uri};

pub mod apresolve;
pub mod auth;
pub mod client;
pub mod clienttoken;
pub mod credentials;
pub mod endpoints;
pub mod gateway;
pub mod http;
pub mod login;
pub mod models;
pub mod player;

#[derive(Debug)]
pub enum NativeError {
    NotImplemented(&'static str),
    Unauthenticated,
    Protocol(String),
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotImplemented(stage) => {
                write!(f, "protocolo nativo ainda não implementado: {stage}")
            }
            Self::Unauthenticated => write!(f, "sessão nativa não autenticada"),
            Self::Protocol(msg) => write!(f, "erro de protocolo nativo: {msg}"),
        }
    }
}

impl std::error::Error for NativeError {}

impl From<NativeError> for String {
    fn from(error: NativeError) -> Self {
        error.to_string()
    }
}

/// Credentials for the native login flow. Passwords/tokens must never be
/// logged or persisted in plaintext; storage belongs to the OS keystore.
#[derive(Clone)]
pub enum Credentials {
    UsernamePassword { username: String, password: String },
    OneTimeToken(String),
    StoredSession,
}

/// Stages of the native bootstrap, inferred from module/string evidence
/// in the reference binary. The runtime order must still be confirmed by
/// black-box observation of our own session (see `docs/native-client.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuthStage {
    #[default]
    Initial,
    ClientTokenChallenge,
    ClientTokenGranted,
    Login5Submit,
    Authenticated,
    AccessPointResolved,
    DealerConnected,
}

impl AuthStage {
    pub fn next(self) -> Option<Self> {
        Some(match self {
            Self::Initial => Self::ClientTokenChallenge,
            Self::ClientTokenChallenge => Self::ClientTokenGranted,
            Self::ClientTokenGranted => Self::Login5Submit,
            Self::Login5Submit => Self::Authenticated,
            Self::Authenticated => Self::AccessPointResolved,
            Self::AccessPointResolved => Self::DealerConnected,
            Self::DealerConnected => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub username: String,
    pub access_point: String,
}

pub trait NativeClient {
    fn authenticate(&mut self, credentials: &Credentials) -> Result<Session, NativeError>;
    fn search(&mut self, query: &str) -> Result<Vec<Track>, NativeError>;
    fn playlist(&mut self, uri: &Uri) -> Result<Vec<Track>, NativeError>;
    fn liked_songs_page(&mut self, offset: usize) -> Result<Vec<Track>, NativeError>;
    fn queue(&mut self) -> Result<Vec<Track>, NativeError>;
    fn playback_state(&mut self) -> Result<PlaybackState, NativeError>;
    fn play(&mut self, uri: &Uri) -> Result<(), NativeError>;
    fn pause(&mut self) -> Result<(), NativeError>;
    fn resume(&mut self) -> Result<(), NativeError>;
    fn next(&mut self) -> Result<(), NativeError>;
    fn previous(&mut self) -> Result<(), NativeError>;
    fn seek(&mut self, position_ms: u64) -> Result<(), NativeError>;
    fn set_volume(&mut self, percent: u8) -> Result<(), NativeError>;
}

/// Stub used until each protocol stage is established from observed
/// runtime behaviour. Every remote operation fails explicitly.
#[derive(Default)]
pub struct StubNativeClient {
    pub stage: AuthStage,
}

impl StubNativeClient {
    pub fn new() -> Self {
        Self {
            stage: AuthStage::Initial,
        }
    }
}

impl NativeClient for StubNativeClient {
    fn authenticate(&mut self, _credentials: &Credentials) -> Result<Session, NativeError> {
        Err(NativeError::NotImplemented(
            "clienttoken/login5 (ordem e payloads aguardando observação)",
        ))
    }

    fn search(&mut self, _query: &str) -> Result<Vec<Track>, NativeError> {
        Err(NativeError::NotImplemented("busca via spclient"))
    }

    fn playlist(&mut self, _uri: &Uri) -> Result<Vec<Track>, NativeError> {
        Err(NativeError::NotImplemented("playlist/v2 via spclient"))
    }

    fn liked_songs_page(&mut self, _offset: usize) -> Result<Vec<Track>, NativeError> {
        Err(NativeError::NotImplemented(
            "coleção do usuário via spclient",
        ))
    }

    fn queue(&mut self) -> Result<Vec<Track>, NativeError> {
        Err(NativeError::NotImplemented("fila via dealer/Connect"))
    }

    fn playback_state(&mut self) -> Result<PlaybackState, NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn play(&mut self, _uri: &Uri) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn pause(&mut self) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn resume(&mut self) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn next(&mut self) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn previous(&mut self) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn seek(&mut self, _position_ms: u64) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }

    fn set_volume(&mut self, _percent: u8) -> Result<(), NativeError> {
        Err(NativeError::Unauthenticated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_stages_advance_in_bootstrap_order() {
        let mut stage = AuthStage::Initial;
        let mut seen = vec![stage];
        while let Some(next) = stage.next() {
            stage = next;
            seen.push(stage);
        }
        assert_eq!(
            seen,
            vec![
                AuthStage::Initial,
                AuthStage::ClientTokenChallenge,
                AuthStage::ClientTokenGranted,
                AuthStage::Login5Submit,
                AuthStage::Authenticated,
                AuthStage::AccessPointResolved,
                AuthStage::DealerConnected,
            ]
        );
    }

    #[test]
    fn stub_client_refuses_remote_work_explicitly() {
        let mut client = StubNativeClient::new();
        let credentials = Credentials::UsernamePassword {
            username: "sintetico".into(),
            password: "sintetico".into(),
        };
        assert!(client.authenticate(&credentials).is_err());
        assert!(client.search("x").is_err());
        assert!(matches!(
            client.playback_state(),
            Err(NativeError::Unauthenticated)
        ));
    }
}
