//! `highdive parse`: command lines in, actions out.

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

use anyhow::Context as _;
use highdive_core::command::LineStream;

/// Parses command lines from `file`, or standard input, into JSON actions.
///
/// Valid lines are written to `out`, one JSON object per line. Invalid lines
/// are reported on standard error by position and make the command fail, but
/// do not stop it.
pub(crate) fn run(file: Option<&Path>, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let text = if let Some(path) = file {
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?
    } else {
        let mut text = String::new();
        io::stdin()
            .lock()
            .read_to_string(&mut text)
            .context("could not read standard input")?;
        text
    };
    let invalid = parse(&text, out, &mut io::stderr().lock())?;
    Ok(if invalid == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Parses `text`, writing actions to `out` and problems to `problems`.
/// Returns the number of invalid commands.
fn parse(text: &str, out: &mut dyn Write, problems: &mut dyn Write) -> anyhow::Result<usize> {
    let mut stream = LineStream::new();
    let mut results = Vec::new();
    stream.push(text, &mut results);
    stream.finish(&mut results);

    let mut invalid = 0_usize;
    for (position, result) in results.into_iter().enumerate() {
        match result {
            Ok(action) => {
                serde_json::to_writer(&mut *out, &action)?;
                writeln!(out)?;
            }
            Err(error) => {
                invalid = invalid.saturating_add(1);
                writeln!(problems, "command {}: {error}", position.saturating_add(1))?;
            }
        }
    }
    Ok(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_one_json_object_per_valid_command() {
        let (mut out, mut problems) = (Vec::new(), Vec::new());
        let invalid = parse("press #3\n\nkey cmd+t\n```\ndone", &mut out, &mut problems).unwrap();
        assert_eq!(invalid, 0);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"verb\":\"press\",\"target\":3}\n\
             {\"verb\":\"key\",\"chord\":\"cmd+t\"}\n\
             {\"verb\":\"done\",\"summary\":null}\n"
        );
        assert!(problems.is_empty());
    }

    #[test]
    fn reports_invalid_commands_by_position_and_keeps_going() {
        let (mut out, mut problems) = (Vec::new(), Vec::new());
        let invalid = parse(
            "press #1\njump\npress #0\npress #2\n",
            &mut out,
            &mut problems,
        )
        .unwrap();
        assert_eq!(invalid, 2);
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 2);
        let problems = String::from_utf8(problems).unwrap();
        assert!(
            problems.starts_with("command 2: unknown verb `jump`"),
            "{problems}"
        );
        assert!(
            problems.contains("command 3: `#0` is not an element"),
            "{problems}"
        );
    }
}
