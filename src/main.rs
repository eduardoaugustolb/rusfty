#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

// The native protocol/domain layers are staged ahead of their runtime
// implementation (see docs/native-client.md); their tests exercise them.
#[allow(dead_code)]
mod domain;
#[allow(dead_code)]
mod native;
mod playback;
#[allow(dead_code)]
mod spicetify;

use domain::Track;
use eframe::egui::{self, Color32, RichText};
use native::StubNativeClient;
use playback::Playback;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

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
    volume: Option<u8>,
    scrub_position: Option<f64>,
    error: Option<String>,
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
    }

    fn next_index(&self) -> Option<usize> {
        self.queue.next_index()
    }

    fn play(&mut self, index: usize) {
        let Some(path) = self.queue.items[index].local_path.clone() else {
            self.error = Some("Faixa remota indisponível: sessão nativa não autenticada.".into());
            return;
        };
        let volume = f32::from(self.volume.unwrap_or(100)) / 100.0;
        match self.playback.play(&path, volume) {
            Ok(()) => {
                self.scrub_position = None;
                self.current = Some(index);
                self.queue.current = Some(index);
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Falha ao reproduzir — {error}")),
        }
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
        let indices = self.filtered_indices();
        let mut selected = None;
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
                if ui
                    .selectable_label(self.current == Some(index), label)
                    .clicked()
                {
                    selected = Some(index);
                }
            }
        });
        if let Some(index) = selected {
            self.play(index);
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
                ui.label("Sessão nativa: não autenticada");
                ui.label(format!("Etapa do protocolo: {:?}", self.native.stage));
                ui.label(
                    "Catálogo remoto depende do protocolo nativo (ver docs/native-client.md).",
                );
            });
    }

    fn show_route(&mut self, ui: &mut egui::Ui) {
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
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Buscar na fila local (título, artista, álbum)"),
                );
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
                ui.horizontal(|ui| {
                    let path = ui.add(
                        egui::TextEdit::singleline(&mut self.path).hint_text("Caminho do arquivo"),
                    );
                    let enter = path.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Adicionar").clicked() || enter {
                        self.add(PathBuf::from(self.path.trim()));
                        if self.error.is_none() {
                            self.path.clear();
                        }
                    }
                });
                ui.add_space(12.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.query).hint_text("Buscar na biblioteca"),
                );
                ui.separator();
                self.show_track_list(ui);
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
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
                    if let Some(track) = &self.playback.track {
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
                        self.play(next);
                    }
                    let mut volume = self.volume.unwrap_or(100);
                    if ui
                        .add(
                            egui::Slider::new(&mut volume, 0..=100)
                                .text("Volume")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.volume = Some(volume);
                        if let Some(track) = &self.playback.track {
                            track.player.set_volume(f32::from(volume) / 100.0);
                        }
                    }
                });
                if let Some(track) = &self.playback.track {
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
        if self.playback.needs_update() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

fn main() -> eframe::Result {
    let mut app = App::default();
    for arg in std::env::args_os().skip(1) {
        app.add(PathBuf::from(arg));
    }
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
            let visuals = spicetify::spicetify_dir()
                .and_then(|dir| spicetify::load_theme(&dir))
                .filter(|(_, scheme)| !scheme.is_empty())
                .map_or_else(egui::Visuals::dark, |(_, scheme)| {
                    spicetify::apply_theme(&egui::Visuals::dark(), &scheme)
                });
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
