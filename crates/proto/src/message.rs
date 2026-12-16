//! Events flow into the session state machine; effects flow out of it.
//!
//! Nothing else crosses that boundary, and every value here serializes, so a
//! log of these messages is a complete recording of a session.

use alloc::{string::String, vec::Vec};

use serde::{Deserialize, Serialize};

use crate::{Action, Nanos};

/// Identifies one dispatched action within a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionId(pub u64);

/// Identifies one request to the planner within a session.
///
/// A response that arrives after its request was abandoned carries an
/// identifier nobody is waiting for, and is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlanId(pub u64);

/// Generation of the kill switch.
///
/// The switch advances whenever the user takes over or asks for a stop. An
/// action is stamped with the epoch it was dispatched under and is dropped,
/// unexecuted, if the switch has advanced since.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Epoch(pub u64);

/// What the session is doing, for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Nothing in progress and not listening.
    Idle,
    /// Waiting for speech.
    Listening,
    /// Waiting for the planner.
    Thinking,
    /// Carrying out actions.
    Acting,
    /// Waiting for the user to approve a consequential action.
    Confirming,
}

/// Why the kill switch advanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptCause {
    /// The user moved the pointer or touched the keyboard: drop the task.
    UserInput,
    /// The session itself asked for a halt, for example on a spoken "stop".
    HaltRequested,
    /// The user pressed Escape twice: drop the task and stop listening.
    EmergencyStop,
}

/// How an action ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Outcome {
    /// It was carried out.
    Done,
    /// It was dropped because the kill switch had advanced.
    Cancelled,
    /// It could not be carried out.
    Failed {
        /// What went wrong, in a form worth showing to the planner.
        message: String,
    },
}

/// Why an action is consequential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// The key chord sends, deletes, quits, locks or logs out.
    ConsequentialChord,
    /// The element's label names a consequential operation. Carries the matched word.
    ConsequentialLabel(String),
    /// The action would submit text: the text contains a line break, or
    /// the planner pressed Return after typing.
    SubmitsText,
    /// The text would run a command with elevated privileges.
    ElevatedCommand,
    /// The text matches a destructive shell command.
    DestructiveCommand,
}

/// When each stage of hearing one utterance happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtteranceTiming {
    /// First voiced audio.
    pub speech_started: Nanos,
    /// Last voiced audio.
    pub speech_ended: Nanos,
    /// The moment the endpointer decided the utterance was over.
    pub endpointed: Nanos,
    /// The moment the final text was available.
    pub transcribed: Nanos,
}

/// Something that happened. The only input the session state machine takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// The user asked Highdive to listen (talk key down, or session start).
    ListenRequested,
    /// The user stopped asking (talk key up).
    ListenReleased,
    /// Speech began.
    SpeechStarted,
    /// The words heard so far in an utterance that is still in progress.
    Hypothesis {
        /// Text so far. May still change.
        text: String,
        /// Whether the speaker has paused, which makes this the whole
        /// utterance unless they go on.
        paused: bool,
    },
    /// A complete utterance.
    Utterance {
        /// The final text.
        text: String,
        /// When each stage happened.
        timing: UtteranceTiming,
    },
    /// The planner produced more output.
    PlanChunk {
        /// Which request this answers.
        plan: PlanId,
        /// Raw text, split wherever the transport split it.
        text: String,
    },
    /// The planner's output ended normally.
    PlanFinished {
        /// Which request this answers.
        plan: PlanId,
    },
    /// The planner could not be reached or gave up.
    PlanFailed {
        /// Which request this answers.
        plan: PlanId,
        /// What went wrong.
        message: String,
    },
    /// An action ended.
    ActionFinished {
        /// Which action.
        id: ActionId,
        /// How it ended.
        outcome: Outcome,
        /// When the hands began carrying it out, by the session clock.
        began: Nanos,
        /// When the hands had finished with it, by the session clock. The
        /// event reaches the session later, so this, not the time it was
        /// recorded, is when the action was done.
        ended: Nanos,
    },
    /// The user answered a confirmation request.
    ConfirmationAnswered {
        /// Which action.
        id: ActionId,
        /// Whether to go ahead.
        approved: bool,
    },
    /// The kill switch advanced.
    Interrupted {
        /// The switch's new generation.
        epoch: Epoch,
        /// Why.
        cause: InterruptCause,
    },
    /// The screen was read. Sent before whoever asked is given the reading,
    /// so the session knows these names before any plan made from it arrives.
    ScreenRead {
        /// The labels of the controls in the reading: `labels[i]` belongs to
        /// control number `i + 1`, and is empty when the control has none.
        labels: Vec<String>,
    },
    /// Audio was lost: what was captured after this does not continue what
    /// came before, because recognition fell behind and the microphone's
    /// buffer overflowed, or because the input device went away and was
    /// opened again. Anything said across the break was not heard.
    AudioLost {
        /// How much audio was lost, in milliseconds; zero when it is not known.
        millis: u64,
    },
}

/// Something the user should be told.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "notice", rename_all = "snake_case")]
pub enum Notice {
    /// Text the planner wants shown.
    Say {
        /// The text.
        text: String,
    },
    /// A question the planner needs answered before it can continue.
    Ask {
        /// The question.
        question: String,
    },
    /// The task is finished.
    Finished {
        /// Optional account of what was done.
        summary: Option<String>,
    },
    /// A request arrived while another was in progress and was not acted on.
    Busy,
    /// An action was refused outright.
    Denied {
        /// The refused action.
        action: Action,
        /// Why.
        risk: Risk,
    },
    /// The user declined a confirmation request.
    Declined,
    /// An action failed and the rest of the sequence was dropped.
    ActionFailed {
        /// What went wrong.
        message: String,
    },
    /// A line of planner output was not a valid command.
    InvalidCommand {
        /// What was wrong with it.
        message: String,
    },
    /// The planner failed.
    PlanFailed {
        /// What went wrong.
        message: String,
    },
    /// A task looked at the screen again as often as it is allowed to
    /// without finishing, and was stopped.
    OutOfSteps {
        /// How many looks a task gets.
        limit: u32,
    },
    /// An utterance stopped short of saying what to do, for example the
    /// start of a command or a sentence ending on "the". Nothing was done.
    Incomplete {
        /// What was heard.
        heard: String,
    },
    /// An utterance had no words worth acting on, only single letters,
    /// hesitations or articles. Nothing was done.
    Unclear {
        /// What was heard.
        heard: String,
    },
    /// Audio was lost, so anything said while it was missing was not
    /// heard and needs saying again. Nothing else changed.
    AudioLost {
        /// How much audio was lost, in milliseconds; zero when it is not known.
        millis: u64,
    },
}

/// Something the session wants done. The only output of the state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Effect {
    /// The displayed state changed.
    StateChanged {
        /// The new state.
        state: SessionState,
    },
    /// Open the microphone.
    StartListening,
    /// Close the microphone.
    StopListening,
    /// Carry out an action.
    Execute {
        /// Identifies the action in the matching [`Event::ActionFinished`].
        id: ActionId,
        /// The kill-switch generation this action is valid under.
        epoch: Epoch,
        /// What to do.
        action: Action,
    },
    /// Ask the user to approve an action before it runs.
    RequestConfirmation {
        /// Identifies the action in the matching [`Event::ConfirmationAnswered`].
        id: ActionId,
        /// What would be done.
        action: Action,
        /// Why it needs approval.
        risk: Risk,
    },
    /// Someone has begun saying something that is not a built-in command:
    /// get ready for a request, for example by reading the screen.
    Prepare,
    /// The speaker has paused, and this is their request unless they go on.
    /// A planner may start work on it; nothing it says is acted on until a
    /// [`Effect::RequestPlan`] for the same words follows.
    Anticipate {
        /// What the user has said so far.
        utterance: String,
    },
    /// Ask the planner what to do next about a request.
    RequestPlan {
        /// Identifies the answer in the matching plan events.
        plan: PlanId,
        /// What the user said.
        utterance: String,
        /// How many times this task has already looked at the screen again.
        /// Zero for a new request.
        step: u32,
    },
    /// Abandon the planner request in progress.
    CancelPlan,
    /// Advance the kill switch: drop everything in flight.
    Halt,
    /// Tell the user something.
    Notify {
        /// What to tell them.
        #[serde(flatten)]
        notice: Notice,
    },
}

/// What a trace line records.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum Record {
    /// An event entered the session.
    Event(Event),
    /// An effect left the session.
    Effect(Effect),
}

/// One line of a session trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceEntry {
    /// Position among everything recorded in the session, from zero, counted
    /// when the entry was recorded and not when it was written. An entry the
    /// writer had no room for still takes its number, so a gap in the
    /// numbers proves that entries are missing there.
    pub seq: u64,
    /// When it happened.
    pub at: Nanos,
    /// What happened.
    #[serde(flatten)]
    pub record: Record,
}

#[cfg(test)]
mod tests {
    use alloc::borrow::ToOwned;

    use super::*;
    use crate::{Key, KeyChord, Modifiers};

    fn round_trip(entry: &TraceEntry) -> String {
        let json = serde_json::to_string(entry).unwrap();
        let back: TraceEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, entry, "{json}");
        json
    }

    #[test]
    fn an_event_line_reads_naturally() {
        let entry = TraceEntry {
            seq: 4,
            at: Nanos(1_500),
            record: Record::Event(Event::Interrupted {
                epoch: Epoch(3),
                cause: InterruptCause::UserInput,
            }),
        };
        assert_eq!(
            round_trip(&entry),
            r#"{"seq":4,"at":1500,"kind":"event","body":{"type":"interrupted","epoch":3,"cause":"user_input"}}"#
        );
    }

    #[test]
    fn an_effect_line_carries_the_action() {
        let chord = KeyChord::new(Modifiers::COMMAND, Key::Char('t'));
        let entry = TraceEntry {
            seq: 0,
            at: Nanos(9),
            record: Record::Effect(Effect::Execute {
                id: ActionId(7),
                epoch: Epoch(2),
                action: Action::Key { chord },
            }),
        };
        assert_eq!(
            round_trip(&entry),
            r#"{"seq":0,"at":9,"kind":"effect","body":{"type":"execute","id":7,"epoch":2,"action":{"verb":"key","chord":"cmd+t"}}}"#
        );
    }

    #[test]
    fn every_notice_round_trips() {
        let notices = [
            Notice::Say {
                text: "hi".to_owned(),
            },
            Notice::Ask {
                question: "which one?".to_owned(),
            },
            Notice::Finished { summary: None },
            Notice::Busy,
            Notice::Denied {
                action: Action::Type {
                    text: "rm -rf /".to_owned(),
                },
                risk: Risk::DestructiveCommand,
            },
            Notice::Declined,
            Notice::ActionFailed {
                message: "no such element".to_owned(),
            },
            Notice::InvalidCommand {
                message: "unknown verb".to_owned(),
            },
            Notice::PlanFailed {
                message: "timeout".to_owned(),
            },
            Notice::OutOfSteps { limit: 12 },
            Notice::Incomplete {
                heard: "press command".to_owned(),
            },
            Notice::Unclear {
                heard: "s".to_owned(),
            },
            Notice::AudioLost { millis: 0 },
            Notice::AudioLost { millis: 2_340 },
        ];
        for notice in notices {
            round_trip(&TraceEntry {
                seq: 0,
                at: Nanos::ZERO,
                record: Record::Effect(Effect::Notify { notice }),
            });
        }
    }

    #[test]
    fn a_reading_of_the_screen_records_the_names_of_its_controls() {
        let entry = TraceEntry {
            seq: 1,
            at: Nanos(2),
            record: Record::Event(Event::ScreenRead {
                labels: alloc::vec!["Send".to_owned(), String::new()],
            }),
        };
        assert_eq!(
            round_trip(&entry),
            r#"{"seq":1,"at":2,"kind":"event","body":{"type":"screen_read","labels":["Send",""]}}"#
        );
    }

    #[test]
    fn a_loss_of_audio_records_how_much_was_lost() {
        let entry = TraceEntry {
            seq: 2,
            at: Nanos(3),
            record: Record::Event(Event::AudioLost { millis: 480 }),
        };
        assert_eq!(
            round_trip(&entry),
            r#"{"seq":2,"at":3,"kind":"event","body":{"type":"audio_lost","millis":480}}"#
        );
    }

    #[test]
    fn outcomes_and_utterances_round_trip() {
        let timing = UtteranceTiming {
            speech_started: Nanos(1),
            speech_ended: Nanos(2),
            endpointed: Nanos(3),
            transcribed: Nanos(4),
        };
        round_trip(&TraceEntry {
            seq: 3,
            at: Nanos(4),
            record: Record::Event(Event::Utterance {
                text: "scroll down".to_owned(),
                timing,
            }),
        });
        for outcome in [
            Outcome::Done,
            Outcome::Cancelled,
            Outcome::Failed {
                message: "stale".to_owned(),
            },
        ] {
            round_trip(&TraceEntry {
                seq: 4,
                at: Nanos(5),
                record: Record::Event(Event::ActionFinished {
                    id: ActionId(1),
                    outcome,
                    began: Nanos(4),
                    ended: Nanos(5),
                }),
            });
        }
    }
}
