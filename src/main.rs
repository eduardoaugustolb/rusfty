#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

// The native protocol/domain layers are staged ahead of their runtime
// implementation (see docs/native-client.md); their tests exercise them.
#[allow(dead_code)]
mod domain;
#[allow(dead_code)]
mod native;
mod playback;
mod session;
mod shortcuts;
#[allow(dead_code)]
mod spicetify;

use domain::Track;
use eframe::egui::{self, Color32, RichText};
use native::StubNativeClient;
use native::player::{EngineEvent, EngineState, Playback as EnginePlayback, PlayerHandle};
use playback::Playback;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use native::login::LoginOutcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Route {
    #[default]
    Home,
    Search,
    YourLibrary,
    LocalFiles,
}

impl Route {
    fn label(self) -> &'static str {
        match self {
            Self::Home => "Início",
            Self::Search => "Buscar",
            Self::YourLibrary => "Sua biblioteca",
            Self::LocalFiles => "Arquivos locais",
        }
    }
}

#[derive(Default)]
struct App {
    route: Route,
    queue: domain::Queue,
    native: StubNativeClient,
    query: String,
    path: String,
    current: Option<usize>,
    playback: Playback,
    /// Native (librespot) engine, when a saved playback grant exists.
    remote: Option<PlayerHandle>,
    /// Playback sign-in in flight (issue #2): the blocking loopback
    /// wait runs on its own thread; the UI only polls the outcome.
    login: Option<native::login::LoginHandle>,
    /// A playback grant exists in the credential store (restored at
    /// boot or saved by a sign-in completed this session).
    native_signed_in: bool,
    remote_state: Option<EngineState>,
    /// The audible source of the current selection: engine (true) or
    /// the local rodio pipeline (false).
    playing_remote: bool,
    volume: Option<u8>,
    scrub_position: Option<f64>,
    error: Option<String>,
    extensions: spicetify::extensions::ExtensionsState,
    /// Spicetify diagnostic captured once at boot; `None` when no
    /// install is detected, in which case the sidebar is unchanged.
    spicetify: Option<spicetify::Diagnostics>,
    muted_from: Option<u8>,
    fullscreen: bool,
    text_edit_focused: bool,
}

fn title(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn clock(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn matches_path(path: &Path, normalized_query: &str) -> bool {
    title(path).to_lowercase().contains(normalized_query)
}

fn matches_track(track: &Track, normalized_query: &str) -> bool {
    if normalized_query.is_empty() {
        return true;
    }
    let mut haystack = track.title.to_lowercase();
    for artist in &track.artists {
        haystack.push(' ');
        haystack.push_str(&artist.to_lowercase());
    }
    if let Some(album) = &track.album {
        haystack.push(' ');
        haystack.push_str(&album.to_lowercase());
    }
    if let Some(path) = &track.local_path {
        return matches_path(path, normalized_query) || haystack.contains(normalized_query);
    }
    haystack.contains(normalized_query)
}

impl App {
    fn add(&mut self, path: PathBuf) {
        if !path.is_file() {
            self.error = Some(format!("Arquivo indisponível — {}", path.display()));
            return;
        }
        self.error = None;
        if self
            .queue
            .items
            .iter()
            .all(|track| track.local_path.as_deref() != Some(path.as_path()))
        {
            self.queue.items.push(Track::local(path));
        }
        self.save_session();
    }

    /// Persist the local session (issue #13) after a relevant
    /// mutation. Best-effort: a failed save is logged once per
    /// mutation point via `eprintln!` and never touches `self.error`,
    /// so a read-only config dir cannot spam the UI every frame.
    /// Only local queue/volume/toggles are captured — never the
    /// remote engine or any credential.
    fn save_session(&self) {
        let Some(path) = session::default_path() else {
            eprintln!("rusfty: diretório de configuração indisponível; sessão local não salva.");
            return;
        };
        let state = session::SessionState::capture(
            &self.queue,
            self.volume,
            self.extensions.keyboard_shortcuts,
            self.extensions.auto_skip_short,
        );
        if let Err(error) = session::save(&path, &state) {
            eprintln!(
                "rusfty: falha ao salvar a sessão local em {}: {error}",
                path.display()
            );
        }
    }

    fn next_index(&self) -> Option<usize> {
        self.queue.next_index()
    }

    fn pause_remote_if_playing(&mut self) {
        let playing = self.playing_remote
            && self
                .remote_state
                .as_ref()
                .is_some_and(|state| state.playback == EnginePlayback::Playing);
        if playing && let Some(handle) = &self.remote {
            handle.toggle();
        }
    }

    /// Drain engine events and refresh the snapshot. Runs on the UI
    /// thread but never blocks: the worker owns the session/network.
    fn poll_remote(&mut self) {
        let Some(handle) = &self.remote else {
            return;
        };
        for event in handle.poll_events() {
            match event {
                EngineEvent::Failed(message) => self.error = Some(message),
                EngineEvent::RemoteVolume { volume, .. } => {
                    self.volume = Some(u8::try_from(volume.min(100)).unwrap_or(100));
                }
                EngineEvent::State(_) | EngineEvent::SessionEnded | EngineEvent::RemoteChanged => {}
            }
        }
        let snapshot = handle.snapshot();
        // The engine advancing its own queue (next, gapless, or another
        // device taking over) moves the selection with it — but only
        // while the engine is the audible source.
        if self.playing_remote
            && let Some(track) = &snapshot.track
            && let Some(position) = self
                .queue
                .items
                .iter()
                .position(|item| item.uri.as_ref().is_some_and(|u| u.as_str() == track.uri))
        {
            self.current = Some(position);
            self.queue.current = Some(position);
        }
        self.remote_state = Some(snapshot);
    }

    /// Start the playback sign-in (issue #2): the authorize URL opens
    /// in the browser and the loopback wait runs on the login thread.
    /// A port conflict surfaces here, before any browser opens.
    fn start_login(&mut self, ctx: &egui::Context) {
        if self.login.is_some() {
            return;
        }
        let Some(store) = native::player::playback_store() else {
            self.error = Some("Diretório de configuração indisponível para salvar o login.".into());
            return;
        };
        match native::login::start_playback_sign_in(store) {
            Ok(started) => {
                ctx.open_url(egui::OpenUrl::new_tab(&started.url));
                self.login = Some(started.handle);
                self.error = None;
            }
            Err(message) => self.error = Some(message),
        }
    }

    fn cancel_login(&mut self) {
        if let Some(handle) = &self.login {
            handle.cancel();
        }
    }

    /// Collect the sign-in outcome without blocking. On success the
    /// grant is already persisted; (re)connect the native engine with
    /// the same store lease the save used.
    fn poll_login(&mut self) {
        let outcome = self.login.as_mut().and_then(|handle| handle.poll());
        let Some(outcome) = outcome else {
            return;
        };
        self.login = None;
        match outcome {
            LoginOutcome::SignedIn {
                token,
                store,
                generation,
            } => {
                self.native_signed_in = true;
                self.error = None;
                match &self.remote {
                    Some(handle) => handle.connect(token, Some(store), generation),
                    None => match native::player::spawn_connected(token, store, generation) {
                        Some(handle) => self.remote = Some(handle),
                        None => {
                            self.error = Some(
                                "Grant salvo, mas o diretório de configuração está \
                                 indisponível para iniciar o engine."
                                    .into(),
                            );
                        }
                    },
                }
            }
            LoginOutcome::Failed(message) => {
                self.error = Some(format!("Login Spotify: {message}"));
            }
        }
    }

    /// Stop the native engine, then delete the saved playback grant.
    /// Dropping the login handle cancels any sign-in still waiting.
    /// The engine stops first (joining its worker) so a refresh it had
    /// in flight cannot rewrite the grant after the delete.
    fn sign_out(&mut self) {
        self.login = None;
        self.native_signed_in = false;
        self.playing_remote = false;
        if let Some(mut handle) = self.remote.take() {
            handle.shutdown();
        }
        if let Some(store) = native::player::playback_store() {
            store.delete(native::credentials::Slot::Playback);
        }
    }

    fn play(&mut self, index: usize) {
        // Auto-skip port: tracks shorter than the threshold advance once
        // per start; the loop walks to the first non-short track (or end).
        let mut index = index;
        loop {
            // Remote rows go to the librespot engine. Auto-skip-short
            // below is a local-file concern (durations there come from
            // the decoder; Spirc advances its own queue), so the
            // engine path returns without entering that loop.
            if self.queue.items[index].local_path.is_none() {
                if self.queue.items[index].uri.is_none() {
                    self.error =
                        Some("Faixa sem origem tocável: nem arquivo local, nem URI remota.".into());
                    return;
                }
                // The local pipeline must not keep sounding underneath.
                if let Some(track) = &self.playback.track {
                    track.player.stop();
                }
                match &self.remote {
                    Some(handle) => match handle.load_queue(&self.queue, index) {
                        Ok(()) => {
                            self.scrub_position = None;
                            self.current = Some(index);
                            self.queue.current = Some(index);
                            self.playing_remote = true;
                            self.error = None;
                            // Selection changed; capture() keeps only
                            // the local queue/volume/toggles (a remote
                            // current saves as None), never the engine.
                            self.save_session();
                        }
                        Err(error) => {
                            self.error = Some(format!("Falha ao reproduzir — {error}"));
                        }
                    },
                    None => {
                        self.error = Some(
                            "Faixa remota indisponível: sessão nativa não autenticada.".into(),
                        );
                    }
                }
                return;
            }
            self.pause_remote_if_playing();
            let Some(path) = self.queue.items[index].local_path.clone() else {
                self.error =
                    Some("Faixa remota indisponível: sessão nativa não autenticada.".into());
                return;
            };
            let volume = f32::from(self.volume.unwrap_or(100)) / 100.0;
            match self.playback.play(&path, volume) {
                Ok(()) => {
                    self.scrub_position = None;
                    self.current = Some(index);
                    self.queue.current = Some(index);
                    self.playing_remote = false;
                    self.error = None;
                }
                Err(error) => {
                    self.error = Some(format!("Falha ao reproduzir — {error}"));
                    return;
                }
            }
            let duration = self.playback.track.as_ref().and_then(|t| t.duration);
            if self.extensions.auto_skip_short
                && spicetify::extensions::should_auto_skip(
                    duration,
                    spicetify::extensions::AUTO_SKIP_THRESHOLD,
                    false,
                )
                && let Some(next) = self.next_index()
            {
                index = next;
                continue;
            }
            self.save_session();
            break;
        }
    }

    fn apply_extension_action(
        &mut self,
        ctx: &egui::Context,
        action: spicetify::extensions::ExtensionAction,
    ) {
        use spicetify::extensions::ExtensionAction;
        match action {
            ExtensionAction::TogglePlayPause => {
                if self.playing_remote {
                    if let Some(handle) = &self.remote {
                        handle.toggle();
                    }
                } else if let (Some(index), Some(track)) = (self.current, &self.playback.track) {
                    if track.player.empty() {
                        self.play(index);
                    } else if track.player.is_paused() {
                        track.player.play();
                    } else {
                        track.player.pause();
                    }
                }
            }
            ExtensionAction::Next => {
                if let Some(next) = self.next_index() {
                    self.play(next);
                }
            }
            ExtensionAction::Previous => {
                if let Some(prev) = self.queue.previous_index() {
                    self.play(prev);
                }
            }
            ExtensionAction::SeekBy(secs) => {
                if self.playing_remote {
                    if let (Some(handle), Some(state)) = (&self.remote, &self.remote_state)
                        && let Some(track) = &state.track
                    {
                        let pos = state.position_now().div_ceil(1000) as i64 + secs;
                        let max = i64::from(track.duration_ms.div_ceil(1000));
                        let target = if max > 0 {
                            pos.clamp(0, max)
                        } else {
                            pos.max(0)
                        };
                        handle.seek_ms(u32::try_from((target * 1000).max(0)).unwrap_or(u32::MAX));
                    }
                } else if let Some(track) = &self.playback.track {
                    let pos = track.player.get_pos().as_secs_f64() + secs as f64;
                    let max = track.duration.map_or(f64::INFINITY, |d| d.as_secs_f64());
                    let target = Duration::from_secs_f64(pos.clamp(0.0, max));
                    if let Err(error) = track.player.try_seek(target) {
                        self.error = Some(format!("Falha ao mudar a posição — {error}"));
                    }
                }
            }
            ExtensionAction::VolumeBy(delta) => {
                let current = i16::from(self.volume.unwrap_or(100));
                let volume = (current + i16::from(delta)).clamp(0, 100) as u8;
                self.volume = Some(volume);
                if delta > 0 {
                    self.muted_from = None;
                }
                if self.playing_remote {
                    if let Some(handle) = &self.remote {
                        handle.set_volume(volume);
                    }
                } else if let Some(track) = &self.playback.track {
                    track.player.set_volume(f32::from(volume) / 100.0);
                }
            }
            ExtensionAction::ToggleMute => {
                let current = self.volume.unwrap_or(100);
                let volume = if current == 0 {
                    self.muted_from.take().unwrap_or(100)
                } else {
                    self.muted_from = Some(current);
                    0
                };
                self.volume = Some(volume);
                if self.playing_remote {
                    if let Some(handle) = &self.remote {
                        handle.set_volume(volume);
                    }
                } else if let Some(track) = &self.playback.track {
                    track.player.set_volume(f32::from(volume) / 100.0);
                }
            }
            ExtensionAction::ToggleFullscreen => {
                self.fullscreen = !self.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            }
            ExtensionAction::CopyTrackInfo => {
                if let Some(index) = self.current {
                    let track = &self.queue.items[index];
                    let text = if track.artists.is_empty() {
                        track.title.clone()
                    } else {
                        format!("{} — {}", track.title, track.artists.join(", "))
                    };
                    ctx.copy_text(text);
                }
            }
        }
    }

    fn handle_extension_keys(&mut self, ctx: &egui::Context) {
        let any_focused = ctx.memory(|memory| memory.focused().is_some());
        let pressed: Vec<(egui::Key, egui::Modifiers)> = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    _ => None,
                })
                .collect()
        });
        for (key, modifiers) in pressed {
            // Always-on first: media keys (none reach egui 0.33 yet)
            // and player transport act regardless of the extension
            // toggle; the extension layer only runs when its toggle
            // is on. The event is consumed once, on the first match.
            let action = shortcuts::media_key_from_egui_key(key)
                .map(shortcuts::media_key_action)
                .or_else(|| {
                    shortcuts::translate(
                        key,
                        modifiers,
                        self.text_edit_focused,
                        any_focused,
                        shortcuts::Layer::AlwaysOn,
                    )
                })
                .or_else(|| {
                    if self.extensions.keyboard_shortcuts {
                        spicetify::extensions::translate_key(
                            key,
                            modifiers,
                            self.text_edit_focused,
                            any_focused,
                        )
                    } else {
                        None
                    }
                });
            let Some(action) = action else {
                continue;
            };
            ctx.input_mut(|input| {
                input.consume_key(modifiers, key);
            });
            self.apply_extension_action(ctx, action);
            break;
        }
    }

    fn stop_local_pipeline(&mut self) {
        if let Some(track) = &self.playback.track {
            track.player.stop();
        }
    }

    /// Reorder keeps the audio running: only the indices follow.
    fn move_queue_item(&mut self, from: usize, to: usize) {
        if self.queue.move_item(from, to) {
            self.current = self.queue.current;
            self.save_session();
        }
    }

    fn remove_queue_item(&mut self, index: usize) {
        let removed_current = self.current == Some(index);
        let was_local = removed_current && !self.playing_remote && self.playback.track.is_some();
        if self.queue.remove(index).is_none() {
            return;
        }
        if was_local {
            self.stop_local_pipeline();
        }
        if removed_current {
            // Remote: the engine has its own queue; clear only the
            // local selection, without commanding the engine. Local
            // was stopped above. Clearing (rather than keeping the
            // domain successor) avoids labelling a silent selection
            // as current and auto-advance after the stop.
            self.current = None;
            self.queue.current = None;
        } else {
            self.current = self.queue.current;
        }
        self.save_session();
    }

    fn clear_queue(&mut self) {
        let was_local =
            !self.playing_remote && self.current.is_some() && self.playback.track.is_some();
        self.queue.clear();
        if was_local {
            self.stop_local_pipeline();
        }
        // Remote current: engine keeps its own queue; only the local
        // selection is cleared here, without commanding the engine.
        self.current = None;
        self.save_session();
    }

    fn filtered_indices(&self) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        self.queue
            .items
            .iter()
            .enumerate()
            .filter(|(_, track)| matches_track(track, &query))
            .map(|(index, _)| index)
            .collect()
    }

    fn show_track_list(&mut self, ui: &mut egui::Ui) {
        enum QueueAction {
            Play(usize),
            MoveUp(usize),
            MoveDown(usize),
            Remove(usize),
            Clear,
        }
        let indices = self.filtered_indices();
        let items_len = self.queue.items.len();
        let mut action = None;
        if !self.queue.items.is_empty() && ui.button("Limpar fila").clicked() {
            action = Some(QueueAction::Clear);
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            if self.queue.items.is_empty() {
                ui.label("Arraste arquivos de áudio para cá ou informe um caminho.");
            } else if indices.is_empty() {
                ui.label("Nenhuma faixa encontrada.");
            }
            for index in indices {
                let track = &self.queue.items[index];
                let label = if track.artists.is_empty() {
                    track.title.clone()
                } else {
                    format!("{} — {}", track.title, track.artists.join(", "))
                };
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(self.current == Some(index), label)
                        .clicked()
                    {
                        action = Some(QueueAction::Play(index));
                    }
                    // Buttons act on the real queue index, not the
                    // filtered display position.
                    if ui
                        .add_enabled(index > 0, egui::Button::new("↑").small())
                        .on_hover_text("Subir")
                        .clicked()
                    {
                        action = Some(QueueAction::MoveUp(index));
                    }
                    if ui
                        .add_enabled(index + 1 < items_len, egui::Button::new("↓").small())
                        .on_hover_text("Descer")
                        .clicked()
                    {
                        action = Some(QueueAction::MoveDown(index));
                    }
                    if ui
                        .add(egui::Button::new("✕").small())
                        .on_hover_text("Remover")
                        .clicked()
                    {
                        action = Some(QueueAction::Remove(index));
                    }
                });
            }
        });
        match action {
            Some(QueueAction::Play(index)) => self.play(index),
            Some(QueueAction::MoveUp(index)) => {
                if index > 0 {
                    self.move_queue_item(index, index - 1)
                }
            }
            Some(QueueAction::MoveDown(index)) => self.move_queue_item(index, index + 1),
            Some(QueueAction::Remove(index)) => self.remove_queue_item(index),
            Some(QueueAction::Clear) => self.clear_queue(),
            None => {}
        }
    }

    fn show_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .default_width(220.0)
            .show(ctx, |ui| {
                ui.add_space(16.0);
                ui.heading(
                    RichText::new("Rusfty")
                        .size(28.0)
                        .color(Color32::from_rgb(251, 146, 171)),
                );
                ui.label("Cliente nativo em Rust");
                ui.add_space(12.0);
                for route in [
                    Route::Home,
                    Route::Search,
                    Route::YourLibrary,
                    Route::LocalFiles,
                ] {
                    ui.selectable_value(&mut self.route, route, route.label());
                }
                ui.separator();
                ui.label(format!("Fila local · {} faixas", self.queue.items.len()));
                if let Some(error) = &self.error {
                    ui.colored_label(Color32::LIGHT_RED, error);
                }
                ui.add_space(8.0);
                if self.remote.is_some() {
                    match &self.remote_state {
                        Some(state) if state.connected => {
                            if state.username.is_empty() {
                                ui.label("Engine nativa: conectada");
                            } else {
                                ui.label(format!("Engine nativa: {}", state.username));
                            }
                        }
                        Some(state) if state.error.is_some() => {
                            ui.label(format!(
                                "Engine nativa: {}",
                                state.error.as_deref().unwrap_or_default()
                            ));
                        }
                        _ => {
                            ui.label("Engine nativa: conectando…");
                        }
                    }
                } else {
                    ui.label("Sessão nativa: não autenticada");
                }
                if self.login.is_some() {
                    ui.label("Aguardando login no navegador…");
                    if ui.button("Cancelar login").clicked() {
                        self.cancel_login();
                    }
                } else if self.native_signed_in {
                    if ui.button("Sair da sessão nativa").clicked() {
                        self.sign_out();
                    }
                } else if ui.button("Entrar (playback Spotify)").clicked() {
                    self.start_login(ctx);
                }
                ui.label(format!("Etapa do protocolo: {:?}", self.native.stage));
                ui.label(
                    "Catálogo remoto depende do protocolo nativo (ver docs/native-client.md).",
                );
                ui.separator();
                ui.label("Extensões (ports nativos)");
                ui.checkbox(
                    &mut self.extensions.keyboard_shortcuts,
                    "Atalhos de teclado",
                );
                ui.label("Espaço e Ctrl+setas: transporte (sempre ativo)");
                ui.checkbox(
                    &mut self.extensions.auto_skip_short,
                    "Pular faixas curtas (<30s)",
                );
                if let Some(diagnostics) = &self.spicetify {
                    ui.separator();
                    ui.label("Spicetify");
                    for line in diagnostics.lines() {
                        ui.label(line);
                    }
                }
            });
    }

    fn show_route(&mut self, ui: &mut egui::Ui) {
        // Recomputed every frame by the routes that own text fields;
        // routes without one must not inherit a stale focused flag.
        self.text_edit_focused = false;
        match self.route {
            Route::Home => {
                ui.heading("Início");
                ui.label("Reproduza arquivos locais enquanto a sessão nativa não é estabelecida.");
                ui.add_space(12.0);
                ui.heading("Sua fila");
                self.show_track_list(ui);
            }
            Route::Search => {
                ui.heading("Buscar");
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Buscar na fila local (título, artista, álbum)"),
                );
                self.text_edit_focused = search.has_focus();
                ui.label(
                    "A busca no catálogo remoto usa o protocolo nativo (spclient) e ainda não está ligada.",
                );
                ui.add_space(12.0);
                self.show_track_list(ui);
            }
            Route::YourLibrary => {
                ui.heading("Sua biblioteca");
                ui.separator();
                if ui
                    .button(format!("Arquivos locais · {}", self.queue.items.len()))
                    .clicked()
                {
                    self.route = Route::LocalFiles;
                }
                ui.add_enabled(false, egui::Button::new("Faixas curtidas (sessão nativa)"));
                ui.add_enabled(false, egui::Button::new("Playlists (sessão nativa)"));
                ui.add_enabled(
                    false,
                    egui::Button::new("Álbuns e artistas (sessão nativa)"),
                );
                ui.label("Coleções remotas aparecem aqui após login5 + spclient.");
            }
            Route::LocalFiles => {
                ui.heading("Arquivos locais");
                let mut path_focused = false;
                ui.horizontal(|ui| {
                    let path = ui.add(
                        egui::TextEdit::singleline(&mut self.path).hint_text("Caminho do arquivo"),
                    );
                    path_focused = path.has_focus();
                    let enter = path.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Adicionar").clicked() || enter {
                        self.add(PathBuf::from(self.path.trim()));
                        if self.error.is_none() {
                            self.path.clear();
                        }
                    }
                });
                ui.add_space(12.0);
                let query = ui.add(
                    egui::TextEdit::singleline(&mut self.query).hint_text("Buscar na biblioteca"),
                );
                self.text_edit_focused = path_focused || query.has_focus();
                ui.separator();
                self.show_track_list(ui);
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll_login();
        self.poll_remote();
        self.handle_extension_keys(ctx);
        for file in ctx.input(|input| input.raw.dropped_files.clone()) {
            if let Some(path) = file.path {
                self.add(path);
            }
        }
        if self.playback.take_finished()
            && let Some(next) = self.next_index()
        {
            self.play(next);
        }
        self.show_sidebar(ctx);
        egui::TopBottomPanel::bottom("player").show(ctx, |ui| {
            ui.add_space(8.0);
            if let Some(index) = self.current {
                ui.strong(self.queue.items[index].title.clone());
                let next = self.next_index();
                if let Some(next) = next {
                    ui.label(format!("A seguir · {}", self.queue.items[next].title));
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(index > 0, egui::Button::new("Anterior"))
                        .clicked()
                    {
                        self.play(index - 1);
                    }
                    if self.playing_remote {
                        let label = match &self.remote_state {
                            Some(state) if state.playback == EnginePlayback::Playing => "Pausar",
                            Some(state) if state.playback == EnginePlayback::Loading => {
                                "Carregando…"
                            }
                            _ => "Reproduzir",
                        };
                        if ui.button(label).clicked()
                            && let Some(handle) = &self.remote
                        {
                            handle.toggle();
                        }
                    } else if let Some(track) = &self.playback.track {
                        let player = &track.player;
                        let ended = player.empty();
                        let paused = player.is_paused();
                        if ui
                            .button(if ended || paused {
                                "Reproduzir"
                            } else {
                                "Pausar"
                            })
                            .clicked()
                        {
                            if ended {
                                self.play(index);
                            } else if paused {
                                player.play();
                            } else {
                                player.pause();
                            }
                        }
                    }
                    if ui
                        .add_enabled(next.is_some(), egui::Button::new("Próxima"))
                        .clicked()
                        && let Some(next) = next
                    {
                        if self.playing_remote {
                            if let Some(handle) = &self.remote {
                                handle.next();
                            }
                        } else {
                            self.play(next);
                        }
                    }
                    let mut volume = self.volume.unwrap_or(100);
                    let volume_slider = ui.add(
                        egui::Slider::new(&mut volume, 0..=100)
                            .text("Volume")
                            .suffix("%"),
                    );
                    let volume_drag_stopped = volume_slider.drag_stopped();
                    if volume_slider.changed() {
                        self.volume = Some(volume);
                        if self.playing_remote {
                            if let Some(handle) = &self.remote {
                                if volume_slider.dragged() {
                                    handle.preview_volume(volume);
                                } else {
                                    handle.set_volume(volume);
                                }
                            }
                        } else if let Some(track) = &self.playback.track {
                            track.player.set_volume(f32::from(volume) / 100.0);
                        }
                        // Discrete changes (keyboard/click step) settle
                        // immediately; drags only save when they stop.
                        if !volume_slider.dragged() {
                            self.save_session();
                        }
                    }
                    if volume_drag_stopped {
                        if self.playing_remote
                            && let Some(handle) = &self.remote
                        {
                            handle.set_volume(volume);
                        }
                        self.save_session();
                    }
                });
                if self.playing_remote {
                    if let Some(state) = &self.remote_state
                        && let Some(track) = &state.track
                    {
                        if track.duration_ms > 0 {
                            let duration = Duration::from_millis(u64::from(track.duration_ms));
                            let mut seconds = self
                                .scrub_position
                                .unwrap_or(f64::from(state.position_now()) / 1000.0);
                            let slider = ui.add_enabled(
                                !duration.is_zero(),
                                egui::Slider::new(&mut seconds, 0.0..=duration.as_secs_f64())
                                    .show_value(false)
                                    .text("Posição"),
                            );
                            if slider.dragged() {
                                self.scrub_position = Some(seconds);
                            } else if slider.changed() || slider.drag_stopped() {
                                self.scrub_position = None;
                                if let Some(handle) = &self.remote {
                                    let position_ms = Duration::from_secs_f64(seconds).as_millis();
                                    handle.seek_ms(u32::try_from(position_ms).unwrap_or(u32::MAX));
                                }
                            }
                            ui.label(format!(
                                "{} / {}",
                                clock(self.scrub_position.map_or_else(
                                    || Duration::from_millis(u64::from(state.position_now())),
                                    Duration::from_secs_f64,
                                )),
                                clock(duration)
                            ));
                        } else {
                            ui.label(format!(
                                "Posição · {}",
                                clock(Duration::from_millis(u64::from(state.position_now())))
                            ));
                        }
                    }
                } else if let Some(track) = &self.playback.track {
                    let elapsed = track.player.get_pos();
                    if let Some(duration) = track.duration {
                        let mut seconds = self.scrub_position.unwrap_or(elapsed.as_secs_f64());
                        let slider = ui.add_enabled(
                            !track.player.empty() && !duration.is_zero(),
                            egui::Slider::new(&mut seconds, 0.0..=duration.as_secs_f64())
                                .show_value(false)
                                .text("Posição"),
                        );
                        if slider.dragged() {
                            self.scrub_position = Some(seconds);
                        } else if slider.changed() || slider.drag_stopped() {
                            self.scrub_position = None;
                            match track.player.try_seek(Duration::from_secs_f64(seconds)) {
                                Ok(()) => self.error = None,
                                Err(error) => {
                                    self.error = Some(format!("Falha ao mudar a posição — {error}"))
                                }
                            }
                        }
                        ui.label(format!(
                            "{} / {}",
                            clock(
                                self.scrub_position.map_or_else(
                                    || track.player.get_pos(),
                                    Duration::from_secs_f64,
                                )
                            ),
                            clock(duration)
                        ));
                    } else {
                        ui.label(format!("Posição · {}", clock(elapsed)));
                    }
                }
            } else {
                ui.label("Selecione uma faixa para reproduzir.");
            }
            ui.add_space(8.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(16.0);
            self.show_route(ui);
        });
        let remote_playing = self.playing_remote
            && self
                .remote_state
                .as_ref()
                .is_some_and(|state| state.playback == EnginePlayback::Playing);
        if self.playback.needs_update() || remote_playing || self.login.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

fn main() -> eframe::Result {
    // Ring is the process-default TLS provider (see
    // auth::ensure_crypto_provider); install before the engine
    // worker or any ureq request can speak TLS. Idempotent.
    native::auth::ensure_crypto_provider();
    let mut app = App::default();
    // Restore the local session first (issue #13): queue/current as a
    // stopped selection (no audio is touched — `playback` stays
    // empty, exactly like the CLI-args queue), plus volume/toggles.
    // CLI args are added afterwards and complement the restored queue
    // (`add` dedupes by path). A corrupt/unknown-version file leaves
    // an empty state with a visible error, never a panic; files that
    // vanished are already filtered by `apply`.
    if let Some(path) = session::default_path() {
        match session::load(&path) {
            Ok(Some(state)) => {
                let (queue, current) = state.apply();
                app.volume = state.volume.map(|volume| volume.min(100));
                app.extensions.keyboard_shortcuts = state.keyboard_shortcuts;
                app.extensions.auto_skip_short = state.auto_skip_short;
                app.queue = queue;
                app.current = current;
            }
            Ok(None) => {}
            Err(error) => {
                app.error = Some(format!(
                    "Sessão local salva ilegível — {error}. Começando com a fila vazia."
                ));
            }
        }
    }
    for arg in std::env::args_os().skip(1) {
        app.add(PathBuf::from(arg));
    }
    // Native engine (issue #5): starts only when a playback grant was
    // saved in the credential store; otherwise the app stays local.
    app.remote = native::player::restore_handle();
    app.native_signed_in = app.remote.is_some();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([780.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Rusfty",
        options,
        Box::new(|cc| {
            // Optional Spicetify theme (config.ini + color.ini): applied
            // only when a real install exists and replace_colors is on.
            // The same boot pass inventories the install once for the
            // sidebar diagnostic; no install detected leaves `app`
            // (and the default dark visuals) exactly as before.
            let mut app = app;
            let mut visuals = egui::Visuals::dark();
            if let Some(dir) = spicetify::spicetify_dir() {
                let loaded = spicetify::load_theme(&dir);
                let inventory = spicetify::inventory(&dir);
                let install_detected = loaded.is_some()
                    || !inventory.themes.is_empty()
                    || !inventory.extensions.is_empty()
                    || !inventory.custom_apps.is_empty();
                if install_detected {
                    app.spicetify = Some(spicetify::diagnostics(
                        loaded.as_ref().map(|(config, _)| config),
                        &inventory,
                    ));
                }
                if let Some((_, scheme)) = loaded.filter(|(_, scheme)| !scheme.is_empty()) {
                    visuals = spicetify::apply_theme(&egui::Visuals::dark(), &scheme);
                }
            }
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_filename_without_directory() {
        let path = Path::new("Jazz/SÓ Agora.flac");
        assert!(matches_path(path, "só agora"));
        assert!(!matches_path(path, "jazz"));
    }

    #[test]
    fn search_matches_remote_track_metadata() {
        let mut track = Track::local(PathBuf::from("/tmp/x.mp3"));
        track.artists = vec!["SÓ".into()];
        track.album = Some("Agora".into());
        assert!(matches_track(&track, "só"));
        assert!(matches_track(&track, "agora"));
        assert!(!matches_track(&track, "jazz"));
    }

    #[test]
    fn adding_directory_preserves_library() {
        let mut app = App::default();
        app.add(PathBuf::from("."));
        assert!(app.queue.items.is_empty());
        assert!(app.error.is_some());
    }
}
