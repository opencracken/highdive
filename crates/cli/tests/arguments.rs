//! The `highdive` command line as a user meets it: the built binary, run
//! with an environment the test controls.
//!
//! Options can come from environment variables, so a test that parsed the
//! arguments inside the test process would read whatever the person running
//! it happens to have exported.

use std::process::{Command, Stdio};

/// Every variable the reasoning options read.
const REASONING_VARIABLES: [&str; 3] = ["HIGHDIVE_MODEL", "HIGHDIVE_PROVIDER", "HIGHDIVE_BASE_URL"];

/// The exit status clap uses for arguments it refuses.
const USAGE_ERROR: i32 = 2;

#[test]
fn reasoning_options_are_refused_without_a_model() {
    let directory = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_highdive"));
    command
        .arg("listen")
        .args(["--base-url", "http://localhost:1"])
        // Were the arguments ever accepted, a recording that does not exist
        // ends the run before any microphone is opened.
        .arg("--recording")
        .arg(directory.path().join("absent.wav"))
        .stdin(Stdio::null());
    for variable in REASONING_VARIABLES {
        command.env_remove(variable);
    }
    let output = command.output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "{}: {err}", output.status);
    assert!(err.contains("--model"), "{err}");
    assert_eq!(
        output.status.code(),
        Some(USAGE_ERROR),
        "refused while reading the arguments, before a session could start: {err}"
    );
    assert!(out.is_empty(), "a session wrote to standard output: {out}");
}

#[test]
fn a_recording_cannot_drive_live_actions() {
    let directory = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_highdive"));
    command
        .arg("listen")
        .arg("--live")
        // A recording that does not exist: were the arguments ever accepted,
        // the run would end on it before any action could be carried out.
        .arg("--recording")
        .arg(directory.path().join("absent.wav"))
        .stdin(Stdio::null());
    for variable in REASONING_VARIABLES {
        command.env_remove(variable);
    }
    let output = command.output().unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "{}: {err}", output.status);
    assert!(err.contains("--live"), "{err}");
    assert!(err.contains("--recording"), "{err}");
    assert_eq!(
        output.status.code(),
        Some(USAGE_ERROR),
        "refused while reading the arguments, before a session could start: {err}"
    );
    assert!(out.is_empty(), "a session wrote to standard output: {out}");
}
