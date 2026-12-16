//! `highdive reflex`: what a spoken phrase does without a planner.

use std::{io::Write, process::ExitCode};

use highdive_core::{
    command::Line,
    reflex::{self, Reflex},
    safety::{self, Verdict},
};
use highdive_proto::Risk;

/// Prints the actions a phrase maps to, as command lines.
///
/// Each line is followed by what the safety rules would do with it. Exits
/// with a failure when the phrase is not a built-in command, which is the
/// case in which a planner would be asked.
pub(crate) fn run(phrase: &str, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    match reflex::recognize(phrase) {
        None => {
            writeln!(out, "not a built-in command: a planner would be asked")?;
            Ok(ExitCode::FAILURE)
        }
        Some(Reflex::Stop) => {
            writeln!(out, "stop: halts whatever is running")?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Reflex::Actions(actions)) => {
            for action in &actions {
                let note = match safety::assess(action, None) {
                    Verdict::Allow => String::new(),
                    Verdict::Confirm(risk) => format!("   (asks first: {})", describe(&risk)),
                    Verdict::Deny(risk) => format!("   (refused: {})", describe(&risk)),
                };
                writeln!(out, "{}{note}", Line(action))?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// A short reason for a risk, for people.
pub(crate) fn describe(risk: &Risk) -> String {
    match risk {
        Risk::ConsequentialChord => {
            "this shortcut sends, deletes, quits, locks or logs out".to_owned()
        }
        Risk::ConsequentialLabel(word) => format!("the control is labelled \"{word}\""),
        Risk::SubmitsText => {
            "it would submit text: a line break, or Return after typing, usually sends it"
                .to_owned()
        }
        Risk::ElevatedCommand => "the text runs a command with elevated privileges".to_owned(),
        Risk::DestructiveCommand => "the text is a command that destroys data".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(phrase: &str) -> (String, ExitCode) {
        let mut out = Vec::new();
        let code = run(phrase, &mut out).unwrap();
        (String::from_utf8(out).unwrap(), code)
    }

    #[test]
    fn prints_the_command_line_for_a_built_in_phrase() {
        let (text, code) = output("press command shift T");
        assert_eq!(text, "key cmd+shift+t\n");
        assert_eq!(code, ExitCode::SUCCESS);
    }

    #[test]
    fn says_when_the_safety_rules_would_ask_first() {
        let (text, _) = output("quit");
        assert!(text.starts_with("key cmd+q   (asks first: "), "{text}");
    }

    #[test]
    fn fails_for_a_phrase_that_needs_a_planner() {
        let (text, code) = output("book a flight to Lisbon");
        assert!(text.contains("planner"), "{text}");
        assert_eq!(code, ExitCode::FAILURE);
    }

    #[test]
    fn recognizes_stop() {
        let (text, code) = output("stop");
        assert!(text.starts_with("stop"), "{text}");
        assert_eq!(code, ExitCode::SUCCESS);
    }
}
