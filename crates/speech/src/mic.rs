//! The microphone.
//!
//! The audio system calls back on its own thread every few milliseconds. The
//! callback does the minimum: mix the frame down to mono, push it into a
//! wait-free ring and wake the listening thread. It allocates nothing and
//! never waits on the recognizer, so capture does not stutter however busy
//! decoding is. If the recognizer does fall behind, the ring fills and
//! samples are counted as lost rather than queued without bound, and a
//! marker in the ring shows the reader exactly where the audio breaks.
//!
//! The audio system also reports trouble through a second callback. An
//! overload is counted and capture carries on. A device that goes away or
//! changes its configuration is replaced, on the reading thread, by whatever
//! input device is the default by then. Anything else ends capture. Either
//! way the callback only stores a number: the message is put into words by
//! the reader.

use std::{
    fmt, hint, mem,
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    thread::{self, Thread},
    time::Duration,
};

use cpal::{
    Device, ErrorKind, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _},
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::engine::{AudioSource, Read, SpeechError};

/// How much audio the ring holds before samples are dropped.
const RING_SECONDS: usize = 2;

/// Marks a break in the ring: the samples after it do not follow the ones
/// before it. Real audio is never NaN; the callback turns any it is given
/// into silence.
const BREAK: f32 = f32::NAN;

/// Attempts to open the default input device again before giving up. They
/// are counted until audio arrives, so a device that keeps opening and
/// failing is given up on as surely as one that never opens.
const REOPEN_ATTEMPTS: u32 = 3;

/// The wait after a failed attempt. When headphones are unplugged, macOS
/// takes a moment to settle on the next default input.
const REOPEN_PAUSE: Duration = Duration::from_millis(250);

/// The default input device, captured as mono.
pub struct Microphone {
    capture: Capture,
    /// The thread that reads, woken by every stream this microphone opens.
    listener: Thread,
    /// Totals that outlive any one stream.
    counters: Arc<Counters>,
    /// Whether capture should be running, so a replacement stream can be
    /// started.
    active: bool,
    recovery: Recovery,
    /// The last read delivered audio up to a break, which the next read reports.
    gap_next: bool,
    /// Capture has just been started and nothing has been read since.
    just_started: bool,
}

impl Microphone {
    /// Opens the default input device without starting it.
    ///
    /// `listener` is the thread that will call [`AudioSource::read`]; it is
    /// woken whenever audio arrives. The microphone must stay on the thread
    /// that opened it.
    ///
    /// # Errors
    ///
    /// Returns [`SpeechError::NoInputDevice`] if no input device can capture,
    /// and another error if it uses a sample format this build does not read
    /// or the audio system refuses.
    pub fn open(listener: Thread) -> Result<Self, SpeechError> {
        let counters = Arc::new(Counters::default());
        let capture = Capture::open(&listener, &counters)?;
        Ok(Self {
            capture,
            listener,
            counters,
            active: false,
            recovery: Recovery::default(),
            gap_next: false,
            just_started: false,
        })
    }

    /// What the audio system calls the device.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.capture.name
    }

    /// The number of channels the device captures. They are mixed to one.
    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.capture.channels
    }

    /// Replaces a stream whose device went away or changed with one on the
    /// current default input device, and reports the break that leaves.
    fn reopen(&mut self) -> Result<Read, SpeechError> {
        while self.recovery.attempt() {
            let opened = Capture::open(&self.listener, &self.counters).and_then(|capture| {
                if self.active {
                    capture.start()?;
                }
                Ok(capture)
            });
            if let Ok(capture) = opened {
                self.capture = capture;
                self.gap_next = false;
                self.just_started = false;
                return Ok(Read::Gap);
            }
            thread::park_timeout(REOPEN_PAUSE);
        }
        Err(SpeechError::NoInputDevice)
    }
}

/// One opened device and its stream.
struct Capture {
    stream: Stream,
    samples: Consumer<f32>,
    sample_rate: u32,
    channels: u16,
    name: String,
    /// The first error that ended this stream, as a [`code`]; zero while it runs.
    failure: Arc<AtomicU8>,
}

impl Capture {
    /// Opens the current default input device, without starting it.
    fn open(listener: &Thread, counters: &Arc<Counters>) -> Result<Self, SpeechError> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or(SpeechError::NoInputDevice)?;
        // macOS names a default input device even when none can capture, and
        // cpal records what such a device plays instead of failing.
        if !device.supports_input() {
            return Err(SpeechError::NoInputDevice);
        }
        let supported = device
            .default_input_config()
            .map_err(|error| refused(&error))?;
        let sample_rate = supported.sample_rate();
        let format = supported.sample_format();
        let channels = supported.channels().max(1);
        let name = device.description().map_or_else(
            |_| "unnamed input".to_owned(),
            |description| description.name().to_owned(),
        );

        let capacity = usize::try_from(sample_rate)
            .unwrap_or(48_000)
            .saturating_mul(RING_SECONDS);
        let (mut producer, samples) = RingBuffer::new(capacity.max(1));
        prefault(&mut producer);
        let failure = Arc::new(AtomicU8::new(0));
        let sink = Sink {
            producer,
            channels: usize::from(channels),
            counters: Arc::clone(counters),
            listener: listener.clone(),
            broken: false,
        };

        let config = supported.config();
        let watch = Watch {
            counters: Arc::clone(counters),
            failure: Arc::clone(&failure),
            listener: listener.clone(),
        };
        let stream = if format == SampleFormat::F32 {
            capture(&device, config, sink, watch, |sample: f32| sample)?
        } else if format == SampleFormat::I16 {
            capture(&device, config, sink, watch, |sample: i16| {
                f32::from(sample) / 32_768.0
            })?
        } else {
            return Err(SpeechError::UnsupportedSampleFormat {
                format: format.to_string(),
            });
        };
        Ok(Self {
            stream,
            samples,
            sample_rate,
            channels,
            name,
            failure,
        })
    }

    fn start(&self) -> Result<(), SpeechError> {
        self.stream.play().map_err(|error| refused(&error))
    }

    /// The error that ended the stream, if one has.
    fn failure(&self) -> Option<ErrorKind> {
        kind(self.failure.load(Ordering::Acquire))
    }
}

/// Totals the audio threads keep, shared by every stream a microphone opens.
#[derive(Debug, Default)]
struct Counters {
    /// Samples dropped because the ring was full.
    lost: AtomicU64,
    /// Overloads the audio system reported.
    overloads: AtomicU64,
    /// Other reports after which capture carried on unchanged.
    notices: AtomicU64,
}

/// The audio callback's half of the microphone.
struct Sink {
    producer: Producer<f32>,
    channels: usize,
    counters: Arc<Counters>,
    listener: Thread,
    /// Samples were dropped and the break is not yet marked in the ring.
    broken: bool,
}

impl Sink {
    /// Mixes interleaved frames down to mono and pushes them into the ring.
    fn write<T: Copy>(&mut self, data: &[T], convert: fn(T) -> f32) {
        if self.broken {
            // Nothing after a break may reach the ring ahead of its marker,
            // so until there is room for the marker everything is lost.
            self.broken = self.producer.push(BREAK).is_err();
        }
        let scale = 1.0 / f32::from(u16::try_from(self.channels).unwrap_or(1));
        let mut lost = 0_u64;
        for frame in data.chunks(self.channels) {
            let mono = frame.iter().map(|&sample| convert(sample)).sum::<f32>() * scale;
            let mono = if mono.is_nan() { 0.0 } else { mono };
            // Once one sample is dropped the rest of this delivery is too:
            // the reader may free room at any moment, and a sample pushed
            // after that would join the audio either side of the hole.
            if self.broken || self.producer.push(mono).is_err() {
                self.broken = true;
                lost = lost.saturating_add(1);
            }
        }
        if lost > 0 {
            self.counters.lost.fetch_add(lost, Ordering::Relaxed);
        }
        self.listener.unpark();
    }
}

/// The error callback's half of the microphone.
struct Watch {
    counters: Arc<Counters>,
    failure: Arc<AtomicU8>,
    listener: Thread,
}

impl Watch {
    /// Records an error the stream reported. Runs on one of the audio
    /// system's threads, so it neither locks nor allocates.
    fn report(&self, kind: ErrorKind) {
        match disposition(kind) {
            Disposition::Overload => {
                self.counters.overloads.fetch_add(1, Ordering::Relaxed);
            }
            Disposition::Notice => {
                self.counters.notices.fetch_add(1, Ordering::Relaxed);
            }
            Disposition::Reopen | Disposition::Fail => {
                if self
                    .failure
                    .compare_exchange(0, code(kind), Ordering::AcqRel, Ordering::Relaxed)
                    .is_err()
                {
                    // A failure is already recorded; later ones follow from it.
                }
                self.listener.unpark();
            }
        }
    }
}

fn capture<T: SizedSample + Send + 'static>(
    device: &Device,
    config: StreamConfig,
    mut sink: Sink,
    watch: Watch,
    convert: fn(T) -> f32,
) -> Result<Stream, SpeechError> {
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| sink.write(data, convert),
            move |error: cpal::Error| watch.report(error.kind()),
            None,
        )
        .map_err(|error| refused(&error))
}

/// Touches every slot of a new ring without making any of it readable.
///
/// The ring's memory is only mapped in when it is first written, and a page
/// fault on the audio thread stalls capture. Writing it here, on the thread
/// that opens the device, takes those faults where they cost nothing.
fn prefault(producer: &mut Producer<f32>) {
    let slots = producer.slots();
    if let Ok(mut chunk) = producer.write_chunk(slots) {
        // The chunk is filled with zeros as it is handed out; this keeps the
        // compiler from deciding nobody looks at them.
        hint::black_box(chunk.as_mut_slices());
        // Dropped without a commit, so the reader still finds the ring empty.
    }
}

/// What one read from the ring produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Taken {
    /// Samples appended to the buffer.
    delivered: usize,
    /// Whether they end at a break.
    gap: bool,
}

/// Moves everything up to the first break, or all there is, from the ring
/// into `buffer`. The break's marker is consumed with it.
fn take(samples: &mut Consumer<f32>, buffer: &mut Vec<f32>) -> Result<Taken, SpeechError> {
    let mut taken = Taken {
        delivered: 0,
        gap: false,
    };
    let available = samples.slots();
    if available == 0 {
        return Ok(taken);
    }
    let chunk = samples
        .read_chunk(available)
        .map_err(|error| SpeechError::Audio {
            message: error.to_string(),
        })?;
    let (first, second) = chunk.as_slices();
    let mut consumed = 0;
    for part in [first, second] {
        if let Some(at) = part.iter().position(|sample| sample.is_nan()) {
            buffer.extend_from_slice(part.get(..at).unwrap_or_default());
            taken.delivered += at;
            taken.gap = true;
            consumed += at + 1;
            break;
        }
        buffer.extend_from_slice(part);
        taken.delivered += part.len();
        consumed += part.len();
    }
    chunk.commit(consumed);
    Ok(taken)
}

/// What an error a running stream reports means for capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Disposition {
    /// The device could not keep up for a moment. Capture carries on.
    Overload,
    /// Worth counting, but capture carries on unchanged.
    Notice,
    /// The device went away or its configuration changed. Opening the
    /// default input device again may well work.
    Reopen,
    /// Capture has failed, and opening the device again would not help.
    Fail,
}

/// Sorts the errors cpal can report.
///
/// The informational ones are those cpal's own examples merely print:
/// overloads, a stream that followed the default device elsewhere, and a
/// refused real-time promotion.
fn disposition(kind: ErrorKind) -> Disposition {
    match kind {
        ErrorKind::Xrun => Disposition::Overload,
        ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => Disposition::Notice,
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => Disposition::Reopen,
        // cpal may add kinds in a minor release, hence the wildcard. One
        // this build does not know cannot be judged safe to carry on after.
        ErrorKind::DeviceBusy
        | ErrorKind::HostUnavailable
        | ErrorKind::InvalidInput
        | ErrorKind::PermissionDenied
        | ErrorKind::ResourceExhausted
        | ErrorKind::UnsupportedConfig
        | ErrorKind::UnsupportedOperation
        | ErrorKind::BackendError
        | ErrorKind::Other
        | _ => Disposition::Fail,
    }
}

/// Every kind of error cpal 0.18 reports, in a fixed order. A stream's
/// failure is stored as its place in this list, counted from one.
const KINDS: [ErrorKind; 14] = [
    ErrorKind::DeviceBusy,
    ErrorKind::DeviceChanged,
    ErrorKind::DeviceNotAvailable,
    ErrorKind::HostUnavailable,
    ErrorKind::InvalidInput,
    ErrorKind::PermissionDenied,
    ErrorKind::RealtimeDenied,
    ErrorKind::ResourceExhausted,
    ErrorKind::StreamInvalidated,
    ErrorKind::UnsupportedConfig,
    ErrorKind::UnsupportedOperation,
    ErrorKind::Xrun,
    ErrorKind::BackendError,
    ErrorKind::Other,
];

/// `kind` as a number that fits in an atomic. Never zero.
fn code(kind: ErrorKind) -> u8 {
    let place = KINDS
        .iter()
        .position(|known| *known == kind)
        .unwrap_or(KINDS.len() - 1);
    u8::try_from(place + 1).unwrap_or(u8::MAX)
}

/// The kind a [`code`] stands for; `None` for zero.
fn kind(code: u8) -> Option<ErrorKind> {
    usize::from(code)
        .checked_sub(1)
        .and_then(|place| KINDS.get(place))
        .copied()
}

/// Counts attempts to open the default input device again, so that a
/// missing or broken device is given up on rather than retried forever.
#[derive(Debug, Default)]
struct Recovery {
    attempts: u32,
}

impl Recovery {
    /// Whether another attempt may be made. Counts it if so.
    fn attempt(&mut self) -> bool {
        if self.attempts >= REOPEN_ATTEMPTS {
            return false;
        }
        self.attempts += 1;
        true
    }

    /// Audio arrived, so the device in use works and a later failure gets
    /// every attempt again.
    const fn delivered(&mut self) {
        self.attempts = 0;
    }
}

/// An error from opening or starting a device.
fn refused(error: &cpal::Error) -> SpeechError {
    if error.kind() == ErrorKind::DeviceNotAvailable {
        SpeechError::NoInputDevice
    } else {
        SpeechError::Audio {
            message: error.to_string(),
        }
    }
}

/// The error for a stream that stopped for good.
fn stopped(kind: ErrorKind) -> SpeechError {
    SpeechError::Audio {
        message: format!(
            "{kind} Check the microphone in System Settings > Sound > Input, then run the command again."
        ),
    }
}

impl AudioSource for Microphone {
    fn sample_rate(&self) -> u32 {
        self.capture.sample_rate
    }

    fn read(&mut self, buffer: &mut Vec<f32>) -> Result<Read, SpeechError> {
        if let Some(kind) = self.capture.failure() {
            return match disposition(kind) {
                Disposition::Reopen => self.reopen(),
                Disposition::Overload | Disposition::Notice | Disposition::Fail => {
                    Err(stopped(kind))
                }
            };
        }
        if mem::take(&mut self.gap_next) {
            return Ok(Read::Gap);
        }
        let mut taken = take(&mut self.capture.samples, buffer)?;
        if taken.gap && taken.delivered == 0 && self.just_started {
            // The break was left from before capture last stopped, and
            // stopping already dropped whatever it interrupted.
            taken = take(&mut self.capture.samples, buffer)?;
        }
        if taken.delivered > 0 || taken.gap {
            self.just_started = false;
        }
        if taken.gap && taken.delivered == 0 {
            return Ok(Read::Gap);
        }
        self.gap_next = taken.gap;
        if taken.delivered == 0 {
            return Ok(Read::Pending);
        }
        self.recovery.delivered();
        Ok(Read::Samples)
    }

    fn dropped(&self) -> u64 {
        self.counters.lost.load(Ordering::Relaxed)
    }

    fn overloads(&self) -> u64 {
        self.counters.overloads.load(Ordering::Relaxed)
    }

    fn set_active(&mut self, active: bool) -> Result<(), SpeechError> {
        self.active = active;
        let failed = self.capture.failure().is_some();
        if active {
            self.just_started = true;
            // A failed stream is dealt with by the next read, which starts
            // its replacement now that capture is wanted.
            return if failed { Ok(()) } else { self.capture.start() };
        }
        let paused = self.capture.stream.pause();
        // A failed stream has already been stopped by the audio system, and
        // whatever it says now changes nothing.
        if !failed {
            paused.map_err(|error| refused(&error))?;
        }
        // Audio captured before the pause belongs to an utterance that was dropped.
        let stale = self.capture.samples.slots();
        if let Ok(chunk) = self.capture.samples.read_chunk(stale) {
            chunk.commit_all();
        }
        self.gap_next = false;
        Ok(())
    }
}

impl fmt::Debug for Microphone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Microphone")
            .field("sample_rate", &self.capture.sample_rate)
            .field("name", &self.capture.name)
            .field("dropped", &self.dropped())
            .field("overloads", &self.overloads())
            .field("notices", &self.counters.notices.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(capacity: usize) -> (Sink, Consumer<f32>) {
        let (producer, consumer) = RingBuffer::new(capacity);
        let sink = Sink {
            producer,
            channels: 1,
            counters: Arc::new(Counters::default()),
            listener: thread::current(),
            broken: false,
        };
        (sink, consumer)
    }

    fn watch() -> (Watch, Arc<Counters>, Arc<AtomicU8>) {
        let counters = Arc::new(Counters::default());
        let failure = Arc::new(AtomicU8::new(0));
        let watch = Watch {
            counters: Arc::clone(&counters),
            failure: Arc::clone(&failure),
            listener: thread::current(),
        };
        (watch, counters, failure)
    }

    #[test]
    fn an_overload_is_counted_and_capture_carries_on() {
        let (watch, counters, failure) = watch();
        watch.report(ErrorKind::Xrun);
        watch.report(ErrorKind::Xrun);
        assert_eq!(counters.overloads.load(Ordering::Relaxed), 2);
        assert_eq!(failure.load(Ordering::Relaxed), 0, "nothing failed");
    }

    #[test]
    fn what_cpals_examples_only_print_is_counted_and_capture_carries_on() {
        let (watch, counters, failure) = watch();
        watch.report(ErrorKind::DeviceChanged);
        watch.report(ErrorKind::RealtimeDenied);
        assert_eq!(counters.notices.load(Ordering::Relaxed), 2);
        assert_eq!(counters.overloads.load(Ordering::Relaxed), 0);
        assert_eq!(failure.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_device_that_went_away_or_changed_is_opened_again() {
        assert_eq!(
            disposition(ErrorKind::DeviceNotAvailable),
            Disposition::Reopen
        );
        assert_eq!(
            disposition(ErrorKind::StreamInvalidated),
            Disposition::Reopen
        );
        let (watch, _, failure) = watch();
        watch.report(ErrorKind::DeviceNotAvailable);
        assert_eq!(
            kind(failure.load(Ordering::Relaxed)),
            Some(ErrorKind::DeviceNotAvailable)
        );
    }

    #[test]
    fn any_other_error_ends_capture_and_the_first_one_is_kept() {
        let carries_on_or_reopens = [
            ErrorKind::Xrun,
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
        ];
        for kind in KINDS {
            if !carries_on_or_reopens.contains(&kind) {
                assert_eq!(disposition(kind), Disposition::Fail, "{kind:?}");
            }
        }
        let (watch, _, failure) = watch();
        watch.report(ErrorKind::PermissionDenied);
        watch.report(ErrorKind::DeviceNotAvailable);
        assert_eq!(
            kind(failure.load(Ordering::Relaxed)),
            Some(ErrorKind::PermissionDenied)
        );
        let message = stopped(ErrorKind::PermissionDenied).to_string();
        assert!(message.contains("Permission denied"), "{message}");
        assert!(
            message.contains("System Settings > Sound > Input"),
            "{message}"
        );
    }

    #[test]
    fn every_kind_survives_being_stored_as_a_number() {
        for known in KINDS {
            assert_ne!(code(known), 0, "{known:?}");
            assert_eq!(kind(code(known)), Some(known));
        }
        assert_eq!(kind(0), None, "zero means nothing failed");
        assert_eq!(kind(u8::MAX), None);
    }

    #[test]
    fn reopening_gives_up_after_a_few_attempts_unless_audio_arrives_in_between() {
        let mut recovery = Recovery::default();
        for _ in 0..REOPEN_ATTEMPTS {
            assert!(recovery.attempt());
        }
        assert!(!recovery.attempt(), "it would have spun");
        assert!(!recovery.attempt());

        recovery.delivered();
        assert!(recovery.attempt(), "a working device earns new attempts");
    }

    #[test]
    fn having_no_input_device_says_what_to_do() {
        let message = SpeechError::NoInputDevice.to_string();
        assert!(message.contains("connect a microphone"), "{message}");
        assert!(
            message.contains("System Settings > Sound > Input"),
            "{message}"
        );
        assert!(message.contains("run the command again"), "{message}");
        let gone = cpal::Error::new(ErrorKind::DeviceNotAvailable);
        assert!(matches!(refused(&gone), SpeechError::NoInputDevice));
    }

    #[test]
    fn audio_dropped_from_a_full_ring_is_marked_where_it_was_lost() {
        let (mut sink, mut consumer) = sink(4);
        sink.write(&[0.1_f32, 0.2, 0.3], |sample| sample);
        // Only one slot is left: 0.4 fits, 0.5 and 0.6 are lost.
        sink.write(&[0.4_f32, 0.5, 0.6], |sample| sample);
        assert_eq!(sink.counters.lost.load(Ordering::Relaxed), 2);

        let mut buffer = Vec::new();
        let first = take(&mut consumer, &mut buffer).unwrap();
        assert_eq!(
            first,
            Taken {
                delivered: 4,
                gap: false
            }
        );
        // The ring has room again; what follows is marked as following a break.
        sink.write(&[0.7_f32, 0.8], |sample| sample);
        let second = take(&mut consumer, &mut buffer).unwrap();
        assert_eq!(
            second,
            Taken {
                delivered: 0,
                gap: true
            }
        );
        let third = take(&mut consumer, &mut buffer).unwrap();
        assert_eq!(
            third,
            Taken {
                delivered: 2,
                gap: false
            }
        );
        assert_eq!(buffer, [0.1, 0.2, 0.3, 0.4, 0.7, 0.8]);
    }

    #[test]
    fn audio_before_a_break_is_delivered_before_the_break_is_reported() {
        let same = |sample: f32| sample;
        let (mut sink, mut consumer) = sink(4);
        let mut buffer = Vec::new();
        sink.write(&[0.1_f32, 0.2, 0.3, 0.4, 0.5], same);
        take(&mut consumer, &mut buffer).unwrap();
        // The marker for the first loss, three samples, then a second loss.
        sink.write(&[0.6_f32, 0.7, 0.8, 0.9], same);
        let marker = take(&mut consumer, &mut buffer).unwrap();
        assert_eq!(
            marker,
            Taken {
                delivered: 0,
                gap: true
            }
        );
        // The second loss's marker takes the one slot that freed up.
        sink.write(&[1.0_f32], same);

        buffer.clear();
        let taken = take(&mut consumer, &mut buffer).unwrap();
        assert_eq!(
            taken,
            Taken {
                delivered: 3,
                gap: true
            }
        );
        assert_eq!(buffer, [0.6, 0.7, 0.8]);
        assert_eq!(consumer.slots(), 0, "the marker was consumed with them");
        assert_eq!(sink.counters.lost.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_stereo_frame_is_mixed_to_one_sample_and_nan_becomes_silence() {
        let (mut sink, mut consumer) = sink(8);
        sink.channels = 2;
        sink.write(&[0.2_f32, 0.4, f32::NAN, 0.0], |sample| sample);
        let mut buffer = Vec::new();
        let taken = take(&mut consumer, &mut buffer).unwrap();
        assert_eq!(
            taken,
            Taken {
                delivered: 2,
                gap: false
            }
        );
        assert!((buffer[0] - 0.3).abs() < 1e-6, "{buffer:?}");
        assert!(buffer[1].abs() < f32::EPSILON, "{buffer:?}");
    }

    #[test]
    fn touching_the_ring_in_advance_leaves_it_empty_and_writable() {
        let (mut producer, consumer) = RingBuffer::<f32>::new(1_000);
        prefault(&mut producer);
        assert_eq!(consumer.slots(), 0, "nothing became readable");
        assert_eq!(producer.slots(), 1_000, "nothing is taken up");
    }
}
