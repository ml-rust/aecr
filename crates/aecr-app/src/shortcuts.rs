//! Headless keyboard shortcut chord representation and action matching.

use aecr_view::RenderMode;
use dioxus_native::winit::event::KeyEvent;
use dioxus_native::winit::keyboard::{Key, ModifiersState, NamedKey};

/// Semantic workbench command triggered by a keyboard shortcut chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    /// Undo the latest committed Command Bus transaction (`Ctrl/Cmd+Z`).
    Undo,
    /// Redo the most recently undone Command Bus transaction (`Ctrl/Cmd+Y` or `Ctrl/Cmd+Shift+Z`).
    Redo,
    /// Fit the orbit camera to the active scene bounds (`F`).
    FitView,
    /// Toggle the 6-face axis-aligned section box (`X`).
    ToggleSectionBox,
    /// Toggle between Perspective and Orthographic camera projections (`P`).
    ToggleProjection,
    /// Switch the viewport shading or overlay mode (`1`..`4`).
    SetRenderMode(RenderMode),
    /// Toggle the `Cmd+K` command palette modal (`Ctrl/Cmd+K`).
    ToggleCommandPalette,
    /// Clear the active element selection or close the command palette (`Escape`).
    ClearSelection,
    /// Delete the currently selected PIG elements (`Delete` or `Backspace`).
    DeleteSelected,
}

/// Normalized keyboard chord decoupled from any windowing or display server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyChord {
    /// Whether Ctrl or Super/Command is held.
    pub primary_mod: bool,
    /// Whether Shift is held.
    pub shift: bool,
    /// Whether Alt/Option is held.
    pub alt: bool,
    /// Lowercase logical key name (e.g. `"z"`, `"f"`, `"1"`, `"escape"`).
    pub key: String,
}

impl KeyChord {
    /// Creates a normalized [`KeyChord`] with a lowercased key identifier.
    pub fn new(primary_mod: bool, shift: bool, alt: bool, key: impl Into<String>) -> Self {
        Self {
            primary_mod,
            shift,
            alt,
            key: key.into().to_ascii_lowercase(),
        }
    }

    /// Converts a `winit` [`KeyEvent`] and [`ModifiersState`] into a [`KeyChord`].
    pub fn from_winit(event: &KeyEvent, modifiers: ModifiersState) -> Option<Self> {
        let key = match &event.logical_key {
            Key::Character(ch) => ch.to_ascii_lowercase(),
            Key::Named(NamedKey::Escape) => "escape".to_owned(),
            Key::Named(NamedKey::Delete) => "delete".to_owned(),
            Key::Named(NamedKey::Backspace) => "backspace".to_owned(),
            _ => return None,
        };
        let primary_mod = modifiers.control_key() || modifiers.meta_key();
        Some(Self {
            primary_mod,
            shift: modifiers.shift_key(),
            alt: modifiers.alt_key(),
            key,
        })
    }
}

/// Resolves a normalized [`KeyChord`] into a [`ShortcutAction`], if bound.
pub fn match_shortcut(chord: &KeyChord) -> Option<ShortcutAction> {
    if chord.alt {
        return None;
    }

    if chord.primary_mod {
        return match (chord.key.as_str(), chord.shift) {
            ("k", false) => Some(ShortcutAction::ToggleCommandPalette),
            ("z", false) => Some(ShortcutAction::Undo),
            ("z", true) | ("y", false) => Some(ShortcutAction::Redo),
            _ => None,
        };
    }

    if chord.shift {
        return None;
    }

    match chord.key.as_str() {
        "f" => Some(ShortcutAction::FitView),
        "x" => Some(ShortcutAction::ToggleSectionBox),
        "p" => Some(ShortcutAction::ToggleProjection),
        "1" => Some(ShortcutAction::SetRenderMode(RenderMode::PbrLite)),
        "2" => Some(ShortcutAction::SetRenderMode(RenderMode::Clay)),
        "3" => Some(ShortcutAction::SetRenderMode(RenderMode::Wireframe)),
        "4" => Some(ShortcutAction::SetRenderMode(RenderMode::DiffOverlay)),
        "escape" => Some(ShortcutAction::ClearSelection),
        "delete" | "backspace" => Some(ShortcutAction::DeleteSelected),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use aecr_view::RenderMode;

    use super::{KeyChord, ShortcutAction, match_shortcut};

    #[test]
    fn matches_undo_redo_and_viewport_chords() {
        assert_eq!(
            match_shortcut(&KeyChord::new(true, false, false, "k")),
            Some(ShortcutAction::ToggleCommandPalette)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(true, false, false, "K")),
            Some(ShortcutAction::ToggleCommandPalette)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(true, false, false, "z")),
            Some(ShortcutAction::Undo)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(true, true, false, "Z")),
            Some(ShortcutAction::Redo)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(true, false, false, "y")),
            Some(ShortcutAction::Redo)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "f")),
            Some(ShortcutAction::FitView)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "x")),
            Some(ShortcutAction::ToggleSectionBox)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "p")),
            Some(ShortcutAction::ToggleProjection)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "1")),
            Some(ShortcutAction::SetRenderMode(RenderMode::PbrLite))
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "2")),
            Some(ShortcutAction::SetRenderMode(RenderMode::Clay))
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "3")),
            Some(ShortcutAction::SetRenderMode(RenderMode::Wireframe))
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "4")),
            Some(ShortcutAction::SetRenderMode(RenderMode::DiffOverlay))
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "escape")),
            Some(ShortcutAction::ClearSelection)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "delete")),
            Some(ShortcutAction::DeleteSelected)
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "backspace")),
            Some(ShortcutAction::DeleteSelected)
        );
    }

    #[test]
    fn ignores_unbound_and_alt_modified_chords() {
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, true, "f")),
            None
        );
        assert_eq!(match_shortcut(&KeyChord::new(true, false, true, "z")), None);
        assert_eq!(
            match_shortcut(&KeyChord::new(false, true, false, "f")),
            None
        );
        assert_eq!(
            match_shortcut(&KeyChord::new(false, false, false, "q")),
            None
        );
    }
}
