//! `highdive listen` with a reasoning model: a recorded request that is not a
//! built-in command, planned by a stand-in endpoint on this machine.
//!
//! The recording is played through the real speech models, which
//! `scripts/fetch-speech-model.sh` installs, so the test is ignored by
//! default and runs with `cargo test -- --ignored` once the models are there.

use std::{
    fs::{self, File},
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

/// Long enough to load the models and play the recording on a slow machine.
const PATIENCE: Duration = Duration::from_secs(180);

/// How often the test looks to see whether the command has finished.
const POLL: Duration = Duration::from_millis(100);

/// What the stand-in plans for every request.
const PLAN: [&str; 2] = ["key cmd+c\n", "done \"Copied\"\n"];

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Starts a stand-in endpoint that answers every streamed request with
/// [`PLAN`] and anything else with an empty object. Returns its address.
fn endpoint() -> io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", listener.local_addr()?);
    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(connection) = connection else { break };
            // A connection that cannot be served shows up in the test as a
            // plan that never arrived.
            thread::spawn(move || serve(connection));
        }
    });
    Ok(address)
}

fn serve(mut connection: TcpStream) -> io::Result<()> {
    let mut reader = BufReader::new(connection.try_clone()?);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        head.push_str(&line.to_lowercase());
    }
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(Ok(0), |value| value.trim().parse::<usize>())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let streamed = serde_json::from_slice::<Value>(&body)
        .is_ok_and(|request| request.get("stream") == Some(&json!(true)));

    if !streamed {
        let body = "{}";
        return write!(
            connection,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    connection.write_all(
        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
    )?;
    for text in PLAN {
        let event =
            json!({"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]});
        write!(connection, "data: {event}\n\n")?;
        connection.flush()?;
    }
    write!(connection, "data: [DONE]\n\n")?;
    connection.flush()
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

/// The cells of a row of the latency table.
fn cells(row: &str) -> Vec<&str> {
    row.split("  ")
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect()
}

#[test]
#[ignore = "needs the speech models: run scripts/fetch-speech-model.sh"]
fn a_spoken_request_is_planned_by_the_model_and_the_session_ends_on_its_own() {
    let address = endpoint().unwrap();
    let models = repository().join("models");
    let recording =
        models.join("sherpa-onnx-zipformer-gigaspeech-2023-12-12/test_wavs/1221-135766-0002.wav");
    let directory = tempfile::tempdir().unwrap();
    let trace = directory.path().join("trace.jsonl");
    let stdout = directory.path().join("stdout.txt");
    let stderr = directory.path().join("stderr.txt");

    let mut child = Command::new(env!("CARGO_BIN_EXE_highdive"))
        .arg("listen")
        .arg("--recording")
        .arg(&recording)
        .arg("--models")
        .arg(&models)
        .args(["--model", "test-model", "--base-url", &address])
        .arg("--trace")
        .arg(&trace)
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).unwrap())
        .stderr(File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let status = wait(&mut child, PATIENCE).unwrap();
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let out = fs::read_to_string(&stdout).unwrap();
    let err = fs::read_to_string(&stderr).unwrap();
    println!("{out}");
    println!("standard error:\n{err}");

    let status = status.expect("the session did not end on its own");
    assert!(status.success(), "{status}");
    assert!(
        err.contains(&format!("reasoning: test-model at {address}")),
        "the model and its address are named at the start: {err}"
    );
    assert!(out.contains("would run: key cmd+c"), "{out}");
    assert!(err.contains("done: Copied"), "{err}");

    let header = out
        .lines()
        .find(|line| line.starts_with("utterance"))
        .expect("there is a latency table");
    let planner_column = cells(header)
        .iter()
        .position(|cell| *cell == "planner")
        .unwrap();
    let planned: Vec<Vec<&str>> = out
        .lines()
        .filter(|line| line.ends_with("  planner"))
        .map(cells)
        .collect();
    assert!(!planned.is_empty(), "no request was planned: {out}");
    for row in planned {
        let time = row[planner_column];
        assert!(
            time.ends_with(" ms"),
            "the planner's share is a time, not {time:?}"
        );
    }
}
