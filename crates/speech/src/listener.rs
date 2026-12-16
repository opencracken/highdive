//! The listening loop: audio source to recognizer to events.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, Thread},
    time::Duration,
};

use highdive_core::platform::Clock;
use highdive_proto::{Event, Nanos};

use crate::{
    engine::{AudioSource, Read, Recognizer, SpeechError},
    tracker::Tracker,
};

/// How long a capturing source may deliver nothing at all before the loop
/// gives up on it. A working microphone hands over audio every few
/// milliseconds, silence included, so a second without any means it has
/// stopped.
const STALL_LIMIT: Duration = Duration::from_secs(1);

/// The state a listening loop obeys. Shared between the loop and its [`Control`].
#[derive(Debug, Clone, Default)]
pub struct Switch {
    listening: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    /// How many times capture has been stopped. A stop followed at once by a
    /// start leaves `listening` as it was, so the loop counts stops in order
    /// not to miss one.
    stops: Arc<AtomicU64>,
}

impl Switch {
    /// A switch that is off and not finished.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Switches a running [`listen`] loop on and off from another thread.
#[derive(Debug, Clone)]
pub struct Control {
    switch: Switch,
    thread: Thread,
}

impl Control {
    /// A control for the loop running on `thread` with `switch`.
    #[must_use]
    pub const fn new(switch: Switch, thread: Thread) -> Self {
        Self { switch, thread }
    }

    /// Starts capturing and recognizing.
    pub fn start(&self) {
        self.switch.listening.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }

    /// Stops capturing and drops the utterance in progress.
    pub fn stop(&self) {
        self.switch.listening.store(false, Ordering::SeqCst);
        self.switch.stops.fetch_add(1, Ordering::SeqCst);
        self.thread.unpark();
    }

    /// Ends the loop for good.
    pub fn finish(&self) {
        self.switch.finished.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}

/// How a listening loop went, for judging whether it kept up with real time.
#[derive(Debug, Default)]
pub struct Listened {
    /// Audio given to the recognizer.
    pub audio: Duration,
    /// The most audio that was ever waiting at once. A source hands over
    /// everything it has, so this is how far behind real time the loop fell
    /// at its worst.
    pub worst_backlog: Duration,
    /// Audio the source threw away because it was not read in time.
    pub dropped: Duration,
    /// How many times the audio system reported that it could not keep up
    /// with the device.
    pub overloads: u64,
    /// Why the loop stopped before its source ended or it was told to
    /// finish. `None` when nothing went wrong.
    pub failure: Option<SpeechError>,
}

/// Runs the listening loop on the calling thread until the source ends,
/// [`Control::finish`] is called, or capture fails.
///
/// While the switch is off the source is inactive and the thread sleeps.
/// While it is on, audio is fed to the recognizer as it arrives and every
/// change is passed to `emit` as an [`Event`], stamped with `clock`. A break
/// in the audio drops the utterance in progress and is reported at once as
/// [`Event::AudioLost`].
///
/// The result always says how the loop kept up, including when it failed:
/// [`Listened::failure`] holds the reason if the source failed, could not be
/// started or stopped, or stopped delivering audio while capturing.
pub fn listen(
    source: &mut dyn AudioSource,
    recognizer: &mut dyn Recognizer,
    clock: &dyn Clock,
    switch: &Switch,
    emit: &mut dyn FnMut(Event),
) -> Listened {
    let mut listened = Listened::default();
    let mut state = Loop {
        tracker: Tracker::new(),
        buffer: Vec::new(),
        events: Vec::new(),
        active: false,
        stops_seen: switch.stops.load(Ordering::SeqCst),
        heard_at: clock.now(),
        dropped_reported: source.dropped(),
    };
    let outcome = state.run(source, recognizer, clock, switch, emit, &mut listened);
    // The device is released however the loop ended, so the operating
    // system's "microphone in use" indicator goes out.
    let released = if state.active {
        source.set_active(false)
    } else {
        Ok(())
    };
    listened.dropped = audio(
        usize::try_from(source.dropped()).unwrap_or(usize::MAX),
        source.sample_rate(),
    );
    listened.overloads = source.overloads();
    listened.failure = outcome.and(released).err();
    listened
}

/// What the listening loop keeps between reads.
struct Loop {
    tracker: Tracker,
    buffer: Vec<f32>,
    events: Vec<Event>,
    active: bool,
    /// The stop count last acted on.
    stops_seen: u64,
    /// When audio last arrived, a break was last reported, or capture last
    /// started: how long the source has been silent is counted from here.
    heard_at: Nanos,
    /// What the source had dropped when the last break was reported.
    dropped_reported: u64,
}

impl Loop {
    fn run(
        &mut self,
        source: &mut dyn AudioSource,
        recognizer: &mut dyn Recognizer,
        clock: &dyn Clock,
        switch: &Switch,
        emit: &mut dyn FnMut(Event),
        listened: &mut Listened,
    ) -> Result<(), SpeechError> {
        while !switch.finished.load(Ordering::SeqCst) {
            let stops = switch.stops.load(Ordering::SeqCst);
            let wanted = switch.listening.load(Ordering::SeqCst);
            if self.active && (!wanted || stops != self.stops_seen) {
                source.set_active(false)?;
                self.active = false;
            }
            if stops != self.stops_seen {
                self.stops_seen = stops;
                recognizer.reset();
                self.tracker.reset();
            }
            if wanted && !self.active {
                source.set_active(true)?;
                self.active = true;
                self.heard_at = clock.now();
            }
            if !self.active {
                thread::park();
                continue;
            }

            self.buffer.clear();
            match source.read(&mut self.buffer)? {
                Read::Samples => {}
                Read::Pending => {
                    let silent = clock.now().since(self.heard_at);
                    if silent >= STALL_LIMIT {
                        return Err(SpeechError::AudioStopped {
                            millis: millis(silent),
                        });
                    }
                    thread::park_timeout(STALL_LIMIT.saturating_sub(silent));
                    continue;
                }
                Read::Gap => {
                    self.lost(source, recognizer, clock, emit);
                    continue;
                }
                Read::Ended => break,
            }

            let arrived = clock.now();
            self.heard_at = arrived;
            let waiting = audio(self.buffer.len(), source.sample_rate());
            listened.audio = listened.audio.saturating_add(waiting);
            listened.worst_backlog = listened.worst_backlog.max(waiting);

            recognizer.accept(source.sample_rate(), &self.buffer);
            while let Some(heard) = recognizer.poll() {
                self.tracker
                    .observe(arrived, clock.now(), heard, &mut self.events);
                self.events.drain(..).for_each(&mut *emit);
            }
        }
        Ok(())
    }

    /// Handles a break in the audio. Whatever was being said across it is
    /// gone, and recognizing on as if it were not would join two halves of
    /// different sentences.
    fn lost(
        &mut self,
        source: &dyn AudioSource,
        recognizer: &mut dyn Recognizer,
        clock: &dyn Clock,
        emit: &mut dyn FnMut(Event),
    ) {
        recognizer.reset();
        self.tracker.reset();
        self.heard_at = clock.now();
        let dropped = source.dropped();
        let lost = dropped.saturating_sub(self.dropped_reported);
        self.dropped_reported = dropped;
        let lost = audio(
            usize::try_from(lost).unwrap_or(usize::MAX),
            source.sample_rate(),
        );
        emit(Event::AudioLost {
            millis: millis(lost),
        });
    }
}

/// The length of `samples` of audio at `sample_rate`.
fn audio(samples: usize, sample_rate: u32) -> Duration {
    let samples = u64::try_from(samples).unwrap_or(u64::MAX);
    let micros = samples.saturating_mul(1_000_000) / u64::from(sample_rate.max(1));
    Duration::from_micros(micros)
}

/// Whole milliseconds in `duration`.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use highdive_core::platform::ManualClock;

    use super::*;
    use crate::engine::Heard;

    /// Yields its script one entry per read, then reports that it is pending,
    /// or fails if `fails_when_done` is set.
    struct ScriptedSource {
        script: Vec<Read>,
        reads: usize,
        activations: Vec<bool>,
        dropped: u64,
        /// Samples counted as dropped with every break in the script.
        lost_per_gap: u64,
        fails_when_done: bool,
        /// Stops and at once restarts the loop through this control just
        /// before the read with this index.
        restart_at: Option<(usize, Control)>,
    }

    fn scripted(script: Vec<Read>) -> ScriptedSource {
        ScriptedSource {
            script,
            reads: 0,
            activations: Vec::new(),
            dropped: 0,
            lost_per_gap: 0,
            fails_when_done: false,
            restart_at: None,
        }
    }

    impl AudioSource for ScriptedSource {
        fn sample_rate(&self) -> u32 {
            16_000
        }

        fn read(&mut self, buffer: &mut Vec<f32>) -> Result<Read, SpeechError> {
            if let Some((at, control)) = &self.restart_at
                && *at == self.reads
            {
                control.stop();
                control.start();
            }
            self.reads += 1;
            if self.script.is_empty() {
                if self.fails_when_done {
                    return Err(SpeechError::Audio {
                        message: "the scripted device was unplugged".to_owned(),
                    });
                }
                return Ok(Read::Pending);
            }
            let next = self.script.remove(0);
            match next {
                Read::Samples => buffer.extend_from_slice(&[0.0; 160]),
                Read::Gap => self.dropped += self.lost_per_gap,
                Read::Pending | Read::Ended => {}
            }
            Ok(next)
        }

        fn dropped(&self) -> u64 {
            self.dropped
        }

        fn set_active(&mut self, active: bool) -> Result<(), SpeechError> {
            self.activations.push(active);
            Ok(())
        }
    }

    /// Starts hearing "copy" at its second chunk and finishes at its fourth,
    /// counting chunks afresh after every reset.
    #[derive(Default)]
    struct CountingRecognizer {
        chunks: u32,
        pending: Vec<Heard>,
        resets: u32,
    }

    impl Recognizer for CountingRecognizer {
        fn accept(&mut self, sample_rate: u32, samples: &[f32]) {
            assert_eq!(sample_rate, 16_000);
            assert_eq!(samples.len(), 160);
            self.chunks += 1;
            match self.chunks {
                2 => self.pending.push(Heard::Started {
                    ago: Duration::ZERO,
                }),
                4 => {
                    self.pending.push(Heard::Ended {
                        silence: Duration::from_millis(300),
                    });
                    self.pending.push(Heard::Final("copy".to_owned()));
                }
                _ => {}
            }
        }

        fn poll(&mut self) -> Option<Heard> {
            (!self.pending.is_empty()).then(|| self.pending.remove(0))
        }

        fn reset(&mut self) {
            self.chunks = 0;
            self.pending.clear();
            self.resets += 1;
        }
    }

    fn on_switch() -> Switch {
        let switch = Switch::new();
        switch.listening.store(true, Ordering::SeqCst);
        switch
    }

    #[test]
    fn audio_becomes_events_until_the_source_ends() {
        let mut source = scripted(vec![
            Read::Samples,
            Read::Samples,
            Read::Samples,
            Read::Samples,
            Read::Ended,
        ]);
        let mut recognizer = CountingRecognizer::default();
        let mut events = Vec::new();

        let listened = listen(
            &mut source,
            &mut recognizer,
            &ManualClock::new(Nanos::from_millis(7)),
            &on_switch(),
            &mut |event| events.push(event),
        );

        assert!(listened.failure.is_none(), "{listened:?}");
        assert_eq!(listened.audio, Duration::from_millis(40));
        assert!(
            matches!(
                events.as_slice(),
                [Event::SpeechStarted, Event::Utterance { .. }]
            ),
            "{events:?}"
        );
        assert_eq!(
            source.activations,
            [true, false],
            "the device is released at the end"
        );
    }

    #[test]
    fn a_break_in_the_audio_drops_the_utterance_is_reported_and_listening_goes_on() {
        let mut source = scripted(vec![
            Read::Samples,
            Read::Samples,
            Read::Gap,
            Read::Samples,
            Read::Samples,
            Read::Samples,
            Read::Samples,
            Read::Ended,
        ]);
        // Half a second at 16 kHz was thrown away to make the break, after a
        // loss that happened before this loop began.
        source.dropped = 4_000;
        source.lost_per_gap = 8_000;
        let mut recognizer = CountingRecognizer::default();
        let mut events = Vec::new();

        let listened = listen(
            &mut source,
            &mut recognizer,
            &ManualClock::new(Nanos::ZERO),
            &on_switch(),
            &mut |event| events.push(event),
        );

        assert!(listened.failure.is_none(), "{listened:?}");
        assert_eq!(recognizer.resets, 1, "the recognizer starts afresh");
        // The second `SpeechStarted` shows the tracker forgot the first
        // utterance: it reports a start only when none is in progress.
        assert!(
            matches!(
                events.as_slice(),
                [
                    Event::SpeechStarted,
                    Event::AudioLost { millis: 500 },
                    Event::SpeechStarted,
                    Event::Utterance { .. },
                ]
            ),
            "{events:?}"
        );
    }

    #[test]
    fn a_break_with_nothing_dropped_reports_an_unknown_loss() {
        let mut source = scripted(vec![Read::Gap, Read::Ended]);
        let mut events = Vec::new();
        let listened = listen(
            &mut source,
            &mut CountingRecognizer::default(),
            &ManualClock::new(Nanos::ZERO),
            &on_switch(),
            &mut |event| events.push(event),
        );
        assert!(listened.failure.is_none(), "{listened:?}");
        assert_eq!(events, [Event::AudioLost { millis: 0 }]);
    }

    #[test]
    fn a_failing_source_still_reports_how_listening_went_and_releases_the_device() {
        let mut source = scripted(vec![Read::Samples, Read::Samples]);
        source.fails_when_done = true;
        source.dropped = 1_600;

        let listened = listen(
            &mut source,
            &mut CountingRecognizer::default(),
            &ManualClock::new(Nanos::ZERO),
            &on_switch(),
            &mut |_| {},
        );

        assert!(
            matches!(&listened.failure, Some(SpeechError::Audio { message }) if message.contains("unplugged")),
            "{listened:?}"
        );
        assert_eq!(listened.audio, Duration::from_millis(20));
        assert_eq!(listened.dropped, Duration::from_millis(100));
        assert_eq!(source.activations, [true, false]);
    }

    /// Never has audio. Each read moves the clock on and leaves a wake-up
    /// behind, so the loop's wait returns at once and the test takes no
    /// real time.
    struct SilentSource<'a> {
        clock: &'a ManualClock,
        reads: u32,
    }

    impl AudioSource for SilentSource<'_> {
        fn sample_rate(&self) -> u32 {
            16_000
        }

        fn read(&mut self, _buffer: &mut Vec<f32>) -> Result<Read, SpeechError> {
            self.reads += 1;
            self.clock.advance(Duration::from_millis(300));
            thread::current().unpark();
            Ok(Read::Pending)
        }

        fn dropped(&self) -> u64 {
            0
        }

        fn set_active(&mut self, _active: bool) -> Result<(), SpeechError> {
            Ok(())
        }
    }

    #[test]
    fn a_microphone_that_stops_delivering_audio_ends_the_loop_with_a_reason() {
        let clock = ManualClock::new(Nanos::ZERO);
        let mut source = SilentSource {
            clock: &clock,
            reads: 0,
        };

        let listened = listen(
            &mut source,
            &mut CountingRecognizer::default(),
            &clock,
            &on_switch(),
            &mut |_| {},
        );

        let Some(failure) = &listened.failure else {
            panic!("the loop waited forever: {listened:?}");
        };
        assert!(
            matches!(failure, SpeechError::AudioStopped { millis: 1_200 }),
            "{failure:?}"
        );
        assert!(
            failure
                .to_string()
                .contains("System Settings > Sound > Input"),
            "{failure}"
        );
        assert_eq!(source.reads, 4, "it gave up after about a second");
    }

    #[test]
    fn a_stop_and_start_before_the_loop_looks_still_drops_the_utterance() {
        let switch = on_switch();
        let mut source = scripted(vec![
            Read::Samples,
            Read::Samples,
            Read::Pending,
            Read::Samples,
            Read::Samples,
            Read::Ended,
        ]);
        source.restart_at = Some((2, Control::new(switch.clone(), thread::current())));
        let mut recognizer = CountingRecognizer::default();
        let mut events = Vec::new();

        let listened = listen(
            &mut source,
            &mut recognizer,
            &ManualClock::new(Nanos::ZERO),
            &switch,
            &mut |event| events.push(event),
        );

        assert!(listened.failure.is_none(), "{listened:?}");
        assert_eq!(recognizer.resets, 1);
        assert_eq!(source.activations, [true, false, true, false]);
        assert_eq!(
            events,
            [Event::SpeechStarted, Event::SpeechStarted],
            "the first utterance was dropped, not finished with the second one's audio"
        );
    }

    #[test]
    fn switching_off_releases_the_device_and_drops_the_utterance() {
        let switch = on_switch();
        let (to_test, from_loop) = mpsc::channel();
        let loop_switch = switch.clone();
        let worker = thread::spawn(move || {
            let mut source = scripted(vec![Read::Samples, Read::Samples]);
            let mut recognizer = CountingRecognizer::default();
            let listened = listen(
                &mut source,
                &mut recognizer,
                &ManualClock::new(Nanos::ZERO),
                &loop_switch,
                &mut |event| to_test.send(event).unwrap(),
            );
            (listened, source.activations, recognizer.resets)
        });
        let control = Control::new(switch, worker.thread().clone());

        // Once speech is reported the loop has consumed its audio; it then
        // sleeps because the source is pending.
        assert_eq!(from_loop.recv().unwrap(), Event::SpeechStarted);

        control.stop();
        control.start();
        control.finish();
        let (listened, activations, resets) = worker.join().unwrap();

        assert!(listened.failure.is_none(), "{listened:?}");
        assert!(activations.starts_with(&[true]), "{activations:?}");
        assert_eq!(activations.last(), Some(&false), "{activations:?}");
        assert!(
            from_loop.try_recv().is_err(),
            "the dropped utterance is never reported"
        );
        assert!(resets <= 1);
    }

    #[test]
    fn a_loop_that_is_never_switched_on_never_opens_the_device() {
        let switch = Switch::new();
        let loop_switch = switch.clone();
        let worker = thread::spawn(move || {
            let mut source = scripted(Vec::new());
            let mut recognizer = CountingRecognizer::default();
            let listened = listen(
                &mut source,
                &mut recognizer,
                &ManualClock::new(Nanos::ZERO),
                &loop_switch,
                &mut |_| {},
            );
            assert!(listened.failure.is_none(), "{listened:?}");
            source.activations
        });
        Control::new(switch, worker.thread().clone()).finish();
        assert!(worker.join().unwrap().is_empty());
    }
}
