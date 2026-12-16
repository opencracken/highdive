//! Renders a snapshot as the compact text the planner reads.
//!
//! A window described as text costs a fraction of the same window as an
//! image, in both tokens and time to first response, and it lets the planner
//! name an element by number instead of guessing coordinates. The format is
//! one line per element:
//!
//! ```text
//! window "Inbox"
//! #1 button "Compose"
//! #2 textfield "Search" value="invoices" focused
//!   #3 link "Quarterly report"
//! #4 button "Archive" disabled
//! ```
//!
//! A reading that is not the whole window ends with one more line saying
//! why, so the planner never takes a partial list for everything there is:
//!
//! ```text
//! incomplete: not the whole window: it has more controls than could be listed; 2 parts of it could not be read
//! ```

use alloc::string::String;
use core::fmt::Write as _;

use highdive_proto::{Element, Snapshot, SnapshotStats, Truncation};

use crate::text::clip;

/// Longest label shown, in characters. Longer labels are cut with an ellipsis.
pub const MAX_LABEL_CHARACTERS: usize = 80;

/// Longest value shown, in characters.
pub const MAX_VALUE_CHARACTERS: usize = 60;

/// Deepest indentation shown. Deeper elements are drawn at this depth.
const MAX_INDENT: u16 = 8;

/// Renders a snapshot for the planner.
#[must_use]
pub fn render(snapshot: &Snapshot) -> String {
    let mut text = String::new();
    // Writing to a `String` cannot fail, so the results are discarded.
    let _ = writeln!(
        text,
        "window {}",
        Quoted(&snapshot.window_title, MAX_LABEL_CHARACTERS)
    );
    for element in &snapshot.elements {
        let _ = writeln!(text, "{}", Row(element));
    }
    if is_incomplete(snapshot.stats) {
        let _ = writeln!(text, "{}", Incomplete(snapshot.stats));
    }
    text
}

/// Whether a reading left part of the window out, for any reason.
fn is_incomplete(stats: SnapshotStats) -> bool {
    stats.truncated.is_some() || stats.unreadable > 0
}

/// The line that ends a reading which is not the whole window: every reason
/// it is not.
struct Incomplete(SnapshotStats);

impl core::fmt::Display for Incomplete {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let SnapshotStats {
            truncated,
            unreadable,
            ..
        } = self.0;
        f.write_str("incomplete: not the whole window")?;
        let mut separator = ": ";
        let mut reason = |f: &mut core::fmt::Formatter<'_>, text: core::fmt::Arguments<'_>| {
            f.write_str(separator)?;
            separator = "; ";
            f.write_fmt(text)
        };
        match truncated {
            Some(Truncation::ElementLimit) => {
                reason(f, format_args!("it has more controls than could be listed"))?;
            }
            Some(Truncation::TimeBudget) => {
                reason(f, format_args!("it took too long to read in full"))?;
            }
            Some(Truncation::Unreadable) | None => {}
        }
        match unreadable {
            0 if truncated == Some(Truncation::Unreadable) => {
                reason(f, format_args!("parts of it could not be read"))?;
            }
            0 => {}
            1 => reason(f, format_args!("1 part of it could not be read"))?,
            parts => reason(f, format_args!("{parts} parts of it could not be read"))?,
        }
        Ok(())
    }
}

/// A rough count of the tokens a text costs a planner.
///
/// Four bytes per token is the usual rule of thumb for English and for this
/// format. It is good enough to compare renderings, not to bill by.
#[must_use]
pub const fn estimated_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

struct Row<'a>(&'a Element);

impl core::fmt::Display for Row<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let element = self.0;
        for _ in 0..element.depth.min(MAX_INDENT) {
            f.write_str("  ")?;
        }
        write!(f, "#{} {}", element.index.get(), element.role.name())?;
        if !element.label.is_empty() {
            write!(f, " {}", Quoted(&element.label, MAX_LABEL_CHARACTERS))?;
        }
        if let Some(value) = element.value.as_deref().filter(|value| !value.is_empty()) {
            write!(f, " value={}", Quoted(value, MAX_VALUE_CHARACTERS))?;
        }
        if element.focused {
            f.write_str(" focused")?;
        }
        if !element.enabled {
            f.write_str(" disabled")?;
        }
        Ok(())
    }
}

/// Text in double quotes, clipped, on one line.
struct Quoted<'a>(&'a str, usize);

impl core::fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_char('"')?;
        for character in clip(self.0, self.1).chars() {
            match character {
                // The planner reads this; it never parses it back. A plain
                // substitute keeps the line readable without escape rules.
                '"' => f.write_char('\'')?,
                '\n' | '\r' | '\t' => f.write_char(' ')?,
                other => f.write_char(other)?,
            }
        }
        f.write_char('"')
    }
}

#[cfg(test)]
mod tests {
    use alloc::{borrow::ToOwned, vec, vec::Vec};

    use highdive_proto::{ElementIndex, Nanos, Role, SnapshotStats};

    use super::*;

    fn element(index: u32, depth: u16, role: Role, label: &str) -> Element {
        Element {
            index: ElementIndex::new(index).unwrap(),
            depth,
            role,
            label: label.to_owned(),
            value: None,
            frame: None,
            enabled: true,
            focused: false,
        }
    }

    fn snapshot(elements: Vec<Element>) -> Snapshot {
        Snapshot {
            id: 1,
            taken_at: Nanos::ZERO,
            pid: 1,
            window_title: "Inbox".to_owned(),
            window_frame: None,
            elements,
            stats: SnapshotStats::default(),
        }
    }

    #[test]
    fn renders_one_line_per_element() {
        let mut search = element(2, 0, Role::TextField, "Search");
        search.value = Some("invoices".to_owned());
        search.focused = true;
        let mut archive = element(4, 0, Role::Button, "Archive");
        archive.enabled = false;

        let text = render(&snapshot(vec![
            element(1, 0, Role::Button, "Compose"),
            search,
            element(3, 1, Role::Link, "Quarterly report"),
            archive,
        ]));

        assert_eq!(
            text,
            "window \"Inbox\"\n\
             #1 button \"Compose\"\n\
             #2 textfield \"Search\" value=\"invoices\" focused\n\
             \x20\x20#3 link \"Quarterly report\"\n\
             #4 button \"Archive\" disabled\n"
        );
    }

    #[test]
    fn keeps_every_element_on_one_line() {
        let mut note = element(1, 0, Role::TextArea, "Notes \"draft\"");
        note.value = Some("line one\nline two\ttabbed".to_owned());
        let text = render(&snapshot(vec![note]));
        assert_eq!(
            text,
            "window \"Inbox\"\n#1 textarea \"Notes 'draft'\" value=\"line one line two tabbed\"\n"
        );
    }

    #[test]
    fn clips_long_text_and_caps_indentation() {
        // `q` appears nowhere else in the row, so counting it counts the label.
        let long = "q".repeat(MAX_LABEL_CHARACTERS + 20);
        let text = render(&snapshot(vec![element(1, 40, Role::Group, &long)]));
        let row = text.lines().nth(1).unwrap();

        let indent = row.len() - row.trim_start().len();
        assert_eq!(indent, usize::from(MAX_INDENT) * 2);
        assert!(row.ends_with("q…\""));
        assert_eq!(row.matches('q').count(), MAX_LABEL_CHARACTERS);
    }

    #[test]
    fn omits_empty_labels_and_values() {
        let mut blank = element(1, 0, Role::Group, "");
        blank.value = Some(String::new());
        assert_eq!(
            render(&snapshot(vec![blank])),
            "window \"Inbox\"\n#1 group\n"
        );
    }

    fn incomplete(truncated: Option<Truncation>, unreadable: u32) -> String {
        let mut reading = snapshot(vec![element(1, 0, Role::Button, "Compose")]);
        reading.stats = SnapshotStats {
            truncated,
            unreadable,
            ..SnapshotStats::default()
        };
        render(&reading)
    }

    #[test]
    fn a_reading_that_is_not_the_whole_window_says_why_on_its_last_line() {
        let cases = [
            (
                Some(Truncation::ElementLimit),
                0,
                "incomplete: not the whole window: it has more controls than could be listed",
            ),
            (
                Some(Truncation::TimeBudget),
                0,
                "incomplete: not the whole window: it took too long to read in full",
            ),
            (
                Some(Truncation::Unreadable),
                1,
                "incomplete: not the whole window: 1 part of it could not be read",
            ),
            (
                Some(Truncation::Unreadable),
                0,
                "incomplete: not the whole window: parts of it could not be read",
            ),
            (
                Some(Truncation::TimeBudget),
                3,
                "incomplete: not the whole window: it took too long to read in full; 3 parts of it could not be read",
            ),
            (
                None,
                2,
                "incomplete: not the whole window: 2 parts of it could not be read",
            ),
        ];
        for (truncated, unreadable, last) in cases {
            let text = incomplete(truncated, unreadable);
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(
                lines,
                ["window \"Inbox\"", "#1 button \"Compose\"", last],
                "{truncated:?} {unreadable}"
            );
        }
    }

    #[test]
    fn a_whole_reading_has_no_such_line() {
        assert_eq!(
            incomplete(None, 0),
            "window \"Inbox\"\n#1 button \"Compose\"\n"
        );
    }

    #[test]
    fn estimates_tokens_from_length() {
        assert_eq!(estimated_tokens(""), 0);
        assert_eq!(estimated_tokens("abcd"), 1);
        assert_eq!(estimated_tokens("abcde"), 2);
    }
}
