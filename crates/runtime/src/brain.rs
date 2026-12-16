//! The brain: the single thread that owns the session.
//!
//! It blocks on its inbox, hands each event to the session, and carries out
//! the effects that come back. Everything it talks to is behind a trait or a
//! channel, so the same loop runs under a test, the command line, and an
//! application shell.

use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
};

use highdive_core::{kill::KillSwitch, platform::Clock, session::Session};
use highdive_proto::{
    Action, ActionId, Effect, Epoch, Event, InterruptCause, Notice, Outcome, PlanId, Record, Risk,
    SessionState, Snapshot,
};

use crate::trace::Tracer;

/// Events that may wait in the inbox before producers have to wait too.
const INBOX_CAPACITY: usize = 1_024;

/// What travels to the brain.
#[derive(Debug)]
pub enum Message {
    /// Something happened.
    Event(Event),
    /// Stop as soon as no task is in progress.
    Drain,
    /// Stop now, abandoning any task in progress.
    Shutdown,
}

/// A handle for sending events to the brain. Cheap to clone: one per producer.
#[derive(Debug, Clone)]
pub struct Inbox {
    sender: SyncSender<Message>,
}

impl Inbox {
    /// Delivers an event, waiting if the brain is behind.
    ///
    /// Returns `false` once the brain has stopped.
    #[must_use = "a `false` means the brain has stopped and the event was lost"]
    pub fn send(&self, event: Event) -> bool {
        self.sender.send(Message::Event(event)).is_ok()
    }

    /// Delivers an event only if there is room right now.
    ///
    /// For producers that must never wait, such as an input-monitor callback.
    /// Returns `false` if the event was not delivered.
    #[must_use = "a `false` means the event was not delivered"]
    pub fn offer(&self, event: Event) -> bool {
        self.sender.try_send(Message::Event(event)).is_ok()
    }

    /// Asks the brain to stop once the task in progress, if any, has
    /// finished. Does nothing if it already has stopped.
    pub fn drain(&self) {
        self.ask(Message::Drain);
    }

    /// Asks the brain to stop now. Does nothing if it already has.
    pub fn shutdown(&self) {
        self.ask(Message::Shutdown);
    }

    fn ask(&self, message: Message) {
        if self.sender.send(message).is_err() {
            // The brain has already stopped, which is what was being asked for.
        }
    }
}

/// Something for the hands to do.
#[derive(Debug)]
pub enum Job {
    /// Carry out an action.
    Act {
        /// Identifies the action when its outcome is reported.
        id: ActionId,
        /// The kill-switch generation the action is valid under.
        epoch: Epoch,
        /// What to do.
        action: Action,
    },
    /// Read the screen and send back what is on it.
    Observe {
        /// Where the reading goes.
        reply: SyncSender<Result<Snapshot, String>>,
    },
}

/// Asks the hands to read the screen, from any thread.
///
/// The screen is read on the hands' own thread, in turn with their actions.
/// That is where the platform layer lives, and a reading taken in the middle
/// of an action would show neither what was there before nor what came after.
#[derive(Debug, Clone)]
pub struct Eyes {
    jobs: SyncSender<Job>,
}

impl Eyes {
    /// Eyes that ask through the brain's end of the job queue.
    #[must_use]
    pub fn new(jobs: &SyncSender<Job>) -> Self {
        Self { jobs: jobs.clone() }
    }

    /// Waits for the hands to read the screen.
    ///
    /// # Errors
    ///
    /// Returns a message for the planner if the screen could not be read or
    /// the hands have stopped.
    pub fn observe(&self) -> Result<Snapshot, String> {
        const STOPPED: &str = "the session is ending";
        let (reply, reading) = mpsc::sync_channel(1);
        self.jobs
            .send(Job::Observe { reply })
            .map_err(|_| STOPPED.to_owned())?;
        reading.recv().map_err(|_| STOPPED.to_owned())?
    }
}

/// The channels that connect producers, the brain and the hands.
#[derive(Debug)]
pub struct Channels {
    /// Handle for producers: clone it for the ears, the monitor and the hands.
    pub inbox: Inbox,
    /// The brain's end of the inbox.
    pub messages: Receiver<Message>,
    /// The brain's end of the job queue.
    pub jobs: SyncSender<Job>,
    /// The hands' end of the job queue.
    pub work: Receiver<Job>,
}

/// Creates the channels for one session.
#[must_use]
pub fn channels() -> Channels {
    let (sender, messages) = mpsc::sync_channel(INBOX_CAPACITY);
    // The session keeps at most one action in flight and a planner asks for
    // one reading at a time, so two slots mean neither ever finds it full.
    let (jobs, work) = mpsc::sync_channel(2);
    Channels {
        inbox: Inbox { sender },
        messages,
        jobs,
        work,
    }
}

/// Opens and closes the microphone.
pub trait Ears: Send {
    /// Start delivering speech.
    fn start(&mut self);
    /// Stop delivering speech.
    fn stop(&mut self);
}

/// One request to a planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanRequest<'a> {
    /// Identifies the answer: every event sent back carries it.
    pub plan: PlanId,
    /// What the user asked for.
    pub utterance: &'a str,
    /// How many times this task has already looked at the screen again.
    /// Zero for a new request.
    pub step: u32,
}

/// Produces a plan for an utterance that is not a built-in command.
pub trait Planner: Send {
    /// Someone has begun a request that is not a built-in command. A planner
    /// can use the time to get ready, for example by reading the screen.
    fn prepare(&mut self) {}

    /// The speaker has paused on `utterance`. A planner can start on it, but
    /// keeps what it produces to itself until [`request`](Self::request)
    /// asks for the same words.
    fn anticipate(&mut self, _utterance: &str) {}

    /// Starts planning. Output is delivered through `inbox` as
    /// [`Event::PlanChunk`], then [`Event::PlanFinished`] or
    /// [`Event::PlanFailed`], each carrying the request's identifier.
    ///
    /// # Errors
    ///
    /// Returns a message for the user when planning cannot even start.
    fn request(&mut self, request: PlanRequest<'_>, inbox: &Inbox) -> Result<(), String>;

    /// Abandons the request in progress, if any.
    fn cancel(&mut self);
}

/// What the interface wants once it has shown a change of state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Carry on.
    Continue,
    /// Finish the session as [`Message::Drain`] would: once no task is in
    /// progress.
    Finish,
}

/// Shows the session to the user.
pub trait Interface: Send {
    /// The displayed state changed. The answer says whether the session
    /// should go on; the brain acts on it directly, because a request sent
    /// through its own inbox from its own thread could wait forever on a
    /// full inbox that only it empties.
    fn state_changed(&mut self, state: SessionState) -> Next;

    /// Something the user should be told.
    fn notify(&mut self, notice: &Notice);

    /// The words heard so far in the utterance in progress. `paused` says
    /// the speaker has stopped, at least for now.
    fn hearing(&mut self, text: &str, paused: bool);

    /// An utterance is over and these are its words. Called once the session
    /// has handled the utterance and its effects have been carried out, so
    /// that showing the words never delays the action they ask for.
    fn heard(&mut self, text: &str);

    /// Asks the user to approve `action`.
    ///
    /// Return `Some(answer)` to answer at once, or `None` and deliver
    /// [`Event::ConfirmationAnswered`] through `inbox` later. An interface
    /// that has no way to ask must return `Some(false)`.
    fn confirm(
        &mut self,
        id: ActionId,
        action: &Action,
        risk: &Risk,
        inbox: &Inbox,
    ) -> Option<bool>;
}

/// The planner used when none is configured: it declines every request.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPlanner;

impl Planner for NoPlanner {
    fn request(&mut self, _request: PlanRequest<'_>, _inbox: &Inbox) -> Result<(), String> {
        Err("no planner is configured, so only built-in voice commands work".to_owned())
    }

    fn cancel(&mut self) {}
}

/// The session and everything it needs in order to act.
pub struct Brain {
    /// The state machine.
    pub session: Session,
    /// The kill switch shared with the hands and the input monitor.
    pub switch: Arc<KillSwitch>,
    /// The session clock.
    pub clock: Arc<dyn Clock>,
    /// Set while a task is running, so the input monitor knows that the
    /// user's input means "take over" rather than nothing.
    pub armed: Arc<AtomicBool>,
    /// Where the session is recorded.
    pub tracer: Tracer,
    /// The microphone.
    pub ears: Box<dyn Ears>,
    /// The planner.
    pub planner: Box<dyn Planner>,
    /// The user-facing side.
    pub interface: Box<dyn Interface>,
}

impl fmt::Debug for Brain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Brain")
            .field("session", &self.session)
            .field("switch", &self.switch)
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

impl Brain {
    /// Runs the session until it is asked to stop or every producer is gone.
    ///
    /// [`Message::Shutdown`] stops it at once. [`Message::Drain`] stops it as
    /// soon as no task is in progress, which is how a session that has run
    /// out of input finishes what it started. An action waiting for approval
    /// does not hold it: once input has run out, or the user has asked to
    /// leave, nobody is going to give that approval.
    ///
    /// Returns the tracer so the caller can close it and learn whether the
    /// trace is complete.
    #[must_use]
    pub fn run(
        mut self,
        messages: &Receiver<Message>,
        inbox: &Inbox,
        jobs: &SyncSender<Job>,
    ) -> Tracer {
        let mut progress = Progress {
            told: self.switch.current(),
            draining: false,
        };
        while !progress.draining || holds_a_drain(self.session.state()) {
            match messages.recv() {
                Ok(Message::Event(event)) => self.receive(&mut progress, event, inbox, jobs),
                Ok(Message::Drain) => progress.draining = true,
                Ok(Message::Shutdown) | Err(_) => break,
            }
        }
        self.ears.stop();
        self.planner.cancel();
        self.armed.store(false, Ordering::SeqCst);
        self.tracer
    }

    /// Handles one incoming event.
    ///
    /// The kill switch is the source of truth. If it has advanced past what
    /// the session has been told, because the report has not arrived yet or
    /// was lost when the inbox was full, the session is told first, so that
    /// nothing is dispatched under a generation that is already dead.
    fn receive(
        &mut self,
        progress: &mut Progress,
        event: Event,
        inbox: &Inbox,
        jobs: &SyncSender<Job>,
    ) {
        let current = self.switch.current();
        if current > progress.told && !matches!(event, Event::Interrupted { .. }) {
            let missed = Event::Interrupted {
                epoch: current,
                cause: InterruptCause::UserInput,
            };
            self.step(progress, missed, inbox, jobs);
        }
        self.step(progress, event, inbox, jobs);
    }

    /// Feeds one event through the session, plus any events its own effects
    /// produce, keeping `progress.told` equal to the newest generation the
    /// session has actually been given.
    ///
    /// The interface is told an utterance's words only after the session has
    /// handled it and the effects have been applied: writing to a terminal
    /// takes time, and the action the words ask for must not wait for it.
    fn step(
        &mut self,
        progress: &mut Progress,
        event: Event,
        inbox: &Inbox,
        jobs: &SyncSender<Job>,
    ) {
        let mut pending = VecDeque::from([event]);
        let mut effects = Vec::new();
        while let Some(event) = pending.pop_front() {
            if let Event::Interrupted { epoch, .. } = &event {
                progress.told = progress.told.max(*epoch);
            }
            self.tracer
                .record(self.clock.now(), Record::Event(event.clone()));
            let mut heard = None;
            match &event {
                Event::Hypothesis { text, paused } => self.interface.hearing(text, *paused),
                Event::Utterance { text, .. } => heard = Some(text.clone()),
                Event::ListenRequested
                | Event::ListenReleased
                | Event::SpeechStarted
                | Event::PlanChunk { .. }
                | Event::PlanFinished { .. }
                | Event::PlanFailed { .. }
                | Event::ActionFinished { .. }
                | Event::ConfirmationAnswered { .. }
                | Event::Interrupted { .. }
                | Event::ScreenRead { .. }
                | Event::AudioLost { .. } => {}
            }
            self.session.handle(event, &mut effects);
            for effect in effects.drain(..) {
                self.tracer
                    .record(self.clock.now(), Record::Effect(effect.clone()));
                pending.extend(self.apply(progress, effect, inbox, jobs));
            }
            if let Some(text) = heard {
                self.interface.heard(&text);
            }
        }
    }

    /// Carries out one effect. Returns an event when the effect's result is
    /// known immediately.
    fn apply(
        &mut self,
        progress: &mut Progress,
        effect: Effect,
        inbox: &Inbox,
        jobs: &SyncSender<Job>,
    ) -> Option<Event> {
        match effect {
            Effect::StateChanged { state } => {
                self.armed.store(is_working(state), Ordering::SeqCst);
                match self.interface.state_changed(state) {
                    Next::Continue => {}
                    Next::Finish => progress.draining = true,
                }
                None
            }
            Effect::StartListening => {
                self.ears.start();
                None
            }
            Effect::StopListening => {
                self.ears.stop();
                None
            }
            Effect::Execute { id, epoch, action } => jobs
                .try_send(Job::Act { id, epoch, action })
                .err()
                .map(|_| {
                    let now = self.clock.now();
                    Event::ActionFinished {
                        id,
                        outcome: Outcome::Failed {
                            message: "the hands are not available to carry out the action"
                                .to_owned(),
                        },
                        began: now,
                        ended: now,
                    }
                }),
            Effect::RequestConfirmation { id, action, risk } => self
                .interface
                .confirm(id, &action, &risk, inbox)
                .map(|approved| Event::ConfirmationAnswered { id, approved }),
            Effect::Prepare => {
                self.planner.prepare();
                None
            }
            Effect::Anticipate { utterance } => {
                self.planner.anticipate(&utterance);
                None
            }
            Effect::RequestPlan {
                plan,
                utterance,
                step,
            } => self
                .planner
                .request(
                    PlanRequest {
                        plan,
                        utterance: &utterance,
                        step,
                    },
                    inbox,
                )
                .err()
                .map(|message| Event::PlanFailed { plan, message }),
            Effect::CancelPlan => {
                self.planner.cancel();
                None
            }
            Effect::Halt => Some(Event::Interrupted {
                epoch: self.switch.trip(),
                cause: InterruptCause::HaltRequested,
            }),
            Effect::Notify { notice } => {
                self.interface.notify(&notice);
                None
            }
        }
    }
}

/// Where a running brain has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Progress {
    /// The newest kill-switch generation the session has been told about.
    told: Epoch,
    /// Whether the session has been asked to finish once no task is in progress.
    draining: bool,
}

/// Whether a session asked to stop should first wait for this state to end.
const fn holds_a_drain(state: SessionState) -> bool {
    match state {
        SessionState::Thinking | SessionState::Acting => true,
        SessionState::Confirming | SessionState::Idle | SessionState::Listening => false,
    }
}

/// Whether the user's own input should interrupt the session in this state.
const fn is_working(state: SessionState) -> bool {
    match state {
        SessionState::Thinking | SessionState::Acting | SessionState::Confirming => true,
        SessionState::Idle | SessionState::Listening => false,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc::{Sender, channel},
        thread,
        time::Duration,
    };

    use highdive_core::{
        command::Line,
        platform::{Hands, ManualClock},
        session::ListenMode,
    };
    use highdive_proto::{Nanos, UtteranceTiming};

    use super::*;
    use crate::{hands::run_hands, trace::read_trace};

    const PATIENCE: Duration = Duration::from_secs(10);

    /// What the fakes report back to the test.
    #[derive(Debug, PartialEq)]
    enum Seen {
        State(SessionState),
        Notice(Notice),
        Executed { epoch: u64, line: String },
        Listening(bool),
        Asked(String),
        Hearing(String, bool),
        Heard(String),
    }

    struct FakeHands(Sender<Seen>);

    impl Hands for FakeHands {
        fn execute(&mut self, epoch: Epoch, action: &Action) -> Outcome {
            let line = Line(action).to_string();
            let _ = self.0.send(Seen::Executed {
                epoch: epoch.0,
                line,
            });
            Outcome::Done
        }

        fn observe(&mut self) -> Result<Snapshot, String> {
            Err("the fake hands cannot see".to_owned())
        }
    }

    struct FakeEars(Sender<Seen>);

    impl Ears for FakeEars {
        fn start(&mut self) {
            let _ = self.0.send(Seen::Listening(true));
        }

        fn stop(&mut self) {
            let _ = self.0.send(Seen::Listening(false));
        }
    }

    struct FakeInterface {
        seen: Sender<Seen>,
        /// The answer to every confirmation, or `None` to leave it waiting.
        answer: Option<bool>,
        /// The state on reaching which it asks the session to finish.
        finish_on: Option<SessionState>,
    }

    impl Interface for FakeInterface {
        fn state_changed(&mut self, state: SessionState) -> Next {
            let _ = self.seen.send(Seen::State(state));
            if self.finish_on == Some(state) {
                Next::Finish
            } else {
                Next::Continue
            }
        }

        fn notify(&mut self, notice: &Notice) {
            let _ = self.seen.send(Seen::Notice(notice.clone()));
        }

        fn hearing(&mut self, text: &str, paused: bool) {
            let _ = self.seen.send(Seen::Hearing(text.to_owned(), paused));
        }

        fn heard(&mut self, text: &str) {
            let _ = self.seen.send(Seen::Heard(text.to_owned()));
        }

        fn confirm(
            &mut self,
            _id: ActionId,
            action: &Action,
            _risk: &Risk,
            _inbox: &Inbox,
        ) -> Option<bool> {
            let _ = self.seen.send(Seen::Asked(Line(action).to_string()));
            self.answer
        }
    }

    /// A running session wired to fakes.
    struct Rig {
        inbox: Inbox,
        seen: Receiver<Seen>,
        switch: Arc<KillSwitch>,
        armed: Arc<AtomicBool>,
        brain: thread::JoinHandle<Tracer>,
        hands: Option<thread::JoinHandle<()>>,
        /// The job queue's far end, kept open when no hands thread drains it
        /// so that a dispatched action stays in flight.
        idle_work: Option<Receiver<Job>>,
    }

    impl Rig {
        fn start(tracer: Tracer, answer: Option<bool>, with_hands: bool) -> Self {
            let Channels {
                inbox,
                messages,
                jobs,
                work,
            } = channels();
            let (seen_tx, seen) = channel();
            let switch = Arc::new(KillSwitch::new());
            let armed = Arc::new(AtomicBool::new(false));
            let brain = Brain {
                session: Session::new(ListenMode::Continuous, switch.current()),
                switch: Arc::clone(&switch),
                clock: Arc::new(ManualClock::new(Nanos::ZERO)),
                armed: Arc::clone(&armed),
                tracer,
                ears: Box::new(FakeEars(seen_tx.clone())),
                planner: Box::new(NoPlanner),
                interface: Box::new(FakeInterface {
                    seen: seen_tx.clone(),
                    answer,
                    finish_on: None,
                }),
            };
            let brain_inbox = inbox.clone();
            let brain = thread::spawn(move || brain.run(&messages, &brain_inbox, &jobs));
            let (hands, idle_work) = if with_hands {
                let hands_inbox = inbox.clone();
                let hands = thread::spawn(move || {
                    run_hands(
                        &mut FakeHands(seen_tx),
                        &work,
                        &hands_inbox,
                        &ManualClock::new(Nanos::ZERO),
                    );
                });
                (Some(hands), None)
            } else {
                (None, Some(work))
            };
            Self {
                inbox,
                seen,
                switch,
                armed,
                brain,
                hands,
                idle_work,
            }
        }

        fn hear(&self, text: &str) {
            let timing = UtteranceTiming {
                speech_started: Nanos::ZERO,
                speech_ended: Nanos::ZERO,
                endpointed: Nanos::ZERO,
                transcribed: Nanos::ZERO,
            };
            assert!(self.inbox.send(Event::Utterance {
                text: text.to_owned(),
                timing
            }));
        }

        /// Everything reported until `last` is seen, inclusive.
        fn until(&self, last: &Seen) -> Vec<Seen> {
            let mut all = Vec::new();
            loop {
                let seen = self
                    .seen
                    .recv_timeout(PATIENCE)
                    .expect("the session went quiet");
                let done = &seen == last;
                all.push(seen);
                if done {
                    return all;
                }
            }
        }

        fn stop(self) -> Tracer {
            self.inbox.shutdown();
            let tracer = self.brain.join().expect("the brain thread panicked");
            drop(self.idle_work);
            if let Some(hands) = self.hands {
                hands.join().expect("the hands thread panicked");
            }
            tracer
        }
    }

    #[test]
    fn a_spoken_command_reaches_the_hands_and_the_session_returns_to_listening() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("trace.jsonl");
        let rig = Rig::start(Tracer::to_file(&path).unwrap(), Some(false), true);

        assert!(rig.inbox.send(Event::ListenRequested));
        rig.until(&Seen::State(SessionState::Listening));
        rig.hear("Scroll down.");

        // The brain reports the state and the words, and the hands report
        // the action, from different threads, so only their presence and the
        // final state are defined here, not their relative order.
        let seen = rig.until(&Seen::State(SessionState::Listening));
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(
            seen.contains(&Seen::Heard("Scroll down.".to_owned())),
            "{seen:?}"
        );
        assert!(
            seen.contains(&Seen::State(SessionState::Acting)),
            "{seen:?}"
        );
        assert!(
            seen.contains(&Seen::Executed {
                epoch: 0,
                line: "scroll down 5".to_owned()
            }),
            "{seen:?}"
        );

        assert_eq!(rig.stop().finish().unwrap(), 0);
        let trace = read_trace(&path).unwrap();
        let rows = highdive_core::latency::utterances(&trace);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].response, highdive_core::latency::Response::Reflex);
    }

    #[test]
    fn the_monitor_is_armed_only_while_a_task_is_running() {
        let rig = Rig::start(Tracer::disabled(), Some(false), false);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.until(&Seen::State(SessionState::Listening));
        assert!(!rig.armed.load(Ordering::SeqCst));

        // No hands thread is running, so the action stays in flight.
        rig.hear("copy");
        rig.until(&Seen::State(SessionState::Acting));
        assert!(rig.armed.load(Ordering::SeqCst));

        let armed = Arc::clone(&rig.armed);
        let _ = rig.stop();
        assert!(
            !armed.load(Ordering::SeqCst),
            "stopping the brain disarms the monitor"
        );
    }

    #[test]
    fn saying_stop_advances_the_kill_switch_and_later_work_uses_the_new_epoch() {
        let rig = Rig::start(Tracer::disabled(), Some(false), true);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.until(&Seen::State(SessionState::Listening));

        rig.hear("stop");
        rig.hear("paste");
        let seen = rig.until(&Seen::State(SessionState::Listening));
        assert!(
            seen.contains(&Seen::Executed {
                epoch: 1,
                line: "key cmd+v".to_owned()
            }),
            "{seen:?}"
        );
        assert_eq!(rig.switch.current(), Epoch(1));
        let _ = rig.stop();
    }

    #[test]
    fn a_trip_the_session_never_heard_about_is_reconciled_before_the_next_event() {
        let rig = Rig::start(Tracer::disabled(), Some(false), true);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.until(&Seen::State(SessionState::Listening));

        // The input monitor trips the switch but its report is lost.
        rig.switch.trip();
        rig.hear("copy");
        let seen = rig.until(&Seen::State(SessionState::Listening));
        assert!(
            seen.contains(&Seen::Executed {
                epoch: 1,
                line: "key cmd+c".to_owned()
            }),
            "{seen:?}"
        );
        let _ = rig.stop();
    }

    #[test]
    fn without_a_planner_an_unknown_request_is_declined_with_a_reason() {
        let rig = Rig::start(Tracer::disabled(), Some(false), true);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.until(&Seen::State(SessionState::Listening));

        rig.hear("book me a flight to Lisbon");
        let seen = rig.until(&Seen::State(SessionState::Listening));
        assert!(
            seen.iter()
                .any(|seen| matches!(seen, Seen::Notice(Notice::PlanFailed { .. }))),
            "{seen:?}"
        );
        let _ = rig.stop();
    }

    #[test]
    fn a_consequential_action_runs_only_when_the_interface_approves() {
        for approve in [false, true] {
            let rig = Rig::start(Tracer::disabled(), Some(approve), true);
            assert!(rig.inbox.send(Event::ListenRequested));
            rig.until(&Seen::State(SessionState::Listening));

            rig.hear("quit");
            let seen = rig.until(&Seen::State(SessionState::Listening));
            assert!(
                seen.contains(&Seen::Asked("key cmd+q".to_owned())),
                "{seen:?}"
            );
            let executed = seen.contains(&Seen::Executed {
                epoch: 0,
                line: "key cmd+q".to_owned(),
            });
            assert_eq!(executed, approve, "{seen:?}");
            let _ = rig.stop();
        }
    }

    #[test]
    fn draining_lets_the_task_in_progress_finish_before_stopping() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("trace.jsonl");
        let rig = Rig::start(Tracer::to_file(&path).unwrap(), Some(false), true);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.hear("copy");
        rig.inbox.drain();

        let tracer = rig.brain.join().expect("the brain thread panicked");
        assert_eq!(tracer.finish().unwrap(), 0);
        let finished = read_trace(&path)
            .unwrap()
            .iter()
            .any(|entry| matches!(entry.record, Record::Event(Event::ActionFinished { .. })));
        assert!(
            finished,
            "the action's outcome was recorded before the brain stopped"
        );
        if let Some(hands) = rig.hands {
            hands.join().expect("the hands thread panicked");
        }
    }

    #[test]
    fn draining_does_not_wait_for_an_approval_nobody_may_give() {
        let rig = Rig::start(Tracer::disabled(), None, true);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.hear("quit");
        rig.until(&Seen::State(SessionState::Confirming));
        rig.inbox.drain();

        let tracer = rig.brain.join().expect("the brain thread panicked");
        assert_eq!(tracer.finish().unwrap(), 0);
        if let Some(hands) = rig.hands {
            hands.join().expect("the hands thread panicked");
        }
    }

    #[test]
    fn a_spoken_yes_approves_what_the_interface_left_waiting() {
        let rig = Rig::start(Tracer::disabled(), None, true);
        assert!(rig.inbox.send(Event::ListenRequested));
        rig.hear("quit");
        rig.until(&Seen::State(SessionState::Confirming));
        rig.hear("yes");
        let seen = rig.until(&Seen::State(SessionState::Listening));
        assert!(
            seen.contains(&Seen::Executed {
                epoch: 0,
                line: "key cmd+q".to_owned()
            }),
            "{seen:?}"
        );
        let _ = rig.stop();
    }

    #[test]
    fn a_trip_seen_between_two_events_is_told_to_the_session_before_the_second() {
        // Single-threaded, so the interleaving is exact: the switch advances
        // after the session has handled one event and before the next, with
        // no report of it ever reaching the inbox.
        let Channels {
            inbox,
            messages: _messages,
            jobs,
            work,
        } = channels();
        let (seen_tx, _seen) = channel();
        let switch = Arc::new(KillSwitch::new());
        let mut brain = Brain {
            session: Session::new(ListenMode::Continuous, switch.current()),
            switch: Arc::clone(&switch),
            clock: Arc::new(ManualClock::new(Nanos::ZERO)),
            armed: Arc::new(AtomicBool::new(false)),
            tracer: Tracer::disabled(),
            ears: Box::new(FakeEars(seen_tx.clone())),
            planner: Box::new(NoPlanner),
            interface: Box::new(FakeInterface {
                seen: seen_tx,
                answer: Some(false),
                finish_on: None,
            }),
        };
        let mut progress = Progress {
            told: switch.current(),
            draining: false,
        };
        let timing = UtteranceTiming {
            speech_started: Nanos::ZERO,
            speech_ended: Nanos::ZERO,
            endpointed: Nanos::ZERO,
            transcribed: Nanos::ZERO,
        };

        brain.receive(&mut progress, Event::ListenRequested, &inbox, &jobs);
        let tripped = switch.trip();
        assert_eq!(
            progress.told,
            Epoch(0),
            "handling an event does not tell the session about the trip"
        );

        let heard = Event::Utterance {
            text: "copy".to_owned(),
            timing,
        };
        brain.receive(&mut progress, heard, &inbox, &jobs);
        assert_eq!(progress.told, tripped);
        assert!(
            matches!(work.try_recv(), Ok(Job::Act { epoch, .. }) if epoch == tripped),
            "the action carries the generation the session was just told about"
        );
    }

    /// An interface that, when told the words of an utterance, notes which
    /// action the hands had been given by then.
    struct Witness {
        seen: Sender<Seen>,
        work: Receiver<Job>,
    }

    impl Interface for Witness {
        fn state_changed(&mut self, _state: SessionState) -> Next {
            Next::Continue
        }

        fn notify(&mut self, _notice: &Notice) {}

        fn hearing(&mut self, _text: &str, _paused: bool) {}

        fn heard(&mut self, text: &str) {
            while let Ok(job) = self.work.try_recv() {
                match job {
                    Job::Act { epoch, action, .. } => {
                        let _ = self.seen.send(Seen::Executed {
                            epoch: epoch.0,
                            line: Line(&action).to_string(),
                        });
                    }
                    Job::Observe { .. } => {}
                }
            }
            let _ = self.seen.send(Seen::Heard(text.to_owned()));
        }

        fn confirm(
            &mut self,
            _id: ActionId,
            _action: &Action,
            _risk: &Risk,
            _inbox: &Inbox,
        ) -> Option<bool> {
            Some(false)
        }
    }

    #[test]
    fn the_hands_are_given_a_built_in_command_before_the_interface_shows_its_words() {
        let Channels {
            inbox,
            messages: _messages,
            jobs,
            work,
        } = channels();
        let (seen_tx, seen) = channel();
        let switch = Arc::new(KillSwitch::new());
        let mut brain = Brain {
            session: Session::new(ListenMode::Continuous, switch.current()),
            switch: Arc::clone(&switch),
            clock: Arc::new(ManualClock::new(Nanos::ZERO)),
            armed: Arc::new(AtomicBool::new(false)),
            tracer: Tracer::disabled(),
            ears: Box::new(FakeEars(seen_tx.clone())),
            planner: Box::new(NoPlanner),
            interface: Box::new(Witness {
                seen: seen_tx,
                work,
            }),
        };
        let mut progress = Progress {
            told: switch.current(),
            draining: false,
        };
        let timing = UtteranceTiming {
            speech_started: Nanos::ZERO,
            speech_ended: Nanos::ZERO,
            endpointed: Nanos::ZERO,
            transcribed: Nanos::ZERO,
        };

        brain.receive(&mut progress, Event::ListenRequested, &inbox, &jobs);
        let heard = Event::Utterance {
            text: "copy".to_owned(),
            timing,
        };
        brain.receive(&mut progress, heard, &inbox, &jobs);

        let shown: Vec<Seen> = seen
            .try_iter()
            .filter(|seen| matches!(seen, Seen::Executed { .. } | Seen::Heard(_)))
            .collect();
        assert_eq!(
            shown,
            [
                Seen::Executed {
                    epoch: 0,
                    line: "key cmd+c".to_owned()
                },
                Seen::Heard("copy".to_owned()),
            ]
        );
    }

    #[test]
    fn an_action_fails_cleanly_when_the_hands_are_gone() {
        let Channels {
            inbox,
            messages,
            jobs,
            work,
        } = channels();
        drop(work);
        let (seen_tx, seen) = channel();
        let switch = Arc::new(KillSwitch::new());
        let brain = Brain {
            session: Session::new(ListenMode::Continuous, switch.current()),
            switch,
            clock: Arc::new(ManualClock::new(Nanos::ZERO)),
            armed: Arc::new(AtomicBool::new(false)),
            tracer: Tracer::disabled(),
            ears: Box::new(FakeEars(seen_tx.clone())),
            planner: Box::new(NoPlanner),
            interface: Box::new(FakeInterface {
                seen: seen_tx,
                answer: Some(false),
                finish_on: None,
            }),
        };
        let brain_inbox = inbox.clone();
        let brain = thread::spawn(move || brain.run(&messages, &brain_inbox, &jobs));

        assert!(inbox.send(Event::ListenRequested));
        let timing = UtteranceTiming {
            speech_started: Nanos::ZERO,
            speech_ended: Nanos::ZERO,
            endpointed: Nanos::ZERO,
            transcribed: Nanos::ZERO,
        };
        assert!(inbox.send(Event::Utterance {
            text: "copy".to_owned(),
            timing
        }));

        let failed = std::iter::from_fn(|| seen.recv_timeout(PATIENCE).ok())
            .any(|seen| matches!(seen, Seen::Notice(Notice::ActionFailed { .. })));
        assert!(failed);
        inbox.shutdown();
        let _ = brain.join().expect("the brain thread panicked");
    }

    #[test]
    fn an_interface_that_asks_to_finish_stops_the_brain_without_writing_to_its_inbox() {
        let Channels {
            inbox,
            messages,
            jobs,
            work: _work,
        } = channels();
        let (seen_tx, seen) = channel();
        let switch = Arc::new(KillSwitch::new());
        let brain = Brain {
            session: Session::new(ListenMode::Continuous, switch.current()),
            switch,
            clock: Arc::new(ManualClock::new(Nanos::ZERO)),
            armed: Arc::new(AtomicBool::new(false)),
            tracer: Tracer::disabled(),
            ears: Box::new(FakeEars(seen_tx.clone())),
            planner: Box::new(NoPlanner),
            interface: Box::new(FakeInterface {
                seen: seen_tx,
                answer: Some(false),
                finish_on: Some(SessionState::Listening),
            }),
        };
        // The inbox is full before the brain takes anything out, and a
        // producer refills every slot it frees, so a request the brain sent
        // itself through the inbox would wait for a slot that never comes.
        assert!(inbox.send(Event::ListenRequested));
        while inbox.offer(Event::SpeechStarted) {}
        let producer = {
            let inbox = inbox.clone();
            thread::spawn(move || while inbox.send(Event::SpeechStarted) {})
        };
        let brain_inbox = inbox.clone();
        let (done, finished) = channel();
        let brain = thread::spawn(move || {
            let tracer = brain.run(&messages, &brain_inbox, &jobs);
            let _ = done.send(());
            tracer
        });

        assert!(
            finished.recv_timeout(PATIENCE).is_ok(),
            "the brain is stuck: it never acted on the request to finish"
        );
        let _ = brain.join().expect("the brain thread panicked");
        drop(inbox);
        producer.join().expect("the producer thread panicked");
        let seen: Vec<Seen> = seen.try_iter().collect();
        assert!(
            seen.contains(&Seen::State(SessionState::Listening)),
            "{seen:?}"
        );
        assert_eq!(
            seen.last(),
            Some(&Seen::Listening(false)),
            "the microphone is closed on the way out"
        );
    }
}
