//! The planner the session talks to: a reasoning model behind an endpoint.
//!
//! The session asks for a plan only once an utterance is over. Everything a
//! plan needs that can be done sooner is done sooner, on threads of its own:
//!
//! * when someone starts to speak, the connection to the endpoint is opened
//!   (or, with warming, the screen is read and shown to the endpoint, and
//!   that reading is used for nothing else);
//! * when they pause on words that need a plan, the screen is read at that
//!   moment and the request is sent with it, and the answer is held back;
//! * when the utterance is declared over with those same words, the answer
//!   that is already arriving, made from the reading taken at the pause, is
//!   the one passed on.
//!
//! In every other case (no early answer, different words, a later step of a
//! task) the screen is read again when the request is made. Control numbers
//! in an answer refer to the reading it was made from, so no plan is made
//! from a reading older than the pause or the request it serves.
//!
//! The planner keeps no reading. Each goes only to the request it was taken
//! for, so after a request or a cancellation nothing is left that a later
//! call could reuse. Readings are taken one at a time, in the order they were
//! asked for, because the hands act on numbers from the newest reading they
//! took, and that must be the one the newest plan was made from.
//!
//! If the speaker goes on instead, the early request is dropped and a new one
//! is sent. Nothing from an answer reaches the session before it asks.

use std::{
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SendError, Sender},
    },
    thread,
};

use highdive_core::render;
use highdive_proto::{Event, PlanId};
use highdive_runtime::{Eyes, Inbox, PlanRequest, Planner};

use crate::{
    endpoint::{Endpoint, EndpointError},
    prompt::{self, Screen},
    transport::Transport,
    wire,
};

/// How far ahead of the speaker the planner may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Eagerness {
    /// As soon as someone starts to speak, have the endpoint read the
    /// instructions and the screen, so the request that follows finds that
    /// work done as far as the screen has not changed. The plan itself is
    /// always made from a reading of its own. Warming sends the screen and
    /// costs a request for every utterance, including the ones that turn out
    /// to need no model.
    pub warm: bool,
    /// Send the request when the speaker pauses instead of when the utterance
    /// is declared over. The request is wasted whenever the speaker goes on.
    pub speculate: bool,
}

impl Eagerness {
    /// What suits `endpoint`: always speculate, and warm only a model on this
    /// machine, where reading the screen early is free and stays private.
    #[must_use]
    pub fn suited_to(endpoint: &Endpoint) -> Self {
        Self {
            warm: endpoint.is_on_this_machine(),
            speculate: true,
        }
    }
}

/// One reading of the screen on its way to the request it was taken for.
type Reading = Receiver<Screen>;

/// A piece of a model's answer on its way to whoever asked.
#[derive(Debug)]
enum Answer {
    Text(String),
    Finished,
    Failed(String),
}

/// A request sent while the speaker paused, with its answer held back.
struct Speculation {
    utterance: String,
    answers: Receiver<Answer>,
    stop: Arc<AtomicBool>,
}

/// The answer being passed to the session.
struct Passing {
    /// What has arrived so far.
    text: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
}

/// Plans with a reasoning model of the user's choosing.
pub struct ModelPlanner {
    endpoint: Arc<Endpoint>,
    transport: Transport,
    eyes: Eyes,
    eagerness: Eagerness,
    instructions: Arc<str>,
    /// Where readings of the screen are asked for, once the thread that
    /// takes them has started.
    looking: Option<Sender<Sender<Screen>>>,
    speculation: Option<Speculation>,
    passing: Option<Passing>,
    /// What the earlier steps of the task in progress carried out.
    carried_out: Vec<String>,
}

impl ModelPlanner {
    /// A planner that asks `endpoint` and reads the screen through `eyes`.
    ///
    /// # Errors
    ///
    /// Returns an error if requests to the endpoint could not be sent safely.
    pub fn new(
        endpoint: Endpoint,
        eyes: Eyes,
        eagerness: Eagerness,
    ) -> Result<Self, EndpointError> {
        endpoint.validate()?;
        Ok(Self {
            endpoint: Arc::new(endpoint),
            transport: Transport::new(),
            eyes,
            eagerness,
            instructions: prompt::instructions().into(),
            looking: None,
            speculation: None,
            passing: None,
            carried_out: Vec::new(),
        })
    }

    /// Asks for the screen to be read now, after every reading asked for
    /// before it, and returns where the reading will arrive.
    fn look(&mut self) -> Reading {
        let (reply, reading) = mpsc::channel();
        let looking = match self.looking.take() {
            Some(looking) => Ok(looking),
            None => self.start_looking(),
        };
        let failed = match looking {
            Ok(looking) => match looking.send(reply) {
                Ok(()) => {
                    self.looking = Some(looking);
                    return reading;
                }
                // The thread that reads has gone; the next look starts another.
                Err(SendError(reply)) => reply.send(Err(STOPPED.to_owned())),
            },
            Err(problem) => reply.send(Err(problem)),
        };
        if failed.is_err() {
            // The reading is returned below, so this cannot happen.
        }
        reading
    }

    /// Starts the thread that reads the screen.
    fn start_looking(&self) -> Result<Sender<Sender<Screen>>, String> {
        let (looking, looks) = mpsc::channel();
        let eyes = self.eyes.clone();
        spawn("highdive-eyes", move || watch(&eyes, &looks)).map(|()| looking)
    }

    /// Gets the endpoint ready for the request that may follow, on a thread
    /// of its own: with warming, shows it the instructions and a reading of
    /// the screen taken for that alone; without, only opens a connection.
    fn get_ready(&mut self) {
        let warm_with = self.eagerness.warm.then(|| self.look());
        let (transport, endpoint) = (self.transport.clone(), Arc::clone(&self.endpoint));
        let instructions = Arc::clone(&self.instructions);
        let started = spawn("highdive-ready", move || {
            let ready = match warm_with {
                Some(reading) => {
                    let screen = prompt::screen(&taken(&reading));
                    transport.warm(&wire::warm(&endpoint, &instructions, &screen))
                }
                None => transport.open(&endpoint.base_url),
            };
            if ready.is_err() {
                // Getting ready early only saves time. The request itself
                // reports whatever is wrong with the endpoint.
            }
        });
        if started.is_err() {
            // As above: nothing depends on getting ready.
        }
    }

    /// Sends a plan request on a thread of its own. The answer arrives
    /// through the returned channel until `stop` is set.
    fn ask(&self, reading: Reading, utterance: &str, stop: &Arc<AtomicBool>) -> Receiver<Answer> {
        let (answers, receiver) = mpsc::channel();
        let (transport, endpoint) = (self.transport.clone(), Arc::clone(&self.endpoint));
        let instructions = Arc::clone(&self.instructions);
        let request = prompt::request(utterance, &self.carried_out);
        let (stop, failed) = (Arc::clone(stop), answers.clone());
        let started = spawn("highdive-planner", move || {
            let screen = prompt::screen(&taken(&reading));
            let outgoing = wire::plan(&endpoint, &instructions, &screen, &request);
            let stopped = || stop.load(Ordering::SeqCst);
            let outcome = transport.stream(endpoint.wire, &outgoing, &stopped, &mut |text| {
                if answers.send(Answer::Text(text)).is_err() {
                    // Nobody is waiting for this answer any more.
                    stop.store(true, Ordering::SeqCst);
                }
            });
            let last = outcome.map_or_else(Answer::Failed, |()| Answer::Finished);
            if answers.send(last).is_err() {
                // As above: the answer was abandoned.
            }
        });
        if let Err(problem) = started
            && failed.send(Answer::Failed(problem)).is_err()
        {
            // The receiver is returned below, so this cannot happen.
        }
        receiver
    }

    fn drop_speculation(&mut self) {
        if let Some(speculation) = self.speculation.take() {
            speculation.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Stops passing on the previous answer and notes what it carried out.
    fn close_step(&mut self) {
        if let Some(passing) = self.passing.take() {
            passing.stop.store(true, Ordering::SeqCst);
            let answer = lock(&passing.text).clone();
            self.carried_out.extend(prompt::carried_out(&answer));
        }
    }
}

impl Planner for ModelPlanner {
    fn prepare(&mut self) {
        self.drop_speculation();
        self.get_ready();
    }

    fn anticipate(&mut self, utterance: &str) {
        if !self.eagerness.speculate {
            return;
        }
        self.drop_speculation();
        // Read now, at the pause: a reading taken when the speaker began is
        // seconds old by the time its plan is carried out.
        let reading = self.look();
        let stop = Arc::new(AtomicBool::new(false));
        let answers = self.ask(reading, utterance, &stop);
        self.speculation = Some(Speculation {
            utterance: utterance.to_owned(),
            answers,
            stop,
        });
    }

    fn request(&mut self, request: PlanRequest<'_>, inbox: &Inbox) -> Result<(), String> {
        self.close_step();
        let first_step = request.step == 0;
        if first_step {
            self.carried_out.clear();
        }

        let (answers, stop) = match self.speculation.take() {
            Some(early) if first_step && early.utterance == request.utterance => {
                (early.answers, early.stop)
            }
            other => {
                if let Some(early) = other {
                    early.stop.store(true, Ordering::SeqCst);
                }
                let reading = self.look();
                let stop = Arc::new(AtomicBool::new(false));
                (self.ask(reading, request.utterance, &stop), stop)
            }
        };

        let text = Arc::new(Mutex::new(String::new()));
        self.passing = Some(Passing {
            text: Arc::clone(&text),
            stop: Arc::clone(&stop),
        });
        let (plan, inbox) = (request.plan, inbox.clone());
        spawn("highdive-plan", move || {
            pass_on(&answers, &stop, &text, plan, &inbox);
        })
    }

    fn cancel(&mut self) {
        self.drop_speculation();
        // The text stays: if the task goes on to another step, what this
        // answer carried out is part of what the model is told.
        if let Some(passing) = &self.passing {
            passing.stop.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for ModelPlanner {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl fmt::Debug for ModelPlanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelPlanner")
            .field("endpoint", &self.endpoint)
            .field("eagerness", &self.eagerness)
            .finish_non_exhaustive()
    }
}

/// What a reading is when the session ends before it could be taken.
const STOPPED: &str = "the session is ending";

/// Reads the screen for whoever asks, one reading at a time and in the order
/// asked, until the planner goes away.
///
/// The hands keep only their newest reading and act on control numbers from
/// it, so two readings taken out of order would leave a plan's numbers
/// pointing into the wrong one.
fn watch(eyes: &Eyes, looks: &Receiver<Sender<Screen>>) {
    for reply in looks {
        let screen = eyes.observe().map(|snapshot| render::render(&snapshot));
        if reply.send(screen).is_err() {
            // Nobody waits for this reading any more.
        }
    }
}

/// Waits for `reading` to be taken.
fn taken(reading: &Reading) -> Screen {
    reading.recv().unwrap_or_else(|_| Err(STOPPED.to_owned()))
}

/// Passes an answer to the session as it arrives, under the plan it answers.
fn pass_on(
    answers: &Receiver<Answer>,
    stop: &AtomicBool,
    text: &Mutex<String>,
    plan: PlanId,
    inbox: &Inbox,
) {
    for answer in answers {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let event = match answer {
            Answer::Text(piece) => {
                lock(text).push_str(&piece);
                Event::PlanChunk { plan, text: piece }
            }
            Answer::Finished => Event::PlanFinished { plan },
            Answer::Failed(message) => Event::PlanFailed { plan, message },
        };
        if !inbox.send(event) {
            break;
        }
    }
}

/// Runs `work` on a named thread.
fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), String> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .map(drop)
        .map_err(|error| format!("could not start a thread for the planner: {error}"))
}

/// Locks `mutex`. A thread that panicked while holding it left a value that
/// is still whole, because every write here is a single assignment or append.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
