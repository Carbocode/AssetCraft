use craft::egui::{Event, Key, Modifiers, Ui};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How the Quick Preview shortcut (`Space` by default) opens and closes the viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickPreviewMode {
    /// Quick tap (< 250ms) stays open until pressed again or Esc; hold (>= 250ms) closes on release.
    #[default]
    Hybrid,
    /// Press to open, press again (or Esc) to close (Eagle / macOS Quick Look style).
    Toggle,
    /// Preview stays open only while the shortcut key is held down and closes immediately on release.
    Hold,
}

/// Customizable keyboard shortcut actions across Library and File Browser workspaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutAction {
    QuickPreview,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
    MoveToTrash,
    FocusSearch,
    ToggleNavigation,
    ToggleInspector,
    Reshuffle,
}

impl ShortcutAction {
    pub const ALL: &'static [Self] = &[
        Self::QuickPreview,
        Self::SelectAll,
        Self::Copy,
        Self::Cut,
        Self::Paste,
        Self::Undo,
        Self::Redo,
        Self::MoveToTrash,
        Self::FocusSearch,
        Self::ToggleNavigation,
        Self::ToggleInspector,
        Self::Reshuffle,
    ];

    pub const fn pref_key(self) -> &'static str {
        match self {
            Self::QuickPreview => "shortcuts.quick_preview",
            Self::SelectAll => "shortcuts.select_all",
            Self::Copy => "shortcuts.copy",
            Self::Cut => "shortcuts.cut",
            Self::Paste => "shortcuts.paste",
            Self::Undo => "shortcuts.undo",
            Self::Redo => "shortcuts.redo",
            Self::MoveToTrash => "shortcuts.move_to_trash",
            Self::FocusSearch => "shortcuts.focus_search",
            Self::ToggleNavigation => "shortcuts.toggle_navigation",
            Self::ToggleInspector => "shortcuts.toggle_inspector",
            Self::Reshuffle => "shortcuts.reshuffle",
        }
    }

    pub fn from_pref_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.pref_key() == key)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::QuickPreview => "Quick Preview (open / close)",
            Self::SelectAll => "Select all",
            Self::Copy => "Copy",
            Self::Cut => "Cut",
            Self::Paste => "Paste",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::MoveToTrash => "Move to Trash",
            Self::FocusSearch => "Focus search",
            Self::ToggleNavigation => "Toggle Navigation sidebar",
            Self::ToggleInspector => "Toggle Inspector sidebar",
            Self::Reshuffle => "Shuffle / Random sort",
        }
    }

    pub const fn keywords(self) -> &'static str {
        match self {
            Self::QuickPreview => "quick preview spacebar look open close viewer",
            Self::SelectAll => "select all ctrl a",
            Self::Copy => "copy clipboard ctrl c",
            Self::Cut => "cut clipboard ctrl x",
            Self::Paste => "paste clipboard ctrl v",
            Self::Undo => "undo history ctrl z",
            Self::Redo => "redo history ctrl shift z",
            Self::MoveToTrash => "delete trash remove",
            Self::FocusSearch => "search find filter ctrl f",
            Self::ToggleNavigation => "navigation sidebar panel toggle ctrl b",
            Self::ToggleInspector => "inspector sidebar panel toggle ctrl i",
            Self::Reshuffle => "random shuffle sort order",
        }
    }

    pub fn default_binding(self) -> KeyBinding {
        match self {
            Self::QuickPreview => KeyBinding::new("Space", false, false, false),
            Self::SelectAll => KeyBinding::new("A", true, false, false),
            Self::Copy => KeyBinding::new("C", true, false, false),
            Self::Cut => KeyBinding::new("X", true, false, false),
            Self::Paste => KeyBinding::new("V", true, false, false),
            Self::Undo => KeyBinding::new("Z", true, false, false),
            Self::Redo => KeyBinding::new("Z", true, true, false),
            Self::MoveToTrash => KeyBinding::new("Delete", false, false, false),
            Self::FocusSearch => KeyBinding::new("F", true, false, false),
            Self::ToggleNavigation => KeyBinding::new("B", true, false, false),
            Self::ToggleInspector => KeyBinding::new("I", true, false, false),
            Self::Reshuffle => KeyBinding::new("R", true, true, false),
        }
    }
}

/// A portable keyboard shortcut binding (Command on macOS, Ctrl on Linux/Windows).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyBinding {
    pub key: String,
    #[serde(default)]
    pub command: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureResult {
    None,
    Cancelled,
    Captured(KeyBinding),
}

impl KeyBinding {
    pub fn new(key: &str, command: bool, shift: bool, alt: bool) -> Self {
        Self {
            key: key.to_owned(),
            command,
            shift,
            alt,
        }
    }

    pub fn is_plain_space(&self) -> bool {
        self.key.eq_ignore_ascii_case("Space") && !self.command && !self.shift && !self.alt
    }

    pub fn modifiers(&self) -> Modifiers {
        let mut mods = Modifiers::NONE;
        if self.command {
            mods |= Modifiers::COMMAND;
        }
        if self.shift {
            mods |= Modifiers::SHIFT;
        }
        if self.alt {
            mods |= Modifiers::ALT;
        }
        mods
    }

    pub fn to_egui_key(&self) -> Option<Key> {
        key_from_name(&self.key)
    }

    pub fn consume(&self, ui: &mut Ui) -> bool {
        let Some(key) = self.to_egui_key() else {
            return false;
        };
        let mods = self.modifiers();
        ui.input_mut(|input| input.consume_key(mods, key))
    }

    pub fn display_label(&self) -> String {
        let key_display = match self.key.as_str() {
            "Space" => "Space",
            "Delete" => {
                if cfg!(target_os = "macos") {
                    "⌦"
                } else {
                    "Del"
                }
            }
            "Backspace" => {
                if cfg!(target_os = "macos") {
                    "⌫"
                } else {
                    "Backspace"
                }
            }
            "Enter" => {
                if cfg!(target_os = "macos") {
                    "↩"
                } else {
                    "Enter"
                }
            }
            "ArrowUp" => "↑",
            "ArrowDown" => "↓",
            "ArrowLeft" => "←",
            "ArrowRight" => "→",
            other => other,
        };
        if cfg!(target_os = "macos") {
            let mut out = String::new();
            if self.alt {
                out.push('⌥');
            }
            if self.shift {
                out.push('⇧');
            }
            if self.command {
                out.push('⌘');
            }
            out.push_str(key_display);
            out
        } else {
            let mut parts: Vec<&str> = Vec::new();
            if self.command {
                parts.push("Ctrl");
            }
            if self.alt {
                parts.push("Alt");
            }
            if self.shift {
                parts.push("Shift");
            }
            parts.push(key_display);
            parts.join("+")
        }
    }

    /// Captures the next key press from egui events while recording a shortcut in Preferences.
    pub fn capture_from_ui(ui: &mut Ui) -> CaptureResult {
        let mut captured = CaptureResult::None;
        ui.input_mut(|input| {
            let mut keep = Vec::with_capacity(input.events.len());
            for event in input.events.drain(..) {
                if captured != CaptureResult::None {
                    keep.push(event);
                    continue;
                }
                if let Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = &event
                {
                    if *key == Key::Escape {
                        captured = CaptureResult::Cancelled;
                        continue;
                    }
                    if let Some(name) = key_to_name(*key) {
                        captured = CaptureResult::Captured(KeyBinding {
                            key: name.to_owned(),
                            command: modifiers.command,
                            shift: modifiers.shift,
                            alt: modifiers.alt,
                        });
                        continue;
                    }
                }
                keep.push(event);
            }
            input.events = keep;
        });
        captured
    }
}

/// User-customizable keyboard shortcut map, persisted in DesktopSettings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutMap {
    bindings: BTreeMap<ShortcutAction, KeyBinding>,
}

impl Default for ShortcutMap {
    fn default() -> Self {
        let bindings = ShortcutAction::ALL
            .iter()
            .map(|&action| (action, action.default_binding()))
            .collect();
        Self { bindings }
    }
}

impl ShortcutMap {
    pub fn binding(&self, action: ShortcutAction) -> KeyBinding {
        self.bindings
            .get(&action)
            .cloned()
            .unwrap_or_else(|| action.default_binding())
    }

    pub fn set(&mut self, action: ShortcutAction, binding: KeyBinding) {
        self.bindings.insert(action, binding);
    }

    pub fn reset(&mut self, action: ShortcutAction) {
        self.bindings.insert(action, action.default_binding());
    }

    pub fn reset_all(&mut self) {
        *self = Self::default();
    }

    pub fn is_default(&self, action: ShortcutAction) -> bool {
        self.binding(action) == action.default_binding()
    }

    pub fn any_customized(&self) -> bool {
        ShortcutAction::ALL
            .iter()
            .any(|&action| !self.is_default(action))
    }

    pub fn conflict(&self, action: ShortcutAction, binding: &KeyBinding) -> Option<ShortcutAction> {
        ShortcutAction::ALL
            .iter()
            .copied()
            .find(|&other| other != action && self.binding(other) == *binding)
    }

    pub fn consume(&self, action: ShortcutAction, ui: &mut Ui) -> bool {
        self.binding(action).consume(ui)
    }

    pub fn hint(&self, action: ShortcutAction) -> String {
        self.binding(action).display_label()
    }
}

pub fn key_to_name(key: Key) -> Option<&'static str> {
    Some(match key {
        Key::A => "A",
        Key::B => "B",
        Key::C => "C",
        Key::D => "D",
        Key::E => "E",
        Key::F => "F",
        Key::G => "G",
        Key::H => "H",
        Key::I => "I",
        Key::J => "J",
        Key::K => "K",
        Key::L => "L",
        Key::M => "M",
        Key::N => "N",
        Key::O => "O",
        Key::P => "P",
        Key::Q => "Q",
        Key::R => "R",
        Key::S => "S",
        Key::T => "T",
        Key::U => "U",
        Key::V => "V",
        Key::W => "W",
        Key::X => "X",
        Key::Y => "Y",
        Key::Z => "Z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::Space => "Space",
        Key::Enter => "Enter",
        Key::Tab => "Tab",
        Key::Backspace => "Backspace",
        Key::Delete => "Delete",
        Key::Insert => "Insert",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        _ => return None,
    })
}

pub fn key_from_name(name: &str) -> Option<Key> {
    Some(match name {
        "A" | "a" => Key::A,
        "B" | "b" => Key::B,
        "C" | "c" => Key::C,
        "D" | "d" => Key::D,
        "E" | "e" => Key::E,
        "F" | "f" => Key::F,
        "G" | "g" => Key::G,
        "H" | "h" => Key::H,
        "I" | "i" => Key::I,
        "J" | "j" => Key::J,
        "K" | "k" => Key::K,
        "L" | "l" => Key::L,
        "M" | "m" => Key::M,
        "N" | "n" => Key::N,
        "O" | "o" => Key::O,
        "P" | "p" => Key::P,
        "Q" | "q" => Key::Q,
        "R" | "r" => Key::R,
        "S" | "s" => Key::S,
        "T" | "t" => Key::T,
        "U" | "u" => Key::U,
        "V" | "v" => Key::V,
        "W" | "w" => Key::W,
        "X" | "x" => Key::X,
        "Y" | "y" => Key::Y,
        "Z" | "z" => Key::Z,
        "0" => Key::Num0,
        "1" => Key::Num1,
        "2" => Key::Num2,
        "3" => Key::Num3,
        "4" => Key::Num4,
        "5" => Key::Num5,
        "6" => Key::Num6,
        "7" => Key::Num7,
        "8" => Key::Num8,
        "9" => Key::Num9,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        "Space" | "space" => Key::Space,
        "Enter" => Key::Enter,
        "Tab" => Key::Tab,
        "Backspace" => Key::Backspace,
        "Delete" => Key::Delete,
        "Insert" => Key::Insert,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "ArrowUp" => Key::ArrowUp,
        "ArrowDown" => Key::ArrowDown,
        "ArrowLeft" => Key::ArrowLeft,
        "ArrowRight" => Key::ArrowRight,
        "/" => Key::Slash,
        "\\" => Key::Backslash,
        "," => Key::Comma,
        "." => Key::Period,
        "-" => Key::Minus,
        "=" => Key::Equals,
        "[" => Key::OpenBracket,
        "]" => Key::CloseBracket,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shortcut_map_has_no_conflicts_and_valid_keys() {
        let map = ShortcutMap::default();
        assert!(!map.any_customized());
        for &action in ShortcutAction::ALL {
            let binding = map.binding(action);
            assert!(
                binding.to_egui_key().is_some(),
                "default binding for {action:?} should map to an egui Key"
            );
            assert_eq!(
                map.conflict(action, &binding),
                None,
                "default binding for {action:?} should not conflict with another action"
            );
            assert!(!binding.display_label().is_empty());
        }
        assert!(map.binding(ShortcutAction::QuickPreview).is_plain_space());
    }

    #[test]
    fn rebinding_detects_conflicts_and_resets_cleanly() {
        let mut map = ShortcutMap::default();
        let custom = KeyBinding::new("P", false, false, false);
        assert_eq!(map.conflict(ShortcutAction::QuickPreview, &custom), None);
        map.set(ShortcutAction::QuickPreview, custom.clone());
        assert!(map.any_customized());
        assert!(!map.is_default(ShortcutAction::QuickPreview));
        assert_eq!(
            map.conflict(ShortcutAction::Copy, &custom),
            Some(ShortcutAction::QuickPreview)
        );
        map.reset(ShortcutAction::QuickPreview);
        assert!(map.is_default(ShortcutAction::QuickPreview));
        assert!(!map.any_customized());
    }

    #[test]
    fn shortcut_map_roundtrips_through_json_and_fills_missing_defaults() {
        let mut map = ShortcutMap::default();
        map.set(
            ShortcutAction::QuickPreview,
            KeyBinding::new("Enter", false, false, false),
        );
        let encoded = serde_json::to_string(&map).unwrap();
        let decoded: ShortcutMap = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, map);

        // Partial/empty deserialization fills defaults.
        let empty: ShortcutMap = serde_json::from_str("{}").unwrap();
        assert_eq!(
            empty.binding(ShortcutAction::QuickPreview),
            ShortcutAction::QuickPreview.default_binding()
        );
    }
}
