//! The session state machine.
//!
//! One [`Session`] turns [`Event`]s into [`Effect`]s and does nothing else.
//! It never blocks, never reads a clock and never touches the machine: the
//! runtime feeds it what happened and carries out what it asks for. Two
//! consequences follow. A log of the events is enough to reproduce a session
//! exactly, and every rule about ordering and interruption can be tested here
//! without a microphone, a model or a screen.
//!
//! The rules it enforces:
//!
//! * One action is in flight at a time. The next one is dispatched only when
//!   the previous one has reported back.
//! * Planner output is acted on line by line as it streams, not when the
//!   response ends. Once an answer has produced an action, a line that is
//!   not a command ends it, and the planner looks at the screen again.
//! * Only the answer to the request in progress is acted on. An answer to a
//!   request that was abandoned is ignored, however late it arrives.
//! * Every action passes the safety rules immediately before dispatch, judged
//!   with the name of the control it targets when the newest reading of the
//!   screen has one. Return pressed by the planner after it typed text is
//!   held for approval, because it usually sends what was typed.
//! * Words that are still being spoken never dispatch an action, ask for a
//!   plan or ask for approval. They can only get the planner ready, or stop
//!   what is running.
//! * An utterance that stops short of a request, or has no words worth
//!   acting on, is reported and never sent to the planner.
//! * An interruption drops everything queued. Anything already dispatched
//!   carries the epoch it was dispatched under, so the executor refuses it
//!   once the kill switch has advanced.
//! * A task that keeps looking at the screen without finishing is stopped.

use alloc::{
    borrow::ToOwned,
    collections::VecDeque,
    string::{String, ToString},
    vec::Vec,
};

use highdive_proto::{
    Action, ActionId, Effect, ElementIndex, Epoch, Event, InterruptCause, Key, Notice, Outcome,
    PlanId, Risk, SessionState, Target,
};

use crate::{
    command::{LineStream, ParseError},
    endpoint::{self, Completeness},
    reflex::{self, Reflex},
    safety::{self, Verdict},
    text::words,
};

/// How many times one task may look at the screen again.
///
/// Each look is another request to the planner. A task that needs more than
/// this is going in circles, and stopping it costs less than letting it run.
pub const MOST_LOOKS: u32 = 12;

/// How listening is controlled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenMode {
    /// Listen only while the talk key is held.
    PushToTalk,
    /// Keep listening between requests.
    Continuous,
}

/// A request that the planner is working through.
#[derive(Debug)]
struct Task {
    /// What the user asked for.
    utterance: String,
    /// How many times it has looked at the screen again.
    looks: u32,
    /// Whether it has typed or set text, after which Return may send it.
    typed: bool,
}

/// Whether the planner was given the words being spoken to start on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anticipation {
    /// Not yet.
    None,
    /// Yes, and that start is still under way: neither asked for nor
    /// cancelled.
    Underway,
    /// Yes, and it has since been cancelled.
    Spent,
}

/// What the session has done for the utterance that is being spoken.
#[derive(Debug, Clone, Copy)]
struct Hearing {
    /// The planner was told to get ready.
    prepared: bool,
    anticipation: Anticipation,
    /// The words so far stopped a running task.
    stopped: bool,
}

impl Hearing {
    const NOTHING: Self = Self {
        prepared: false,
        anticipation: Anticipation::None,
        stopped: false,
    };
}

/// What has come of the planner answer that is streaming in.
#[derive(Debug, Clone, Copy)]
struct Answer {
    /// It has produced at least one action.
    acted: bool,
    /// A line that was not a command ended it; the rest is ignored.
    broken: bool,
}

impl Answer {
    const FRESH: Self = Self {
        acted: false,
        broken: false,
    };
}

/// One user's session: at most one task at a time.
#[derive(Debug)]
pub struct Session {
    mode: ListenMode,
    /// The kill-switch generation this session last heard about.
    epoch: Epoch,
    listening: bool,
    /// The planned task in progress.
    task: Option<Task>,
    /// The planner request whose answer is streaming in.
    streaming: Option<PlanId>,
    lines: LineStream,
    answer: Answer,
    queue: VecDeque<Action>,
    in_flight: Option<ActionId>,
    awaiting_approval: Option<(ActionId, Action)>,
    next_action: u64,
    next_plan: u64,
    hearing: Hearing,
    /// The labels of the controls in the newest reading of the screen.
    labels: Vec<String>,
    shown: SessionState,
}

impl Session {
    /// A session that is idle and not listening.
    ///
    /// `epoch` is the kill switch's current generation.
    #[must_use]
    pub const fn new(mode: ListenMode, epoch: Epoch) -> Self {
        Self {
            mode,
            epoch,
            listening: false,
            task: None,
            streaming: None,
            lines: LineStream::new(),
            answer: Answer::FRESH,
            queue: VecDeque::new(),
            in_flight: None,
            awaiting_approval: None,
            next_action: 0,
            next_plan: 0,
            hearing: Hearing::NOTHING,
            labels: Vec::new(),
            shown: SessionState::Idle,
        }
    }

    /// What the session is doing, for display.
    #[must_use]
    pub const fn state(&self) -> SessionState {
        self.shown
    }

    /// Advances the session by one event, appending what should happen to `out`.
    pub fn handle(&mut self, event: Event, out: &mut Vec<Effect>) {
        match event {
            Event::ListenRequested => self.set_listening(true, out),
            Event::ListenReleased => {
                if self.mode == ListenMode::PushToTalk {
                    self.set_listening(false, out);
                }
            }
            // A sound is not yet a request: the first words decide whether
            // there is anything to get ready for.
            Event::SpeechStarted => {}
            Event::Hypothesis { text, paused } => self.on_hypothesis(&text, paused, out),
            Event::Utterance { text, .. } => self.on_utterance(&text, out),
            Event::PlanChunk { plan, text } => self.on_plan_chunk(plan, &text, out),
            Event::PlanFinished { plan } => self.on_plan_finished(plan, out),
            Event::PlanFailed { plan, message } => {
                if self.streaming == Some(plan) {
                    self.streaming = None;
                    self.lines = LineStream::new();
                    notify(out, Notice::PlanFailed { message });
                }
            }
            Event::ActionFinished { id, outcome, .. } => self.on_action_finished(id, outcome, out),
            Event::ConfirmationAnswered { id, approved } => self.on_confirmation(id, approved, out),
            Event::Interrupted { epoch, cause } => self.on_interrupted(epoch, cause, out),
            Event::ScreenRead { labels } => self.labels = labels,
            // The utterance in progress went with the lost audio, and the
            // ears have already forgotten it. The user has to be told,
            // because what they said will never arrive.
            Event::AudioLost { millis } => notify(out, Notice::AudioLost { millis }),
        }
        if !self.is_busy() {
            self.task = None;
        }
        self.publish_state(out);
    }

    /// Words heard while the speaker is still talking.
    ///
    /// While something runs, they can stop it at once: waiting for the end
    /// of "stop, stop" would let the task do more damage. Otherwise they can
    /// get the planner ready for what is coming, but never act: the speaker
    /// may yet say something else.
    fn on_hypothesis(&mut self, text: &str, paused: bool, out: &mut Vec<Effect>) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if self.is_busy() {
            if reflex::asks_to_stop(text) {
                self.hearing.stopped = true;
                self.halt(out);
            }
            return;
        }
        if self.hearing.stopped && reflex::asks_to_stop(text) {
            // The rest of the words that already stopped the task.
            return;
        }
        // One word says too little to be worth reading the screen for, and
        // the start of a built-in command will need no planner.
        if !self.hearing.prepared
            && words(text).len() >= 2
            && reflex::recognize(text).is_none()
            && !reflex::begins_command(text)
        {
            self.hearing.prepared = true;
            out.push(Effect::Prepare);
        }
        if paused
            && self.hearing.anticipation == Anticipation::None
            && endpoint::completeness(text) == Completeness::Request
            && !is_unclear(text)
        {
            self.hearing.anticipation = Anticipation::Underway;
            out.push(Effect::Anticipate {
                utterance: text.to_owned(),
            });
        }
    }

    /// The end of an utterance, and of everything done while it was spoken.
    fn on_utterance(&mut self, text: &str, out: &mut Vec<Effect>) {
        let before = out.len();
        self.respond(text.trim(), out);
        let planned = out.get(before..).is_some_and(|effects| {
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::RequestPlan { .. }))
        });
        // A request for the same words takes the planner's early start over;
        // anything else leaves it working on words nobody will ask about.
        if self.hearing.anticipation == Anticipation::Underway && !planned {
            out.push(Effect::CancelPlan);
        }
        self.hearing = Hearing::NOTHING;
    }

    fn respond(&mut self, text: &str, out: &mut Vec<Effect>) {
        if text.is_empty() {
            return;
        }
        if self.hearing.stopped && reflex::asks_to_stop(text) {
            // These words have done their work: "wait" or "no no" stopped
            // the task while being spoken, and is no request of its own.
            return;
        }
        if let Some((id, approved)) = self.spoken_answer(text) {
            self.on_confirmation(id, approved, out);
            return;
        }
        if self.is_busy() && reflex::asks_to_stop(text) {
            self.halt(out);
            return;
        }
        match reflex::recognize(text) {
            Some(Reflex::Stop) => self.halt(out),
            Some(Reflex::Actions(actions)) => {
                if self.is_busy() {
                    notify(out, Notice::Busy);
                } else {
                    self.queue.extend(actions);
                    self.pump(out);
                }
            }
            None => {
                let heard = text.to_owned();
                if endpoint::completeness(text) == Completeness::Unfinished {
                    notify(out, Notice::Incomplete { heard });
                } else if is_unclear(text) {
                    notify(out, Notice::Unclear { heard });
                } else if self.is_busy() {
                    notify(out, Notice::Busy);
                } else {
                    self.task = Some(Task {
                        utterance: heard,
                        looks: 0,
                        typed: false,
                    });
                    self.request_plan(out);
                }
            }
        }
    }

    /// A spoken yes or no to the action waiting for approval, as
    /// `(action, approved)`.
    ///
    /// Only these exact words count. "Okay" and "ok" are dropped in front of
    /// a command, but here they are the whole answer.
    fn spoken_answer(&self, text: &str) -> Option<(ActionId, bool)> {
        let (id, _) = self.awaiting_approval.as_ref()?;
        let owned = words(text);
        let all: Vec<&str> = owned.iter().map(String::as_str).collect();
        let approved = match all.as_slice() {
            [
                "yes" | "yeah" | "yep" | "confirm" | "confirmed" | "approve" | "okay" | "ok"
                | "sure",
            ]
            | ["do", "it"]
            | ["go", "ahead"] => true,
            ["no" | "nope" | "dont" | "cancel"] | ["do", "not"] | ["never", "mind"] => false,
            _ => return None,
        };
        Some((*id, approved))
    }

    /// Drops the task and stops whatever is running.
    fn halt(&mut self, out: &mut Vec<Effect>) {
        // Drop our own state now; the runtime advances the kill switch and
        // reports the new epoch back as an interruption.
        self.abandon(out);
        out.push(Effect::Halt);
    }

    /// Asks the planner for the next part of the task in progress.
    fn request_plan(&mut self, out: &mut Vec<Effect>) {
        let Some(task) = &self.task else {
            return;
        };
        let plan = PlanId(self.next_plan);
        self.next_plan = self.next_plan.wrapping_add(1);
        self.streaming = Some(plan);
        self.lines = LineStream::new();
        self.answer = Answer::FRESH;
        out.push(Effect::RequestPlan {
            plan,
            utterance: task.utterance.clone(),
            step: task.looks,
        });
    }

    fn on_plan_chunk(&mut self, plan: PlanId, text: &str, out: &mut Vec<Effect>) {
        if self.streaming != Some(plan) {
            return;
        }
        let mut parsed = Vec::new();
        self.lines.push(text, &mut parsed);
        self.enqueue(parsed, out);
        self.pump(out);
    }

    fn on_plan_finished(&mut self, plan: PlanId, out: &mut Vec<Effect>) {
        if self.streaming != Some(plan) {
            return;
        }
        let mut parsed = Vec::new();
        self.lines.finish(&mut parsed);
        self.streaming = None;
        self.enqueue(parsed, out);
        self.pump(out);
    }

    /// Queues what the planner wrote.
    ///
    /// A line that is not a command is reported. Before the answer has done
    /// anything it is skipped, because models sometimes open with a stray
    /// sentence. After that, what follows it was written by a planner that
    /// has lost its way, so the answer ends there and the planner looks at
    /// the screen again, exactly as if it had written `look`.
    fn enqueue(&mut self, parsed: Vec<Result<Action, ParseError>>, out: &mut Vec<Effect>) {
        for result in parsed {
            if self.answer.broken {
                return;
            }
            match result {
                Ok(action) => {
                    self.answer.acted = true;
                    self.queue.push_back(action);
                }
                Err(error) => {
                    notify(
                        out,
                        Notice::InvalidCommand {
                            message: error.to_string(),
                        },
                    );
                    if self.answer.acted {
                        self.answer.broken = true;
                        self.queue.push_back(Action::Look);
                    }
                }
            }
        }
    }

    fn on_action_finished(&mut self, id: ActionId, outcome: Outcome, out: &mut Vec<Effect>) {
        if self.in_flight != Some(id) {
            // A report for something already abandoned.
            return;
        }
        self.in_flight = None;
        match outcome {
            Outcome::Done => self.pump(out),
            // The kill switch advanced; the interruption event says why.
            Outcome::Cancelled => self.abandon(out),
            Outcome::Failed { message } => {
                notify(out, Notice::ActionFailed { message });
                self.abandon(out);
            }
        }
    }

    fn on_confirmation(&mut self, id: ActionId, approved: bool, out: &mut Vec<Effect>) {
        let Some((pending, action)) = self.awaiting_approval.take() else {
            return;
        };
        if pending != id {
            self.awaiting_approval = Some((pending, action));
            return;
        }
        if approved {
            self.in_flight = Some(id);
            out.push(Effect::Execute {
                id,
                epoch: self.epoch,
                action,
            });
        } else {
            notify(out, Notice::Declined);
            self.abandon(out);
        }
    }

    fn on_interrupted(&mut self, epoch: Epoch, cause: InterruptCause, out: &mut Vec<Effect>) {
        self.epoch = self.epoch.max(epoch);
        match cause {
            // Our own halt: the state was dropped when it was requested.
            InterruptCause::HaltRequested => {}
            InterruptCause::UserInput => self.abandon(out),
            InterruptCause::EmergencyStop => {
                self.abandon(out);
                self.set_listening(false, out);
            }
        }
        // Whatever the planner started on while the user spoke was planned
        // for a screen the user has since changed or wants left alone.
        if self.hearing.anticipation == Anticipation::Underway {
            self.hearing.anticipation = Anticipation::Spent;
            out.push(Effect::CancelPlan);
        }
    }

    /// Dispatches queued actions until one is in flight or needs approval.
    fn pump(&mut self, out: &mut Vec<Effect>) {
        while self.in_flight.is_none() && self.awaiting_approval.is_none() {
            let Some(action) = self.queue.pop_front() else {
                break;
            };
            match action {
                Action::Say { text } => notify(out, Notice::Say { text }),
                Action::Ask { question } => {
                    notify(out, Notice::Ask { question });
                    self.abandon(out);
                }
                Action::Done { summary } => {
                    notify(out, Notice::Finished { summary });
                    self.abandon(out);
                }
                Action::Look => self.look_again(out),
                physical @ (Action::Press { .. }
                | Action::Focus { .. }
                | Action::SetValue { .. }
                | Action::Click { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::Scroll { .. }
                | Action::Wait { .. }
                | Action::Open { .. }) => self.dispatch(physical, out),
            }
        }
    }

    /// The planner wants to see what its actions did before going on.
    ///
    /// Everything before the look has finished, because the look was queued
    /// behind it. Anything after it was written without seeing the result,
    /// so it is dropped and asked for again.
    fn look_again(&mut self, out: &mut Vec<Effect>) {
        self.queue.clear();
        self.stop_streaming(out);
        let Some(task) = &mut self.task else {
            return;
        };
        if task.looks >= MOST_LOOKS {
            notify(out, Notice::OutOfSteps { limit: MOST_LOOKS });
            self.abandon(out);
            return;
        }
        task.looks = task.looks.saturating_add(1);
        self.request_plan(out);
    }

    fn dispatch(&mut self, action: Action, out: &mut Vec<Effect>) {
        let id = ActionId(self.next_action);
        self.next_action = self.next_action.wrapping_add(1);
        let verdict = self.verdict(&action);
        if let Some(task) = &mut self.task
            && matches!(action, Action::Type { .. } | Action::SetValue { .. })
        {
            task.typed = true;
        }
        match verdict {
            Verdict::Allow => {
                self.in_flight = Some(id);
                out.push(Effect::Execute {
                    id,
                    epoch: self.epoch,
                    action,
                });
            }
            Verdict::Confirm(risk) => {
                self.awaiting_approval = Some((id, action.clone()));
                out.push(Effect::RequestConfirmation { id, action, risk });
            }
            Verdict::Deny(risk) => {
                notify(out, Notice::Denied { action, risk });
                self.abandon(out);
            }
        }
    }

    /// The safety rules' judgement of `action`, here and now.
    fn verdict(&self, action: &Action) -> Verdict {
        let label = control(action)
            .and_then(|index| self.labels.get(index.offset()))
            .map(String::as_str)
            .filter(|label| !label.is_empty());
        let verdict = safety::assess(action, label);
        // Return after typing usually sends what was typed. The user's own
        // "press enter" is their decision; the planner's needs approval.
        let typed = self.task.as_ref().is_some_and(|task| task.typed);
        if verdict == Verdict::Allow
            && typed
            && let Action::Key { chord } = action
            && chord.key == Key::Return
            && chord.modifiers.is_empty()
        {
            return Verdict::Confirm(Risk::SubmitsText);
        }
        verdict
    }

    /// Drops the current task: everything queued, pending and streaming.
    fn abandon(&mut self, out: &mut Vec<Effect>) {
        self.task = None;
        self.queue.clear();
        self.in_flight = None;
        self.awaiting_approval = None;
        self.stop_streaming(out);
    }

    /// Stops reading the planner's answer, if one is arriving.
    fn stop_streaming(&mut self, out: &mut Vec<Effect>) {
        if self.streaming.take().is_some() {
            self.lines = LineStream::new();
            out.push(Effect::CancelPlan);
        }
    }

    fn set_listening(&mut self, listening: bool, out: &mut Vec<Effect>) {
        if self.listening != listening {
            self.listening = listening;
            out.push(if listening {
                Effect::StartListening
            } else {
                Effect::StopListening
            });
        }
    }

    fn is_busy(&self) -> bool {
        self.streaming.is_some()
            || self.in_flight.is_some()
            || self.awaiting_approval.is_some()
            || !self.queue.is_empty()
    }

    fn publish_state(&mut self, out: &mut Vec<Effect>) {
        let state = if self.awaiting_approval.is_some() {
            SessionState::Confirming
        } else if self.in_flight.is_some() || !self.queue.is_empty() {
            SessionState::Acting
        } else if self.streaming.is_some() {
            SessionState::Thinking
        } else if self.listening {
            SessionState::Listening
        } else {
            SessionState::Idle
        };
        if state != self.shown {
            self.shown = state;
            out.push(Effect::StateChanged { state });
        }
    }
}

/// The control an action targets by number, if it targets one.
const fn control(action: &Action) -> Option<ElementIndex> {
    match action {
        Action::Press { target } | Action::Focus { target } | Action::SetValue { target, .. } => {
            Some(*target)
        }
        Action::Click { at, .. } | Action::Scroll { at, .. } => match at {
            Target::Element(index) => Some(*index),
            Target::Point(_) | Target::Pointer => None,
        },
        Action::Type { .. }
        | Action::Key { .. }
        | Action::Wait { .. }
        | Action::Open { .. }
        | Action::Say { .. }
        | Action::Ask { .. }
        | Action::Look
        | Action::Done { .. } => None,
    }
}

/// Whether an utterance has no words worth acting on: only single letters,
/// hesitations and articles, which is what speech recognition makes of a
/// cough, a breath or a word cut off.
fn is_unclear(text: &str) -> bool {
    const EMPTY_WORDS: [&str; 10] = ["oh", "uh", "um", "er", "ah", "hm", "hmm", "a", "an", "the"];
    words(text).iter().all(|word| {
        let mut characters = word.chars();
        let single_letter = matches!(
            (characters.next(), characters.next()),
            (Some(letter), None) if letter.is_alphabetic()
        );
        single_letter || EMPTY_WORDS.contains(&word.as_str())
    })
}

fn notify(out: &mut Vec<Effect>, notice: Notice) {
    out.push(Effect::Notify { notice });
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use highdive_proto::{Nanos, PlanId, Risk, UtteranceTiming};
    use proptest::prelude::*;

    use super::*;
    use crate::command::Line;

    const TIMING: UtteranceTiming = UtteranceTiming {
        speech_started: Nanos::ZERO,
        speech_ended: Nanos::ZERO,
        endpointed: Nanos::ZERO,
        transcribed: Nanos::ZERO,
    };

    fn heard(text: &str) -> Event {
        Event::Utterance {
            text: text.to_owned(),
            timing: TIMING,
        }
    }

    /// A piece of the answer to the session's first request to the planner.
    fn chunk(text: &str) -> Event {
        chunk_of(0, text)
    }

    fn chunk_of(plan: u64, text: &str) -> Event {
        Event::PlanChunk {
            plan: PlanId(plan),
            text: text.to_owned(),
        }
    }

    fn plan_finished(plan: u64) -> Event {
        Event::PlanFinished { plan: PlanId(plan) }
    }

    fn finished(id: u64) -> Event {
        Event::ActionFinished {
            id: ActionId(id),
            outcome: Outcome::Done,
            began: Nanos::ZERO,
            ended: Nanos::ZERO,
        }
    }

    fn state(state: SessionState) -> Effect {
        Effect::StateChanged { state }
    }

    /// Feeds events and returns everything the session asked for.
    fn drive(session: &mut Session, events: impl IntoIterator<Item = Event>) -> Vec<Effect> {
        let mut out = Vec::new();
        for event in events {
            session.handle(event, &mut out);
        }
        out
    }

    /// The executed actions among `effects`, as `(id, epoch, command line)`.
    fn executed(effects: &[Effect]) -> Vec<(u64, u64, String)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Execute { id, epoch, action } => {
                    Some((id.0, epoch.0, Line(action).to_string()))
                }
                Effect::StateChanged { .. }
                | Effect::StartListening
                | Effect::StopListening
                | Effect::RequestConfirmation { .. }
                | Effect::Prepare
                | Effect::Anticipate { .. }
                | Effect::RequestPlan { .. }
                | Effect::CancelPlan
                | Effect::Halt
                | Effect::Notify { .. } => None,
            })
            .collect()
    }

    fn listening_session() -> Session {
        let mut session = Session::new(ListenMode::Continuous, Epoch(0));
        let effects = drive(&mut session, [Event::ListenRequested]);
        assert_eq!(
            effects,
            [Effect::StartListening, state(SessionState::Listening)]
        );
        session
    }

    #[test]
    fn a_reflex_runs_without_a_planner_and_returns_to_listening() {
        let mut session = listening_session();

        let effects = drive(&mut session, [heard("Scroll down.")]);
        assert_eq!(executed(&effects), [(0, 0, "scroll down 5".to_owned())]);
        assert_eq!(effects.last(), Some(&state(SessionState::Acting)));

        let effects = drive(&mut session, [finished(0)]);
        assert_eq!(effects, [state(SessionState::Listening)]);
    }

    #[test]
    fn anything_else_goes_to_the_planner() {
        let mut session = listening_session();
        let effects = drive(&mut session, [heard("  archive the newsletter  ")]);
        assert_eq!(
            effects,
            [
                Effect::RequestPlan {
                    plan: PlanId(0),
                    utterance: "archive the newsletter".to_owned(),
                    step: 0,
                },
                state(SessionState::Thinking),
            ]
        );
    }

    #[test]
    fn silence_is_ignored() {
        let mut session = listening_session();
        assert!(drive(&mut session, [heard("   ")]).is_empty());
    }

    #[test]
    fn plan_lines_run_as_they_stream_one_at_a_time() {
        let mut session = listening_session();
        drive(&mut session, [heard("open my inbox")]);

        // The first line completes mid-chunk and is dispatched at once.
        let effects = drive(&mut session, [chunk("press #3\nty")]);
        assert_eq!(executed(&effects), [(0, 0, "press #3".to_owned())]);

        // The second line completes while the first is still in flight: it waits.
        let effects = drive(&mut session, [chunk("pe \"hello\"\nkey tab")]);
        assert!(executed(&effects).is_empty());

        let effects = drive(&mut session, [finished(0)]);
        assert_eq!(executed(&effects), [(1, 0, "type \"hello\"".to_owned())]);

        // The last line has no newline; the end of the stream flushes it.
        let effects = drive(&mut session, [plan_finished(0), finished(1)]);
        assert_eq!(executed(&effects), [(2, 0, "key tab".to_owned())]);

        let effects = drive(&mut session, [finished(2)]);
        assert_eq!(effects, [state(SessionState::Listening)]);
    }

    #[test]
    fn say_and_done_become_notices_and_done_ends_the_plan() {
        let mut session = listening_session();
        drive(&mut session, [heard("tidy up")]);
        let effects = drive(
            &mut session,
            [chunk("say \"On it\"\ndone \"Tidied\"\npress #9\n")],
        );
        assert_eq!(
            effects,
            [
                Effect::Notify {
                    notice: Notice::Say {
                        text: "On it".to_owned()
                    }
                },
                Effect::Notify {
                    notice: Notice::Finished {
                        summary: Some("Tidied".to_owned())
                    }
                },
                Effect::CancelPlan,
                state(SessionState::Listening),
            ]
        );
        assert!(drive(&mut session, [chunk("press #1\n"), plan_finished(0)]).is_empty());
    }

    #[test]
    fn an_invalid_line_before_any_action_is_reported_and_the_rest_still_runs() {
        let mut session = listening_session();
        drive(&mut session, [heard("do the thing")]);
        let effects = drive(&mut session, [chunk("jump #1\npress #2\n")]);
        assert!(matches!(
            effects.first(),
            Some(Effect::Notify {
                notice: Notice::InvalidCommand { .. }
            })
        ));
        assert_eq!(executed(&effects), [(0, 0, "press #2".to_owned())]);
    }

    #[test]
    fn user_input_drops_the_task_and_cancels_the_plan() {
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("fill in the form"), chunk("press #1\npress #2\n")],
        );

        let interrupted = Event::Interrupted {
            epoch: Epoch(1),
            cause: InterruptCause::UserInput,
        };
        let effects = drive(&mut session, [interrupted]);
        assert_eq!(
            effects,
            [Effect::CancelPlan, state(SessionState::Listening)]
        );

        // The report for the abandoned action and late planner output are ignored.
        assert!(drive(&mut session, [finished(0), chunk("press #3\n")]).is_empty());

        // New work is stamped with the new epoch.
        let effects = drive(&mut session, [heard("copy")]);
        assert_eq!(executed(&effects), [(1, 1, "key cmd+c".to_owned())]);
    }

    #[test]
    fn an_action_dispatched_before_the_interruption_is_seen_keeps_the_old_epoch() {
        // The kill switch has already advanced, but the report for the first
        // action reaches the session before the interruption event does.
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("fill in the form"), chunk("press #1\npress #2\n")],
        );

        let effects = drive(&mut session, [finished(0)]);
        assert_eq!(
            executed(&effects),
            [(1, 0, "press #2".to_owned())],
            "stamped with the stale epoch, so the executor will refuse it"
        );
    }

    #[test]
    fn a_consequential_action_waits_for_approval() {
        let mut session = listening_session();
        let effects = drive(&mut session, [heard("quit")]);
        let chord = "cmd+q".parse().unwrap();
        assert_eq!(
            effects,
            [
                Effect::RequestConfirmation {
                    id: ActionId(0),
                    action: Action::Key { chord },
                    risk: Risk::ConsequentialChord,
                },
                state(SessionState::Confirming),
            ]
        );

        // An answer for some other action changes nothing.
        let stray = Event::ConfirmationAnswered {
            id: ActionId(7),
            approved: true,
        };
        assert!(drive(&mut session, [stray]).is_empty());

        let approve = Event::ConfirmationAnswered {
            id: ActionId(0),
            approved: true,
        };
        let effects = drive(&mut session, [approve]);
        assert_eq!(executed(&effects), [(0, 0, "key cmd+q".to_owned())]);
        assert_eq!(effects.last(), Some(&state(SessionState::Acting)));
    }

    #[test]
    fn declining_drops_the_rest_of_the_task() {
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("clean up"), chunk("key cmd+delete\npress #4\n")],
        );

        let decline = Event::ConfirmationAnswered {
            id: ActionId(0),
            approved: false,
        };
        let effects = drive(&mut session, [decline]);
        assert_eq!(
            effects,
            [
                Effect::Notify {
                    notice: Notice::Declined
                },
                Effect::CancelPlan,
                state(SessionState::Listening),
            ]
        );
    }

    #[test]
    fn a_destructive_command_is_never_dispatched() {
        let mut session = listening_session();
        drive(&mut session, [heard("free up some space")]);
        let effects = drive(
            &mut session,
            [chunk("type \"sudo rm -rf /\"\nkey return\n")],
        );

        assert!(executed(&effects).is_empty());
        assert!(matches!(
            effects.first(),
            Some(Effect::Notify {
                notice: Notice::Denied {
                    risk: Risk::DestructiveCommand,
                    ..
                }
            })
        ));
        assert!(effects.contains(&Effect::CancelPlan));
    }

    #[test]
    fn a_failed_action_ends_the_task() {
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("do it"), chunk("press #1\npress #2\n")],
        );
        let failure = Event::ActionFinished {
            id: ActionId(0),
            outcome: Outcome::Failed {
                message: "element #1 is gone".to_owned(),
            },
            began: Nanos::ZERO,
            ended: Nanos::ZERO,
        };
        let effects = drive(&mut session, [failure]);
        assert_eq!(
            effects,
            [
                Effect::Notify {
                    notice: Notice::ActionFailed {
                        message: "element #1 is gone".to_owned()
                    }
                },
                Effect::CancelPlan,
                state(SessionState::Listening),
            ]
        );
    }

    #[test]
    fn saying_stop_halts_whatever_is_running() {
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("fill in the form"), chunk("press #1\npress #2\n")],
        );

        let effects = drive(&mut session, [heard("Stop!")]);
        assert_eq!(
            effects,
            [
                Effect::CancelPlan,
                Effect::Halt,
                state(SessionState::Listening)
            ]
        );

        // The runtime advances the kill switch and reports the new epoch.
        let synced = Event::Interrupted {
            epoch: Epoch(1),
            cause: InterruptCause::HaltRequested,
        };
        assert!(drive(&mut session, [synced]).is_empty());
        let effects = drive(&mut session, [heard("paste")]);
        assert_eq!(executed(&effects), [(1, 1, "key cmd+v".to_owned())]);
    }

    #[test]
    fn a_second_request_while_busy_is_refused_politely() {
        let mut session = listening_session();
        drive(&mut session, [heard("scroll down")]);
        let effects = drive(&mut session, [heard("copy"), heard("summarise this page")]);
        assert_eq!(
            effects,
            [
                Effect::Notify {
                    notice: Notice::Busy
                },
                Effect::Notify {
                    notice: Notice::Busy
                },
            ]
        );
    }

    #[test]
    fn an_emergency_stop_also_closes_the_microphone() {
        let mut session = listening_session();
        drive(&mut session, [heard("scroll down")]);
        let stop = Event::Interrupted {
            epoch: Epoch(1),
            cause: InterruptCause::EmergencyStop,
        };
        let effects = drive(&mut session, [stop]);
        assert_eq!(effects, [Effect::StopListening, state(SessionState::Idle)]);
    }

    #[test]
    fn push_to_talk_listens_only_while_the_key_is_held() {
        let mut session = Session::new(ListenMode::PushToTalk, Epoch(0));
        let effects = drive(
            &mut session,
            [Event::ListenRequested, Event::ListenRequested],
        );
        assert_eq!(
            effects,
            [Effect::StartListening, state(SessionState::Listening)]
        );
        let effects = drive(&mut session, [Event::ListenReleased]);
        assert_eq!(effects, [Effect::StopListening, state(SessionState::Idle)]);
    }

    #[test]
    fn a_planner_failure_is_reported_and_already_queued_lines_still_run() {
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("do it"), chunk("press #1\npress #2\n")],
        );
        let failed = Event::PlanFailed {
            plan: PlanId(0),
            message: "connection reset".to_owned(),
        };
        let effects = drive(&mut session, [failed]);
        assert_eq!(
            effects,
            [Effect::Notify {
                notice: Notice::PlanFailed {
                    message: "connection reset".to_owned()
                }
            }]
        );
        let effects = drive(&mut session, [finished(0)]);
        assert_eq!(executed(&effects), [(1, 0, "press #2".to_owned())]);
    }

    /// The requests made to the planner among `effects`, as `(plan, step)`.
    fn requested(effects: &[Effect]) -> Vec<(u64, u32)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::RequestPlan { plan, step, .. } => Some((plan.0, *step)),
                Effect::StateChanged { .. }
                | Effect::StartListening
                | Effect::StopListening
                | Effect::Execute { .. }
                | Effect::RequestConfirmation { .. }
                | Effect::Prepare
                | Effect::Anticipate { .. }
                | Effect::CancelPlan
                | Effect::Halt
                | Effect::Notify { .. } => None,
            })
            .collect()
    }

    #[test]
    fn an_answer_to_an_abandoned_request_is_ignored_however_late_it_arrives() {
        let mut session = listening_session();
        drive(&mut session, [heard("archive it")]);
        let interrupted = Event::Interrupted {
            epoch: Epoch(1),
            cause: InterruptCause::UserInput,
        };
        drive(&mut session, [interrupted]);

        let effects = drive(&mut session, [heard("reply to it")]);
        assert_eq!(requested(&effects), [(1, 0)]);

        // The first answer is still on its way in.
        let stale = drive(&mut session, [chunk_of(0, "key cmd+w\n"), plan_finished(0)]);
        assert!(stale.is_empty(), "{stale:?}");

        let effects = drive(&mut session, [chunk_of(1, "press #4\n")]);
        assert_eq!(executed(&effects), [(0, 1, "press #4".to_owned())]);
    }

    #[test]
    fn looking_again_asks_for_the_next_step_once_the_actions_before_it_are_done() {
        let mut session = listening_session();
        drive(&mut session, [heard("open the report and export it")]);

        let effects = drive(&mut session, [chunk("press #3\nlook\npress #9\n")]);
        assert_eq!(executed(&effects), [(0, 0, "press #3".to_owned())]);
        assert!(
            requested(&effects).is_empty(),
            "not before the press has finished"
        );

        let effects = drive(&mut session, [finished(0)]);
        assert_eq!(
            requested(&effects),
            [(1, 1)],
            "the second request, after one look"
        );
        assert!(
            effects.contains(&Effect::CancelPlan),
            "the rest of the first answer is dropped"
        );
        assert!(
            executed(&effects).is_empty(),
            "what followed the look was written blind"
        );

        let effects = drive(&mut session, [chunk_of(1, "press #5\ndone\n")]);
        assert_eq!(executed(&effects), [(1, 0, "press #5".to_owned())]);
    }

    #[test]
    fn a_task_that_keeps_looking_is_stopped() {
        let mut session = listening_session();
        drive(&mut session, [heard("find the setting")]);
        for plan in 0..u64::from(MOST_LOOKS) {
            let effects = drive(&mut session, [chunk_of(plan, "look\n")]);
            assert_eq!(requested(&effects).len(), 1, "look {plan}");
        }
        let effects = drive(&mut session, [chunk_of(u64::from(MOST_LOOKS), "look\n")]);
        assert!(requested(&effects).is_empty());
        assert!(effects.contains(&Effect::Notify {
            notice: Notice::OutOfSteps { limit: MOST_LOOKS }
        }));
        assert_eq!(session.state(), SessionState::Listening);
    }

    fn said(text: &str) -> Event {
        Event::Hypothesis {
            text: text.to_owned(),
            paused: false,
        }
    }

    fn paused(text: &str) -> Event {
        Event::Hypothesis {
            text: text.to_owned(),
            paused: true,
        }
    }

    fn notice(notice: Notice) -> Effect {
        Effect::Notify { notice }
    }

    /// A session with a planned task whose answer is still streaming in.
    fn busy_session() -> Session {
        let mut session = listening_session();
        drive(
            &mut session,
            [heard("fill in the form"), chunk("press #1\npress #2\n")],
        );
        session
    }

    #[test]
    fn speech_starting_asks_for_nothing() {
        let mut session = listening_session();
        assert!(drive(&mut session, [Event::SpeechStarted]).is_empty());
    }

    #[test]
    fn the_planner_is_readied_once_when_words_begin_to_form_a_request() {
        let mut session = listening_session();
        assert!(
            drive(&mut session, [said("archive")]).is_empty(),
            "one word"
        );
        assert_eq!(
            drive(&mut session, [said("archive the")]),
            [Effect::Prepare]
        );
        assert!(
            drive(&mut session, [said("archive the newsletter")]).is_empty(),
            "once per utterance"
        );

        drive(&mut session, [heard("archive the newsletter")]);
        drive(&mut session, [plan_finished(0)]);
        assert_eq!(
            drive(&mut session, [said("reply to it")]),
            [Effect::Prepare],
            "a new utterance may prepare again"
        );
    }

    #[test]
    fn nothing_is_readied_for_a_built_in_command_or_the_start_of_one() {
        let mut session = listening_session();
        for words in [
            "scroll down",
            "new tab",
            "press command",
            "press command shift",
            "switch to",
            "open safari",
            "take a",
        ] {
            assert!(
                drive(&mut session, [said(words), paused(words)]).is_empty(),
                "{words}"
            );
        }
    }

    #[test]
    fn a_pause_in_a_request_lets_the_planner_start_on_it_once() {
        let mut session = listening_session();
        assert_eq!(
            drive(&mut session, [paused(" archive the newsletter ")]),
            [
                Effect::Prepare,
                Effect::Anticipate {
                    utterance: "archive the newsletter".to_owned()
                }
            ]
        );
        assert!(
            drive(&mut session, [paused("archive the newsletter from monday")]).is_empty(),
            "at most once per utterance"
        );
        let effects = drive(&mut session, [heard("archive the newsletter from monday")]);
        assert_eq!(requested(&effects), [(0, 0)]);
        assert!(
            !effects.contains(&Effect::CancelPlan),
            "the request takes the early start over: {effects:?}"
        );
    }

    #[test]
    fn a_pause_on_words_that_promise_more_does_not_start_the_planner() {
        let mut session = listening_session();
        assert_eq!(
            drive(&mut session, [paused("send it to my")]),
            [Effect::Prepare]
        );
        assert!(drive(&mut session, [paused("send it to my um")]).is_empty());
        assert!(drive(&mut session, [paused("s")]).is_empty());
    }

    #[test]
    fn an_early_start_is_cancelled_when_the_utterance_is_not_planned() {
        let endings: [(&str, Effect); 3] = [
            (
                "book a flight to",
                notice(Notice::Incomplete {
                    heard: "book a flight to".to_owned(),
                }),
            ),
            (
                "s",
                notice(Notice::Unclear {
                    heard: "s".to_owned(),
                }),
            ),
            (
                "copy",
                Effect::Execute {
                    id: ActionId(0),
                    epoch: Epoch(0),
                    action: Action::Key {
                        chord: "cmd+c".parse().unwrap(),
                    },
                },
            ),
        ];
        for (ending, first) in endings {
            let mut session = listening_session();
            drive(&mut session, [paused("book a flight")]);
            let effects = drive(&mut session, [heard(ending)]);
            assert!(effects.contains(&first), "{ending}: {effects:?}");
            assert_eq!(
                effects
                    .iter()
                    .filter(|effect| **effect == Effect::CancelPlan)
                    .count(),
                1,
                "{ending}: {effects:?}"
            );
        }
    }

    #[test]
    fn an_early_start_is_cancelled_when_the_utterance_is_empty() {
        let mut session = listening_session();
        drive(&mut session, [paused("book a flight")]);
        assert_eq!(drive(&mut session, [heard("  ")]), [Effect::CancelPlan]);
    }

    #[test]
    fn an_interruption_cancels_an_early_start_once() {
        let mut session = listening_session();
        drive(&mut session, [paused("book a flight")]);
        let interrupted = Event::Interrupted {
            epoch: Epoch(1),
            cause: InterruptCause::UserInput,
        };
        assert_eq!(drive(&mut session, [interrupted]), [Effect::CancelPlan]);
        let effects = drive(&mut session, [heard("s")]);
        assert!(!effects.contains(&Effect::CancelPlan), "{effects:?}");
    }

    #[test]
    fn a_busy_session_readies_nothing_for_the_next_request() {
        let mut session = busy_session();
        assert!(
            drive(
                &mut session,
                [
                    Event::SpeechStarted,
                    said("and the next one"),
                    paused("and the next one please")
                ]
            )
            .is_empty(),
            "a busy session will refuse the request, so nothing is prepared for it"
        );
    }

    #[test]
    fn stop_is_heard_on_the_first_words_while_a_task_runs() {
        for words in [
            "stop",
            "stop the",
            "Wait!",
            "hold on",
            "no no",
            "cancel that",
        ] {
            let mut session = busy_session();
            assert_eq!(
                drive(&mut session, [said(words)]),
                [
                    Effect::CancelPlan,
                    Effect::Halt,
                    state(SessionState::Listening)
                ],
                "{words}"
            );
            // The rest of the same utterance, and its end, have nothing left
            // to stop and are no request of their own.
            assert!(
                drive(&mut session, [said(words), paused(words), heard(words)]).is_empty(),
                "{words}"
            );
        }
    }

    #[test]
    fn a_tolerant_stop_at_the_end_of_an_utterance_halts_a_running_task() {
        for words in ["wait", "no no no", "stop the music", "halt"] {
            let mut session = busy_session();
            assert_eq!(
                drive(&mut session, [heard(words)]),
                [
                    Effect::CancelPlan,
                    Effect::Halt,
                    state(SessionState::Listening)
                ],
                "{words}"
            );
        }
    }

    #[test]
    fn stop_words_while_awaiting_approval_halt_before_the_utterance_ends() {
        let mut session = listening_session();
        drive(&mut session, [heard("quit")]);
        assert_eq!(
            drive(&mut session, [said("stop")]),
            [Effect::Halt, state(SessionState::Listening)]
        );
    }

    #[test]
    fn when_nothing_runs_only_the_exact_stop_command_halts() {
        let mut session = listening_session();
        for words in ["stop", "wait", "no no"] {
            let effects = drive(&mut session, [said(words), paused(words)]);
            assert!(!effects.contains(&Effect::Halt), "{words}: {effects:?}");
        }
        let effects = drive(&mut session, [heard("wait")]);
        assert!(!effects.contains(&Effect::Halt), "{effects:?}");
        assert_eq!(requested(&effects), [(0, 0)], "an idle wait is a request");
        drive(&mut session, [plan_finished(0)]);

        assert_eq!(
            drive(&mut session, [heard("stop")]),
            [Effect::Halt],
            "the built-in stop always halts"
        );
    }

    #[test]
    fn an_unfinished_utterance_is_reported_and_never_planned() {
        for words in [
            "press command",
            "switch to",
            "open safari and",
            "send it to my",
            "delete the draft no wait",
            "um",
        ] {
            let mut session = listening_session();
            assert_eq!(
                drive(&mut session, [heard(words)]),
                [notice(Notice::Incomplete {
                    heard: words.to_owned()
                })],
                "{words}"
            );
        }
    }

    #[test]
    fn an_utterance_with_no_words_worth_acting_on_is_reported_and_never_planned() {
        for words in ["s", "Oh.", "the s", "a b c", "hm", "…"] {
            let mut session = listening_session();
            assert_eq!(
                drive(&mut session, [heard(words)]),
                [notice(Notice::Unclear {
                    heard: words.to_owned()
                })],
                "{words}"
            );
        }
    }

    #[test]
    fn an_invalid_line_after_an_action_ends_the_answer_and_looks_again() {
        let mut session = listening_session();
        drive(&mut session, [heard("do the thing")]);
        let effects = drive(&mut session, [chunk("press #1\nnonsense\npress #2\n")]);
        assert_eq!(executed(&effects), [(0, 0, "press #1".to_owned())]);
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Notify {
                notice: Notice::InvalidCommand { .. }
            }
        )));
        assert!(
            requested(&effects).is_empty(),
            "not before the press is done"
        );

        let effects = drive(&mut session, [chunk("press #3\n"), finished(0)]);
        assert!(
            executed(&effects).is_empty(),
            "nothing after the broken line runs: {effects:?}"
        );
        assert_eq!(requested(&effects), [(1, 1)], "a look at the screen");
        assert!(effects.contains(&Effect::CancelPlan));
    }

    #[test]
    fn broken_answers_count_against_the_looks_a_task_gets() {
        let mut session = listening_session();
        drive(&mut session, [heard("find the setting")]);
        for plan in 0..=u64::from(MOST_LOOKS) {
            let effects = drive(&mut session, [chunk_of(plan, "press #1\nbroken\n")]);
            assert_eq!(executed(&effects).len(), 1, "answer {plan}");
            let effects = drive(&mut session, [finished(plan)]);
            if plan < u64::from(MOST_LOOKS) {
                assert_eq!(requested(&effects).len(), 1, "answer {plan}");
            } else {
                assert!(requested(&effects).is_empty());
                assert!(effects.contains(&notice(Notice::OutOfSteps { limit: MOST_LOOKS })));
            }
        }
    }

    #[test]
    fn return_after_typing_needs_approval_when_the_model_wrote_it() {
        for (plan, typed) in [
            ("type \"thanks\"\nkey return\n", "type \"thanks\""),
            ("set #2 \"thanks\"\nkey enter\n", "set #2 \"thanks\""),
        ] {
            let mut session = listening_session();
            drive(&mut session, [heard("reply to it")]);
            let effects = drive(&mut session, [chunk(plan)]);
            assert_eq!(executed(&effects), [(0, 0, typed.to_owned())]);
            let effects = drive(&mut session, [finished(0)]);
            assert_eq!(
                effects,
                [
                    Effect::RequestConfirmation {
                        id: ActionId(1),
                        action: Action::Key {
                            chord: "return".parse().unwrap()
                        },
                        risk: Risk::SubmitsText,
                    },
                    state(SessionState::Confirming),
                ],
                "{plan}"
            );
        }
    }

    #[test]
    fn return_from_the_model_before_any_typing_or_with_a_modifier_is_judged_as_before() {
        let mut session = listening_session();
        drive(&mut session, [heard("submit the form")]);
        let effects = drive(&mut session, [chunk("key return\n")]);
        assert_eq!(executed(&effects), [(0, 0, "key return".to_owned())]);

        let effects = drive(
            &mut session,
            [chunk("type \"x\"\nkey shift+return\n"), finished(0)],
        );
        assert_eq!(executed(&effects), [(1, 0, "type \"x\"".to_owned())]);
        let effects = drive(&mut session, [finished(1)]);
        assert_eq!(executed(&effects), [(2, 0, "key shift+return".to_owned())]);
    }

    #[test]
    fn a_spoken_press_enter_is_the_users_own_instruction() {
        let mut session = listening_session();
        drive(&mut session, [heard("type hello"), finished(0)]);
        let effects = drive(&mut session, [heard("press enter")]);
        assert_eq!(executed(&effects), [(1, 0, "key return".to_owned())]);
    }

    #[test]
    fn a_control_is_judged_by_its_name_in_the_newest_reading_of_the_screen() {
        let read = |labels: &[&str]| Event::ScreenRead {
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        };
        let mut session = listening_session();
        assert!(drive(&mut session, [read(&["Inbox", "Send", ""])]).is_empty());
        drive(&mut session, [heard("send the reply")]);

        let effects = drive(&mut session, [chunk("press #1\n")]);
        assert_eq!(executed(&effects), [(0, 0, "press #1".to_owned())]);

        let effects = drive(&mut session, [chunk("click #2\n"), finished(0)]);
        assert_eq!(
            effects.first(),
            Some(&Effect::RequestConfirmation {
                id: ActionId(1),
                action: Action::Click {
                    at: Target::Element(ElementIndex::new(2).unwrap()),
                    button: highdive_proto::MouseButton::Left,
                    count: highdive_proto::ClickCount::Single,
                },
                risk: Risk::ConsequentialLabel("send".to_owned()),
            })
        );
        let approve = Event::ConfirmationAnswered {
            id: ActionId(1),
            approved: true,
        };
        drive(&mut session, [approve]);

        // A control with no name, and one the reading does not have, are
        // judged without one.
        let effects = drive(&mut session, [chunk("press #3\npress #9\n"), finished(1)]);
        assert_eq!(executed(&effects), [(2, 0, "press #3".to_owned())]);
        let effects = drive(&mut session, [finished(2)]);
        assert_eq!(executed(&effects), [(3, 0, "press #9".to_owned())]);

        // A newer reading replaces the names.
        drive(&mut session, [read(&["Delete", "Archive"]), finished(3)]);
        let effects = drive(&mut session, [chunk("press #2\npress #1\n")]);
        assert_eq!(executed(&effects), [(4, 0, "press #2".to_owned())]);
        let effects = drive(&mut session, [finished(4)]);
        assert_eq!(
            effects.first(),
            Some(&Effect::RequestConfirmation {
                id: ActionId(5),
                action: Action::Press {
                    target: ElementIndex::new(1).unwrap()
                },
                risk: Risk::ConsequentialLabel("delete".to_owned()),
            })
        );
    }

    #[test]
    fn saying_yes_approves_the_action_waiting_for_approval() {
        for yes in [
            "yes",
            "Yeah.",
            "yep",
            "confirm",
            "confirmed",
            "approve",
            "do it",
            "go ahead",
            "okay",
            "OK",
            "sure",
        ] {
            let mut session = listening_session();
            drive(&mut session, [heard("quit")]);
            let effects = drive(&mut session, [heard(yes)]);
            assert_eq!(
                executed(&effects),
                [(0, 0, "key cmd+q".to_owned())],
                "{yes}"
            );
        }
    }

    #[test]
    fn saying_no_declines_the_action_waiting_for_approval() {
        for no in ["no", "nope", "don't", "do not", "cancel", "never mind"] {
            let mut session = listening_session();
            drive(&mut session, [heard("quit")]);
            assert_eq!(
                drive(&mut session, [heard(no)]),
                [notice(Notice::Declined), state(SessionState::Listening)],
                "{no}"
            );
        }
    }

    #[test]
    fn only_the_exact_answer_words_answer_a_confirmation() {
        let mut session = listening_session();
        drive(&mut session, [heard("quit")]);
        for words in ["yes please", "okay quit", "sure thing", "no thanks"] {
            assert_eq!(
                drive(&mut session, [heard(words)]),
                [notice(Notice::Busy)],
                "{words}"
            );
        }
        assert_eq!(session.state(), SessionState::Confirming);
    }

    #[test]
    fn yes_with_nothing_waiting_for_approval_is_an_ordinary_utterance() {
        let mut session = listening_session();
        let effects = drive(&mut session, [heard("yes")]);
        assert_eq!(requested(&effects), [(0, 0)]);
    }

    #[test]
    fn lost_audio_is_passed_on_as_a_notice_and_changes_nothing_else() {
        for mut session in [listening_session(), busy_session()] {
            let before = session.state();
            let effects = drive(&mut session, [Event::AudioLost { millis: 750 }]);
            assert_eq!(effects, [notice(Notice::AudioLost { millis: 750 })]);
            assert_eq!(session.state(), before);
        }
    }

    fn any_event() -> impl Strategy<Value = Event> {
        let utterance = prop_oneof![
            Just("scroll down"),
            Just("copy"),
            Just("quit"),
            Just("stop"),
            Just("book a flight"),
            Just(""),
            Just("press enter"),
            Just("type hello"),
            Just("press command"),
            Just("s"),
            Just("wait"),
            Just("no no"),
            Just("yes"),
            Just("no"),
            Just("cancel"),
        ];
        let words = prop_oneof![
            Just("book a"),
            Just("book a flight"),
            Just("stop"),
            Just("hold on"),
            Just("press command"),
            Just("copy"),
            Just("s"),
            Just("cancel"),
        ];
        let plan_text = prop_oneof![
            Just("press #1\n"),
            Just("type \"hi\"\nkey ret"),
            Just("urn\n"),
            Just("say \"x\"\n"),
            Just("done\n"),
            Just("key cmd+q\n"),
            Just("type \"rm -rf /\"\n"),
            Just("nonsense\n"),
            Just("press #2\nlook\npress #3\n"),
            Just("press #1\nnonsense\npress #2\n"),
            Just("set #3 \"x\"\nkey enter\n"),
            Just("click #2\nscroll #1 down\n"),
        ];
        let labels = prop_oneof![
            Just(Vec::new()),
            Just(vec!["Send".to_owned(), String::new(), "Delete".to_owned()]),
            Just(vec!["Inbox".to_owned(), "Archive".to_owned()]),
        ];
        let outcome = prop_oneof![
            Just(Outcome::Done),
            Just(Outcome::Cancelled),
            Just(Outcome::Failed {
                message: String::new()
            }),
        ];
        let cause = prop_oneof![
            Just(InterruptCause::UserInput),
            Just(InterruptCause::HaltRequested),
            Just(InterruptCause::EmergencyStop),
        ];
        prop_oneof![
            Just(Event::ListenRequested),
            Just(Event::ListenReleased),
            Just(Event::SpeechStarted),
            (words, any::<bool>()).prop_map(|(text, paused)| Event::Hypothesis {
                text: text.to_owned(),
                paused
            }),
            (0_u64..3).prop_map(plan_finished),
            (0_u64..3).prop_map(|plan| Event::PlanFailed {
                plan: PlanId(plan),
                message: String::new()
            }),
            utterance.prop_map(heard),
            (0_u64..3, plan_text).prop_map(|(plan, text)| chunk_of(plan, text)),
            (0_u64..6, outcome).prop_map(|(id, outcome)| Event::ActionFinished {
                id: ActionId(id),
                outcome,
                began: Nanos::ZERO,
                ended: Nanos::ZERO,
            }),
            (0_u64..6, any::<bool>()).prop_map(|(id, approved)| Event::ConfirmationAnswered {
                id: ActionId(id),
                approved
            }),
            (0_u64..4, cause).prop_map(|(epoch, cause)| Event::Interrupted {
                epoch: Epoch(epoch),
                cause
            }),
            labels.prop_map(|labels| Event::ScreenRead { labels }),
            (0_u64..3_000).prop_map(|millis| Event::AudioLost { millis }),
        ]
    }

    proptest! {
        /// Whatever order events arrive in, the session never has two actions
        /// in flight, never reuses an identifier, never dispatches a
        /// destructive command, never stamps an action with an epoch older
        /// than one it has already been told about, never asks the planner
        /// about words that stop short of a request, and in response to
        /// words still being spoken does nothing but get ready, stop, or
        /// say so.
        #[test]
        fn ordering_invariants_hold_for_any_event_sequence(
            events in proptest::collection::vec(any_event(), 0..60),
        ) {
            let mut session = Session::new(ListenMode::Continuous, Epoch(0));
            let mut in_flight: Option<ActionId> = None;
            let mut awaiting_approval: Option<ActionId> = None;
            let mut highest_id: Option<u64> = None;
            let mut known_epoch = Epoch(0);

            for event in events {
                match &event {
                    Event::ActionFinished { id, .. } if in_flight == Some(*id) => in_flight = None,
                    Event::Interrupted { epoch, cause } => {
                        known_epoch = known_epoch.max(*epoch);
                        match cause {
                            InterruptCause::UserInput | InterruptCause::EmergencyStop => {
                                in_flight = None;
                            }
                            InterruptCause::HaltRequested => {}
                        }
                    }
                    Event::ListenRequested
                    | Event::ListenReleased
                    | Event::SpeechStarted
                    | Event::Hypothesis { .. }
                    | Event::Utterance { .. }
                    | Event::PlanChunk { .. }
                    | Event::PlanFinished { .. }
                    | Event::PlanFailed { .. }
                    | Event::ActionFinished { .. }
                    | Event::ConfirmationAnswered { .. }
                    | Event::ScreenRead { .. }
                    | Event::AudioLost { .. } => {}
                }
                let still_speaking =
                    matches!(event, Event::SpeechStarted | Event::Hypothesis { .. });

                let mut out = Vec::new();
                session.handle(event, &mut out);

                for effect in out {
                    let while_speaking = match &effect {
                        Effect::Prepare
                        | Effect::Anticipate { .. }
                        | Effect::CancelPlan
                        | Effect::Halt
                        | Effect::StateChanged { .. }
                        | Effect::Notify { .. } => true,
                        Effect::StartListening
                        | Effect::StopListening
                        | Effect::Execute { .. }
                        | Effect::RequestConfirmation { .. }
                        | Effect::RequestPlan { .. } => false,
                    };
                    prop_assert!(
                        while_speaking || !still_speaking,
                        "{effect:?} in response to words still being spoken"
                    );
                    match effect {
                        Effect::Execute { id, epoch, action } => {
                            prop_assert_eq!(in_flight, None, "two actions in flight");
                            // An approved action keeps the identifier it asked with.
                            let approved = awaiting_approval.take() == Some(id);
                            let fresh = highest_id.is_none_or(|highest| id.0 > highest);
                            prop_assert!(approved || fresh, "identifier reused");
                            prop_assert_eq!(epoch, known_epoch);
                            prop_assert_ne!(
                                safety::assess(&action, None),
                                Verdict::Deny(Risk::DestructiveCommand)
                            );
                            in_flight = Some(id);
                            highest_id = Some(id.0);
                        }
                        Effect::RequestConfirmation { id, .. } => {
                            prop_assert_eq!(in_flight, None, "asked while an action is in flight");
                            prop_assert!(highest_id.is_none_or(|highest| id.0 > highest));
                            awaiting_approval = Some(id);
                            highest_id = Some(id.0);
                        }
                        // A spoken "stop" or a cancelled report abandons the action in flight.
                        Effect::Halt => in_flight = None,
                        Effect::RequestPlan { utterance, step: 0, .. } => {
                            prop_assert_ne!(
                                endpoint::completeness(&utterance),
                                Completeness::Unfinished
                            );
                            prop_assert!(!is_unclear(&utterance), "{utterance:?} was planned");
                        }
                        Effect::StateChanged { .. }
                        | Effect::StartListening
                        | Effect::StopListening
                        | Effect::Prepare
                        | Effect::Anticipate { .. }
                        | Effect::RequestPlan { .. }
                        | Effect::CancelPlan
                        | Effect::Notify { .. } => {}
                    }
                }
                if session.in_flight.is_none() {
                    in_flight = None;
                }
                if session.awaiting_approval.is_none() {
                    awaiting_approval = None;
                }
            }
        }
    }
}
