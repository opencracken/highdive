//! Recordings as an audio source, for tests and for measuring an engine.
//!
//! [`transcribe_recording`] plays a recording through a recognizer the way a
//! microphone would deliver it, a slice at a time, and times everything on
//! the recording's own clock. The result does not depend on how fast the
//! machine is, so it can be compared between runs and between machines; the
//! processing cost is reported separately.

use std::{path::Path, time::Duration};

use highdive_core::platform::Clock;
use highdive_proto::{Event, Nanos, UtteranceTiming};
use sherpa_onnx::Wave;

use crate::{
    engine::{AudioSource, Read, Recognizer, SpeechError},
    tracker::Tracker,
};

/// How much audio is delivered at a time when a recording is not played in
/// real time.
const SLICE: Duration = Duration::from_millis(100);

/// How often a microphone hands over audio. A recording played in real time
/// arrives in the same steps.
const TICK: Duration = Duration::from_millis(10);

/// Silence played before a recording. A microphone is already open when
/// someone starts to speak, and a detector that has heard no quiet at all
/// clips the first word.
const LEAD_IN: Duration = Duration::from_millis(500);

/// Silence always played after a recording, so that speech ending on its
/// last sample is still noticed.
const LEAD_OUT: Duration = Duration::from_secs(1);

/// Longest silence played after a recording while an utterance is unfinished.
const LONGEST_LEAD_OUT: Duration = Duration::from_secs(3);

/// Mono audio held in memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    samples: Vec<f32>,
    sample_rate: u32,
    position: usize,
}

impl Recording {
    /// Reads a WAV file.
    ///
    /// # Errors
    ///
    /// Returns [`SpeechError::RecordingUnreadable`] if the file is not a WAV
    /// file the engine's reader accepts.
    pub fn open(path: &Path) -> Result<Self, SpeechError> {
        let unreadable = || SpeechError::RecordingUnreadable {
            path: path.to_owned(),
        };
        let wave = Wave::read(&path.to_string_lossy()).ok_or_else(unreadable)?;
        let sample_rate = u32::try_from(wave.sample_rate()).map_err(|_| unreadable())?;
        if sample_rate == 0 {
            return Err(unreadable());
        }
        Ok(Self::from_samples(sample_rate, wave.samples().to_vec()))
    }

    /// Wraps samples already in memory. A `sample_rate` of zero is treated as one.
    #[must_use]
    pub fn from_samples(sample_rate: u32, samples: Vec<f32>) -> Self {
        Self {
            samples,
            sample_rate: sample_rate.max(1),
            position: 0,
        }
    }

    /// The length of the recording.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.time_of(self.samples.len())
    }

    /// This recording with silence added before and after it.
    ///
    /// A recording usually starts on its first word and stops on its last. A
    /// microphone delivers quiet on both sides, and the recognizer relies on
    /// it to find where speech starts and ends.
    #[must_use]
    pub fn with_silence(self, before: Duration, after: Duration) -> Self {
        let (before, after) = (self.samples_in(before), self.samples_in(after));
        let mut samples = Vec::with_capacity(before + self.samples.len() + after);
        samples.resize(before, 0.0);
        samples.extend_from_slice(&self.samples);
        samples.resize(samples.len() + after, 0.0);
        Self {
            samples,
            sample_rate: self.sample_rate,
            position: 0,
        }
    }

    /// How far into the recording `samples` samples is.
    fn time_of(&self, samples: usize) -> Duration {
        let samples = u128::try_from(samples).unwrap_or(u128::MAX);
        let nanos = samples.saturating_mul(1_000_000_000) / u128::from(self.sample_rate);
        Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
    }

    /// The number of samples that `duration` of audio holds.
    fn samples_in(&self, duration: Duration) -> usize {
        let samples = u128::from(self.sample_rate) * duration.as_millis() / 1_000;
        usize::try_from(samples).unwrap_or(usize::MAX)
    }
}

impl AudioSource for Recording {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn read(&mut self, buffer: &mut Vec<f32>) -> Result<Read, SpeechError> {
        let slice = self.samples_in(SLICE).max(1);
        let end = self.position.saturating_add(slice).min(self.samples.len());
        let Some(samples) = self
            .samples
            .get(self.position..end)
            .filter(|slice| !slice.is_empty())
        else {
            return Ok(Read::Ended);
        };
        buffer.extend_from_slice(samples);
        self.position = end;
        Ok(Read::Samples)
    }

    fn dropped(&self) -> u64 {
        0
    }

    fn set_active(&mut self, _active: bool) -> Result<(), SpeechError> {
        Ok(())
    }
}

/// A recording played at the speed it was recorded.
///
/// Like a microphone, it hands over everything that has become due since the
/// last read and makes the reader wait when nothing has. A reader that falls
/// behind gets its backlog in one piece, so a session fed from a recording
/// keeps the timing of a session fed from a microphone. That is what makes a
/// latency measured from a recording mean something.
#[derive(Debug)]
pub struct Paced<'a> {
    recording: Recording,
    clock: &'a dyn Clock,
    started: Option<Nanos>,
}

impl<'a> Paced<'a> {
    /// Plays `recording` in real time according to `clock`, starting at the first read.
    #[must_use]
    pub const fn new(recording: Recording, clock: &'a dyn Clock) -> Self {
        Self {
            recording,
            clock,
            started: None,
        }
    }
}

impl AudioSource for Paced<'_> {
    fn sample_rate(&self) -> u32 {
        self.recording.sample_rate()
    }

    fn read(&mut self, buffer: &mut Vec<f32>) -> Result<Read, SpeechError> {
        let started = *self.started.get_or_insert_with(|| self.clock.now());
        let total = self.recording.samples.len();
        let position = self.recording.position;
        if position >= total {
            return Ok(Read::Ended);
        }
        let tick = self.recording.samples_in(TICK).max(1);
        loop {
            let elapsed = self.clock.now().since(started);
            let due = (self.recording.samples_in(elapsed) / tick)
                .saturating_mul(tick)
                .min(total);
            let arrived = self
                .recording
                .samples
                .get(position..due)
                .unwrap_or_default();
            if !arrived.is_empty() {
                buffer.extend_from_slice(arrived);
                self.recording.position = due;
                return Ok(Read::Samples);
            }
            let next = started.after(self.recording.time_of(position.saturating_add(tick)));
            std::thread::park_timeout(next.since(self.clock.now()));
        }
    }

    fn dropped(&self) -> u64 {
        0
    }

    fn set_active(&mut self, _active: bool) -> Result<(), SpeechError> {
        Ok(())
    }
}

/// What a recognizer made of a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingReport {
    /// Each utterance heard, timed on the recording's clock: zero is the
    /// first sample.
    pub utterances: Vec<(String, UtteranceTiming)>,
    /// The length of the recording.
    pub audio: Duration,
    /// All the audio the recognizer was given: the recording and the
    /// silence played around it, as an open microphone would deliver it.
    pub processed: Duration,
    /// Processing time spent, on the wall clock.
    pub compute: Duration,
}

impl RecordingReport {
    /// Processing time as a fraction of the audio that was processed. Below
    /// one is faster than real time.
    ///
    /// The silence around the recording is part of the work, as it is for a
    /// microphone, so it counts in both halves of the fraction.
    #[must_use]
    pub fn real_time_factor(&self) -> f64 {
        if self.processed.is_zero() {
            return 0.0;
        }
        self.compute.as_secs_f64() / self.processed.as_secs_f64()
    }
}

/// Plays `recording` through `recognizer` from its current position.
///
/// A moment of silence is played first and afterwards, as an open microphone
/// would deliver it. `wall` measures processing time only; utterance timings
/// come from the position in the recording.
pub fn transcribe_recording(
    recording: &mut Recording,
    recognizer: &mut dyn Recognizer,
    wall: &dyn Clock,
) -> RecordingReport {
    let started = wall.now();
    let silence = vec![0.0; recording.samples_in(SLICE).max(1)];
    let mut playback = Playback::default();

    let lead_in = recording.samples_in(LEAD_IN);
    while playback.played < lead_in {
        playback.deliver(recording, recognizer, &silence);
    }
    playback.lead_in = playback.played;

    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match recording.read(&mut buffer) {
            Ok(Read::Samples) => {}
            // A recording in memory has no breaks; a source that had one
            // would leave nothing of the utterance across it worth finishing.
            Ok(Read::Gap) => {
                recognizer.reset();
                playback.tracker.reset();
                continue;
            }
            Ok(Read::Pending | Read::Ended) | Err(_) => break,
        }
        playback.deliver(recording, recognizer, &buffer);
    }

    let lead_out = playback
        .played
        .saturating_add(recording.samples_in(LEAD_OUT));
    let limit = playback
        .played
        .saturating_add(recording.samples_in(LONGEST_LEAD_OUT));
    while playback.played < lead_out || (playback.tracker.in_progress() && playback.played < limit)
    {
        playback.deliver(recording, recognizer, &silence);
    }

    let utterances = playback
        .events
        .into_iter()
        .filter_map(|event| match event {
            Event::Utterance { text, timing } => Some((text, timing)),
            Event::ListenRequested
            | Event::ListenReleased
            | Event::SpeechStarted
            | Event::Hypothesis { .. }
            | Event::PlanChunk { .. }
            | Event::PlanFinished { .. }
            | Event::PlanFailed { .. }
            | Event::ActionFinished { .. }
            | Event::ConfirmationAnswered { .. }
            | Event::Interrupted { .. }
            | Event::ScreenRead { .. }
            | Event::AudioLost { .. } => None,
        })
        .collect();
    RecordingReport {
        utterances,
        audio: recording.duration(),
        processed: recording.time_of(playback.played),
        compute: wall.now().since(started),
    }
}

/// The state of one playback.
#[derive(Default)]
struct Playback {
    tracker: Tracker,
    events: Vec<Event>,
    /// Samples delivered so far, including the lead-in.
    played: usize,
    /// Samples of silence delivered before the recording began.
    lead_in: usize,
}

impl Playback {
    /// Delivers `samples` and records what the recognizer makes of them,
    /// timed from the recording's first sample.
    fn deliver(&mut self, recording: &Recording, recognizer: &mut dyn Recognizer, samples: &[f32]) {
        self.played = self.played.saturating_add(samples.len());
        recognizer.accept(recording.sample_rate(), samples);
        let position = recording.time_of(self.played.saturating_sub(self.lead_in));
        let now = Nanos::ZERO.after(position);
        while let Some(heard) = recognizer.poll() {
            self.tracker.observe(now, now, heard, &mut self.events);
        }
    }
}

#[cfg(test)]
mod tests {
    use highdive_core::platform::ManualClock;

    use super::*;
    use crate::engine::Heard;

    /// Hears "copy" once a second of loud audio has been fed, and ends the
    /// utterance after half a second of silence.
    #[derive(Default)]
    struct LoudnessRecognizer {
        loud: usize,
        quiet: usize,
        speaking: bool,
        pending: Vec<Heard>,
    }

    impl Recognizer for LoudnessRecognizer {
        fn accept(&mut self, sample_rate: u32, samples: &[f32]) {
            let rate = usize::try_from(sample_rate).unwrap();
            for &sample in samples {
                if sample.abs() > 0.1 {
                    self.loud += 1;
                    self.quiet = 0;
                } else {
                    self.quiet += 1;
                }
            }
            if !self.speaking && self.loud >= rate {
                self.speaking = true;
                self.pending.push(Heard::Started {
                    ago: Duration::ZERO,
                });
            }
            if self.speaking && self.quiet >= rate / 2 {
                self.speaking = false;
                self.loud = 0;
                self.pending.push(Heard::Ended {
                    silence: Duration::from_millis(500),
                });
                self.pending.push(Heard::Final("copy".to_owned()));
            }
        }

        fn poll(&mut self) -> Option<Heard> {
            (!self.pending.is_empty()).then(|| self.pending.remove(0))
        }

        fn reset(&mut self) {
            *self = Self::default();
        }
    }

    fn tone(sample_rate: u32, seconds: u32) -> Vec<f32> {
        vec![0.5; usize::try_from(sample_rate * seconds).unwrap()]
    }

    #[test]
    fn a_recording_is_delivered_in_slices_and_then_ends() {
        let mut recording = Recording::from_samples(1_000, vec![0.0; 250]);
        let mut buffer = Vec::new();
        let mut sizes = Vec::new();
        while recording.read(&mut buffer).unwrap() == Read::Samples {
            sizes.push(buffer.len());
            buffer.clear();
        }
        assert_eq!(sizes, [100, 100, 50]);
        assert_eq!(recording.read(&mut buffer).unwrap(), Read::Ended);
        assert_eq!(recording.duration(), Duration::from_millis(250));
    }

    #[test]
    fn utterances_are_timed_from_the_recordings_first_sample() {
        let mut recording = Recording::from_samples(16_000, tone(16_000, 2));
        let mut recognizer = LoudnessRecognizer::default();
        let wall = ManualClock::new(Nanos::ZERO);

        let report = transcribe_recording(&mut recording, &mut recognizer, &wall);

        assert_eq!(report.audio, Duration::from_secs(2));
        assert_eq!(
            report.processed,
            Duration::from_millis(3_500),
            "the half second before and the second after are processed too"
        );
        assert_eq!(report.utterances.len(), 1);
        let (text, timing) = &report.utterances[0];
        assert_eq!(text, "copy");
        assert_eq!(
            timing.speech_started,
            Nanos::from_millis(1_000),
            "the lead-in is not counted"
        );
        assert_eq!(timing.speech_ended, Nanos::from_millis(2_000));
        assert_eq!(
            timing.endpointed,
            Nanos::from_millis(2_500),
            "the endpoint is found in the silence played after the recording"
        );
        assert_eq!(
            report.compute,
            Duration::ZERO,
            "the manual wall clock did not move"
        );
    }

    #[test]
    fn a_silent_recording_yields_no_utterances() {
        let mut recording = Recording::from_samples(16_000, vec![0.0; 16_000]);
        let report = transcribe_recording(
            &mut recording,
            &mut LoudnessRecognizer::default(),
            &ManualClock::new(Nanos::ZERO),
        );
        assert!(report.utterances.is_empty());
        assert!(report.real_time_factor().abs() < f64::EPSILON);
    }

    #[test]
    fn silence_can_be_added_on_both_sides() {
        let recording = Recording::from_samples(1_000, vec![0.5; 100])
            .with_silence(Duration::from_millis(50), Duration::from_millis(200));
        assert_eq!(recording.duration(), Duration::from_millis(350));
        assert_eq!(recording.samples.first(), Some(&0.0));
        assert_eq!(recording.samples.get(50), Some(&0.5));
        assert_eq!(recording.samples.last(), Some(&0.0));
    }

    #[test]
    fn paced_playback_takes_as_long_as_the_recording() {
        // The clock is real because the point is that reading waits.
        let clock = highdive_runtime::MonotonicClock::start();
        let recording = Recording::from_samples(1_000, vec![0.0; 300]);
        let mut paced = Paced::new(recording, &clock);
        let mut buffer = Vec::new();
        while paced.read(&mut buffer).unwrap() == Read::Samples {}
        assert_eq!(buffer.len(), 300);
        let elapsed = clock.now().since(Nanos::ZERO);
        assert!(
            elapsed >= Duration::from_millis(300),
            "playback finished early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(900),
            "playback dragged: {elapsed:?}"
        );
    }

    #[test]
    fn an_unreadable_file_is_reported_by_path() {
        let error = Recording::open(Path::new("/nonexistent/clip.wav")).unwrap_err();
        assert!(
            error.to_string().contains("/nonexistent/clip.wav"),
            "{error}"
        );
    }
}
