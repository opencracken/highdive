//! How finished an utterance looks from its words alone.
//!
//! A listener cannot know that a speaker has finished. It can only wait for
//! silence, and that wait is the largest cost between the last word and the
//! first action. The words heard so far say how long the wait needs to be,
//! and how much it costs to be wrong: "scroll down" has said everything it is
//! going to and is undone by "scroll up", "copy" is finished but replaces the
//! clipboard, and "open the report and" has not finished at all.

use alloc::{string::String, vec::Vec};

use highdive_proto::{Action, Key, KeyChord, Modifiers};

use crate::{
    reflex::{self, Reflex},
    text::words,
};

/// How finished an utterance looks, from most to least sure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    /// A built-in command that is harmless to carry out at once and is
    /// undone by its opposite: stopping, scrolling, paging, zooming. A
    /// listener can act on it the moment it is heard; if the speaker goes on,
    /// little is lost.
    Immediate,
    /// A built-in command made only of key chords. Nothing said afterwards
    /// could change which keys it presses, so a listener can be sure it is
    /// finished, but pressing them has effects that are not simply undone.
    Command,
    /// A built-in command that types, opens or clicks. It is complete as it
    /// stands, but it takes an object and the speaker may still be supplying
    /// it, so a listener should wait the usual pause.
    Phrase,
    /// Not a built-in command, and the words promise more: the start of a
    /// command, a last word that joins or introduces what follows, a
    /// hesitation, or a retraction. A listener should wait longest, and never
    /// act on it as it stands.
    Unfinished,
    /// Anything else: possibly the whole request, for the reasoning model. A
    /// listener should wait the usual pause.
    Request,
}

/// Last words that join or introduce what follows them.
const DANGLING: [&str; 19] = [
    "a", "an", "and", "as", "but", "by", "called", "for", "from", "into", "my", "named", "of",
    "or", "the", "then", "to", "with", "your",
];

/// Last words that are the speaker thinking, not finishing.
const HESITATIONS: [&str; 4] = ["um", "uh", "er", "hmm"];

/// Endings that take back what came before them.
const RETRACTIONS: [&[&str]; 6] = [
    &["no", "wait"],
    &["actually"],
    &["never", "mind"],
    &["nevermind"],
    &["scratch", "that"],
    &["cancel", "that"],
];

/// Judges how finished `utterance` looks.
#[must_use]
pub fn completeness(utterance: &str) -> Completeness {
    match reflex::recognize(utterance) {
        Some(Reflex::Stop) => Completeness::Immediate,
        Some(Reflex::Actions(actions)) => of_command(&actions),
        None if promises_more(utterance) => Completeness::Unfinished,
        None => Completeness::Request,
    }
}

/// The class of a built-in command, from what it does.
fn of_command(actions: &[Action]) -> Completeness {
    if !actions.is_empty() && actions.iter().all(is_scroll) {
        return Completeness::Immediate;
    }
    if let [Action::Key { chord }] = actions
        && is_undone_by_its_opposite(*chord)
    {
        return Completeness::Immediate;
    }
    if !actions.is_empty() && actions.iter().all(is_key) {
        Completeness::Command
    } else {
        Completeness::Phrase
    }
}

const fn is_scroll(action: &Action) -> bool {
    matches!(action, Action::Scroll { .. })
}

const fn is_key(action: &Action) -> bool {
    matches!(action, Action::Key { .. })
}

/// Chords that only move the view, or put it back: paging, the arrows,
/// Escape, jumping to the top or bottom, and zooming.
fn is_undone_by_its_opposite(chord: KeyChord) -> bool {
    const CMD: Modifiers = Modifiers::COMMAND;
    const HARMLESS: [KeyChord; 14] = [
        KeyChord::bare(Key::PageUp),
        KeyChord::bare(Key::PageDown),
        KeyChord::bare(Key::Home),
        KeyChord::bare(Key::End),
        KeyChord::bare(Key::Up),
        KeyChord::bare(Key::Down),
        KeyChord::bare(Key::Left),
        KeyChord::bare(Key::Right),
        KeyChord::bare(Key::Escape),
        KeyChord::new(CMD, Key::Up),
        KeyChord::new(CMD, Key::Down),
        KeyChord::new(CMD, Key::Char('=')),
        KeyChord::new(CMD, Key::Char('-')),
        KeyChord::new(CMD, Key::Char('0')),
    ];
    HARMLESS.contains(&chord)
}

/// Whether words that are not a built-in command promise more to come.
fn promises_more(utterance: &str) -> bool {
    if reflex::begins_command(utterance) {
        return true;
    }
    let owned = words(utterance);
    let all: Vec<&str> = owned.iter().map(String::as_str).collect();
    let dangling = all
        .last()
        .is_some_and(|last| DANGLING.contains(last) || HESITATIONS.contains(last));
    dangling
        || RETRACTIONS
            .iter()
            .any(|retraction| all.ends_with(retraction))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_class(class: Completeness, phrases: &[&str]) {
        for phrase in phrases {
            assert_eq!(completeness(phrase), class, "{phrase:?}");
        }
    }

    #[test]
    fn harmless_commands_undone_by_their_opposite_are_immediate() {
        assert_class(
            Completeness::Immediate,
            &[
                "scroll down",
                "Scroll down.",
                "scroll up a bit",
                "scroll to the top",
                "scroll to bottom",
                "page up",
                "page down",
                "press page down",
                "press home",
                "press end",
                "press the left arrow",
                "escape",
                "zoom in",
                "zoom out",
                "actual size",
                "reset zoom",
                "stop",
                "never mind",
                "please stop now",
            ],
        );
    }

    #[test]
    fn other_commands_made_of_key_chords_are_commands() {
        assert_class(
            Completeness::Command,
            &[
                "copy",
                "paste",
                "undo",
                "new tab",
                "quit",
                "press command shift t",
                "press a",
                "press enter",
                "press command plus",
                "press shift down",
                "press control escape",
                "the paste",
            ],
        );
    }

    #[test]
    fn commands_that_take_an_object_are_phrases() {
        assert_class(
            Completeness::Phrase,
            &[
                "open safari",
                "switch to finder",
                "type hello world",
                "type the",
                "click",
                "double click",
                "right click",
            ],
        );
    }

    #[test]
    fn words_that_promise_more_are_unfinished() {
        assert_class(
            Completeness::Unfinished,
            &[
                // The start of a built-in command.
                "press command",
                "press",
                "switch to",
                "new",
                "type",
                "scroll to the",
                "take a",
                // A last word that joins or introduces what follows.
                "send it to my",
                "what is this for",
                "reply to the",
                "First this, then",
                "save it as",
                "a file called",
                "move it into",
                "open safari and",
                "switch to finder then",
                // A hesitation.
                "delete the um",
                "find the report uh",
                // A retraction.
                "delete the draft no wait",
                "open the report actually",
                "archive it never mind",
                "archive it nevermind",
                "reply all scratch that",
                "close everything cancel that",
            ],
        );
    }

    #[test]
    fn anything_else_is_a_request_for_the_reasoning_model() {
        assert_class(
            Completeness::Request,
            &[
                "search for flights to lisbon",
                "turn it on",
                "what time is it",
                "open safari and search for flights",
                "scroll down to the comments section",
                "close all tabs",
                "press command banana",
                "s",
                "",
            ],
        );
    }
}
