//! `highdive listen` on spoken built-in commands: how soon after the last word
//! each is dispatched.
//!
//! Each command is synthesized with the macOS `say` command and played,
//! through the real speech models, by the built binary, which only prints
//! what it would do. The models come from `scripts/fetch-speech-model.sh`, so
//! the test is ignored by default and runs with `cargo test -- --ignored`
//! once they are there.
//!
//! The bounds are about twice what is measured today: 195 ms for "scroll
//! down" and 320 ms for "copy" (`docs/benchmarks.md`, "Last word to action").
//! A failure is therefore a regression of the waits for the end of an
//! utterance, not noise.

#![cfg(target_os = "macos")]

use std::{
    env,
    error::Error,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    time::Duration,
};

use highdive_core::latency::{self, Response};
use highdive_runtime::read_trace;

/// Long enough to load the models and play the recording on a slow machine.
const PATIENCE: Duration = Duration::from_secs(180);

/// How often the test looks to see whether the command has finished.
const POLL: Duration = Duration::from_millis(100);

/// One spoken built-in command and what it must lead to.
struct Case {
    spoken: &'static str,
    /// The line `listen` prints for the action it would carry out.
    printed: &'static str,
    /// The longest acceptable time from the last voiced audio to dispatch.
    bound: Duration,
}

const CASES: [Case; 2] = [
    Case {
        spoken: "scroll down",
        printed: "would run: scroll down 5",
        bound: Duration::from_millis(400),
    },
    Case {
        spoken: "copy",
        printed: "would run: key cmd+c",
        bound: Duration::from_millis(600),
    },
];

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Writes `text`, spoken by Samantha, to `path` as 16 kHz mono 16-bit audio,
/// the models' own format, so that no resampling stands between the
/// synthesis and the measurement.
fn synthesize(text: &str, path: &Path) -> Result<(), Box<dyn Error>> {
    let output = Command::new("say")
        .args(["-v", "Samantha", "-o"])
        .arg(path)
        .arg("--data-format=LEI16@16000")
        .arg(text)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "say -v Samantha {text:?} failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )
    .into())
}

/// Waits for `child` to exit, for at most `patience`.
fn wait(child: &mut Child, patience: Duration) -> io::Result<Option<ExitStatus>> {
    // Nothing is ever sent: receiving with a timeout is a wait that does not
    // read the clock.
    let (_never, tick) = mpsc::channel::<()>();
    let mut waited = Duration::ZERO;
    while waited < patience {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let _ = tick.recv_timeout(POLL);
        waited += POLL;
    }
    Ok(None)
}

/// What `highdive listen` printed for `recording`, and how it ended: `None`
/// when it had not finished within [`PATIENCE`].
struct Listened {
    status: Option<ExitStatus>,
    out: String,
    err: String,
}

/// Plays `recording` through `highdive listen`, recording the session to
/// `trace`. Settings from the environment of whoever runs the test are left
/// out, so they cannot change what is measured.
fn listen(recording: &Path, trace: &Path, directory: &Path) -> io::Result<Listened> {
    let stdout = directory.join("stdout.txt");
    let stderr = directory.join("stderr.txt");
    let mut command = Command::new(env!("CARGO_BIN_EXE_highdive"));
    command
        .arg("listen")
        .arg("--recording")
        .arg(recording)
        .arg("--models")
        .arg(repository().join("models"))
        .arg("--trace")
        .arg(trace)
        .stdin(Stdio::null())
        .stdout(File::create(&stdout)?)
        .stderr(File::create(&stderr)?);
    for (name, _) in env::vars_os() {
        if name.to_string_lossy().starts_with("HIGHDIVE_") {
            command.env_remove(name);
        }
    }
    let mut child = command.spawn()?;
    let status = wait(&mut child, PATIENCE)?;
    if status.is_none() {
        child.kill()?;
        child.wait()?;
    }
    Ok(Listened {
        status,
        out: fs::read_to_string(&stdout)?,
        err: fs::read_to_string(&stderr)?,
    })
}

#[test]
#[ignore = "needs the speech models and the macOS `say` command: run scripts/fetch-speech-model.sh"]
fn built_in_commands_are_dispatched_soon_after_the_last_word() {
    let directory = tempfile::tempdir().unwrap();
    for (index, case) in CASES.iter().enumerate() {
        let recording = directory.path().join(format!("{index}.wav"));
        let trace = directory.path().join(format!("{index}.jsonl"));
        synthesize(case.spoken, &recording).unwrap();

        let listened = listen(&recording, &trace, directory.path()).unwrap();
        println!("{:?}:\n{}", case.spoken, listened.out);
        let status = listened
            .status
            .unwrap_or_else(|| panic!("the session did not end on its own: {}", listened.err));
        assert!(status.success(), "{status}: {}", listened.err);
        assert!(
            listened.out.contains(case.printed),
            "{:?} did not lead to {:?}: {}",
            case.spoken,
            case.printed,
            listened.out
        );

        let rows = latency::utterances(&read_trace(&trace).unwrap());
        let row = rows.first().expect("the trace holds the utterance");
        assert_eq!(
            row.response,
            Response::Reflex,
            "{:?} was not taken as a built-in command: {rows:?}",
            case.spoken
        );
        let waited = row
            .speech_to_action
            .expect("a dispatched command has a time from the last word");
        assert!(
            waited < case.bound,
            "{:?} was dispatched {waited:?} after the last word, more than {:?}: the waits \
             for the end of an utterance have grown",
            case.spoken,
            case.bound
        );
    }
}
