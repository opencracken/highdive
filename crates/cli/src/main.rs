//! The `highdive` command.
//!
//! A thin shell over the library crates: each subcommand parses its
//! arguments, calls into `core`, `runtime`, `speech` or the platform layer,
//! and prints the result. Everything except snapshots, live actions and the
//! microphone runs on any platform, including in a container.

#![forbid(unsafe_code)]

mod commands;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use clap::{Parser, Subcommand};

/// Operate a Mac by voice, at the speed of the machine rather than the model.
#[derive(Debug, Parser)]
#[command(name = "highdive", version, about, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check permissions, models and what this machine is set up to do.
    Doctor(commands::doctor::Request),
    /// Listen for spoken commands and carry them out.
    ///
    /// Requests that are not built-in commands go to the reasoning model named
    /// with `--model`; without one, only built-in commands work. Actions are
    /// only printed unless `--live` is given. Press Escape twice to stop a
    /// live session.
    Listen(commands::listen::Request),
    /// Parse command lines into actions, one JSON object per line.
    ///
    /// Reads the file, or standard input when no file is given. Exits with a
    /// failure if any line is not a valid command.
    Parse {
        /// File of command lines; standard input when omitted.
        file: Option<PathBuf>,
    },
    /// Show what a spoken phrase does without a planner.
    Reflex {
        /// The phrase, as it would be heard.
        #[arg(required = true)]
        phrase: Vec<String>,
    },
    /// Print where the time went in a recorded session.
    Replay {
        /// A session trace in JSON Lines form.
        trace: PathBuf,
    },
    /// Read the focused window through the accessibility API.
    Snapshot(commands::snapshot::Request),
    /// Transcribe recordings with the on-device speech models.
    Transcribe(commands::transcribe::Request),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut out = io::stdout().lock();
    let result = match cli.command {
        Command::Doctor(request) => commands::doctor::run(&request, &mut out),
        Command::Listen(request) => commands::listen::run(&request, &mut out),
        Command::Parse { file } => commands::parse::run(file.as_deref(), &mut out),
        Command::Reflex { phrase } => commands::reflex::run(&phrase.join(" "), &mut out),
        Command::Replay { trace } => commands::replay::run(&trace, &mut out),
        Command::Snapshot(request) => commands::snapshot::run(&request, &mut out),
        Command::Transcribe(request) => commands::transcribe::run(&request, &mut out),
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            if writeln!(io::stderr().lock(), "error: {error:#}").is_err() {
                // Standard error is closed: there is nowhere left to report to.
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_line_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn reflex_needs_a_phrase() {
        assert!(Cli::try_parse_from(["highdive", "reflex"]).is_err());
        assert!(Cli::try_parse_from(["highdive", "reflex", "scroll", "down"]).is_ok());
    }
}
