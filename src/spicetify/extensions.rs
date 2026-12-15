//! Manual native ports of selected Spicetify extensions (issue #6, via B).
//!
//! These are *ports of behaviour*, not transpilation: each module
//! re-implements, in Rust, what a well-known API-only Spicetify
//! extension does through `Spicetify.Player`. Extensions that poke the
//! XPUI DOM/React cannot be ported this way and are not represented
//! here; the corresponding JS stays unexecuted (see `docs/spicetify.md`).

use std::time::Duration;

/// An intention produced by an extension, executed by the host app
/// through the same paths as the on-screen controls.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionAction {
    TogglePlayPause,
    Next,
    Previous,
    /// Relative seek in whole seconds (may be negative).
    SeekBy(i64),
    /// Relative volume delta in percent points (may be negative).
    VolumeBy(i8),
    ToggleMute,
    ToggleFullscreen,
    /// Copy the current track's "title — artists" line to the clipboard.
    CopyTrackInfo,
}

/// Port of the classic `keyboardShortcut` extension behaviour:
/// transport and volume keys that work without reaching for the mouse.
///
/// Space only acts when no widget holds focus (so buttons and text
/// fields keep their native behaviour); every other shortcut is inert
/// while the user is typing in a text field.
pub fn translate_key(
    key: egui::Key,
    modifiers: egui::Modifiers,
    text_focused: bool,
    any_widget_focused: bool,
) -> Option<ExtensionAction> {
    use egui::Key::*;
    if modifiers.command || modifiers.alt {
        // Ctrl/Cmd shortcuts belong to the OS/app, except the
        // copy-track chord handled below.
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

/// Port of the `autoSkip` idea (skip intros/ads): when a track that
/// just started is shorter than the threshold, advance once. The
/// `already_handled` guard makes each start skip at most once, so a
/// queue of short tracks walks to the end instead of looping.
pub fn should_auto_skip(
    duration: Option<Duration>,
    threshold: Duration,
    already_handled_for_this_start: bool,
) -> bool {
    !already_handled_for_this_start && duration.is_some_and(|d| !d.is_zero() && d < threshold)
}

/// Default auto-skip threshold: tracks under 30s are treated as skippable.
pub const AUTO_SKIP_THRESHOLD: Duration = Duration::from_secs(30);

/// The set of ported extensions and whether each is enabled. State is
/// session-local; persistence belongs with the rest of settings later.
#[derive(Debug, Clone, Copy)]
pub struct ExtensionsState {
    pub keyboard_shortcuts: bool,
    pub auto_skip_short: bool,
}

impl Default for ExtensionsState {
    fn default() -> Self {
        Self {
            keyboard_shortcuts: true,
            auto_skip_short: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers};

    fn mods() -> Modifiers {
        Modifiers::NONE
    }

    #[test]
    fn keyboard_port_maps_transport_and_volume() {
        let none = Modifiers::NONE;
        assert_eq!(
            translate_key(Key::Space, none, false, false),
            Some(ExtensionAction::TogglePlayPause)
        );
        // Space with a focused button stays with the button.
        assert_eq!(translate_key(Key::Space, none, false, true), None);
        // Typing in a text field swallows everything but copy-track.
        assert_eq!(translate_key(Key::ArrowRight, none, true, true), None);
        assert_eq!(
            translate_key(
                Key::C,
                Modifiers {
                    command: true,
                    shift: true,
                    ..Modifiers::NONE
                },
                true,
                true,
            ),
            Some(ExtensionAction::CopyTrackInfo)
        );
        assert_eq!(
            translate_key(Key::ArrowRight, none, false, false),
            Some(ExtensionAction::SeekBy(10))
        );
        assert_eq!(
            translate_key(
                Key::ArrowRight,
                Modifiers {
                    ctrl: true,
                    ..Modifiers::NONE
                },
                false,
                false,
            ),
            Some(ExtensionAction::Next)
        );
        assert_eq!(
            translate_key(Key::ArrowDown, none, false, false),
            Some(ExtensionAction::VolumeBy(-10))
        );
        assert_eq!(
            translate_key(Key::M, none, false, false),
            Some(ExtensionAction::ToggleMute)
        );
        assert_eq!(
            translate_key(Key::F, none, false, false),
            Some(ExtensionAction::ToggleFullscreen)
        );
        assert_eq!(translate_key(Key::Q, mods(), false, false), None);
    }

    #[test]
    fn auto_skip_only_fires_once_for_short_known_durations() {
        let threshold = AUTO_SKIP_THRESHOLD;
        assert!(should_auto_skip(
            Some(Duration::from_secs(5)),
            threshold,
            false
        ));
        assert!(!should_auto_skip(
            Some(Duration::from_secs(5)),
            threshold,
            true
        ));
        assert!(!should_auto_skip(
            Some(Duration::from_secs(180)),
            threshold,
            false
        ));
        assert!(!should_auto_skip(None, threshold, false));
        assert!(!should_auto_skip(Some(Duration::ZERO), threshold, false));
    }
}
