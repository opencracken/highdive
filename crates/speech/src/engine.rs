//! The two seams of the speech pipeline, and its errors.

use std::{path::PathBuf, time::Duration};

use thiserror::Error;

/// What a recognizer noticed since it was last polled.
///
/// One utterance produces `Started`, any number of `Partial`s and `Paused`s,
/// then `Ended` and `Final`. A `Started` that turns out not to be speech is
/// followed by `Dismissed` instead.
///
/// The two durations are measured in audio, back from the newest sample the
/// recognizer had been given, so they stay true however long the recognizer
/// then takes to think.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// Speech began `ago`.
    Started {
        /// How far back the speech began.
        ago: Duration,
    },
    /// The words so far, while the speaker is still talking or has only just
    /// paused. They may change.
    Partial(String),
    /// The speaker has paused, and these are the settled words: heard with
    /// all the audio after the speech that a transcription uses, and the
    /// final text unless the speaker goes on. Reported once per pause, and
    /// not at all for an utterance that is final the moment its words are
    /// known.
    Paused(String),
    /// The utterance is over. The speech itself ended `silence` ago.
    Ended {
        /// How long ago the speech ended.
        silence: Duration,
    },
    /// The text of the utterance that just ended.
    Final(String),
    /// What had started was not speech after all.
    Dismissed,
}

/// A streaming speech recognizer.
///
/// Implementations own the model and its state. They are driven from one
/// thread and need not be `Send`.
pub trait Recognizer {
    /// Feeds mono audio captured at `sample_rate` hertz, in the range -1 to 1.
    fn accept(&mut self, sample_rate: u32, samples: &[f32]);

    /// Decodes the audio that is ready and reports one change, if there is one.
    ///
    /// Call it until it returns `None` after every [`accept`](Self::accept).
    fn poll(&mut self) -> Option<Heard>;

    /// Discards the utterance in progress.
    fn reset(&mut self);
}

/// The result of asking an [`AudioSource`] for audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// Samples were appended to the buffer.
    Samples,
    /// Nothing is available yet. The source wakes the reading thread when
    /// that changes.
    Pending,
    /// The source has ended and will produce nothing more.
    Ended,
    /// There is a break in the audio here: what the next read appends does
    /// not continue what came before, because samples were lost or the
    /// device was replaced. Nothing was appended to the buffer.
    Gap,
}

/// Somewhere mono audio comes from.
pub trait AudioSource {
    /// The rate of the samples this source produces, in hertz.
    fn sample_rate(&self) -> u32;

    /// Appends the audio that is available now to `buffer`.
    ///
    /// # Errors
    ///
    /// Returns an error if the source has failed, for example because the
    /// input device was unplugged.
    fn read(&mut self, buffer: &mut Vec<f32>) -> Result<Read, SpeechError>;

    /// Samples the source had to throw away because they were not read in time.
    fn dropped(&self) -> u64;

    /// How many times the audio system reported that it could not keep up
    /// with the device (an overload, or xrun). Capture carries on after each
    /// one, but the audio around it may have a glitch. A source with no
    /// device behind it never overloads.
    fn overloads(&self) -> u64 {
        0
    }

    /// Starts or stops capturing.
    ///
    /// A source that is switched off releases the device, so the operating
    /// system's "microphone in use" indicator goes out.
    ///
    /// # Errors
    ///
    /// Returns an error if the device cannot be started or stopped.
    fn set_active(&mut self, active: bool) -> Result<(), SpeechError>;
}

/// Why speech could not be captured or recognized.
#[derive(Debug, Error)]
pub enum SpeechError {
    /// A file the model needs is not where it was looked for.
    #[error(
        "speech model file not found: {path}; run `scripts/fetch-speech-model.sh` or pass the models directory"
    )]
    ModelFileMissing {
        /// The file that is missing.
        path: PathBuf,
    },
    /// The engine refused a model file.
    #[error("the speech engine could not load {path}")]
    ModelRejected {
        /// The file that was offered.
        path: PathBuf,
    },
    /// There is no microphone to open.
    #[error(
        "no audio input device is available; connect a microphone or choose one in System Settings > Sound > Input, then run the command again"
    )]
    NoInputDevice,
    /// The microphone was capturing but stopped delivering audio.
    #[error(
        "the microphone stopped delivering audio: nothing arrived for {millis} ms; check that it is still connected and chosen in System Settings > Sound > Input, then run the command again"
    )]
    AudioStopped {
        /// How long nothing arrived before the session gave up on it.
        millis: u64,
    },
    /// The microphone produces a sample format this build does not read.
    #[error("the input device uses the unsupported sample format {format}")]
    UnsupportedSampleFormat {
        /// The format's name.
        format: String,
    },
    /// The audio system reported a failure.
    #[error("audio input failed: {message}")]
    Audio {
        /// What the audio system said.
        message: String,
    },
    /// A recording could not be read.
    #[error("could not read the recording {path}; expected a mono or stereo WAV file")]
    RecordingUnreadable {
        /// The file that was offered.
        path: PathBuf,
    },
}
