//! Highdive's ears: audio in, session events out.
//!
//! Speech is recognized on the device by a small model, so nothing leaves
//! the machine and there is no network round trip between the last word and
//! the first action. The pieces, in the order audio flows through them:
//!
//! * an [`AudioSource`]: the microphone, or a recording for tests and benchmarks;
//! * a [`Recognizer`]: the models, behind a trait so they can be swapped. The
//!   one here reports words while the speaker is still talking;
//! * a [`Tracker`], which stamps what was heard with the session clock and
//!   turns it into the events the session consumes.
//!
//! [`listen`] runs those three until the source ends or it is told to stop.
//! It never polls: with no audio it sleeps until the source wakes it.

#![forbid(unsafe_code)]

mod detector;
mod engine;
mod listener;
#[cfg(target_os = "macos")]
mod mic;
mod recording;
mod streaming;
mod tracker;
mod transcriber;
mod utterance;

pub use engine::{AudioSource, Heard, Read, Recognizer, SpeechError};
pub use listener::{Control, Listened, Switch, listen};
#[cfg(target_os = "macos")]
pub use mic::Microphone;
pub use recording::{Paced, Recording, RecordingReport, transcribe_recording};
pub use streaming::{SpeechModel, StreamingRecognizer};
pub use tracker::Tracker;
pub use utterance::Endpointing;
