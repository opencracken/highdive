//! Keys and key chords.

use alloc::{
    borrow::ToOwned,
    string::{String, ToString},
};
use core::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Modifier keys held while a key is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    /// No modifier.
    pub const NONE: Self = Self(0);
    /// The Command key.
    pub const COMMAND: Self = Self(1);
    /// The Control key.
    pub const CONTROL: Self = Self(1 << 1);
    /// The Option (Alt) key.
    pub const OPTION: Self = Self(1 << 2);
    /// The Shift key.
    pub const SHIFT: Self = Self(1 << 3);
    /// The Fn key.
    pub const FUNCTION: Self = Self(1 << 4);

    /// Canonical names, in the order they are written in a chord.
    const CANONICAL: [(Self, &'static str); 5] = [
        (Self::COMMAND, "cmd"),
        (Self::CONTROL, "ctrl"),
        (Self::OPTION, "opt"),
        (Self::SHIFT, "shift"),
        (Self::FUNCTION, "fn"),
    ];

    /// Every accepted spelling, written or spoken.
    const SPELLINGS: [(&'static str, Self); 11] = [
        ("cmd", Self::COMMAND),
        ("command", Self::COMMAND),
        ("meta", Self::COMMAND),
        ("super", Self::COMMAND),
        ("ctrl", Self::CONTROL),
        ("control", Self::CONTROL),
        ("opt", Self::OPTION),
        ("option", Self::OPTION),
        ("alt", Self::OPTION),
        ("shift", Self::SHIFT),
        ("fn", Self::FUNCTION),
    ];

    /// Whether every modifier in `other` is also in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The union of both sets.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether no modifier is held.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Looks up a single modifier by any accepted spelling, ignoring ASCII case.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::SPELLINGS
            .iter()
            .find(|(spelling, _)| spelling.eq_ignore_ascii_case(name))
            .map(|&(_, modifier)| modifier)
    }
}

/// A key on the keyboard, independent of keyboard layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A printable character, stored lowercase. Whitespace is never stored
    /// here: [`Key::from_char`] maps it to the named keys.
    Char(char),
    /// Return (Enter).
    Return,
    /// Tab.
    Tab,
    /// Space bar.
    Space,
    /// Escape.
    Escape,
    /// Delete backward (Backspace).
    Delete,
    /// Delete forward.
    ForwardDelete,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// Page Up.
    PageUp,
    /// Page Down.
    PageDown,
    /// A function key, F1 through F20.
    Function(u8),
}

impl Key {
    /// Highest supported function key.
    const MAX_FUNCTION: u8 = 20;

    /// Every accepted spelling of a named key. The first spelling of each key
    /// is its canonical name.
    const SPELLINGS: [(&'static str, Self); 24] = [
        ("return", Self::Return),
        ("enter", Self::Return),
        ("tab", Self::Tab),
        ("space", Self::Space),
        ("spacebar", Self::Space),
        ("esc", Self::Escape),
        ("escape", Self::Escape),
        ("delete", Self::Delete),
        ("backspace", Self::Delete),
        ("fwddelete", Self::ForwardDelete),
        ("forwarddelete", Self::ForwardDelete),
        ("up", Self::Up),
        ("down", Self::Down),
        ("left", Self::Left),
        ("right", Self::Right),
        ("home", Self::Home),
        ("end", Self::End),
        ("pageup", Self::PageUp),
        ("pagedown", Self::PageDown),
        ("plus", Self::Char('+')),
        ("minus", Self::Char('-')),
        ("comma", Self::Char(',')),
        ("period", Self::Char('.')),
        ("slash", Self::Char('/')),
    ];

    /// The key that produces `character`, if it is something a key can type.
    ///
    /// Letters are lowered; space, tab and line breaks become their named
    /// keys; other whitespace and control characters have no key.
    #[must_use]
    pub fn from_char(character: char) -> Option<Self> {
        match character {
            ' ' => Some(Self::Space),
            '\t' => Some(Self::Tab),
            '\n' | '\r' => Some(Self::Return),
            other if other.is_whitespace() || other.is_control() => None,
            other => {
                let mut lowered = other.to_lowercase();
                match (lowered.next(), lowered.next()) {
                    (Some(single), None) => Some(Self::Char(single)),
                    _ => Some(Self::Char(other)),
                }
            }
        }
    }

    /// Looks up a key by name (`return`, `esc`, `f5`, `plus`) or by its single
    /// character, ignoring ASCII case.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        if let Some(&(_, key)) = Self::SPELLINGS
            .iter()
            .find(|(spelling, _)| spelling.eq_ignore_ascii_case(name))
        {
            return Some(key);
        }
        let mut characters = name.chars();
        if let (Some(only), None) = (characters.next(), characters.next()) {
            return Self::from_char(only);
        }
        let digits = name.strip_prefix(['f', 'F'])?;
        let number = digits.parse::<u8>().ok()?;
        (1..=Self::MAX_FUNCTION)
            .contains(&number)
            .then_some(Self::Function(number))
    }

    /// The canonical name of a key that is not written as its own character.
    const fn fixed_name(self) -> Option<&'static str> {
        match self {
            Self::Return => Some("return"),
            Self::Tab => Some("tab"),
            Self::Space => Some("space"),
            Self::Escape => Some("esc"),
            Self::Delete => Some("delete"),
            Self::ForwardDelete => Some("fwddelete"),
            Self::Up => Some("up"),
            Self::Down => Some("down"),
            Self::Left => Some("left"),
            Self::Right => Some("right"),
            Self::Home => Some("home"),
            Self::End => Some("end"),
            Self::PageUp => Some("pageup"),
            Self::PageDown => Some("pagedown"),
            // `+` separates the parts of a chord, so it cannot stand for itself.
            Self::Char('+') => Some("plus"),
            Self::Char(_) | Self::Function(_) => None,
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = self.fixed_name() {
            return f.write_str(name);
        }
        match *self {
            Self::Function(number) => write!(f, "f{number}"),
            Self::Char(character) => write!(f, "{character}"),
            // Every remaining key has a fixed name and returned above.
            Self::Return
            | Self::Tab
            | Self::Space
            | Self::Escape
            | Self::Delete
            | Self::ForwardDelete
            | Self::Up
            | Self::Down
            | Self::Left
            | Self::Right
            | Self::Home
            | Self::End
            | Self::PageUp
            | Self::PageDown => Ok(()),
        }
    }
}

/// A key pressed together with zero or more modifiers, written `cmd+shift+t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyChord {
    /// Modifiers held during the press.
    pub modifiers: Modifiers,
    /// The key that is pressed.
    pub key: Key,
}

impl KeyChord {
    /// A key with modifiers.
    #[must_use]
    pub const fn new(modifiers: Modifiers, key: Key) -> Self {
        Self { modifiers, key }
    }

    /// A key on its own.
    #[must_use]
    pub const fn bare(key: Key) -> Self {
        Self {
            modifiers: Modifiers::NONE,
            key,
        }
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in Modifiers::CANONICAL {
            if self.modifiers.contains(modifier) {
                write!(f, "{name}+")?;
            }
        }
        write!(f, "{}", self.key)
    }
}

/// Why a string is not a key chord.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChordError {
    /// A part between `+` signs is missing.
    #[error("a key chord is a key, optionally preceded by modifiers joined with `+`")]
    EmptyPart,
    /// A part before the final key is not a modifier.
    #[error("`{0}` is not a modifier; use cmd, ctrl, opt, shift or fn")]
    UnknownModifier(String),
    /// The final part is not a key.
    #[error("`{0}` is not a key; use one character or a name such as return, tab, esc, up, f5")]
    UnknownKey(String),
}

impl FromStr for KeyChord {
    type Err = ChordError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut modifiers = Modifiers::NONE;
        let mut parts = text.split('+').map(str::trim).peekable();
        while let Some(part) = parts.next() {
            if part.is_empty() {
                return Err(ChordError::EmptyPart);
            }
            if parts.peek().is_none() {
                let key =
                    Key::from_name(part).ok_or_else(|| ChordError::UnknownKey(part.to_owned()))?;
                return Ok(Self { modifiers, key });
            }
            let modifier = Modifiers::from_name(part)
                .ok_or_else(|| ChordError::UnknownModifier(part.to_owned()))?;
            modifiers = modifiers.with(modifier);
        }
        Err(ChordError::EmptyPart)
    }
}

impl TryFrom<String> for KeyChord {
    type Error = ChordError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<KeyChord> for String {
    fn from(chord: KeyChord) -> Self {
        chord.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> KeyChord {
        text.parse().unwrap()
    }

    #[test]
    fn parses_modifiers_in_any_order_and_spelling() {
        let expected = KeyChord::new(Modifiers::COMMAND.with(Modifiers::SHIFT), Key::Char('t'));
        assert_eq!(chord("cmd+shift+t"), expected);
        assert_eq!(chord("Shift+Command+T"), expected);
        assert_eq!(chord(" shift + cmd + t "), expected);
    }

    #[test]
    fn writes_modifiers_in_canonical_order() {
        assert_eq!(
            chord("shift+opt+ctrl+cmd+return").to_string(),
            "cmd+ctrl+opt+shift+return"
        );
        assert_eq!(chord("enter").to_string(), "return");
        assert_eq!(chord("F5").to_string(), "f5");
        assert_eq!(chord("cmd+plus").to_string(), "cmd+plus");
    }

    #[test]
    fn a_single_letter_is_a_character_not_a_function_key() {
        assert_eq!(chord("f").key, Key::Char('f'));
        assert_eq!(chord("f1").key, Key::Function(1));
        assert_eq!(chord("f20").key, Key::Function(20));
    }

    #[test]
    fn rejects_malformed_chords() {
        assert_eq!("".parse::<KeyChord>(), Err(ChordError::EmptyPart));
        assert_eq!("cmd+".parse::<KeyChord>(), Err(ChordError::EmptyPart));
        assert_eq!("+t".parse::<KeyChord>(), Err(ChordError::EmptyPart));
        assert_eq!(
            "hyper+t".parse::<KeyChord>(),
            Err(ChordError::UnknownModifier("hyper".into()))
        );
        assert_eq!(
            "cmd+f21".parse::<KeyChord>(),
            Err(ChordError::UnknownKey("f21".into()))
        );
        assert_eq!(
            "cmd+nope".parse::<KeyChord>(),
            Err(ChordError::UnknownKey("nope".into()))
        );
    }

    #[test]
    fn every_spelling_round_trips_through_its_canonical_name() {
        for (spelling, key) in Key::SPELLINGS {
            assert_eq!(Key::from_name(spelling), Some(key), "{spelling}");
            assert_eq!(Key::from_name(&key.to_string()), Some(key), "{spelling}");
        }
        for (spelling, modifier) in Modifiers::SPELLINGS {
            assert_eq!(Modifiers::from_name(spelling), Some(modifier), "{spelling}");
        }
        for (modifier, name) in Modifiers::CANONICAL {
            assert_eq!(Modifiers::from_name(name), Some(modifier), "{name}");
        }
    }

    #[test]
    fn characters_map_to_keys() {
        assert_eq!(Key::from_char('A'), Some(Key::Char('a')));
        assert_eq!(Key::from_char(' '), Some(Key::Space));
        assert_eq!(Key::from_char('\n'), Some(Key::Return));
        assert_eq!(Key::from_char('\u{7}'), None);
    }

    #[test]
    fn serializes_as_its_written_form() {
        let json = serde_json::to_string(&chord("cmd+shift+t")).unwrap();
        assert_eq!(json, "\"cmd+shift+t\"");
        assert_eq!(
            serde_json::from_str::<KeyChord>(&json).unwrap(),
            chord("cmd+shift+t")
        );
        assert!(serde_json::from_str::<KeyChord>("\"cmd+\"").is_err());
    }
}
