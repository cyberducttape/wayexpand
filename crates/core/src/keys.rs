//! Backend-independent keyboard chord types.
//!
//! Backends report physical/compositor-specific events; the automation layer
//! consumes this normalized representation. Keeping parsing here prevents
//! each backend and frontend from inventing slightly different hotkey syntax.

use std::fmt;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

#[derive(Debug, Clone)]
pub struct KeyChord {
    pub modifiers: Modifiers,
    pub key: String,
    /// Another name for a captured key, which a configured chord may use:
    /// its unshifted symbol when Shift changed it (Shift+1 on a US layout
    /// arrives as `EXCLAM` with `1` here), or its symbol in a Latin layout
    /// of the keymap when the active layout's is not Latin (C on a Russian
    /// layout arrives as `CYRILLIC_ES` with `C` here). Equality and hashing
    /// ignore it; [`KeyChord::matches`] reads it.
    pub alternate_key: Option<String>,
}

impl PartialEq for KeyChord {
    fn eq(&self, other: &Self) -> bool {
        self.modifiers == other.modifiers && self.key == other.key
    }
}

impl Eq for KeyChord {}

impl std::hash::Hash for KeyChord {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.modifiers.hash(state);
        self.key.hash(state);
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum KeyChordError {
    #[error("key chord is empty")]
    Empty,
    #[error("key chord has only modifiers; add a key, for example Ctrl+Alt+T")]
    OnlyModifiers,
    #[error("key chord contains an empty component")]
    EmptyComponent,
    #[error("unknown modifier {0:?}")]
    UnknownModifier(String),
    #[error("key chord must contain exactly one key")]
    MultipleKeys,
    #[error("key name is too long")]
    KeyTooLong,
}

impl KeyChord {
    /// Parse a human-readable chord such as `Ctrl+Alt+M` or `Super+Enter`.
    /// Modifier names are case-insensitive; the key name is normalized to
    /// uppercase for stable comparisons and diagnostics.
    pub fn parse(value: &str) -> Result<Self, KeyChordError> {
        if value.trim().is_empty() {
            return Err(KeyChordError::Empty);
        }
        let mut modifiers = Modifiers::default();
        let mut key = None;
        for component in value.split('+') {
            let component = component.trim();
            if component.is_empty() {
                return Err(KeyChordError::EmptyComponent);
            }
            match component.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers.ctrl = true,
                "alt" | "option" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "super" | "meta" | "win" | "logo" => modifiers.super_key = true,
                _ if key.is_none() => {
                    if component.chars().count() > 64 {
                        return Err(KeyChordError::KeyTooLong);
                    }
                    key = Some(canonical_key_name(component));
                }
                _ => return Err(KeyChordError::MultipleKeys),
            }
        }
        let Some(key) = key else {
            return Err(KeyChordError::OnlyModifiers);
        };
        Ok(Self {
            modifiers,
            key,
            alternate_key: None,
        })
    }

    /// Whether this configured chord matches the `captured` key event, by
    /// its symbol or by its alternate name.
    pub fn matches(&self, captured: &Self) -> bool {
        self == captured
            || captured
                .alternate()
                .is_some_and(|alternate| *self == alternate)
    }

    /// The captured chord named by its alternate name, if it has one.
    pub fn alternate(&self) -> Option<Self> {
        self.alternate_key.as_ref().map(|key| Self {
            modifiers: self.modifiers,
            key: key.clone(),
            alternate_key: None,
        })
    }
}

/// The name a captured key event carries for `name`. The backends report
/// XKB keysym names upper-cased, except that Return and KP_Enter arrive as
/// ENTER and Escape as ESC; a configured chord naming them by keysym must
/// still match. XKB names the page keys by their older synonyms Prior and
/// Next, so Page_Up and the common PageUp and PgUp spellings map there.
fn canonical_key_name(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "RETURN" | "KP_ENTER" => "ENTER".to_owned(),
        "ESCAPE" => "ESC".to_owned(),
        "PAGE_UP" | "PAGEUP" | "PGUP" => "PRIOR".to_owned(),
        "PAGE_DOWN" | "PAGEDOWN" | "PGDN" | "PGDOWN" => "NEXT".to_owned(),
        "KP_PAGE_UP" => "KP_PRIOR".to_owned(),
        "KP_PAGE_DOWN" => "KP_NEXT".to_owned(),
        _ => upper,
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let modifiers = [
            (self.modifiers.ctrl, "Ctrl"),
            (self.modifiers.alt, "Alt"),
            (self.modifiers.shift, "Shift"),
            (self.modifiers.super_key, "Super"),
        ];
        let mut first = true;
        for (enabled, name) in modifiers {
            if enabled {
                if !first {
                    formatter.write_str("+")?;
                }
                formatter.write_str(name)?;
                first = false;
            }
        }
        if !first {
            formatter.write_str("+")?;
        }
        formatter.write_str(&self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysym_names_match_the_names_captured_keys_carry() {
        // The backends report Return and KP_Enter as ENTER, Escape as ESC.
        let enter = KeyChord::parse("Ctrl+Enter").unwrap();
        assert_eq!(KeyChord::parse("ctrl+Return").unwrap(), enter);
        assert_eq!(KeyChord::parse("Ctrl+KP_Enter").unwrap(), enter);
        assert_eq!(enter.key, "ENTER");
        let escape = KeyChord::parse("Super+Esc").unwrap();
        assert_eq!(KeyChord::parse("super+Escape").unwrap(), escape);
        assert_eq!(escape.key, "ESC");
        // XKB reports the page keys as Prior and Next.
        for spelling in ["Ctrl+Page_Up", "Ctrl+PageUp", "Ctrl+PgUp", "ctrl+prior"] {
            assert_eq!(
                KeyChord::parse(spelling).unwrap().key,
                "PRIOR",
                "{spelling}"
            );
        }
        for spelling in ["Ctrl+Page_Down", "Ctrl+PageDown", "Ctrl+PgDn", "ctrl+next"] {
            assert_eq!(KeyChord::parse(spelling).unwrap().key, "NEXT", "{spelling}");
        }
    }

    #[test]
    fn parses_and_normalizes_chords() {
        let chord = KeyChord::parse("ctrl + alt + m").unwrap();
        assert_eq!(chord.to_string(), "Ctrl+Alt+M");
        assert!(chord.modifiers.ctrl);
        assert!(chord.modifiers.alt);
        assert!(!chord.modifiers.shift);
    }

    #[test]
    fn accepts_common_modifier_aliases() {
        let chord = KeyChord::parse("Control+Option+Win+Enter").unwrap();
        assert_eq!(chord.to_string(), "Ctrl+Alt+Super+ENTER");
    }

    #[test]
    fn rejects_ambiguous_or_empty_chords() {
        assert_eq!(KeyChord::parse("").unwrap_err(), KeyChordError::Empty);
        assert_eq!(
            KeyChord::parse("Ctrl+").unwrap_err(),
            KeyChordError::EmptyComponent
        );
        assert_eq!(
            KeyChord::parse("Ctrl+A+B").unwrap_err(),
            KeyChordError::MultipleKeys
        );
        assert_eq!(
            KeyChord::parse("Shift").unwrap_err(),
            KeyChordError::OnlyModifiers
        );
    }

    #[test]
    fn equality_is_suitable_for_dispatch() {
        let left = KeyChord::parse("Super+K").unwrap();
        let right = KeyChord::parse("logo+k").unwrap();
        assert!(left.matches(&right));
    }
}
