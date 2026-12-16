//! Session traces: one JSON object per line, for everything that crossed the
//! session boundary.
//!
//! The same file serves three purposes: it is the latency report's input, a
//! bug report's attachment, and a test fixture that replays exactly.
//!
//! Recording must never slow the session down, so [`Tracer::record`] only
//! hands the entry to a writer thread. If that thread falls behind, entries
//! are dropped and counted rather than making the brain wait. Every entry is
//! numbered as it is recorded, dropped or not, so a reader of the file can
//! tell that entries are missing and where.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
};

use highdive_proto::{Nanos, Record, TraceEntry};
use thiserror::Error;

/// Entries the writer may lag behind by before new ones are dropped.
const BACKLOG: usize = 4_096;

/// Why a trace could not be written or read.
#[derive(Debug, Error)]
pub enum TraceError {
    /// The file could not be opened, written or read.
    #[error("trace file {path}: {source}")]
    Io {
        /// The file involved.
        path: PathBuf,
        /// What the operating system reported.
        source: io::Error,
    },
    /// A line is not a trace entry.
    #[error("trace file {path}, line {line}: {source}")]
    Malformed {
        /// The file involved.
        path: PathBuf,
        /// One-based line number.
        line: usize,
        /// What is wrong with the line.
        source: serde_json::Error,
    },
    /// The writer thread panicked.
    #[error("the trace writer stopped unexpectedly")]
    WriterPanicked,
}

/// Records a session as it happens.
#[derive(Debug)]
pub struct Tracer {
    writer: Option<Writer>,
}

#[derive(Debug)]
struct Writer {
    path: PathBuf,
    entries: SyncSender<TraceEntry>,
    /// The number the next entry recorded will carry.
    next: AtomicU64,
    dropped: Arc<AtomicU64>,
    thread: JoinHandle<io::Result<()>>,
}

impl Tracer {
    /// A tracer that records nothing.
    #[must_use]
    pub const fn disabled() -> Self {
        Self { writer: None }
    }

    /// Starts recording to `path`, replacing any file already there.
    ///
    /// # Errors
    ///
    /// Returns [`TraceError::Io`] if the file cannot be created or the writer
    /// thread cannot be started.
    pub fn to_file(path: &Path) -> Result<Self, TraceError> {
        let io_error = |source| TraceError::Io {
            path: path.to_owned(),
            source,
        };
        let file = File::create(path).map_err(io_error)?;
        let (entries, backlog) = mpsc::sync_channel::<TraceEntry>(BACKLOG);
        let thread = thread::Builder::new()
            .name("highdive-trace".to_owned())
            .spawn(move || {
                let mut out = BufWriter::new(file);
                for entry in backlog {
                    serde_json::to_writer(&mut out, &entry)?;
                    out.write_all(b"\n")?;
                    // A crash must not cost the lines that explain it.
                    out.flush()?;
                }
                out.flush()
            })
            .map_err(io_error)?;
        Ok(Self {
            writer: Some(Writer {
                path: path.to_owned(),
                entries,
                next: AtomicU64::new(0),
                dropped: Arc::new(AtomicU64::new(0)),
                thread,
            }),
        })
    }

    /// Records one entry. Never blocks.
    pub fn record(&self, at: Nanos, record: Record) {
        let Some(writer) = &self.writer else { return };
        let seq = writer.next.fetch_add(1, Ordering::Relaxed);
        match writer.entries.try_send(TraceEntry { seq, at, record }) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                writer.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Flushes and closes the trace.
    ///
    /// Returns how many entries were dropped because the writer fell behind;
    /// zero means the trace is complete.
    ///
    /// # Errors
    ///
    /// Returns an error if writing failed or the writer thread panicked.
    pub fn finish(self) -> Result<u64, TraceError> {
        let Some(Writer {
            path,
            entries,
            dropped,
            thread,
            ..
        }) = self.writer
        else {
            return Ok(0);
        };
        // Closing the channel ends the writer's loop.
        drop(entries);
        match thread.join() {
            Ok(Ok(())) => Ok(dropped.load(Ordering::Relaxed)),
            Ok(Err(source)) => Err(TraceError::Io { path, source }),
            Err(_) => Err(TraceError::WriterPanicked),
        }
    }
}

/// Reads a whole trace file.
///
/// # Errors
///
/// Returns an error if the file cannot be read or a line is not a trace entry.
pub fn read_trace(path: &Path) -> Result<Vec<TraceEntry>, TraceError> {
    let io_error = |source| TraceError::Io {
        path: path.to_owned(),
        source,
    };
    let file = File::open(path).map_err(io_error)?;
    let mut entries = Vec::new();
    for (index, line) in BufReader::new(file).lines().enumerate() {
        let line = line.map_err(io_error)?;
        if line.trim().is_empty() {
            continue;
        }
        let entry = serde_json::from_str(&line).map_err(|source| TraceError::Malformed {
            path: path.to_owned(),
            line: index.saturating_add(1),
            source,
        })?;
        entries.push(entry);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use highdive_proto::{Effect, Event, SessionState};

    use super::*;

    #[test]
    fn a_trace_reads_back_exactly_as_recorded() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.jsonl");

        let tracer = Tracer::to_file(&path).unwrap();
        let recorded = vec![
            (Nanos(10), Record::Event(Event::ListenRequested)),
            (Nanos(20), Record::Effect(Effect::StartListening)),
            (
                Nanos(30),
                Record::Effect(Effect::StateChanged {
                    state: SessionState::Listening,
                }),
            ),
        ];
        for (at, record) in recorded.clone() {
            tracer.record(at, record);
        }
        assert_eq!(tracer.finish().unwrap(), 0, "nothing was dropped");

        let read: Vec<_> = read_trace(&path)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.at, entry.record))
            .collect();
        assert_eq!(read, recorded);
    }

    #[test]
    fn entries_are_numbered_in_the_order_they_were_recorded() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("session.jsonl");

        let tracer = Tracer::to_file(&path).unwrap();
        for millis in [30, 10, 20] {
            tracer.record(
                Nanos::from_millis(millis),
                Record::Event(Event::SpeechStarted),
            );
        }
        assert_eq!(tracer.finish().unwrap(), 0);

        let numbers: Vec<_> = read_trace(&path)
            .unwrap()
            .iter()
            .map(|entry| (entry.seq, entry.at.as_millis()))
            .collect();
        assert_eq!(numbers, [(0, 30), (1, 10), (2, 20)]);
    }

    #[test]
    fn a_disabled_tracer_accepts_everything_and_writes_nothing() {
        let tracer = Tracer::disabled();
        tracer.record(Nanos::ZERO, Record::Event(Event::SpeechStarted));
        assert_eq!(tracer.finish().unwrap(), 0);
    }

    #[test]
    fn a_malformed_line_is_reported_with_its_number() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("broken.jsonl");
        std::fs::write(
            &path,
            "{\"seq\":0,\"at\":1,\"kind\":\"event\",\"body\":{\"type\":\"speech_started\"}}\n\nnot json\n",
        )
        .unwrap();

        let error = read_trace(&path).unwrap_err();
        assert!(
            matches!(error, TraceError::Malformed { line: 3, .. }),
            "{error}"
        );
    }

    #[test]
    fn a_missing_file_is_an_io_error_naming_the_path() {
        let error = read_trace(Path::new("/nonexistent/highdive.jsonl")).unwrap_err();
        assert!(
            error.to_string().contains("/nonexistent/highdive.jsonl"),
            "{error}"
        );
    }
}
