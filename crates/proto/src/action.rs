//! Actions: the things Highdive can do to the machine.

use alloc::string::String;
use core::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::{KeyChord, Point};

/// One-based position of an element in the snapshot the planner was shown.
///
/// Written `#N`. Zero is unrepresentable, so "element zero" cannot reach the
/// executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ElementIndex(NonZeroU32);

impl ElementIndex {
    /// Wraps a one-based index; `None` for zero.
    #[must_use]
    pub const fn new(index: u32) -> Option<Self> {
        match NonZeroU32::new(index) {
            Some(index) => Some(Self(index)),
            None => None,
        }
    }

    /// The one-based index, as written after `#`.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// The zero-based position in a snapshot's element list.
    #[must_use]
    pub fn offset(self) -> usize {
        usize::try_from(self.0.get().saturating_sub(1)).unwrap_or(usize::MAX)
    }
}

/// Where a pointer action lands.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The centre of an element from the current snapshot.
    Element(ElementIndex),
    /// A position in global screen coordinates.
    Point(Point),
    /// Wherever the pointer currently is.
    Pointer,
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Middle button.
    Middle,
}

/// How many times a click repeats.
///
/// An enum rather than a number so that "zero clicks" and "seven clicks"
/// cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickCount {
    /// One click.
    Single,
    /// A double click.
    Double,
    /// A triple click.
    Triple,
}

impl ClickCount {
    /// The number of clicks.
    #[must_use]
    pub const fn get(self) -> u8 {
        match self {
            Self::Single => 1,
            Self::Double => 2,
            Self::Triple => 3,
        }
    }
}

/// A scroll direction: the way the view moves through the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Toward the top of the content.
    Up,
    /// Toward the bottom of the content.
    Down,
    /// Toward the left edge of the content.
    Left,
    /// Toward the right edge of the content.
    Right,
}

/// Something Highdive can do. The planner writes one per line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum Action {
    /// Activate an element through the accessibility API, without moving the pointer.
    Press {
        /// The element to activate.
        target: ElementIndex,
    },
    /// Give an element keyboard focus.
    Focus {
        /// The element to focus.
        target: ElementIndex,
    },
    /// Replace the text of a field through the accessibility API.
    SetValue {
        /// The field to change.
        target: ElementIndex,
        /// The new contents.
        text: String,
    },
    /// Click with the pointer.
    Click {
        /// Where to click.
        at: Target,
        /// Which button.
        button: MouseButton,
        /// How many times.
        count: ClickCount,
    },
    /// Type text into whatever has keyboard focus.
    Type {
        /// The text to type.
        text: String,
    },
    /// Press a key chord.
    Key {
        /// The chord to press.
        chord: KeyChord,
    },
    /// Scroll.
    Scroll {
        /// Where the pointer should be while scrolling.
        at: Target,
        /// Which way to move through the content.
        direction: Direction,
        /// How far, in lines.
        lines: u32,
    },
    /// Give the interface time to react. Ends early once it changes.
    Wait {
        /// Upper bound, in milliseconds.
        millis: u32,
    },
    /// Show text to the user.
    Say {
        /// What to show.
        text: String,
    },
    /// Ask the user a question and stop until they answer.
    Ask {
        /// The question.
        question: String,
    },
    /// Look at the screen again before deciding what to do next.
    Look,
    /// Declare the task finished.
    Done {
        /// Optional one-line account of what was done.
        summary: Option<String>,
    },
    /// Bring an application to the front, launching it if needed.
    Open {
        /// The application's name.
        app: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_index_rejects_zero() {
        assert_eq!(ElementIndex::new(0), None);
        let third = ElementIndex::new(3).unwrap();
        assert_eq!(third.get(), 3);
        assert_eq!(third.offset(), 2);
    }

    #[test]
    fn actions_serialize_with_a_verb_tag() {
        let action = Action::Press {
            target: ElementIndex::new(4).unwrap(),
        };
        let json = serde_json::to_string(&action).unwrap();
        assert_eq!(json, r#"{"verb":"press","target":4}"#);
        assert_eq!(serde_json::from_str::<Action>(&json).unwrap(), action);
    }

    #[test]
    fn element_zero_does_not_deserialize() {
        assert!(serde_json::from_str::<Action>(r#"{"verb":"press","target":0}"#).is_err());
    }
}
