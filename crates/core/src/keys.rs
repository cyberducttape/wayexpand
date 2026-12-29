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
    #[error("write the + key as plus, for example Ctrl+plus")]
    LiteralPlus,
}

impl KeyChord {
    /// Parse a human-readable chord such as `Ctrl+Alt+M` or `Super+Enter`.
    /// Modifier names are case-insensitive; the key name is normalized to
    /// uppercase for stable comparisons and diagnostics.
    pub fn parse(value: &str) -> Result<Self, KeyChordError> {
        if value.trim().is_empty() {
            return Err(KeyChordError::Empty);
        }
        // `+` separates the parts of a chord, so the plus key itself is
        // spelled by its keysym name, `plus`.
        if value.trim() == "+" || value.trim_end().ends_with("++") {
            return Err(KeyChordError::LiteralPlus);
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

    /// Whether the key name is one a backend can report: an XKB keysym name
    /// (in any case), one of the spellings [`KeyChord::parse`] accepts for
    /// them, or a `U`+hex Unicode keysym. A chord naming any other key can
    /// never match.
    pub fn key_is_known(&self) -> bool {
        is_known_key_name(&self.key)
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
/// A single character other than a letter or digit (`!`, `/`, `ä`) is
/// written as the keysym that types it (EXCLAM, SLASH, ADIAERESIS), which
/// is the name the backends report for that key (WX-1229-07).
fn canonical_key_name(name: &str) -> String {
    let mut characters = name.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        if !character.is_ascii_alphanumeric() {
            if let Some(keysym) = character_keysym_name(character) {
                return keysym;
            }
        }
    }
    let upper = name.to_ascii_uppercase();
    if let Some(code_point) = unicode_key_name_code_point(&upper) {
        // `U1F600` and `U0001F600` name the same Unicode keysym; capture
        // reports xkbcommon's spelling. A `U` name stays a Unicode keysym
        // name: a keymap that uses the Unicode keysym (`U03C8`) is reported
        // by that name, not as the legacy keysym (GREEK_PSI).
        return unicode_key_name(code_point);
    }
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

/// The upper-cased keysym name XKB reports for the key that types
/// `character`, or `U`+hex for an unnamed Unicode keysym.
fn character_keysym_name(character: char) -> Option<String> {
    let keysym = xkeysym::Keysym::from_char(character);
    if keysym == xkeysym::Keysym::NoSymbol {
        return None;
    }
    Some(keysym_name(keysym).unwrap_or_else(|| unicode_key_name(u32::from(character))))
}

/// The name xkbcommon gives an unnamed Unicode keysym: `U` and four hex
/// digits in the Basic Multilingual Plane, eight above it (`U0001F600`).
/// Capture reports exactly this spelling, and chords are compared by name.
fn unicode_key_name(code_point: u32) -> String {
    if code_point > 0xffff {
        format!("U{code_point:08X}")
    } else {
        format!("U{code_point:04X}")
    }
}

/// The code point of an upper-cased `U`+hex key name (4 to 8 digits) that
/// names a Unicode scalar value.
fn unicode_key_name_code_point(name: &str) -> Option<u32> {
    let hex = name.strip_prefix('U')?;
    if !(4..=8).contains(&hex.len()) || !hex.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let code_point = u32::from_str_radix(hex, 16).ok()?;
    char::from_u32(code_point).map(u32::from)
}

/// The upper-cased name xkbcommon gives `keysym`. The xkeysym crate spells
/// names as C constants (`XK_exclam`, `XF86XK_AudioPlay`); xkbcommon drops
/// the `XK_` (`exclam`, `XF86AudioPlay`).
fn keysym_name(keysym: xkeysym::Keysym) -> Option<String> {
    let constant = keysym.name()?;
    let (vendor, name) = constant.split_once("XK_")?;
    Some(format!("{vendor}{name}").to_ascii_uppercase())
}

/// Upper-cased names of the keysyms XKB defines, by the ranges they occupy.
fn known_keysym_names() -> &'static std::collections::HashSet<String> {
    static NAMES: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        const RANGES: [std::ops::RangeInclusive<u32>; 9] = [
            0x0000..=0x2fff,
            0xf000..=0xffff,
            0x00ff_ffff..=0x00ff_ffff,
            0x0100_0000..=0x0100_2fff,
            0x1000_0000..=0x1000_00ff,
            0x1000_f000..=0x1000_ffff,
            0x1004_f000..=0x1005_ffff,
            0x1008_1000..=0x1008_1fff,
            0x1008_f000..=0x1008_ffff,
        ];
        RANGES
            .into_iter()
            .flatten()
            .filter_map(|raw| keysym_name(xkeysym::Keysym::new(raw)))
            .collect()
    })
}

fn is_known_key_name(key: &str) -> bool {
    if matches!(
        key,
        "ENTER" | "ESC" | "PRIOR" | "NEXT" | "KP_PRIOR" | "KP_NEXT"
    ) {
        return true;
    }
    if unicode_key_name_code_point(key).is_some() {
        return true;
    }
    known_keysym_names().contains(key)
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

    /// WX-1229-07: literal punctuation is written as the keysym the key
    /// types, which is the name the backends report.
    #[test]
    fn literal_punctuation_names_the_keysym_it_types() {
        for (literal, keysym) in [
            ("!", "EXCLAM"),
            ("?", "QUESTION"),
            ("/", "SLASH"),
            ("\\", "BACKSLASH"),
            (";", "SEMICOLON"),
            (":", "COLON"),
            ("=", "EQUAL"),
            ("-", "MINUS"),
            ("_", "UNDERSCORE"),
            ("@", "AT"),
            ("&", "AMPERSAND"),
            ("ä", "ADIAERESIS"),
            ("Ä", "ADIAERESIS"),
            ("ß", "SSHARP"),
            ("é", "EACUTE"),
            ("§", "SECTION"),
            ("€", "EUROSIGN"),
            ("с", "CYRILLIC_ES"),
            ("ψ", "GREEK_PSI"),
        ] {
            let chord = KeyChord::parse(&format!("Ctrl+Shift+{literal}")).unwrap();
            assert_eq!(chord.key, keysym, "{literal}");
            assert!(chord.key_is_known(), "{literal}");
            // The keysym spelling is the same chord.
            assert_eq!(
                chord,
                KeyChord::parse(&format!("ctrl+shift+{keysym}")).unwrap()
            );
        }
        // Letters and digits keep their names.
        assert_eq!(KeyChord::parse("Ctrl+a").unwrap().key, "A");
        assert_eq!(KeyChord::parse("Ctrl+1").unwrap().key, "1");
    }

    #[test]
    fn the_plus_key_is_spelled_plus() {
        assert_eq!(KeyChord::parse("Ctrl+plus").unwrap().key, "PLUS");
        for value in ["Ctrl++", "+", "Ctrl+Shift++ "] {
            assert_eq!(
                KeyChord::parse(value).unwrap_err(),
                KeyChordError::LiteralPlus,
                "{value}"
            );
        }
    }

    /// Capture reports an unnamed supplementary character as `U` and eight
    /// hex digits (xkbcommon's spelling); every way of writing that key
    /// matches it.
    #[test]
    fn unicode_key_names_use_the_spelling_capture_reports() {
        for written in ["Ctrl+😀", "Ctrl+U1F600", "Ctrl+u0001f600", "Ctrl+U01F600"] {
            let chord = KeyChord::parse(written).unwrap();
            assert_eq!(chord.key, "U0001F600", "{written}");
            assert!(chord.key_is_known(), "{written}");
        }
        // A `U` name stays the Unicode keysym capture reports for it.
        assert_eq!(KeyChord::parse("Ctrl+u03c8").unwrap().key, "U03C8");
        // Not a Unicode scalar value: left as written, and unknown.
        let surrogate = KeyChord::parse("Ctrl+UD800").unwrap();
        assert_eq!(surrogate.key, "UD800");
        assert!(!surrogate.key_is_known());
        // Key names that merely start with U are untouched.
        assert_eq!(KeyChord::parse("Ctrl+Up").unwrap().key, "UP");
    }

    #[test]
    fn unknown_key_names_are_recognized() {
        for known in [
            "Ctrl+F5",
            "Super+Return",
            "Ctrl+PgUp",
            "Ctrl+KP_Enter",
            "Shift+ISO_Left_Tab",
            "Ctrl+Cyrillic_es",
            "XF86AudioPlay",
            "Ctrl+U1F600",
            "Ctrl+Delete",
        ] {
            assert!(KeyChord::parse(known).unwrap().key_is_known(), "{known}");
        }
        for unknown in [
            "Ctrl+PrintScreen",
            "Ctrl+Exclamation",
            "Ctrl+UZZZZ",
            "Ctrl+Foo",
        ] {
            assert!(
                !KeyChord::parse(unknown).unwrap().key_is_known(),
                "{unknown}"
            );
        }
    }
}
