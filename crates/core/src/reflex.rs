//! Spoken phrases that need no planner.
//!
//! A small, fixed vocabulary of requests whose meaning does not depend on
//! what is on screen: "scroll down", "press command T", "copy", "type hello".
//! Recognising one costs microseconds, against hundreds of milliseconds for a
//! model call, so these are what make simple requests feel instant.
//!
//! The vocabulary is deliberately narrow. A phrase is only a reflex when the
//! *whole* utterance matches; "scroll down to the comments" is a task, and
//! anything not listed here goes to the planner. Shortcuts are the macOS
//! ones; another platform brings its own table.

use alloc::{borrow::ToOwned, format, string::String, vec, vec::Vec};

use highdive_proto::{
    Action, ClickCount, Direction, Key, KeyChord, Modifiers, MouseButton, Target,
};

use crate::{command::DEFAULT_SCROLL_LINES, text::words};

/// What an utterance means without consulting a planner.
#[derive(Debug, Clone, PartialEq)]
pub enum Reflex {
    /// Carry out these actions.
    Actions(Vec<Action>),
    /// Stop whatever is in progress.
    Stop,
}

/// Recognises an utterance as a reflex, or returns `None` to hand it to the planner.
#[must_use]
pub fn recognize(utterance: &str) -> Option<Reflex> {
    if let Some(text) = dictation(utterance) {
        return Some(Reflex::Actions(vec![Action::Type { text }]));
    }
    let owned = words(utterance);
    let all: Vec<&str> = owned.iter().map(String::as_str).collect();
    let action = match without_fillers(&all) {
        ["stop" | "cancel" | "abort" | "nevermind"]
        | ["never", "mind"]
        | ["stop", "it" | "that" | "everything"] => return Some(Reflex::Stop),
        ["scroll", rest @ ..] => scroll(rest)?,
        ["page", "up"] => bare(Key::PageUp),
        ["page", "down"] => bare(Key::PageDown),
        ["press" | "hit" | "tap", rest @ ..] => Action::Key {
            chord: spoken_chord(rest)?,
        },
        ["click"] => click(MouseButton::Left, ClickCount::Single),
        ["double", "click"] => click(MouseButton::Left, ClickCount::Double),
        ["triple", "click"] => click(MouseButton::Left, ClickCount::Triple),
        ["right", "click"] => click(MouseButton::Right, ClickCount::Single),
        ["open" | "launch", name @ ..] | ["switch", "to", name @ ..] => open(name)?,
        other => Action::Key {
            chord: shortcut(other)?,
        },
    };
    Some(Reflex::Actions(vec![action]))
}

/// "type hello world" types exactly what followed "type".
///
/// This is handled before normalization because the text must keep its case
/// and punctuation. One trailing full stop is dropped: speech recognizers end
/// every sentence with one whether or not the user dictated it. Fillers
/// before "type" are skipped, as they are before any other command, but
/// nothing after it is touched: "type the report" types "the report".
fn dictation(utterance: &str) -> Option<String> {
    let mut rest = utterance.trim();
    loop {
        let (verb, text) = rest.split_once(char::is_whitespace)?;
        let verb = verb.trim_matches(|character: char| !character.is_alphanumeric());
        if verb.eq_ignore_ascii_case("type") {
            let text = text.trim();
            let text = text.strip_suffix('.').unwrap_or(text);
            return (!text.is_empty()).then(|| text.to_owned());
        }
        if !LEADING
            .iter()
            .any(|filler| filler.eq_ignore_ascii_case(verb))
        {
            return None;
        }
        rest = text.trim_start();
    }
}

/// Words people put in front of a command, and words speech recognition
/// puts there when it hears a breath or a hesitation as one.
///
/// Only words in front of the command's first word are ever dropped, so a
/// filler can still be part of a command: "press a" presses the A key.
const LEADING: [&str; 18] = [
    "please", "hey", "ok", "okay", "now", "then", "just", "the", "to", "a", "an", "and", "so",
    "oh", "uh", "um", "er", "ah",
];

/// Drops the polite and connective words people wrap around a command.
fn without_fillers<'a, 'b>(mut all: &'a [&'b str]) -> &'a [&'b str] {
    const TRAILING: [&str; 3] = ["please", "now", "thanks"];
    while let [first, rest @ ..] = all
        && LEADING.contains(first)
    {
        all = rest;
    }
    while let [rest @ .., last] = all
        && TRAILING.contains(last)
    {
        all = rest;
    }
    all
}

/// Whether `utterance` is the start of a built-in command that is not
/// finished yet: "press command", "scroll to", "switch to", "new".
///
/// A complete command is never a beginning, even when a longer command
/// starts with it: "scroll down" and "quit" are finished as they stand.
#[must_use]
pub fn begins_command(utterance: &str) -> bool {
    /// Words that may sit between the parts of a spoken chord.
    const JOINING: [&str; 3] = ["plus", "and", "the"];

    if recognize(utterance).is_some() {
        return false;
    }
    let owned = words(utterance);
    let all: Vec<&str> = owned.iter().map(String::as_str).collect();
    match without_fillers(&all) {
        [] => false,
        ["press" | "hit" | "tap", rest @ ..] => rest
            .iter()
            .all(|word| JOINING.contains(word) || Modifiers::from_name(word).is_some()),
        ["scroll", direction, "a"] => direction_named(direction).is_some(),
        [
            "scroll" | "page" | "double" | "triple" | "right" | "open" | "launch" | "switch"
            | "type" | "never",
        ]
        | ["scroll" | "switch", "to"]
        | ["scroll", "to", "the"] => true,
        phrase => SHORTCUTS
            .iter()
            .any(|(spoken, _)| spoken.len() > phrase.len() && spoken.starts_with(phrase)),
    }
}

/// Whether `utterance` asks for whatever is running to stop.
///
/// More tolerant than [`recognize`], because it is only asked while
/// something is running, when stopping too readily costs a repeated request
/// and stopping too late can cost the user their work: "stop the music",
/// "wait wait", "no no no" all count.
#[must_use]
pub fn asks_to_stop(utterance: &str) -> bool {
    /// More words than this is a sentence that merely starts with "stop".
    const MOST_WORDS: usize = 4;

    if matches!(recognize(utterance), Some(Reflex::Stop)) {
        return true;
    }
    let owned = words(utterance);
    let all: Vec<&str> = owned.iter().map(String::as_str).collect();
    if all.len() > MOST_WORDS {
        return false;
    }
    match all.as_slice() {
        ["stop" | "cancel" | "abort" | "halt", ..]
        | ["wait"]
        | ["wait", "wait"]
        | ["hold", "on"] => true,
        nos => nos.len() >= 2 && nos.iter().all(|word| *word == "no"),
    }
}

fn bare(key: Key) -> Action {
    Action::Key {
        chord: KeyChord::bare(key),
    }
}

fn click(button: MouseButton, count: ClickCount) -> Action {
    Action::Click {
        at: Target::Pointer,
        button,
        count,
    }
}

fn scroll(rest: &[&str]) -> Option<Action> {
    const CMD: Modifiers = Modifiers::COMMAND;
    let action = match rest {
        ["to", "the", "top"] | ["to", "top"] => Action::Key {
            chord: KeyChord::new(CMD, Key::Up),
        },
        ["to", "the", "bottom"] | ["to", "bottom"] => Action::Key {
            chord: KeyChord::new(CMD, Key::Down),
        },
        [direction, amount @ ..] => Action::Scroll {
            at: Target::Pointer,
            direction: direction_named(direction)?,
            lines: scroll_amount(amount)?,
        },
        [] => return None,
    };
    Some(action)
}

fn direction_named(word: &str) -> Option<Direction> {
    match word {
        "up" => Some(Direction::Up),
        "down" => Some(Direction::Down),
        "left" => Some(Direction::Left),
        "right" => Some(Direction::Right),
        _ => None,
    }
}

fn scroll_amount(rest: &[&str]) -> Option<u32> {
    /// More than a screenful at a time is disorienting, and is almost
    /// certainly a misheard number.
    const MOST_LINES: u32 = 200;
    match rest {
        [] => Some(DEFAULT_SCROLL_LINES),
        ["a", "bit" | "little"] | ["a", "little", "bit"] | ["slightly"] => Some(2),
        ["a", "lot"] | ["far"] => Some(20),
        [number] | [number, "line" | "lines"] => {
            spoken_number(number).filter(|lines| (1..=MOST_LINES).contains(lines))
        }
        _ => None,
    }
}

/// A number as digits ("12") or as a word up to twenty ("twelve").
fn spoken_number(word: &str) -> Option<u32> {
    const NAMES: [&str; 21] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
    ];
    word.parse().ok().or_else(|| {
        NAMES
            .iter()
            .position(|name| *name == word)
            .and_then(|value| u32::try_from(value).ok())
    })
}

/// A key chord as it is spoken: "command shift T", "control plus C", "the escape key".
fn spoken_chord(rest: &[&str]) -> Option<KeyChord> {
    /// Keys that are spoken as two words, and the name they are written with.
    const TWO_WORD_KEYS: [([&str; 2], &str); 4] = [
        (["page", "up"], "pageup"),
        (["page", "down"], "pagedown"),
        (["space", "bar"], "space"),
        (["forward", "delete"], "fwddelete"),
    ];

    let mut parts: Vec<String> = Vec::new();
    let mut remaining = rest;
    while let [word, tail @ ..] = remaining {
        if let Some((spoken, name)) = TWO_WORD_KEYS
            .iter()
            .find(|(spoken, _)| remaining.starts_with(spoken.as_slice()))
        {
            parts.push((*name).to_owned());
            remaining = remaining.get(spoken.len()..).unwrap_or(&[]);
            continue;
        }
        remaining = tail;
        match (*word, tail) {
            // Words that carry no meaning in a spoken chord, and the "plus"
            // or "and" that joins its parts. A final "plus" is the key itself.
            ("the" | "key" | "keys" | "button" | "arrow", _) | ("plus" | "and", [_, ..]) => {}
            // "F five" is the F5 key.
            ("f", [number, after @ ..]) => match spoken_number(number) {
                Some(number) => {
                    parts.push(format!("f{number}"));
                    remaining = after;
                }
                None => parts.push("f".to_owned()),
            },
            (other, _) => parts.push(other.to_owned()),
        }
    }

    let (key, modifiers) = parts.split_last()?;
    let key = match spoken_number(key) {
        // "press five" means the 5 key.
        Some(digit @ 0..=9) => Key::from_char(char::from_digit(digit, 10)?)?,
        Some(_) | None => Key::from_name(key)?,
    };
    let modifiers = modifiers.iter().try_fold(Modifiers::NONE, |held, name| {
        Modifiers::from_name(name).map(|modifier| held.with(modifier))
    })?;
    Some(KeyChord::new(modifiers, key))
}

/// "open safari": bring an application forward by name.
///
/// Only short names qualify. Anything that reads like a task ("open the file
/// menu", "open a new tab") is left to the planner, and so is a name that
/// ends on a word joining it to more ("open safari and").
fn open(name: &[&str]) -> Option<Action> {
    /// A first word that shows the phrase is not an application name.
    const NOT_A_NAME: [&str; 16] = [
        "a", "an", "document", "file", "folder", "it", "link", "menu", "my", "new", "page", "tab",
        "that", "the", "this", "window",
    ];
    /// A last word that no application name ends on: the speaker is joining
    /// the name to whatever comes next.
    const NOT_A_LAST_WORD: [&str; 11] = [
        "a", "an", "and", "for", "in", "on", "or", "the", "then", "to", "with",
    ];
    /// What people call an application, mapped to what it is actually named.
    const ALIASES: [(&[&str], &str); 5] = [
        (&["chrome"], "Google Chrome"),
        (&["settings"], "System Settings"),
        (&["system", "preferences"], "System Settings"),
        (&["vs", "code"], "Visual Studio Code"),
        (&["vscode"], "Visual Studio Code"),
    ];
    const LONGEST_NAME: usize = 3;

    let (first, last) = (name.first()?, name.last()?);
    if NOT_A_NAME.contains(first) || NOT_A_LAST_WORD.contains(last) || name.len() > LONGEST_NAME {
        return None;
    }
    let app = ALIASES
        .iter()
        .find(|(spoken, _)| *spoken == name)
        .map_or_else(|| name.join(" "), |&(_, actual)| actual.to_owned());
    Some(Action::Open { app })
}

const CMD: Modifiers = Modifiers::COMMAND;
const CTRL: Modifiers = Modifiers::CONTROL;
const CMD_SHIFT: Modifiers = CMD.with(Modifiers::SHIFT);
const CMD_CTRL: Modifiers = CMD.with(CTRL);
const CTRL_SHIFT: Modifiers = CTRL.with(Modifiers::SHIFT);

/// Whole utterances that stand for one macOS key chord.
const SHORTCUTS: [(&[&str], KeyChord); 42] = [
    (&["actual", "size"], KeyChord::new(CMD, Key::Char('0'))),
    (&["bold"], KeyChord::new(CMD, Key::Char('b'))),
    (&["close", "tab"], KeyChord::new(CMD, Key::Char('w'))),
    (&["copy"], KeyChord::new(CMD, Key::Char('c'))),
    (&["cut"], KeyChord::new(CMD, Key::Char('x'))),
    (&["escape"], KeyChord::bare(Key::Escape)),
    (&["find"], KeyChord::new(CMD, Key::Char('f'))),
    (&["full", "screen"], KeyChord::new(CMD_CTRL, Key::Char('f'))),
    (&["fullscreen"], KeyChord::new(CMD_CTRL, Key::Char('f'))),
    (&["go", "back"], KeyChord::new(CMD, Key::Char('['))),
    (&["go", "forward"], KeyChord::new(CMD, Key::Char(']'))),
    (&["italic"], KeyChord::new(CMD, Key::Char('i'))),
    (&["lock", "screen"], KeyChord::new(CMD_CTRL, Key::Char('q'))),
    (
        &["lock", "the", "screen"],
        KeyChord::new(CMD_CTRL, Key::Char('q')),
    ),
    (&["minimize"], KeyChord::new(CMD, Key::Char('m'))),
    (&["mission", "control"], KeyChord::new(CTRL, Key::Up)),
    (&["new", "tab"], KeyChord::new(CMD, Key::Char('t'))),
    (&["new", "window"], KeyChord::new(CMD, Key::Char('n'))),
    (&["next", "app"], KeyChord::new(CMD, Key::Tab)),
    (&["next", "tab"], KeyChord::new(CTRL, Key::Tab)),
    (&["paste"], KeyChord::new(CMD, Key::Char('v'))),
    (&["previous", "tab"], KeyChord::new(CTRL_SHIFT, Key::Tab)),
    (&["print"], KeyChord::new(CMD, Key::Char('p'))),
    (&["quit"], KeyChord::new(CMD, Key::Char('q'))),
    (&["quit", "this", "app"], KeyChord::new(CMD, Key::Char('q'))),
    (&["redo"], KeyChord::new(CMD_SHIFT, Key::Char('z'))),
    (&["refresh"], KeyChord::new(CMD, Key::Char('r'))),
    (&["reload"], KeyChord::new(CMD, Key::Char('r'))),
    (
        &["reopen", "closed", "tab"],
        KeyChord::new(CMD_SHIFT, Key::Char('t')),
    ),
    (&["reopen", "tab"], KeyChord::new(CMD_SHIFT, Key::Char('t'))),
    (&["reset", "zoom"], KeyChord::new(CMD, Key::Char('0'))),
    (&["save"], KeyChord::new(CMD, Key::Char('s'))),
    (&["screenshot"], KeyChord::new(CMD_SHIFT, Key::Char('3'))),
    (&["select", "all"], KeyChord::new(CMD, Key::Char('a'))),
    (&["spotlight"], KeyChord::new(CMD, Key::Space)),
    (&["switch", "app"], KeyChord::new(CMD, Key::Tab)),
    (&["switch", "apps"], KeyChord::new(CMD, Key::Tab)),
    (
        &["take", "a", "screenshot"],
        KeyChord::new(CMD_SHIFT, Key::Char('3')),
    ),
    (&["underline"], KeyChord::new(CMD, Key::Char('u'))),
    (&["undo"], KeyChord::new(CMD, Key::Char('z'))),
    (&["zoom", "in"], KeyChord::new(CMD, Key::Char('='))),
    (&["zoom", "out"], KeyChord::new(CMD, Key::Char('-'))),
];

fn shortcut(phrase: &[&str]) -> Option<KeyChord> {
    SHORTCUTS
        .iter()
        .find(|(spoken, _)| *spoken == phrase)
        .map(|&(_, chord)| chord)
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;
    use crate::command::Line;

    /// The reflex for an utterance, written as command lines.
    fn lines(utterance: &str) -> Option<Vec<String>> {
        match recognize(utterance)? {
            Reflex::Actions(actions) => Some(
                actions
                    .iter()
                    .map(|action| Line(action).to_string())
                    .collect(),
            ),
            Reflex::Stop => Some(vec!["<stop>".to_owned()]),
        }
    }

    #[test]
    fn recognizes_the_vocabulary() {
        let cases = [
            ("scroll down", "scroll down 5"),
            ("Scroll down.", "scroll down 5"),
            ("please scroll up a bit", "scroll up 2"),
            ("scroll down a lot", "scroll down 20"),
            ("scroll left 12", "scroll left 12"),
            ("Scroll down ten lines", "scroll down 10"),
            ("scroll to the top", "key cmd+up"),
            ("scroll to bottom", "key cmd+down"),
            ("page down", "key pagedown"),
            ("press enter", "key return"),
            ("Hit the escape key", "key esc"),
            ("press command shift T", "key cmd+shift+t"),
            ("Press Control plus C.", "key ctrl+c"),
            ("press command and option and escape", "key cmd+opt+esc"),
            ("press command plus", "key cmd+plus"),
            ("press page down", "key pagedown"),
            ("press the space bar", "key space"),
            ("press shift forward delete", "key shift+fwddelete"),
            ("press five", "key 5"),
            ("press F five", "key f5"),
            ("press the down arrow", "key down"),
            ("copy", "key cmd+c"),
            ("Paste, please.", "key cmd+v"),
            ("okay now undo", "key cmd+z"),
            ("new tab", "key cmd+t"),
            ("next tab", "key ctrl+tab"),
            ("previous tab", "key ctrl+shift+tab"),
            ("zoom in", "key cmd+="),
            ("take a screenshot", "key cmd+shift+3"),
            ("click", "click pointer"),
            ("double click", "click pointer x2"),
            ("right click", "click pointer right"),
            ("open Safari", "open \"safari\""),
            ("launch chrome", "open \"Google Chrome\""),
            ("switch to VS Code", "open \"Visual Studio Code\""),
            ("open settings", "open \"System Settings\""),
            ("open activity monitor", "open \"activity monitor\""),
            ("Type hello world.", "type \"hello world\""),
            (
                "type Dear Sam, see you at 5.",
                "type \"Dear Sam, see you at 5\"",
            ),
            ("type: 3.5", "type \"3.5\""),
        ];
        for (utterance, expected) in cases {
            assert_eq!(
                lines(utterance),
                Some(vec![expected.to_owned()]),
                "{utterance}"
            );
        }
    }

    #[test]
    fn recognizes_requests_to_stop() {
        for utterance in [
            "stop",
            "Stop!",
            "cancel",
            "never mind",
            "stop it",
            "please stop now",
        ] {
            assert_eq!(recognize(utterance), Some(Reflex::Stop), "{utterance}");
        }
    }

    #[test]
    fn leaves_tasks_to_the_planner() {
        let tasks = [
            "",
            "   ",
            "open safari and search for flights",
            // An application name never ends on a word joining it to more.
            "open safari and",
            "launch chrome then",
            "switch to finder with",
            "open the file menu",
            "open a new tab",
            "scroll down to the comments section",
            "scroll",
            "scroll sideways",
            "scroll down 5000",
            "scroll down zero",
            "click the blue button",
            "press",
            "press shift",
            "press command banana",
            "type",
            "what time is it",
            "copy this paragraph into notes",
        ];
        for utterance in tasks {
            assert_eq!(recognize(utterance), None, "{utterance}");
        }
    }

    #[test]
    fn words_heard_before_a_command_are_ignored_but_not_what_follows_it() {
        let cases = [
            ("the paste", "key cmd+v"),
            ("to open safari", "open \"safari\""),
            ("oh scroll down", "scroll down 5"),
            ("Uh, um, copy.", "key cmd+c"),
            ("and so a new tab", "key cmd+t"),
            ("an escape", "key esc"),
            ("er ah undo", "key cmd+z"),
            ("press a", "key a"),
            ("the press a", "key a"),
            ("type the report", "type \"the report\""),
            ("type a b c", "type \"a b c\""),
            ("the type hello", "type \"hello\""),
            ("So, type Hello there.", "type \"Hello there\""),
            ("okay type 42", "type \"42\""),
        ];
        for (utterance, expected) in cases {
            assert_eq!(
                lines(utterance),
                Some(vec![expected.to_owned()]),
                "{utterance}"
            );
        }
        for utterance in [
            "the",
            "um",
            "a",
            "the type",
            "oh type",
            "the banana type hello",
        ] {
            assert_eq!(recognize(utterance), None, "{utterance}");
        }
    }

    #[test]
    fn the_beginning_of_a_command_is_recognized_as_one() {
        for utterance in [
            "press",
            "hit command",
            "press command shift",
            "Press command and",
            "tap the",
            "the press control",
            "scroll",
            "scroll to",
            "scroll to the",
            "scroll down a",
            "page",
            "double",
            "triple",
            "right",
            "open",
            "launch",
            "switch",
            "switch to",
            "type",
            "the type",
            "never",
            "new",
            "close",
            "select",
            "go",
            "take",
            "take a",
            "reopen",
            "reopen closed",
            "lock the",
            "quit this",
            "zoom",
        ] {
            assert!(begins_command(utterance), "{utterance}");
        }
    }

    #[test]
    fn a_complete_command_or_anything_else_is_not_a_beginning() {
        for utterance in [
            "",
            "   ",
            "the",
            "scroll down",
            "scroll down a bit",
            "scroll to the top",
            "quit",
            "press f",
            "press command shift t",
            // A final "plus" is the plus key, so this is already ctrl+plus.
            "press control plus",
            "copy",
            "new tab",
            "open safari",
            "type hello",
            "stop",
            "press command banana",
            "scroll sideways",
            "scroll down a lot more",
            "search for flights",
            "close all tabs",
            // Unfinished through its last word, not as the start of a command.
            "open safari and",
        ] {
            assert!(!begins_command(utterance), "{utterance}");
        }
    }

    #[test]
    fn every_unfinished_part_of_a_shortcut_is_a_beginning() {
        for (phrase, _) in SHORTCUTS {
            for length in 1..phrase.len() {
                let prefix = phrase[..length].join(" ");
                assert_eq!(
                    begins_command(&prefix),
                    recognize(&prefix).is_none(),
                    "{prefix:?}, the start of {phrase:?}"
                );
            }
        }
    }

    #[test]
    fn stopping_is_heard_in_many_forms_while_something_runs() {
        for utterance in [
            "stop",
            "Stop!",
            "stop the music",
            "stop it right now",
            "cancel",
            "cancel that",
            "abort",
            "halt",
            "wait",
            "Wait, wait!",
            "hold on",
            "no no",
            "No, no, no.",
            "never mind",
            "nevermind",
            "please stop now",
            "oh stop",
        ] {
            assert!(asks_to_stop(utterance), "{utterance}");
        }
        for utterance in [
            "",
            "no",
            "wait for the page to load",
            "hold on to this file",
            "stop the music and open my calendar",
            "no no no no no",
            "scroll down",
            "open safari",
            "never",
            "please wait",
        ] {
            assert!(!asks_to_stop(utterance), "{utterance}");
        }
    }

    #[test]
    fn everything_recognized_as_stop_asks_to_stop() {
        for utterance in [
            "stop",
            "abort",
            "never mind",
            "stop everything",
            "hey stop that please",
            "um cancel",
            "the nevermind",
        ] {
            assert_eq!(recognize(utterance), Some(Reflex::Stop), "{utterance}");
            assert!(asks_to_stop(utterance), "{utterance}");
        }
    }

    #[test]
    fn the_shortcut_table_is_sorted_unique_and_normalized() {
        let phrases: Vec<&[&str]> = SHORTCUTS.iter().map(|(phrase, _)| *phrase).collect();
        assert!(phrases.is_sorted(), "keep SHORTCUTS in alphabetical order");
        for pair in phrases.windows(2) {
            assert_ne!(pair[0], pair[1], "duplicate phrase");
        }
        for phrase in phrases {
            assert_eq!(
                words(&phrase.join(" ")),
                phrase,
                "phrases must already be normalized"
            );
            assert_eq!(
                lines(&phrase.join(" ")).map(|lines| lines.len()),
                Some(1),
                "{phrase:?} must be reachable"
            );
        }
    }
}
