//! Pure keyboard map for player transport (issue #14): the single
//! source mapping `(Key, modifiers, focus) -> ExtensionAction`, split
//! into two layers. No UI, no state — `main.rs` consumes the event
//! once and applies the action through the existing paths.

use crate::spicetify::extensions::ExtensionAction;

/// Which layer of the keyboard map a translation belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// Player transport: always active, independent of any extension
    /// toggle. This is the player itself, not an extension.
    AlwaysOn,
    /// The `keyboardShortcut` extension port: only acts while the
    /// "Atalhos de teclado" toggle is on (behaviour unchanged).
    Extension,
}

/// Translate a key press into a player action under `layer`.
///
/// Decision (issue #14): transport must not be hostage to text focus.
/// `Ctrl+ArrowRight/Left` therefore act even while a text field is
/// focused — the consagrated transport chord; the field loses the
/// event through `consume_key`, as before. Space is stricter: it
/// never acts while any widget is focused, so buttons and text
/// fields keep their native activation. Plain arrows and letters are
/// extension-layer behaviour and stay inert here.
///
/// `command`/`alt` modifiers are inert in both layers, except the
/// existing `Ctrl+Shift+C` copy-track chord on the Extension layer.
pub fn translate(
    key: egui::Key,
    modifiers: egui::Modifiers,
    text_focused: bool,
    any_widget_focused: bool,
    layer: Layer,
) -> Option<ExtensionAction> {
    use egui::Key::*;
    match layer {
        Layer::AlwaysOn => {
            if modifiers.command || modifiers.alt {
                return None;
            }
            match key {
                Space if !any_widget_focused && !text_focused => {
                    Some(ExtensionAction::TogglePlayPause)
                }
                ArrowRight if modifiers.ctrl => Some(ExtensionAction::Next),
                ArrowLeft if modifiers.ctrl => Some(ExtensionAction::Previous),
                _ => None,
            }
        }
        Layer::Extension => {
            if modifiers.command || modifiers.alt {
                // Ctrl/Cmd shortcuts belong to the OS/app, except the
                // copy-track chord handled here.
                if modifiers.command && modifiers.shift && key == C {
                    return Some(ExtensionAction::CopyTrackInfo);
                }
                return None;
            }
            if text_focused {
                return None;
            }
            let action = match key {
                Space if !any_widget_focused => ExtensionAction::TogglePlayPause,
                ArrowRight if modifiers.ctrl => ExtensionAction::Next,
                ArrowLeft if modifiers.ctrl => ExtensionAction::Previous,
                ArrowRight => ExtensionAction::SeekBy(10),
                ArrowLeft => ExtensionAction::SeekBy(-10),
                ArrowUp => ExtensionAction::VolumeBy(10),
                ArrowDown => ExtensionAction::VolumeBy(-10),
                M => ExtensionAction::ToggleMute,
                F => ExtensionAction::ToggleFullscreen,
                _ => return None,
            };
            Some(action)
        }
    }
}

/// A dedicated media key of the OS/keyboard. `Stop` is intentionally
/// absent: there is no honest `ExtensionAction` for it (stop is not
/// pause/toggle), so only keys with a direct action are listed.
// Variants are constructed by `media_key_from_egui_key` only once
// egui exposes media keys; until then tests exercise them.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKey {
    PlayPause,
    NextTrack,
    PreviousTrack,
    VolumeUp,
    VolumeDown,
    VolumeMute,
}

/// The direct player action of a media key. Always-on layer: media
/// keys are player control, not extension behaviour.
pub fn media_key_action(key: MediaKey) -> ExtensionAction {
    match key {
        MediaKey::PlayPause => ExtensionAction::TogglePlayPause,
        MediaKey::NextTrack => ExtensionAction::Next,
        MediaKey::PreviousTrack => ExtensionAction::Previous,
        MediaKey::VolumeUp => ExtensionAction::VolumeBy(10),
        MediaKey::VolumeDown => ExtensionAction::VolumeBy(-10),
        MediaKey::VolumeMute => ExtensionAction::ToggleMute,
    }
}

/// Map an `egui::Key` to a media key.
///
/// Verified limit (egui 0.33.3, pinned in `Cargo.toml`): the `Key`
/// enum in the crate source (`egui-0.33.3/src/data/key.rs` in the
/// local registry) ends at `BrowserBack` and has no `Media*`
/// variants; neither egui nor egui-winit expose media keys. OS media
/// keys therefore never reach the app as `egui::Key` today, and this
/// returns `None` for every key. It is the single extension point to
/// fill in when eframe exposes them — do not invent variants.
pub fn media_key_from_egui_key(_key: egui::Key) -> Option<MediaKey> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers};

    fn ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        }
    }

    #[test]
    fn always_on_space_needs_no_widget_focus() {
        let t = |key, text, any| translate(key, Modifiers::NONE, text, any, Layer::AlwaysOn);
        assert_eq!(
            t(Key::Space, false, false),
            Some(ExtensionAction::TogglePlayPause)
        );
        // A focused button keeps Space for its own activation.
        assert_eq!(t(Key::Space, false, true), None);
        // Any focus (including text) holds Space back.
        assert_eq!(t(Key::Space, true, true), None);
        assert_eq!(t(Key::Space, true, false), None);
    }

    #[test]
    fn always_on_ctrl_arrows_act_even_with_text_focused() {
        assert_eq!(
            translate(Key::ArrowRight, ctrl(), true, true, Layer::AlwaysOn),
            Some(ExtensionAction::Next)
        );
        assert_eq!(
            translate(Key::ArrowLeft, ctrl(), true, true, Layer::AlwaysOn),
            Some(ExtensionAction::Previous)
        );
        // Plain arrows are not transport on this layer.
        assert_eq!(
            translate(
                Key::ArrowRight,
                Modifiers::NONE,
                true,
                true,
                Layer::AlwaysOn
            ),
            None
        );
        assert_eq!(
            translate(
                Key::ArrowRight,
                Modifiers::NONE,
                false,
                false,
                Layer::AlwaysOn
            ),
            None
        );
    }

    #[test]
    fn always_on_ignores_letters_and_command_alt() {
        let t = |key, mods| translate(key, mods, false, false, Layer::AlwaysOn);
        assert_eq!(t(Key::M, Modifiers::NONE), None);
        assert_eq!(t(Key::F, Modifiers::NONE), None);
        assert_eq!(
            t(
                Key::ArrowRight,
                Modifiers {
                    command: true,
                    ..ctrl()
                }
            ),
            None
        );
        assert_eq!(
            t(
                Key::ArrowRight,
                Modifiers {
                    alt: true,
                    ..ctrl()
                }
            ),
            None
        );
        // The copy chord belongs to the Extension layer only.
        assert_eq!(
            t(
                Key::C,
                Modifiers {
                    command: true,
                    shift: true,
                    ..Modifiers::NONE
                },
            ),
            None
        );
    }

    #[test]
    fn extension_layer_keeps_current_behaviour() {
        let t = |key, mods, text, any| translate(key, mods, text, any, Layer::Extension);
        assert_eq!(
            t(Key::ArrowRight, Modifiers::NONE, false, false),
            Some(ExtensionAction::SeekBy(10))
        );
        assert_eq!(
            t(Key::ArrowLeft, Modifiers::NONE, false, false),
            Some(ExtensionAction::SeekBy(-10))
        );
        assert_eq!(
            t(Key::ArrowUp, Modifiers::NONE, false, false),
            Some(ExtensionAction::VolumeBy(10))
        );
        assert_eq!(
            t(Key::ArrowDown, Modifiers::NONE, false, false),
            Some(ExtensionAction::VolumeBy(-10))
        );
        assert_eq!(
            t(Key::M, Modifiers::NONE, false, false),
            Some(ExtensionAction::ToggleMute)
        );
        assert_eq!(
            t(Key::F, Modifiers::NONE, false, false),
            Some(ExtensionAction::ToggleFullscreen)
        );
        assert_eq!(
            t(Key::ArrowRight, ctrl(), false, false),
            Some(ExtensionAction::Next)
        );
        assert_eq!(t(Key::Q, Modifiers::NONE, false, false), None);
    }

    #[test]
    fn extension_text_focus_suppresses_everything_but_copy() {
        let t = |key, mods| translate(key, mods, true, true, Layer::Extension);
        assert_eq!(t(Key::ArrowRight, Modifiers::NONE), None);
        assert_eq!(t(Key::ArrowRight, ctrl()), None);
        assert_eq!(t(Key::M, Modifiers::NONE), None);
        assert_eq!(t(Key::F, Modifiers::NONE), None);
        assert_eq!(
            t(
                Key::C,
                Modifiers {
                    command: true,
                    shift: true,
                    ..Modifiers::NONE
                },
            ),
            Some(ExtensionAction::CopyTrackInfo)
        );
    }

    #[test]
    fn extension_command_alt_inert_except_copy_chord() {
        let t = |key, mods| translate(key, mods, false, false, Layer::Extension);
        assert_eq!(
            t(
                Key::ArrowRight,
                Modifiers {
                    command: true,
                    ..ctrl()
                }
            ),
            None
        );
        assert_eq!(
            t(
                Key::ArrowRight,
                Modifiers {
                    alt: true,
                    ..ctrl()
                }
            ),
            None
        );
        assert_eq!(
            t(
                Key::C,
                Modifiers {
                    alt: true,
                    shift: true,
                    ..Modifiers::NONE
                }
            ),
            None
        );
        assert_eq!(
            t(
                Key::C,
                Modifiers {
                    command: true,
                    ..Modifiers::NONE
                }
            ),
            None
        );
    }

    #[test]
    fn media_key_action_covers_the_six_direct_actions() {
        assert_eq!(
            media_key_action(MediaKey::PlayPause),
            ExtensionAction::TogglePlayPause
        );
        assert_eq!(media_key_action(MediaKey::NextTrack), ExtensionAction::Next);
        assert_eq!(
            media_key_action(MediaKey::PreviousTrack),
            ExtensionAction::Previous
        );
        assert_eq!(
            media_key_action(MediaKey::VolumeUp),
            ExtensionAction::VolumeBy(10)
        );
        assert_eq!(
            media_key_action(MediaKey::VolumeDown),
            ExtensionAction::VolumeBy(-10)
        );
        assert_eq!(
            media_key_action(MediaKey::VolumeMute),
            ExtensionAction::ToggleMute
        );
    }

    #[test]
    fn media_key_from_egui_key_is_none_while_egui_has_no_media_variants() {
        // egui 0.33.3 has no Media* Key variants (enum ends at
        // BrowserBack), so no Key maps to a media key today.
        assert_eq!(media_key_from_egui_key(Key::Space), None);
        assert_eq!(media_key_from_egui_key(Key::ArrowRight), None);
        assert_eq!(media_key_from_egui_key(Key::BrowserBack), None);
    }
}
