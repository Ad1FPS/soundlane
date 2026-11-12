//! Key-combination parsing and formatting.
//!
//! This module is deliberately free of Windows API calls so that it can be
//! unit tested without touching the keyboard or the message loop.

use std::fmt;

/// A virtual-key code together with the modifier keys that must be held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    /// The Windows virtual-key code of the non-modifier key.
    pub vk: u32,
    /// Whether Ctrl must be held.
    pub ctrl: bool,
    /// Whether Alt must be held.
    pub alt: bool,
    /// Whether Shift must be held.
    pub shift: bool,
    /// Whether the Windows key must be held.
    pub win: bool,
}

impl KeyCombo {
    /// Parses a combination such as `Ctrl+Alt+F13`.
    ///
    /// Modifier names are case-insensitive and may appear in any order. The
    /// final `+`-separated component is the key name. Returns `None` for
    /// unknown key or modifier names.
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let key_name = parts.pop()?;
        if key_name.is_empty() {
            return None;
        }

        let vk = vk_from_name(key_name)?;
        let mut combo = Self {
            vk,
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
        };

        for part in parts {
            if part.is_empty() {
                return None;
            }
            if part.eq_ignore_ascii_case("ctrl") {
                combo.ctrl = true;
            } else if part.eq_ignore_ascii_case("alt") {
                combo.alt = true;
            } else if part.eq_ignore_ascii_case("shift") {
                combo.shift = true;
            } else if part.eq_ignore_ascii_case("win") {
                combo.win = true;
            } else {
                return None;
            }
        }

        Some(combo)
    }

    /// Returns whether this combination matches a key press while the given
    /// modifiers are held.
    pub(crate) fn matches(&self, vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> bool {
        self.vk == vk
            && self.ctrl == ctrl
            && self.alt == alt
            && self.shift == shift
            && self.win == win
    }

    /// Returns whether this combination names `vk` and requires no modifiers.
    ///
    /// Only the hook's volume-key fallback uses this. A game or Alt+Tab can
    /// leave Ctrl/Alt/Shift/Win reported as down even though the player is not
    /// holding them, so a plain volume binding must still match. Bindings that
    /// declare their own modifiers keep using [`Self::matches`].
    pub(crate) fn matches_without_modifiers(&self, vk: u32) -> bool {
        self.vk == vk && !self.ctrl && !self.alt && !self.shift && !self.win
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.alt {
            f.write_str("Alt+")?;
        }
        if self.shift {
            f.write_str("Shift+")?;
        }
        if self.win {
            f.write_str("Win+")?;
        }

        if (0x70..=0x87).contains(&self.vk) {
            return write!(f, "F{}", self.vk - 0x70 + 1);
        }
        if (0x41..=0x5A).contains(&self.vk) {
            let c = char::from_u32(self.vk).unwrap_or('?');
            return write!(f, "{c}");
        }
        if (0x30..=0x39).contains(&self.vk) {
            let c = char::from_u32(self.vk).unwrap_or('?');
            return write!(f, "{c}");
        }
        if (0x60..=0x69).contains(&self.vk) {
            return write!(f, "Numpad{}", self.vk - 0x60);
        }

        let name = match self.vk {
            0xAF => "VolumeUp",
            0xAE => "VolumeDown",
            0xAD => "VolumeMute",
            0xB0 => "MediaNext",
            0xB1 => "MediaPrev",
            0xB2 => "MediaStop",
            0xB3 => "MediaPlayPause",
            0x20 => "Space",
            0x0D => "Enter",
            0x1B => "Escape",
            0x09 => "Tab",
            0x2D => "Insert",
            0x2E => "Delete",
            0x24 => "Home",
            0x23 => "End",
            0x21 => "PageUp",
            0x22 => "PageDown",
            0x26 => "Up",
            0x28 => "Down",
            0x25 => "Left",
            0x27 => "Right",
            0x13 => "Pause",
            0x14 => "ScrollLock",
            other => return write!(f, "VK_{other:02X}"),
        };
        f.write_str(name)
    }
}

/// Maps a canonical key name (case-insensitive) to a virtual-key code.
fn vk_from_name(name: &str) -> Option<u32> {
    // Named keys with no numeric suffix.
    let named = [
        ("volumeup", 0xAF),
        ("volumedown", 0xAE),
        ("volumemute", 0xAD),
        ("medianext", 0xB0),
        ("mediaprev", 0xB1),
        ("mediastop", 0xB2),
        ("mediaplaypause", 0xB3),
        ("space", 0x20),
        ("enter", 0x0D),
        ("escape", 0x1B),
        ("tab", 0x09),
        ("insert", 0x2D),
        ("delete", 0x2E),
        ("home", 0x24),
        ("end", 0x23),
        ("pageup", 0x21),
        ("pagedown", 0x22),
        ("up", 0x26),
        ("down", 0x28),
        ("left", 0x25),
        ("right", 0x27),
        ("pause", 0x13),
        ("scrolllock", 0x14),
    ];
    for (candidate, vk) in named {
        if name.eq_ignore_ascii_case(candidate) {
            return Some(vk);
        }
    }

    let upper = name.to_ascii_uppercase();

    // F1..F24.
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(number) = rest.parse::<u32>() {
            if (1..=24).contains(&number) {
                return Some(0x70 + number - 1);
            }
            return None;
        }
    }

    // Numpad0..Numpad9.
    if let Some(rest) = upper.strip_prefix("NUMPAD") {
        if rest.len() == 1 {
            let digit = rest.as_bytes()[0];
            if digit.is_ascii_digit() {
                return Some(0x60 + u32::from(digit - b'0'));
            }
        }
        return None;
    }

    // A..Z and 0..9.
    if upper.len() == 1 {
        let byte = upper.as_bytes()[0];
        if byte.is_ascii_uppercase() || byte.is_ascii_digit() {
            return Some(u32::from(byte));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_key() {
        let combo = KeyCombo::parse("VolumeUp").expect("VolumeUp should parse");
        assert_eq!(
            combo,
            KeyCombo {
                vk: 0xAF,
                ctrl: false,
                alt: false,
                shift: false,
                win: false,
            }
        );
    }

    #[test]
    fn parses_modifiers() {
        let combo = KeyCombo::parse("Ctrl+Alt+F13").expect("combo should parse");
        assert_eq!(combo.vk, 0x7C);
        assert!(combo.ctrl);
        assert!(combo.alt);
        assert!(!combo.shift);
        assert!(!combo.win);
    }

    #[test]
    fn parses_all_modifiers_in_any_order() {
        let combo = KeyCombo::parse("win+shift+alt+ctrl+A").expect("combo should parse");
        assert_eq!(combo.vk, 0x41);
        assert!(combo.ctrl && combo.alt && combo.shift && combo.win);
        assert_eq!(combo.to_string(), "Ctrl+Alt+Shift+Win+A");
    }

    #[test]
    fn parsing_is_case_insensitive() {
        assert_eq!(KeyCombo::parse("volumeup").unwrap().vk, 0xAF);
        assert_eq!(KeyCombo::parse("NUMPAD9").unwrap().vk, 0x69);
        assert_eq!(KeyCombo::parse("pageup").unwrap().vk, 0x21);
        assert_eq!(KeyCombo::parse("scrollLOCK").unwrap().vk, 0x14);
    }

    #[test]
    fn ignores_whitespace_around_components() {
        let combo = KeyCombo::parse(" ctrl + alt + f13 ").expect("combo should parse");
        assert_eq!(combo.to_string(), "Ctrl+Alt+F13");
    }

    #[test]
    fn duplicate_modifiers_are_accepted() {
        let combo = KeyCombo::parse("Ctrl+Ctrl+A").expect("combo should parse");
        assert!(combo.ctrl);
        assert_eq!(combo.vk, 0x41);
    }

    #[test]
    fn unknown_names_return_none() {
        assert!(KeyCombo::parse("Hyper+F13").is_none());
        assert!(KeyCombo::parse("F13+Ctrl").is_none());
        assert!(KeyCombo::parse("Banana").is_none());
        assert!(KeyCombo::parse("").is_none());
        assert!(KeyCombo::parse("Ctrl+").is_none());
        assert!(KeyCombo::parse("+").is_none());
    }

    #[test]
    fn f24_is_the_boundary() {
        let f24 = KeyCombo::parse("f24").expect("F24 should parse");
        assert_eq!(f24.vk, 0x87);
        assert_eq!(f24.to_string(), "F24");
        assert!(KeyCombo::parse("F25").is_none());
        assert!(KeyCombo::parse("F0").is_none());
    }

    #[test]
    fn every_supported_name_round_trips() {
        let mut names = vec![
            "VolumeUp",
            "VolumeDown",
            "VolumeMute",
            "MediaNext",
            "MediaPrev",
            "MediaStop",
            "MediaPlayPause",
            "Space",
            "Enter",
            "Escape",
            "Tab",
            "Insert",
            "Delete",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "Up",
            "Down",
            "Left",
            "Right",
            "Pause",
            "ScrollLock",
        ];
        for n in 1..=24 {
            // Keep the strings alive for the duration of the loop.
            names.push(Box::leak(format!("F{n}").into_boxed_str()));
        }
        for c in 'A'..='Z' {
            names.push(Box::leak(c.to_string().into_boxed_str()));
        }
        for d in 0..=9 {
            names.push(Box::leak(d.to_string().into_boxed_str()));
        }
        for d in 0..=9 {
            names.push(Box::leak(format!("Numpad{d}").into_boxed_str()));
        }

        for name in names {
            let combo = KeyCombo::parse(name).unwrap_or_else(|| panic!("{name} should parse"));
            assert_eq!(combo.to_string(), name, "canonical display for {name}");
            assert_eq!(KeyCombo::parse(&combo.to_string()), Some(combo));
        }
    }

    #[test]
    fn display_uses_canonical_modifier_order() {
        let combo = KeyCombo {
            vk: 0x70,
            ctrl: true,
            alt: true,
            shift: true,
            win: true,
        };
        assert_eq!(combo.to_string(), "Ctrl+Alt+Shift+Win+F1");
    }

    #[test]
    fn matches_checks_modifier_state_exactly() {
        let combo = KeyCombo::parse("Ctrl+F16").unwrap();
        assert!(combo.matches(0x7F, true, false, false, false));
        assert!(!combo.matches(0x7F, false, false, false, false));
        assert!(!combo.matches(0x7F, true, true, false, false));
        assert!(!combo.matches(0x7E, true, false, false, false));
    }

    #[test]
    fn matches_without_modifiers_requires_an_unmodified_combo() {
        let combo = KeyCombo::parse("VolumeUp").unwrap();
        assert!(combo.matches_without_modifiers(0xAF));
        assert!(!combo.matches_without_modifiers(0xAE));

        let ctrl = KeyCombo::parse("Ctrl+VolumeUp").unwrap();
        assert!(!ctrl.matches_without_modifiers(0xAF));
    }
}
