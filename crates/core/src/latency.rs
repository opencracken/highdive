//! Turns a session trace into the numbers that matter: where the time went.
//!
//! Latency is this project's product, so it is measured from the same trace
//! that records a session, not from separate instrumentation that could
//! drift from what really happened. For every utterance the trace yields
//! four stages:
//!
//! ```text
//! first voiced audio ──speaking──▶ last voiced audio ──endpoint wait──▶ deciding audio arrived
//!     ──transcription──▶ final text ──reaction──▶ first action dispatched
//! ```
//!
//! A request that needs the planner has one more stage inside the last one:
//! from asking the planner to the first action its answer leads to.
//!
//! The last three add up to what the user waits through after they stop
//! talking before anything is dispatched. All four add up to how long after
//! their first word that happens. The hands then take time of their own, so
//! the report also gives the moment the first action was done, from the
//! stamps the hands put on its outcome.
//!
//! Every trace entry carries a sequence number, and a gap in the numbers
//! means the trace writer fell behind and entries are missing.
//! [`missing`] counts them, because a time measured across a gap may be
//! measured to the wrong entry.

use alloc::{borrow::ToOwned, string::String, vec::Vec};
use core::time::Duration;

use highdive_proto::{Effect, Event, Record, TraceEntry};

/// How the session responded to an utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    /// A built-in command was dispatched without a planner.
    Reflex,
    /// The utterance was handed to the planner.
    Planned,
    /// Nothing was dispatched: silence, a refusal, or a request made while busy.
    None,
}

/// Where the time went for one utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UtteranceLatency {
    /// What was heard.
    pub text: String,
    /// How long it took to say.
    pub speaking: Duration,
    /// From the last voiced audio to the arrival of the audio that showed the
    /// utterance was over.
    pub endpoint_wait: Duration,
    /// From then to the final text.
    pub transcription: Duration,
    /// From the final text to the session's first response to it: an action
    /// for a built-in command, a request to the planner otherwise.
    pub reaction: Option<Duration>,
    /// From asking the planner to the first action it led to.
    pub planning: Option<Duration>,
    /// From the last voiced audio to the dispatch of the first action.
    pub speech_to_action: Option<Duration>,
    /// From the last voiced audio to the moment the hands had finished the
    /// first action: the wait the user feels.
    pub done: Option<Duration>,
    /// From the first voiced audio to the first action.
    pub first_word_to_action: Option<Duration>,
    /// What the session did about it.
    pub response: Response,
}

/// Extracts one row per utterance from a trace.
#[must_use]
pub fn utterances(entries: &[TraceEntry]) -> Vec<UtteranceLatency> {
    let mut rows = Vec::new();
    let mut remaining = entries;
    while let [entry, rest @ ..] = remaining {
        remaining = rest;
        let Record::Event(Event::Utterance { text, timing }) = &entry.record else {
            continue;
        };

        // What the session did about it is whatever it dispatched before the
        // next utterance: at most one request to the planner, then actions.
        let mut asked = None;
        let mut acted = None;
        let mut first = None;
        let mut searched = rest;
        while let [later, after @ ..] = searched {
            searched = after;
            match &later.record {
                Record::Event(Event::Utterance { .. }) => break,
                Record::Effect(Effect::RequestPlan { .. }) => {
                    asked.get_or_insert(later.at);
                }
                Record::Effect(Effect::Execute { id, .. }) => {
                    acted = Some(later.at);
                    first = Some(*id);
                    break;
                }
                Record::Event(_) | Record::Effect(_) => {}
            }
        }
        // The action may finish after the next utterance has begun, so its
        // outcome is looked for in the rest of the trace.
        let finished = first.and_then(|first| {
            searched.iter().find_map(|later| match &later.record {
                Record::Event(Event::ActionFinished { id, ended, .. }) if *id == first => {
                    Some(*ended)
                }
                Record::Event(_) | Record::Effect(_) => None,
            })
        });

        rows.push(UtteranceLatency {
            text: text.to_owned(),
            speaking: timing.speech_ended.since(timing.speech_started),
            endpoint_wait: timing.endpointed.since(timing.speech_ended),
            transcription: timing.transcribed.since(timing.endpointed),
            reaction: asked.or(acted).map(|at| at.since(timing.transcribed)),
            planning: asked.zip(acted).map(|(asked, acted)| acted.since(asked)),
            speech_to_action: acted.map(|at| at.since(timing.speech_ended)),
            done: finished.map(|at| at.since(timing.speech_ended)),
            first_word_to_action: acted.map(|at| at.since(timing.speech_started)),
            response: match (asked, acted) {
                (Some(_), _) => Response::Planned,
                (None, Some(_)) => Response::Reflex,
                (None, None) => Response::None,
            },
        });
    }
    rows
}

/// How many entries are missing from a trace: those whose sequence numbers
/// are skipped, before the first entry read or between two of them.
///
/// Entries dropped after the last one written leave no gap and are not
/// counted; the tracer reports those when the session ends.
#[must_use]
pub fn missing(entries: &[TraceEntry]) -> u64 {
    let mut expected = 0_u64;
    let mut missing = 0_u64;
    for entry in entries {
        missing = missing.saturating_add(entry.seq.saturating_sub(expected));
        expected = expected.max(entry.seq.saturating_add(1));
    }
    missing
}

/// The median of a set of durations, or `None` if it is empty.
///
/// With an even number of values it is the upper of the two middle ones, so
/// that a latency claim made from it is never the more flattering choice.
#[must_use]
pub fn median(durations: &[Duration]) -> Option<Duration> {
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    sorted.get(sorted.len() / 2).copied()
}

/// The nearest-rank percentile of a set of durations, or `None` if it is empty.
///
/// `percent` above 100 is treated as 100.
#[must_use]
pub fn percentile(durations: &[Duration], percent: u8) -> Option<Duration> {
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    let count = sorted.len();
    let percent = usize::from(percent.min(100));
    // Nearest rank: the smallest value with at least `percent` of the data at or below it.
    let rank = (count.saturating_mul(percent)).div_ceil(100).max(1);
    sorted.get(rank.saturating_sub(1)).copied()
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use highdive_proto::{
        Action, ActionId, Epoch, Key, KeyChord, Nanos, Outcome, PlanId, UtteranceTiming,
    };

    use super::*;

    const fn at(millis: u64) -> Nanos {
        Nanos::from_millis(millis)
    }

    fn heard(
        received: u64,
        text: &str,
        ended: u64,
        endpointed: u64,
        transcribed: u64,
    ) -> TraceEntry {
        TraceEntry {
            seq: 0,
            at: at(received),
            record: Record::Event(Event::Utterance {
                text: text.to_owned(),
                timing: UtteranceTiming {
                    speech_started: at(ended.saturating_sub(800)),
                    speech_ended: at(ended),
                    endpointed: at(endpointed),
                    transcribed: at(transcribed),
                },
            }),
        }
    }

    fn executed(when: u64) -> TraceEntry {
        executed_as(0, when)
    }

    fn executed_as(id: u64, when: u64) -> TraceEntry {
        TraceEntry {
            seq: 0,
            at: at(when),
            record: Record::Effect(Effect::Execute {
                id: ActionId(id),
                epoch: Epoch(0),
                action: Action::Key {
                    chord: KeyChord::bare(Key::Return),
                },
            }),
        }
    }

    fn finished(id: u64, began: u64, ended: u64, recorded: u64) -> TraceEntry {
        TraceEntry {
            seq: 0,
            at: at(recorded),
            record: Record::Event(Event::ActionFinished {
                id: ActionId(id),
                outcome: Outcome::Done,
                began: at(began),
                ended: at(ended),
            }),
        }
    }

    fn numbered(seq: u64) -> TraceEntry {
        TraceEntry {
            seq,
            at: at(seq),
            record: Record::Event(Event::SpeechStarted),
        }
    }

    fn planned(when: u64) -> TraceEntry {
        TraceEntry {
            seq: 0,
            at: at(when),
            record: Record::Effect(Effect::RequestPlan {
                plan: PlanId(0),
                utterance: "x".to_owned(),
                step: 0,
            }),
        }
    }

    #[test]
    fn splits_an_utterance_into_its_stages() {
        let trace = vec![
            heard(1_385, "scroll down", 1_000, 1_300, 1_380),
            executed(1_386),
            finished(0, 1_388, 1_401, 1_402),
        ];
        let rows = utterances(&trace);
        assert_eq!(
            rows,
            [UtteranceLatency {
                text: "scroll down".to_owned(),
                speaking: Duration::from_millis(800),
                endpoint_wait: Duration::from_millis(300),
                transcription: Duration::from_millis(80),
                reaction: Some(Duration::from_millis(6)),
                planning: None,
                speech_to_action: Some(Duration::from_millis(386)),
                done: Some(Duration::from_millis(401)),
                first_word_to_action: Some(Duration::from_millis(1_186)),
                response: Response::Reflex,
            }]
        );
    }

    #[test]
    fn an_answer_belongs_to_the_utterance_before_it() {
        let trace = vec![
            heard(100, "mumble", 50, 80, 95),
            heard(500, "book a flight", 400, 450, 490),
            planned(501),
            heard(900, "copy", 800, 850, 890),
            executed(902),
        ];
        let responses: Vec<_> = utterances(&trace).iter().map(|row| row.response).collect();
        assert_eq!(
            responses,
            [Response::None, Response::Planned, Response::Reflex]
        );
        assert_eq!(
            utterances(&trace)
                .first()
                .and_then(|row| row.speech_to_action),
            None
        );
    }

    #[test]
    fn a_planned_request_is_timed_to_the_first_action_it_leads_to() {
        let trace = vec![
            heard(2_000, "archive it", 1_500, 1_820, 1_990),
            planned(2_001),
            executed(2_240),
        ];
        let rows = utterances(&trace);
        let row = rows.first().unwrap();
        assert_eq!(row.response, Response::Planned);
        assert_eq!(row.reaction, Some(Duration::from_millis(11)));
        assert_eq!(row.planning, Some(Duration::from_millis(239)));
        assert_eq!(row.speech_to_action, Some(Duration::from_millis(740)));
    }

    #[test]
    fn an_utterance_is_done_when_its_first_action_finishes_even_after_the_next_began() {
        let trace = vec![
            heard(1_000, "copy", 600, 920, 990),
            executed_as(4, 1_001),
            heard(1_100, "paste", 1_000, 1_050, 1_090),
            executed_as(5, 1_101),
            finished(5, 1_102, 1_130, 1_131),
            finished(4, 1_002, 1_250, 1_251),
        ];
        let done: Vec<_> = utterances(&trace).iter().map(|row| row.done).collect();
        assert_eq!(
            done,
            [
                Some(Duration::from_millis(650)),
                Some(Duration::from_millis(130)),
            ],
            "each utterance is paired with its own action's outcome, by its stamp"
        );
    }

    #[test]
    fn an_action_whose_outcome_is_not_in_the_trace_is_not_done() {
        let trace = vec![heard(1_000, "copy", 600, 920, 990), executed(1_001)];
        let rows = utterances(&trace);
        assert_eq!(rows.first().and_then(|row| row.done), None);
        assert_eq!(
            rows.first().and_then(|row| row.speech_to_action),
            Some(Duration::from_millis(401))
        );
    }

    #[test]
    fn missing_entries_are_counted_from_the_gaps_in_their_numbers() {
        let whole: Vec<_> = (0..4).map(numbered).collect();
        assert_eq!(missing(&whole), 0);
        let gaps = [numbered(2), numbered(3), numbered(7), numbered(8)];
        assert_eq!(missing(&gaps), 5, "two before the first and three inside");
        assert_eq!(missing(&[]), 0);
    }

    #[test]
    fn the_median_of_an_even_number_of_values_is_the_upper_middle_one() {
        let even: Vec<Duration> = [40, 10, 30, 20].map(Duration::from_millis).to_vec();
        assert_eq!(median(&even), Some(Duration::from_millis(30)));
        let odd: Vec<Duration> = [50, 10, 40, 20, 30].map(Duration::from_millis).to_vec();
        assert_eq!(median(&odd), Some(Duration::from_millis(30)));
        assert_eq!(median(&[]), None);
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let values: Vec<Duration> = [50, 10, 40, 20, 30].map(Duration::from_millis).to_vec();
        assert_eq!(percentile(&values, 50), Some(Duration::from_millis(30)));
        assert_eq!(percentile(&values, 95), Some(Duration::from_millis(50)));
        assert_eq!(percentile(&values, 100), Some(Duration::from_millis(50)));
        assert_eq!(percentile(&values, 0), Some(Duration::from_millis(10)));
        assert_eq!(percentile(&values, 200), Some(Duration::from_millis(50)));
        assert_eq!(percentile(&[], 50), None);
    }
}
