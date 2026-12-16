//! Stamps what the recognizer noticed with the clock and turns it into events.
//!
//! This is the one place that decides when each stage of an utterance
//! happened, so the latency report measures the same thing whatever engine
//! is behind it. Two instants come with every report: when the audio behind
//! it arrived, and when the recognizer had finished thinking about it.
//!
//! * speech started as long before its audio arrived as the engine says;
//! * speech ended the reported silence before the audio that settled it arrived;
//! * the utterance was endpointed when that audio arrived;
//! * it was transcribed when the text was handed over.
//!
//! The gap between the second and the third is the silence the engine waited
//! through to be sure, usually the largest single cost in the pipeline. The
//! gap between the third and the fourth is what the engine still had to work
//! out once the deciding audio was in.

use highdive_proto::{Event, Nanos, UtteranceTiming};

use crate::engine::Heard;

/// Follows one utterance at a time.
#[derive(Debug, Default)]
pub struct Tracker {
    started: Option<Nanos>,
    ended: Option<Nanos>,
    endpointed: Option<Nanos>,
}

impl Tracker {
    /// A tracker with no utterance in progress.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            started: None,
            ended: None,
            endpointed: None,
        }
    }

    /// Whether an utterance has started and not yet finished.
    #[must_use]
    pub const fn in_progress(&self) -> bool {
        self.started.is_some()
    }

    /// Records something the recognizer reported and appends the resulting
    /// events to `out`. `arrived` is when the audio behind the report reached
    /// the recognizer and `now` is when the report came out of it.
    pub fn observe(&mut self, arrived: Nanos, now: Nanos, heard: Heard, out: &mut Vec<Event>) {
        match heard {
            Heard::Started { ago } => self.start(arrived.before(ago), out),
            Heard::Partial(text) => self.hypothesis(arrived, text, false, out),
            Heard::Paused(text) => self.hypothesis(arrived, text, true, out),
            Heard::Ended { silence } => {
                self.start(arrived.before(silence), out);
                self.ended = Some(arrived.before(silence));
                self.endpointed = Some(arrived);
            }
            Heard::Final(text) => {
                let endpointed = self.endpointed.unwrap_or(arrived);
                let speech_ended = self.ended.unwrap_or(endpointed);
                let timing = UtteranceTiming {
                    speech_started: self.started.unwrap_or(speech_ended),
                    speech_ended,
                    endpointed,
                    transcribed: now,
                };
                self.reset();
                if !text.trim().is_empty() {
                    out.push(Event::Utterance { text, timing });
                }
            }
            Heard::Dismissed => self.reset(),
        }
    }

    fn hypothesis(&mut self, arrived: Nanos, text: String, paused: bool, out: &mut Vec<Event>) {
        if !text.trim().is_empty() {
            self.start(arrived, out);
            out.push(Event::Hypothesis { text, paused });
        }
    }

    /// Forgets the utterance in progress.
    pub const fn reset(&mut self) {
        self.started = None;
        self.ended = None;
        self.endpointed = None;
    }

    fn start(&mut self, at: Nanos, out: &mut Vec<Event>) {
        if self.started.is_none() {
            self.started = Some(at);
            out.push(Event::SpeechStarted);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const fn at(millis: u64) -> Nanos {
        Nanos::from_millis(millis)
    }

    fn observe(tracker: &mut Tracker, steps: Vec<(u64, Heard)>) -> Vec<Event> {
        let mut events = Vec::new();
        for (millis, heard) in steps {
            tracker.observe(at(millis), at(millis), heard, &mut events);
        }
        events
    }

    #[test]
    fn a_segmented_utterance_is_timed_through_all_four_stages() {
        let events = observe(
            &mut Tracker::new(),
            vec![
                (
                    200,
                    Heard::Started {
                        ago: Duration::ZERO,
                    },
                ),
                (
                    1_300,
                    Heard::Ended {
                        silence: Duration::from_millis(300),
                    },
                ),
                (1_340, Heard::Final("Scroll down".to_owned())),
            ],
        );
        let expected = Event::Utterance {
            text: "Scroll down".to_owned(),
            timing: UtteranceTiming {
                speech_started: at(200),
                speech_ended: at(1_000),
                endpointed: at(1_300),
                transcribed: at(1_340),
            },
        };
        assert_eq!(events, [Event::SpeechStarted, expected]);
    }

    #[test]
    fn each_stage_is_placed_by_when_its_audio_arrived_not_when_it_was_worked_out() {
        let mut tracker = Tracker::new();
        let mut events = Vec::new();
        let ms = Duration::from_millis;
        let steps = [
            (100, 100, Heard::Started { ago: ms(60) }),
            (400, 420, Heard::Partial("scroll".to_owned())),
            (900, 915, Heard::Paused("scroll down".to_owned())),
            (1_060, 1_060, Heard::Ended { silence: ms(320) }),
            (1_060, 1_080, Heard::Final("scroll down".to_owned())),
        ];
        for (arrived, now, heard) in steps {
            tracker.observe(at(arrived), at(now), heard, &mut events);
        }
        let timing = UtteranceTiming {
            speech_started: at(40),
            speech_ended: at(740),
            endpointed: at(1_060),
            transcribed: at(1_080),
        };
        assert_eq!(
            events,
            [
                Event::SpeechStarted,
                Event::Hypothesis {
                    text: "scroll".to_owned(),
                    paused: false
                },
                Event::Hypothesis {
                    text: "scroll down".to_owned(),
                    paused: true
                },
                Event::Utterance {
                    text: "scroll down".to_owned(),
                    timing
                },
            ]
        );
    }

    #[test]
    fn each_utterance_starts_afresh() {
        let mut tracker = Tracker::new();
        observe(
            &mut tracker,
            vec![
                (
                    10,
                    Heard::Started {
                        ago: Duration::ZERO,
                    },
                ),
                (500, Heard::Final("copy".to_owned())),
            ],
        );
        assert!(!tracker.in_progress());

        let events = observe(
            &mut tracker,
            vec![
                (
                    2_000,
                    Heard::Started {
                        ago: Duration::ZERO,
                    },
                ),
                (2_600, Heard::Final("paste".to_owned())),
            ],
        );
        let Some(Event::Utterance { timing, .. }) = events.last() else {
            panic!("expected an utterance, got {events:?}");
        };
        assert_eq!(timing.speech_started, at(2_000));
    }

    #[test]
    fn a_false_start_is_dismissed_without_an_utterance() {
        let mut tracker = Tracker::new();
        let events = observe(
            &mut tracker,
            vec![
                (
                    10,
                    Heard::Started {
                        ago: Duration::ZERO,
                    },
                ),
                (90, Heard::Dismissed),
            ],
        );
        assert_eq!(events, [Event::SpeechStarted]);
        assert!(!tracker.in_progress());
    }

    #[test]
    fn empty_text_produces_no_utterance() {
        let mut tracker = Tracker::new();
        let events = observe(
            &mut tracker,
            vec![
                (10, Heard::Partial("   ".to_owned())),
                (900, Heard::Final(String::new())),
            ],
        );
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn an_end_reported_before_any_start_still_yields_a_consistent_timing() {
        let events = observe(
            &mut Tracker::new(),
            vec![
                (
                    1_000,
                    Heard::Ended {
                        silence: Duration::from_millis(250),
                    },
                ),
                (1_030, Heard::Final("undo".to_owned())),
            ],
        );
        let Some(Event::Utterance { timing, .. }) = events.last() else {
            panic!("expected an utterance, got {events:?}");
        };
        assert!(timing.speech_started <= timing.speech_ended);
        assert!(timing.speech_ended <= timing.endpointed);
        assert!(timing.endpointed <= timing.transcribed);
    }
}
