//! Finding the stretches of speech in a stream of audio.

use std::{path::Path, time::Duration};

use sherpa_onnx::{VadModelConfig, VoiceActivityDetector};

use crate::engine::SpeechError;

/// The sample rate the detector and the transcriber work at, in hertz.
pub(crate) const RATE: u32 = 16_000;

/// The number of samples the detector takes at a time. Fixed by the model.
pub(crate) const WINDOW: usize = 512;

/// How long after speech begins the detector says so, in samples: the
/// shortest burst it accepts plus the two windows it looks back over.
pub(crate) const DETECTION_DELAY: u64 = 2_048;

/// Probability above which a window counts as speech.
///
/// Chosen by measurement on 320 recordings of single words from many
/// speakers, counting the recordings the detector noticed at all. With the
/// shortest speech at 64 ms, 0.4 noticed 309 and 0.5 noticed 301; at 100 ms,
/// 0.4 noticed 293 and 0.5 noticed 281. At 0.3 the detector no longer closed
/// utterances in background noise.
const SPEECH_THRESHOLD: f32 = 0.4;

/// Shortest burst treated as speech: two windows.
///
/// Short words such as "up" and "go" are over almost as soon as they begin.
/// Of the same 320 recordings, asking for 64 ms of speech noticed 309 at the
/// threshold of 0.4 and 301 at 0.5; asking for 100 ms noticed 293 and 281.
const SHORTEST_SPEECH: Duration = Duration::from_millis(64);

/// Seconds of audio the detector can hold while an utterance is in progress.
const BUFFER_SECONDS: f32 = 30.0;

/// A stretch of the stream, in samples since the detector was last reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl Span {
    pub(crate) const fn len(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// Something that finds speech in a stream of audio.
pub(crate) trait Detector {
    /// Takes the next [`WINDOW`] samples.
    fn accept(&mut self, window: &[f32]);

    /// Whether speech is in progress.
    fn speaking(&self) -> bool;

    /// The oldest stretch of speech that has ended and not yet been taken.
    fn closed(&mut self) -> Option<Span>;

    /// Forgets everything and restarts the stream at zero.
    fn reset(&mut self);
}

/// The Silero voice-activity detector.
pub(crate) struct Silero(VoiceActivityDetector);

impl Silero {
    /// Loads the model. A stretch of speech is closed after `closing_silence`
    /// and never runs longer than `longest_speech`.
    pub(crate) fn load(
        model: &Path,
        closing_silence: Duration,
        longest_speech: Duration,
    ) -> Result<Self, SpeechError> {
        let mut config = VadModelConfig::default();
        config.silero_vad.model = Some(model.to_string_lossy().into_owned());
        config.silero_vad.threshold = SPEECH_THRESHOLD;
        config.silero_vad.min_silence_duration = closing_silence.as_secs_f32();
        config.silero_vad.min_speech_duration = SHORTEST_SPEECH.as_secs_f32();
        config.silero_vad.max_speech_duration = longest_speech.as_secs_f32();
        config.silero_vad.window_size = i32::try_from(WINDOW).unwrap_or(i32::MAX);
        config.sample_rate = i32::try_from(RATE).unwrap_or(i32::MAX);
        VoiceActivityDetector::create(&config, BUFFER_SECONDS)
            .map(Self)
            .ok_or_else(|| SpeechError::ModelRejected {
                path: model.to_owned(),
            })
    }
}

impl Detector for Silero {
    fn accept(&mut self, window: &[f32]) {
        self.0.accept_waveform(window);
    }

    fn speaking(&self) -> bool {
        self.0.detected()
    }

    fn closed(&mut self) -> Option<Span> {
        let (start, length) = {
            let segment = self.0.front()?;
            (
                u64::try_from(segment.start()).unwrap_or(0),
                u64::try_from(segment.n()).unwrap_or(0),
            )
        };
        self.0.pop();
        Some(Span {
            start,
            end: start.saturating_add(length),
        })
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}
