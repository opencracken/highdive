//! The line-oriented command language the planner writes.
//!
//! One action per line, a verb followed by its arguments:
//!
//! ```text
//! press #12
//! focus #4
//! set #4 "hello@example.com"
//! click #7 right
//! click 640 360 x2
//! click pointer
//! type "Hello, world"
//! key cmd+shift+t
//! scroll down
//! scroll #3 up 10
//! wait 300
//! open "Safari"
//! look
//! say "Opening your inbox"
//! ask "Which account?"
//! done "Sent the email"
//! ```
//!
//! Lines are short on purpose. Every output token costs latency, and a line
//! can be parsed and acted on the moment its newline arrives, while the
//! planner is still writing the next one. [`LineStream`] does that splitting.
//!
//! [`Line`] writes an action back out in the form that parses to it, which is
//! also how actions are shown to the planner and to the user.

use alloc::{borrow::ToOwned, string::String, vec::Vec};
use core::{
    fmt::{self, Write as _},
    str::FromStr,
};

use highdive_proto::{
    Action, ChordError, ClickCount, Direction, ElementIndex, KeyChord, MouseButton, Point, Target,
};
use thiserror::Error;

/// Longest command line accepted, in bytes.
///
/// A planner that never ends a line must not grow the buffer without bound.
pub const MAX_LINE_BYTES: usize = 8 * 1024;

/// Scroll distance, in lines, when none is given.
pub const DEFAULT_SCROLL_LINES: u32 = 5;

/// Longest scroll accepted, in lines. A planner that wants the end of a long
/// page should press the key that goes there, not count its lines.
pub const MOST_SCROLL_LINES: u32 = 1_000;

/// Why a line is not a command.
///
/// The messages are written for the planner: each says what to write instead.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    /// The line has no verb.
    #[error("empty command")]
    Empty,
    /// The first word is not a verb of the language.
    #[error(
        "unknown verb `{0}`; use press, focus, set, click, type, key, scroll, wait, open, look, say, ask or done"
    )]
    UnknownVerb(String),
    /// A required argument is absent.
    #[error("`{verb}` needs {needs}")]
    Missing {
        /// The verb being parsed.
        verb: &'static str,
        /// What it lacks.
        needs: &'static str,
    },
    /// An element reference is malformed.
    #[error("`{0}` is not an element; write `#` followed by its number, starting at 1")]
    BadElement(String),
    /// A number is malformed or out of range.
    #[error("`{0}` is not a valid number here")]
    BadNumber(String),
    /// Text was expected but did not start with a double quote.
    #[error("text must be wrapped in double quotes")]
    ExpectedQuote,
    /// Quoted text never closes.
    #[error("the text is missing its closing double quote")]
    UnterminatedString,
    /// A backslash is followed by a character that is not an escape.
    #[error("unsupported escape `\\{0}`; use \\\" \\\\ \\n \\r or \\t")]
    BadEscape(char),
    /// A key chord is malformed.
    #[error("`{text}` is not a key chord: {source}")]
    BadChord {
        /// The offending text.
        text: String,
        /// What is wrong with it.
        source: ChordError,
    },
    /// Something follows a complete command.
    #[error("unexpected `{0}` after the command")]
    Trailing(String),
    /// The line exceeds [`MAX_LINE_BYTES`].
    #[error("line is longer than {} bytes", MAX_LINE_BYTES)]
    TooLong,
    /// A scroll is longer than [`MOST_SCROLL_LINES`].
    #[error(
        "`scroll` goes at most {most} lines, not {0}; to reach the end write `key end` (or `key home` for the start)",
        most = MOST_SCROLL_LINES
    )]
    TooFar(u32),
}

/// Parses one command line.
///
/// Surrounding whitespace is ignored and the verb is matched without regard
/// to ASCII case.
///
/// # Errors
///
/// Returns a [`ParseError`] describing the first problem found.
pub fn parse_line(line: &str) -> Result<Action, ParseError> {
    if line.len() > MAX_LINE_BYTES {
        return Err(ParseError::TooLong);
    }
    let mut cursor = Cursor::new(line);
    let verb = cursor.word().ok_or(ParseError::Empty)?;
    let action = match verb.to_ascii_lowercase().as_str() {
        "press" => Action::Press {
            target: cursor.element("press")?,
        },
        "focus" => Action::Focus {
            target: cursor.element("focus")?,
        },
        "set" => {
            let target = cursor.element("set")?;
            Action::SetValue {
                target,
                text: cursor.string("set")?,
            }
        }
        "click" => click(&mut cursor)?,
        "type" => Action::Type {
            text: cursor.string("type")?,
        },
        "key" => key(&mut cursor)?,
        "scroll" => scroll(&mut cursor)?,
        "wait" => Action::Wait {
            millis: cursor.number("wait", "a duration in milliseconds")?,
        },
        "open" => Action::Open {
            app: cursor.string("open")?,
        },
        "say" => Action::Say {
            text: cursor.string("say")?,
        },
        "ask" => Action::Ask {
            question: cursor.string("ask")?,
        },
        "look" => Action::Look,
        "done" => {
            let summary = if cursor.is_empty() {
                None
            } else {
                Some(cursor.string("done")?)
            };
            Action::Done { summary }
        }
        _ => return Err(ParseError::UnknownVerb(verb.to_owned())),
    };
    cursor.finish()?;
    Ok(action)
}

fn click(cursor: &mut Cursor<'_>) -> Result<Action, ParseError> {
    let at = cursor.target()?.ok_or(ParseError::Missing {
        verb: "click",
        needs: "a target: #N, `pointer`, or X Y",
    })?;
    let mut button = MouseButton::Left;
    let mut count = ClickCount::Single;
    while let Some(word) = cursor.word() {
        match word {
            "left" => button = MouseButton::Left,
            "right" => button = MouseButton::Right,
            "middle" => button = MouseButton::Middle,
            "x1" => count = ClickCount::Single,
            "x2" => count = ClickCount::Double,
            "x3" => count = ClickCount::Triple,
            _ => return Err(ParseError::Trailing(word.to_owned())),
        }
    }
    Ok(Action::Click { at, button, count })
}

fn key(cursor: &mut Cursor<'_>) -> Result<Action, ParseError> {
    let text = cursor.word().ok_or(ParseError::Missing {
        verb: "key",
        needs: "a chord such as cmd+t",
    })?;
    let chord = text
        .parse::<KeyChord>()
        .map_err(|source| ParseError::BadChord {
            text: text.to_owned(),
            source,
        })?;
    Ok(Action::Key { chord })
}

fn scroll(cursor: &mut Cursor<'_>) -> Result<Action, ParseError> {
    const NEEDS: &str = "a direction: up, down, left or right";
    let at = cursor.target()?.unwrap_or(Target::Pointer);
    let direction = match cursor.word() {
        Some("up") => Direction::Up,
        Some("down") => Direction::Down,
        Some("left") => Direction::Left,
        Some("right") => Direction::Right,
        Some(_) | None => {
            return Err(ParseError::Missing {
                verb: "scroll",
                needs: NEEDS,
            });
        }
    };
    let lines = if cursor.is_empty() {
        DEFAULT_SCROLL_LINES
    } else {
        cursor.number("scroll", "a number of lines")?
    };
    if lines > MOST_SCROLL_LINES {
        return Err(ParseError::TooFar(lines));
    }
    Ok(Action::Scroll {
        at,
        direction,
        lines,
    })
}

/// A forward-only view over the unparsed remainder of a line.
struct Cursor<'a> {
    rest: &'a str,
}

impl<'a> Cursor<'a> {
    fn new(line: &'a str) -> Self {
        Self { rest: line.trim() }
    }

    fn is_empty(&self) -> bool {
        self.rest.trim_start().is_empty()
    }

    /// Takes the next whitespace-delimited word.
    fn word(&mut self) -> Option<&'a str> {
        let rest = self.rest.trim_start();
        if rest.is_empty() {
            self.rest = rest;
            return None;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let (word, rest) = rest.split_at_checked(end)?;
        self.rest = rest;
        Some(word)
    }

    /// Looks at the next word without taking it.
    fn peek(&self) -> Option<&'a str> {
        Self { rest: self.rest }.word()
    }

    fn element(&mut self, verb: &'static str) -> Result<ElementIndex, ParseError> {
        let word = self.word().ok_or(ParseError::Missing {
            verb,
            needs: "an element such as #3",
        })?;
        element(word)
    }

    fn number<T: FromStr>(
        &mut self,
        verb: &'static str,
        needs: &'static str,
    ) -> Result<T, ParseError> {
        let word = self.word().ok_or(ParseError::Missing { verb, needs })?;
        word.parse()
            .map_err(|_| ParseError::BadNumber(word.to_owned()))
    }

    /// Takes an optional pointer target: `#N`, `pointer`, or two coordinates.
    fn target(&mut self) -> Result<Option<Target>, ParseError> {
        let Some(next) = self.peek() else {
            return Ok(None);
        };
        if next.starts_with('#') {
            self.word();
            return element(next).map(|index| Some(Target::Element(index)));
        }
        if next == "pointer" {
            self.word();
            return Ok(Some(Target::Pointer));
        }
        if next.parse::<f64>().is_err() {
            return Ok(None);
        }
        let x = self.coordinate()?;
        let y = self.coordinate()?;
        Ok(Some(Target::Point(Point { x, y })))
    }

    fn coordinate(&mut self) -> Result<f64, ParseError> {
        let word = self.word().ok_or(ParseError::Missing {
            verb: "a point",
            needs: "two coordinates, X then Y",
        })?;
        match word.parse::<f64>() {
            Ok(value) if value.is_finite() => Ok(value),
            Ok(_) | Err(_) => Err(ParseError::BadNumber(word.to_owned())),
        }
    }

    /// Takes a double-quoted string, resolving escapes.
    fn string(&mut self, verb: &'static str) -> Result<String, ParseError> {
        let rest = self.rest.trim_start();
        if rest.is_empty() {
            return Err(ParseError::Missing {
                verb,
                needs: "text in double quotes",
            });
        }
        let body = rest.strip_prefix('"').ok_or(ParseError::ExpectedQuote)?;
        let mut text = String::new();
        let mut characters = body.char_indices();
        while let Some((offset, character)) = characters.next() {
            match character {
                '"' => {
                    // The quote is one byte long, so the remainder starts right after it.
                    self.rest = body.get(offset.saturating_add(1)..).unwrap_or("");
                    return Ok(text);
                }
                '\\' => {
                    let (_, escaped) = characters.next().ok_or(ParseError::UnterminatedString)?;
                    text.push(match escaped {
                        '"' => '"',
                        '\\' => '\\',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => return Err(ParseError::BadEscape(other)),
                    });
                }
                other => text.push(other),
            }
        }
        Err(ParseError::UnterminatedString)
    }

    fn finish(mut self) -> Result<(), ParseError> {
        self.word()
            .map_or(Ok(()), |extra| Err(ParseError::Trailing(extra.to_owned())))
    }
}

fn element(word: &str) -> Result<ElementIndex, ParseError> {
    word.strip_prefix('#')
        .and_then(|digits| digits.parse::<u32>().ok())
        .and_then(ElementIndex::new)
        .ok_or_else(|| ParseError::BadElement(word.to_owned()))
}

/// Displays an action as the command line that parses back to it.
#[derive(Debug, Clone, Copy)]
pub struct Line<'a>(pub &'a Action);

impl fmt::Display for Line<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Action::Press { target } => write!(f, "press #{}", target.get()),
            Action::Focus { target } => write!(f, "focus #{}", target.get()),
            Action::SetValue { target, text } => {
                write!(f, "set #{} ", target.get())?;
                quoted(f, text)
            }
            Action::Click { at, button, count } => {
                f.write_str("click ")?;
                target(f, *at)?;
                match button {
                    MouseButton::Left => {}
                    MouseButton::Right => f.write_str(" right")?,
                    MouseButton::Middle => f.write_str(" middle")?,
                }
                match count {
                    ClickCount::Single => Ok(()),
                    ClickCount::Double | ClickCount::Triple => write!(f, " x{}", count.get()),
                }
            }
            Action::Type { text } => {
                f.write_str("type ")?;
                quoted(f, text)
            }
            Action::Key { chord } => write!(f, "key {chord}"),
            Action::Scroll {
                at,
                direction,
                lines,
            } => {
                f.write_str("scroll ")?;
                match at {
                    Target::Pointer => {}
                    Target::Element(_) | Target::Point(_) => {
                        target(f, *at)?;
                        f.write_char(' ')?;
                    }
                }
                let direction = match direction {
                    Direction::Up => "up",
                    Direction::Down => "down",
                    Direction::Left => "left",
                    Direction::Right => "right",
                };
                write!(f, "{direction} {lines}")
            }
            Action::Wait { millis } => write!(f, "wait {millis}"),
            Action::Open { app } => {
                f.write_str("open ")?;
                quoted(f, app)
            }
            Action::Say { text } => {
                f.write_str("say ")?;
                quoted(f, text)
            }
            Action::Ask { question } => {
                f.write_str("ask ")?;
                quoted(f, question)
            }
            Action::Look => f.write_str("look"),
            Action::Done { summary: None } => f.write_str("done"),
            Action::Done {
                summary: Some(summary),
            } => {
                f.write_str("done ")?;
                quoted(f, summary)
            }
        }
    }
}

fn target(f: &mut fmt::Formatter<'_>, target: Target) -> fmt::Result {
    match target {
        Target::Element(index) => write!(f, "#{}", index.get()),
        Target::Point(point) => write!(f, "{} {}", point.x, point.y),
        Target::Pointer => f.write_str("pointer"),
    }
}

fn quoted(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('"')?;
    for character in text.chars() {
        match character {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            other => f.write_char(other)?,
        }
    }
    f.write_char('"')
}

/// Splits streamed planner output into commands as each line completes.
///
/// Feed it whatever chunks the transport delivers. A command is produced the
/// moment its newline arrives, so the first action can run while the planner
/// is still writing the second. Blank lines and Markdown code fences are
/// skipped, because models add them unprompted.
#[derive(Debug, Default)]
pub struct LineStream {
    pending: String,
    discarding: bool,
}

impl LineStream {
    /// An empty stream.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: String::new(),
            discarding: false,
        }
    }

    /// Feeds a chunk, appending one result to `out` for every command line it completes.
    pub fn push(&mut self, chunk: &str, out: &mut Vec<Result<Action, ParseError>>) {
        for piece in chunk.split_inclusive('\n') {
            let ends_line = piece.ends_with('\n');
            if self.discarding {
                self.discarding = !ends_line;
                continue;
            }
            self.pending.push_str(piece);
            if ends_line {
                emit(&self.pending, out);
                self.pending.clear();
            } else if self.pending.len() > MAX_LINE_BYTES {
                self.pending.clear();
                self.discarding = true;
                out.push(Err(ParseError::TooLong));
            }
        }
    }

    /// Flushes a final line that was not terminated by a newline.
    pub fn finish(&mut self, out: &mut Vec<Result<Action, ParseError>>) {
        if !self.discarding {
            emit(&self.pending, out);
        }
        self.pending.clear();
        self.discarding = false;
    }
}

fn emit(line: &str, out: &mut Vec<Result<Action, ParseError>>) {
    let line = line.trim();
    if line.is_empty() || line.starts_with("```") {
        return;
    }
    out.push(parse_line(line));
}

#[cfg(test)]
mod tests {
    use highdive_proto::{Key, Modifiers};
    use proptest::prelude::*;

    use super::*;

    fn index(number: u32) -> ElementIndex {
        ElementIndex::new(number).unwrap()
    }

    fn parse(line: &str) -> Action {
        parse_line(line).unwrap_or_else(|error| panic!("`{line}` should parse: {error}"))
    }

    fn written(action: &Action) -> String {
        Line(action).to_string()
    }

    #[test]
    fn parses_every_verb() {
        let cases = [
            ("press #12", Action::Press { target: index(12) }),
            ("focus #4", Action::Focus { target: index(4) }),
            (
                "set #4 \"a@b.c\"",
                Action::SetValue {
                    target: index(4),
                    text: "a@b.c".into(),
                },
            ),
            (
                "click #7 right",
                Action::Click {
                    at: Target::Element(index(7)),
                    button: MouseButton::Right,
                    count: ClickCount::Single,
                },
            ),
            (
                "click 640 360.5 x2",
                Action::Click {
                    at: Target::Point(Point { x: 640.0, y: 360.5 }),
                    button: MouseButton::Left,
                    count: ClickCount::Double,
                },
            ),
            (
                "click pointer middle x3",
                Action::Click {
                    at: Target::Pointer,
                    button: MouseButton::Middle,
                    count: ClickCount::Triple,
                },
            ),
            (
                "type \"Hello, world\"",
                Action::Type {
                    text: "Hello, world".into(),
                },
            ),
            (
                "key cmd+shift+t",
                Action::Key {
                    chord: KeyChord::new(Modifiers::COMMAND.with(Modifiers::SHIFT), Key::Char('t')),
                },
            ),
            (
                "scroll down",
                Action::Scroll {
                    at: Target::Pointer,
                    direction: Direction::Down,
                    lines: DEFAULT_SCROLL_LINES,
                },
            ),
            (
                "scroll #3 up 10",
                Action::Scroll {
                    at: Target::Element(index(3)),
                    direction: Direction::Up,
                    lines: 10,
                },
            ),
            ("wait 300", Action::Wait { millis: 300 }),
            (
                "open \"Safari\"",
                Action::Open {
                    app: "Safari".into(),
                },
            ),
            (
                "say \"On it\"",
                Action::Say {
                    text: "On it".into(),
                },
            ),
            (
                "ask \"Which one?\"",
                Action::Ask {
                    question: "Which one?".into(),
                },
            ),
            ("look", Action::Look),
            ("done", Action::Done { summary: None }),
            (
                "done \"Sent\"",
                Action::Done {
                    summary: Some("Sent".into()),
                },
            ),
        ];
        for (line, expected) in cases {
            assert_eq!(parse(line), expected, "{line}");
        }
    }

    #[test]
    fn tolerates_case_and_surrounding_whitespace() {
        assert_eq!(
            parse("  PRESS   #3  \r"),
            Action::Press { target: index(3) }
        );
    }

    #[test]
    fn resolves_escapes_in_text() {
        assert_eq!(
            parse(r#"type "say \"hi\"\n\ttab \\ done""#),
            Action::Type {
                text: "say \"hi\"\n\ttab \\ done".into()
            }
        );
    }

    #[test]
    fn explains_what_is_wrong() {
        let cases: [(&str, ParseError); 16] = [
            ("", ParseError::Empty),
            ("jump #1", ParseError::UnknownVerb("jump".into())),
            (
                "press",
                ParseError::Missing {
                    verb: "press",
                    needs: "an element such as #3",
                },
            ),
            ("press 3", ParseError::BadElement("3".into())),
            ("press #0", ParseError::BadElement("#0".into())),
            ("press #3 now", ParseError::Trailing("now".into())),
            ("type hello", ParseError::ExpectedQuote),
            ("type \"hello", ParseError::UnterminatedString),
            ("type \"a\\qb\"", ParseError::BadEscape('q')),
            ("wait soon", ParseError::BadNumber("soon".into())),
            (
                "click 10",
                ParseError::Missing {
                    verb: "a point",
                    needs: "two coordinates, X then Y",
                },
            ),
            ("click nan 4", ParseError::BadNumber("nan".into())),
            ("click #2 hard", ParseError::Trailing("hard".into())),
            (
                "scroll sideways",
                ParseError::Missing {
                    verb: "scroll",
                    needs: "a direction: up, down, left or right",
                },
            ),
            ("scroll down 1001", ParseError::TooFar(1_001)),
            ("scroll #3 up 100000", ParseError::TooFar(100_000)),
        ];
        for (line, expected) in cases {
            assert_eq!(parse_line(line), Err(expected), "{line}");
        }
        assert!(matches!(
            parse_line("key cmd+"),
            Err(ParseError::BadChord { .. })
        ));
        assert_eq!(
            parse_line(&"x".repeat(MAX_LINE_BYTES + 1)),
            Err(ParseError::TooLong)
        );
    }

    #[test]
    fn error_messages_say_what_to_write() {
        let message = parse_line("press 3").unwrap_err().to_string();
        assert_eq!(
            message,
            "`3` is not an element; write `#` followed by its number, starting at 1"
        );
        let message = parse_line("key hyper+t").unwrap_err().to_string();
        assert!(
            message.contains("use cmd, ctrl, opt, shift or fn"),
            "{message}"
        );
        let message = parse_line("scroll down 40000").unwrap_err().to_string();
        assert_eq!(
            message,
            "`scroll` goes at most 1000 lines, not 40000; to reach the end write `key end` (or `key home` for the start)"
        );
    }

    #[test]
    fn a_scroll_of_up_to_a_thousand_lines_is_accepted() {
        assert_eq!(
            parse_line("scroll down 1000"),
            Ok(Action::Scroll {
                at: Target::Pointer,
                direction: Direction::Down,
                lines: MOST_SCROLL_LINES,
            })
        );
    }

    #[test]
    fn a_command_is_emitted_the_moment_its_newline_arrives() {
        let mut stream = LineStream::new();
        let mut out = Vec::new();

        stream.push("press #1\nty", &mut out);
        assert_eq!(out, [Ok(Action::Press { target: index(1) })]);

        stream.push("pe \"hi\"", &mut out);
        assert_eq!(out.len(), 1, "the second line is not complete yet");

        stream.push("\n", &mut out);
        assert_eq!(out.get(1), Some(&Ok(Action::Type { text: "hi".into() })));

        stream.push("done", &mut out);
        stream.finish(&mut out);
        assert_eq!(out.get(2), Some(&Ok(Action::Done { summary: None })));
    }

    #[test]
    fn skips_blank_lines_and_code_fences() {
        let mut stream = LineStream::new();
        let mut out = Vec::new();
        stream.push("```text\n\npress #2\n   \n```\n", &mut out);
        stream.finish(&mut out);
        assert_eq!(out, [Ok(Action::Press { target: index(2) })]);
    }

    #[test]
    fn a_runaway_line_is_reported_once_and_then_skipped() {
        let mut stream = LineStream::new();
        let mut out = Vec::new();
        let flood = "x".repeat(MAX_LINE_BYTES / 2 + 1);
        stream.push(&flood, &mut out);
        assert!(out.is_empty());
        stream.push(&flood, &mut out);
        stream.push(&flood, &mut out);
        assert_eq!(out, [Err(ParseError::TooLong)]);

        stream.push(" still the same line\npress #5\n", &mut out);
        assert_eq!(out.get(1), Some(&Ok(Action::Press { target: index(5) })));
        assert_eq!(out.len(), 2);
    }

    fn any_element() -> impl Strategy<Value = ElementIndex> {
        (1_u32..=1_000_000).prop_map(index)
    }

    fn any_key() -> impl Strategy<Value = Key> {
        prop_oneof![
            Just(Key::Return),
            Just(Key::Tab),
            Just(Key::Space),
            Just(Key::Escape),
            Just(Key::Delete),
            Just(Key::ForwardDelete),
            Just(Key::Up),
            Just(Key::Down),
            Just(Key::Left),
            Just(Key::Right),
            Just(Key::Home),
            Just(Key::End),
            Just(Key::PageUp),
            Just(Key::PageDown),
            (1_u8..=20).prop_map(Key::Function),
            any::<char>().prop_filter_map("a character a key can type", |character| {
                Key::from_char(character).filter(|key| matches!(key, Key::Char(_)))
            }),
        ]
    }

    fn any_chord() -> impl Strategy<Value = KeyChord> {
        (any::<[bool; 5]>(), any_key()).prop_map(|(held, key)| {
            let all = [
                Modifiers::COMMAND,
                Modifiers::CONTROL,
                Modifiers::OPTION,
                Modifiers::SHIFT,
                Modifiers::FUNCTION,
            ];
            let modifiers = all
                .into_iter()
                .zip(held)
                .filter(|&(_, is_held)| is_held)
                .fold(Modifiers::NONE, |set, (modifier, _)| set.with(modifier));
            KeyChord::new(modifiers, key)
        })
    }

    fn any_target() -> impl Strategy<Value = Target> {
        prop_oneof![
            any_element().prop_map(Target::Element),
            (-1.0e6_f64..1.0e6, -1.0e6_f64..1.0e6).prop_map(|(x, y)| Target::Point(Point { x, y })),
            Just(Target::Pointer),
        ]
    }

    fn any_direction() -> impl Strategy<Value = Direction> {
        prop_oneof![
            Just(Direction::Up),
            Just(Direction::Down),
            Just(Direction::Left),
            Just(Direction::Right),
        ]
    }

    fn any_action() -> impl Strategy<Value = Action> {
        let button = prop_oneof![
            Just(MouseButton::Left),
            Just(MouseButton::Right),
            Just(MouseButton::Middle)
        ];
        let count = prop_oneof![
            Just(ClickCount::Single),
            Just(ClickCount::Double),
            Just(ClickCount::Triple)
        ];
        prop_oneof![
            any_element().prop_map(|target| Action::Press { target }),
            any_element().prop_map(|target| Action::Focus { target }),
            (any_element(), any::<String>())
                .prop_map(|(target, text)| Action::SetValue { target, text }),
            (any_target(), button, count).prop_map(|(at, button, count)| Action::Click {
                at,
                button,
                count
            }),
            any::<String>().prop_map(|text| Action::Type { text }),
            any_chord().prop_map(|chord| Action::Key { chord }),
            (any_target(), any_direction(), 0..=MOST_SCROLL_LINES).prop_map(
                |(at, direction, lines)| {
                    Action::Scroll {
                        at,
                        direction,
                        lines,
                    }
                }
            ),
            any::<u32>().prop_map(|millis| Action::Wait { millis }),
            any::<String>().prop_map(|app| Action::Open { app }),
            any::<String>().prop_map(|text| Action::Say { text }),
            any::<String>().prop_map(|question| Action::Ask { question }),
            Just(Action::Look),
            proptest::option::of(any::<String>()).prop_map(|summary| Action::Done { summary }),
        ]
    }

    proptest! {
        #[test]
        fn every_action_round_trips_through_its_line(action in any_action()) {
            let line = written(&action);
            prop_assert!(!line.contains('\n'), "a line must stay on one line: {line:?}");
            prop_assert_eq!(parse_line(&line), Ok(action));
        }

        #[test]
        fn parsing_arbitrary_text_never_panics(line in any::<String>()) {
            let _ = parse_line(&line);
        }

        #[test]
        fn chunk_boundaries_do_not_change_the_result(
            actions in proptest::collection::vec(any_action(), 0..8),
            cuts in proptest::collection::vec(any::<proptest::sample::Index>(), 0..12),
        ) {
            let text: String = actions.iter().map(|action| written(action) + "\n").collect();
            let boundaries: Vec<usize> =
                text.char_indices().map(|(offset, _)| offset).chain([text.len()]).collect();
            let mut offsets: Vec<usize> =
                cuts.iter().map(|cut| *cut.get(&boundaries)).chain([0, text.len()]).collect();
            offsets.sort_unstable();

            let mut stream = LineStream::new();
            let mut out = Vec::new();
            for window in offsets.windows(2) {
                stream.push(text.get(window[0]..window[1]).unwrap(), &mut out);
            }
            stream.finish(&mut out);

            let expected: Vec<_> = actions.into_iter().map(Ok).collect();
            prop_assert_eq!(out, expected);
        }
    }
}
