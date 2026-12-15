//! Playback sign-in orchestration for the UI (issue #2).
//!
//! The blocking pieces of [`super::auth`] — reserving the loopback
//! listener, waiting for the browser redirect, exchanging the code and
//! persisting the grant — never run on the UI thread: a dedicated
//! thread (`rusfty-login`) owns them and reports one [`LoginOutcome`]
//! over a channel the UI polls, the same bridge shape the player
//! engine uses. The caller opens [`StartedLogin::url`] in the browser
//! (egui `open_url`); this module only produces it.
//!
//! The grant is saved through the caller-provided
//! [`CredentialStore`] under the store generation captured when the
//! flow starts, so a sign-out/delete racing the wait rejects the save
//! instead of resurrecting the old grant (issue #3's lease rule).
//! Tokens are never logged or `Debug`-printed.

use std::{
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    thread::JoinHandle,
};

use super::{
    auth::{self, Flow, Grant, StoredToken, TokenEndpointError, TokenResponse},
    credentials::{CredentialStore, Slot},
};

/// Result of a sign-in attempt, delivered once on the outcome channel.
pub enum LoginOutcome {
    /// The grant was persisted; carrying the store and generation lets
    /// the caller hand the engine the same lease the save used.
    SignedIn {
        token: StoredToken,
        store: Arc<dyn CredentialStore>,
        generation: u64,
    },
    /// User-facing failure (already sanitised by `auth`: token-endpoint
    /// bodies are never echoed).
    Failed(String),
}

/// Handle to the in-flight sign-in thread. Polling never blocks;
/// dropping the handle cancels the loopback wait and joins the thread,
/// mirroring `PlayerHandle`'s teardown.
pub struct LoginHandle {
    cancel: Arc<AtomicBool>,
    receiver: Receiver<LoginOutcome>,
    thread: Option<JoinHandle<()>>,
    finished: bool,
}

impl LoginHandle {
    /// Ask the loopback wait to end; the outcome arrives as
    /// `Failed("sign-in cancelled")` unless the redirect already landed.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Non-blocking poll: `Some` exactly once when the attempt ends.
    pub fn poll(&mut self) -> Option<LoginOutcome> {
        if self.finished {
            return None;
        }
        match self.receiver.try_recv() {
            Ok(outcome) => {
                self.finished = true;
                Some(outcome)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                Some(LoginOutcome::Failed(
                    "o fluxo de login terminou sem resultado".into(),
                ))
            }
        }
    }
}

impl Drop for LoginHandle {
    fn drop(&mut self) {
        self.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A sign-in whose authorize URL is ready to open in the browser.
pub struct StartedLogin {
    pub url: String,
    pub handle: LoginHandle,
}

/// Start the playback-grant sign-in: reserve the loopback port before
/// the browser opens (so a port conflict fails immediately, in the
/// caller's thread), then hand the wait to the login thread.
pub fn start_playback_sign_in(store: Arc<dyn CredentialStore>) -> Result<StartedLogin, String> {
    let listener =
        auth::listen_for_redirect(auth::PLAYBACK_REDIRECT_PORT).map_err(|e| e.to_string())?;
    let grant = Grant::playback();
    let flow = auth::begin(grant.clone());
    let url = flow.url.clone();
    let handle = spawn_sign_in(
        listener,
        flow,
        grant,
        store,
        auth::exchange_code,
        auth::now_secs,
    );
    Ok(StartedLogin { url, handle })
}

/// Spawn the login thread over pre-built pieces. The production entry
/// point is [`start_playback_sign_in`]; the pieces are parameters so
/// tests can drive the whole flow over an ephemeral port with a fake
/// exchange and synthetic tokens.
fn spawn_sign_in<F>(
    listener: TcpListener,
    flow: Flow,
    grant: Grant,
    store: Arc<dyn CredentialStore>,
    exchange: F,
    now: impl Fn() -> u64 + Send + 'static,
) -> LoginHandle
where
    F: FnOnce(&Grant, &str, &str) -> Result<TokenResponse, TokenEndpointError> + Send + 'static,
{
    let generation = store.generation();
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_cancel = Arc::clone(&cancel);
    let (sender, receiver) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("rusfty-login".to_string())
        .spawn(move || {
            let result = auth::wait_for_code(&listener, &flow.state, &thread_cancel)
                .map_err(|error| error.to_string())
                .and_then(|code| {
                    let response =
                        exchange(&grant, &code, &flow.verifier).map_err(|e| e.to_string())?;
                    let token = StoredToken::from_response(&grant.client_id, response, None, now())
                        .map_err(|error| error.to_string())?;
                    store
                        .save(Slot::Playback, token.clone(), generation)
                        .map_err(|error| error.to_string())?;
                    Ok(token)
                });
            let outcome = match result {
                Ok(token) => LoginOutcome::SignedIn {
                    token,
                    store,
                    generation,
                },
                Err(message) => LoginOutcome::Failed(message),
            };
            let _ = sender.send(outcome);
        })
        .expect("spawn rusfty-login thread");
    LoginHandle {
        cancel,
        receiver,
        thread: Some(thread),
        finished: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::credentials::MemoryStore;
    use std::{
        io::{Read, Write},
        net::Ipv4Addr,
        time::{Duration, Instant},
    };

    const NOW: u64 = 1_000_000;

    fn synthetic_flow() -> Flow {
        Flow {
            verifier: "verifier-sintetico".into(),
            state: "state-sintetico".into(),
            url: "https://accounts.spotify.com/authorize?sintetico".into(),
        }
    }

    fn ephemeral_listener() -> TcpListener {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind ephemeral loopback port")
    }

    /// Simulate the browser redirect the authorize URL triggers.
    fn send_callback(port: u16, state: &str) {
        let mut stream =
            std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect callback");
        let request = format!(
            "GET /login?code=codigo-sintetico&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).expect("send callback");
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        assert!(
            response.contains("200 OK"),
            "callback answered: {response:?}"
        );
    }

    fn fake_exchange(
        grant: &Grant,
        code: &str,
        verifier: &str,
    ) -> Result<TokenResponse, TokenEndpointError> {
        assert_eq!(grant.client_id, auth::PLAYBACK_CLIENT_ID);
        assert_eq!(code, "codigo-sintetico");
        assert_eq!(verifier, "verifier-sintetico");
        Ok(TokenResponse {
            access_token: "access-sintetico".into(),
            refresh_token: Some("refresh-sintetico".into()),
            expires_in: Some(3600),
            scope: Some("streaming".into()),
        })
    }

    fn wait_outcome(handle: &mut LoginHandle) -> LoginOutcome {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(outcome) = handle.poll() {
                return outcome;
            }
            assert!(Instant::now() < deadline, "login outcome never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_with_store<F>(listener: TcpListener, exchange: F) -> (Arc<MemoryStore>, LoginHandle)
    where
        F: FnOnce(&Grant, &str, &str) -> Result<TokenResponse, TokenEndpointError> + Send + 'static,
    {
        let store = Arc::new(MemoryStore::new());
        let dyn_store: Arc<dyn CredentialStore> = store.clone();
        let handle = spawn_sign_in(
            listener,
            synthetic_flow(),
            Grant::playback(),
            dyn_store,
            exchange,
            || NOW,
        );
        (store, handle)
    }

    #[test]
    fn sign_in_saves_grant_and_reports_the_token() {
        let listener = ephemeral_listener();
        let port = listener.local_addr().unwrap().port();
        let (store, mut handle) = start_with_store(listener, fake_exchange);
        let callback = std::thread::spawn(move || send_callback(port, "state-sintetico"));

        match wait_outcome(&mut handle) {
            LoginOutcome::SignedIn {
                token, generation, ..
            } => {
                assert_eq!(token.access_token, "access-sintetico");
                assert_eq!(token.refresh_token, "refresh-sintetico");
                assert_eq!(token.expires_at, NOW + 3600);
                assert_eq!(generation, store.generation());
            }
            LoginOutcome::Failed(message) => panic!("expected sign-in, got failure: {message}"),
        }
        callback.join().expect("callback thread");
        let lease = store.load(Slot::Playback).expect("grant persisted");
        assert_eq!(lease.token.access_token, "access-sintetico");
    }

    #[test]
    fn cancel_ends_the_wait_without_saving() {
        let (store, mut handle) = start_with_store(ephemeral_listener(), fake_exchange);
        handle.cancel();
        match wait_outcome(&mut handle) {
            LoginOutcome::Failed(message) => {
                assert!(message.contains("cancelled"), "{message}");
            }
            LoginOutcome::SignedIn { .. } => panic!("cancelled sign-in must not succeed"),
        }
        assert!(store.load(Slot::Playback).is_none());
    }

    #[test]
    fn delete_during_the_wait_rejects_the_save_as_stale() {
        let listener = ephemeral_listener();
        let port = listener.local_addr().unwrap().port();
        let (store, mut handle) = start_with_store(listener, fake_exchange);
        // Sign-out bumps the generation the flow captured at start.
        store.delete(Slot::Playback);
        let callback = std::thread::spawn(move || send_callback(port, "state-sintetico"));

        match wait_outcome(&mut handle) {
            LoginOutcome::Failed(message) => {
                assert!(message.contains("generation"), "{message}");
            }
            LoginOutcome::SignedIn { .. } => panic!("stale-generation save must be rejected"),
        }
        callback.join().expect("callback thread");
        assert!(store.load(Slot::Playback).is_none());
    }

    #[test]
    fn exchange_failure_surfaces_without_saving() {
        fn rejected(
            _grant: &Grant,
            _code: &str,
            _verifier: &str,
        ) -> Result<TokenResponse, TokenEndpointError> {
            Err(TokenEndpointError::Rejected {
                status: 400,
                detail: "The grant expired or was revoked. Sign in again.".into(),
            })
        }

        let listener = ephemeral_listener();
        let port = listener.local_addr().unwrap().port();
        let (store, mut handle) = start_with_store(listener, rejected);
        let callback = std::thread::spawn(move || send_callback(port, "state-sintetico"));

        match wait_outcome(&mut handle) {
            LoginOutcome::Failed(message) => {
                assert!(message.contains("expired or was revoked"), "{message}");
            }
            LoginOutcome::SignedIn { .. } => panic!("failed exchange must not sign in"),
        }
        callback.join().expect("callback thread");
        assert!(store.load(Slot::Playback).is_none());
    }
}
