//! `highdive listen`: the voice loop.
//!
//! Audio goes in, actions come out, and every step in between is recorded.
//! The threads are the ones the runtime describes: the ears recognize speech,
//! the brain owns the session, and this thread, the main one, is the hands,
//! because the platform layer must act from the thread that created it.
//!
//! A request that is not a built-in command goes to the reasoning model named
//! with `--model`. A session that is not live may still let that model read
//! the screen, but never acts.
//!
//! Standard output carries the actions and the final latency table; the
//! running commentary goes to standard error.

use std::{
    env, fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::AtomicBool,
        mpsc::{self, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context as _, anyhow};
use clap::{Args, ValueEnum};
use highdive_core::{
    command::Line,
    kill::KillSwitch,
    platform::{Clock, Hands},
    session::{ListenMode, Session},
};
use highdive_planner::{Credential, Eagerness, Endpoint, ModelPlanner, Wire};
use highdive_proto::{
    Action, ActionId, Epoch, Event, Notice, Outcome, Risk, SessionState, Snapshot,
};
use highdive_runtime::{
    Brain, Channels, Ears, Eyes, Inbox, Interface, Job, MonotonicClock, Next, NoPlanner, Planner,
    Tracer, channels, read_trace, run_hands,
};
use highdive_speech::{
    AudioSource, Control, Endpointing, Listened, Paced, Recording, SpeechError, SpeechModel,
    StreamingRecognizer, Switch, listen,
};
use serde_json::{Map, Value};

use super::{reflex::describe, replay::write_trace_report};

/// Silence played around a recording, standing in for an open microphone.
/// What follows it outlasts the longest wait for the end of an utterance,
/// so the last one in the recording is always finished.
const LEAD_IN: Duration = Duration::from_millis(500);
const LEAD_OUT: Duration = Duration::from_millis(2_000);

/// Arguments of `highdive listen`.
#[derive(Debug, Args)]
pub(crate) struct Request {
    /// Play this WAV recording, in real time, instead of opening the microphone.
    #[arg(long, value_name = "FILE")]
    recording: Option<PathBuf>,
    /// Carry the actions out. Without this they are only printed.
    #[arg(long, conflicts_with = "recording")]
    live: bool,
    /// Directory holding the speech models.
    #[arg(long, value_name = "DIRECTORY", default_value = "models")]
    models: PathBuf,
    /// Silence that ends a request for the reasoning model. Shorter answers
    /// sooner but splits a request spoken with a pause in it. Built-in
    /// commands have their own shorter waits.
    #[arg(long, value_name = "MILLISECONDS", default_value_t = 700)]
    silence: u32,
    /// Record the session to this file and print where the time went. The
    /// record includes the names of the controls on screen each time the
    /// screen is read.
    #[arg(long, value_name = "FILE")]
    trace: Option<PathBuf>,
    /// Stop after this many seconds. Without it, a microphone session runs
    /// until Ctrl-C.
    #[arg(long = "for", value_name = "SECONDS")]
    limit: Option<u32>,
    #[command(flatten)]
    reasoning: Reasoning,
}

/// The reasoning model that plans requests which are not built-in commands.
#[derive(Debug, Args)]
#[command(next_help_heading = "Reasoning model")]
struct Reasoning {
    /// The reasoning model, as the endpoint names it. Without one, only
    /// built-in voice commands work.
    #[arg(long, value_name = "NAME", env = "HIGHDIVE_MODEL")]
    model: Option<String>,
    /// The dialect the endpoint speaks.
    #[arg(
        long,
        value_enum,
        env = "HIGHDIVE_PROVIDER",
        default_value_t = Provider::OpenAi,
        requires = "model"
    )]
    provider: Provider,
    /// Where the endpoint is. Defaults to a local Ollama for `openai` and to
    /// Anthropic's own service for `anthropic`.
    #[arg(
        long,
        value_name = "URL",
        env = "HIGHDIVE_BASE_URL",
        requires = "model"
    )]
    base_url: Option<String>,
    /// The environment variable that holds the API key. The key itself is
    /// never taken from the command line. Anthropic's own service also finds
    /// it in `ANTHROPIC_API_KEY`, or else takes a sign-in token from
    /// `ANTHROPIC_AUTH_TOKEN` (set it from `ant auth print-credentials
    /// --access-token` after `ant auth login`).
    #[arg(
        long,
        value_name = "NAME",
        default_value = DEFAULT_KEY_VARIABLE,
        requires = "model"
    )]
    api_key_env: String,
    /// A JSON object merged into the body of every request, for whatever the
    /// provider needs, for example '{"temperature": 0}'.
    #[arg(
        long = "request",
        value_name = "JSON",
        value_parser = request_fields,
        requires = "model"
    )]
    extra: Option<Map<String, Value>>,
    /// Ask the model only once an utterance is over, never while the speaker
    /// pauses.
    #[arg(long, requires = "model")]
    no_speculation: bool,
    /// Whether to show the model the screen as soon as someone starts to
    /// speak. `auto` does it only for a model on this machine.
    #[arg(
        long,
        value_enum,
        value_name = "WHEN",
        default_value_t = Warm::Auto,
        requires = "model"
    )]
    warm: Warm,
}

/// The dialect a reasoning endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Provider {
    /// Chat completions, as spoken by Ollama, LM Studio, llama.cpp and most
    /// hosted providers.
    #[value(name = "openai")]
    OpenAi,
    /// Anthropic's Messages API.
    Anthropic,
}

impl Provider {
    const fn wire(self) -> Wire {
        match self {
            Self::OpenAi => Wire::OpenAi,
            Self::Anthropic => Wire::Anthropic,
        }
    }
}

/// When the model is shown the screen ahead of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Warm {
    /// Only when the model runs on this machine.
    Auto,
    /// Always, which sends the screen for every utterance.
    Always,
    /// Never.
    Never,
}

/// The variable `--api-key-env` names when it is not given.
const DEFAULT_KEY_VARIABLE: &str = "HIGHDIVE_API_KEY";

/// Where Anthropic's own tools keep its key.
const ANTHROPIC_KEY_VARIABLE: &str = "ANTHROPIC_API_KEY";

/// Where Anthropic's own tools look for a sign-in token.
const ANTHROPIC_TOKEN_VARIABLE: &str = "ANTHROPIC_AUTH_TOKEN";

impl Reasoning {
    /// The endpoint that serves `model`, with its credential found through
    /// `lookup`.
    fn endpoint(&self, model: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Endpoint {
        let wire = self.provider.wire();
        let base_url = self
            .base_url
            .clone()
            .unwrap_or_else(|| wire.default_base_url().to_owned());
        Endpoint {
            wire,
            credential: credential(&self.api_key_env, wire, &base_url, lookup),
            base_url,
            model: model.to_owned(),
            extra: self.extra.clone().unwrap_or_default(),
        }
    }

    /// How far ahead of the speaker the planner for `endpoint` may run.
    fn eagerness(&self, endpoint: &Endpoint) -> Eagerness {
        let suited = Eagerness::suited_to(endpoint);
        Eagerness {
            warm: match self.warm {
                Warm::Auto => suited.warm,
                Warm::Always => true,
                Warm::Never => false,
            },
            speculate: suited.speculate && !self.no_speculation,
        }
    }

    /// The planner for this session: the configured model, or none.
    ///
    /// `jobs` is borrowed, not kept: the planner's eyes hold the only extra
    /// sender, and they go when the brain that owns the planner does, which
    /// is what lets the hands' loop end.
    fn planner(&self, jobs: &SyncSender<Job>) -> anyhow::Result<Box<dyn Planner>> {
        let Some(model) = &self.model else {
            return Ok(Box::new(NoPlanner));
        };
        let endpoint = self.endpoint(model, &|name| env::var(name).ok());
        let eagerness = self.eagerness(&endpoint);
        let introduction = introduction(model, &endpoint);
        let planner = ModelPlanner::new(endpoint, Eyes::new(jobs), eagerness)?;
        narrate(format_args!("{introduction}"));
        Ok(Box::new(planner))
    }
}

/// The line that says which model a session asks. It says whether a
/// credential is set, and never what it is or which kind.
fn introduction(model: &str, endpoint: &Endpoint) -> String {
    let credential = if endpoint.credential.is_set() {
        "credential set"
    } else {
        "no credential"
    };
    format!("reasoning: {model} at {} ({credential})", endpoint.base_url)
}

/// The credential for an endpoint, read with `lookup`.
///
/// The variable named `named` holds an API key. Anthropic's own service may
/// also use the variables Anthropic's tools keep a key in and, failing both,
/// a sign-in token in. A variable that is set but empty counts as unset. No
/// other variable is ever read, so a credential only reaches an endpoint its
/// owner chose.
fn credential(
    named: &str,
    wire: Wire,
    base_url: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Credential {
    let read = |name: &str| lookup(name).filter(|value| !value.is_empty());
    if let Some(key) = read(named) {
        return Credential::ApiKey(key);
    }
    let anthropic_itself = wire == Wire::Anthropic
        && base_url.trim_end_matches('/') == Wire::Anthropic.default_base_url();
    if !anthropic_itself {
        return Credential::None;
    }
    read(ANTHROPIC_KEY_VARIABLE).map_or_else(
        || read(ANTHROPIC_TOKEN_VARIABLE).map_or(Credential::None, Credential::Bearer),
        Credential::ApiKey,
    )
}

/// Parses `--request`, which must be a JSON object.
fn request_fields(text: &str) -> Result<Map<String, Value>, String> {
    const EXAMPLE: &str = r#"for example --request '{"temperature": 0, "max_tokens": 1024}'"#;
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("this is not valid JSON ({error}); pass an object, {EXAMPLE}"))?;
    if let Value::Object(fields) = value {
        Ok(fields)
    } else {
        Err(format!(
            "the fields to add to every request must be a JSON object, {EXAMPLE}"
        ))
    }
}

/// Runs a voice session until its audio ends or the user stops it.
pub(crate) fn run(request: &Request, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let clock = Arc::new(MonotonicClock::start());
    let switch = Arc::new(KillSwitch::new());
    let armed = Arc::new(AtomicBool::new(false));
    let Channels {
        inbox,
        messages,
        jobs,
        work,
    } = channels();

    let planner = request.reasoning.planner(&jobs)?;
    let model = SpeechModel::in_directory(&request.models)?;
    let endpointing = Endpointing {
        request_silence: Duration::from_millis(u64::from(request.silence)),
        ..Endpointing::default()
    };
    let tracer = match &request.trace {
        Some(path) => Tracer::to_file(path)?,
        None => Tracer::disabled(),
    };
    let mut machine = machine(request, &switch, &armed, &clock, &inbox)?;
    let ears = EarsThread::spawn(
        request.recording.clone(),
        model,
        endpointing,
        Arc::clone(&clock),
        inbox.clone(),
    )?;

    // The timer and the hands read the same clock as the session.
    let own_clock = Arc::clone(&clock);
    let session_clock: Arc<dyn Clock> = clock;
    let brain = Brain {
        session: Session::new(ListenMode::Continuous, switch.current()),
        switch,
        clock: session_clock,
        armed,
        tracer,
        ears: Box::new(EarSwitch(ears.control.clone())),
        planner,
        interface: Box::new(Terminal),
    };
    let brain_inbox = inbox.clone();
    let brain = thread::Builder::new()
        .name("highdive-brain".to_owned())
        .spawn(move || brain.run(&messages, &brain_inbox, &jobs))?;

    let interrupted = inbox.clone();
    ctrlc::set_handler(move || interrupted.drain())
        .context("could not arrange for Ctrl-C to end the session")?;
    if let Some(seconds) = request.limit {
        stop_after(
            Duration::from_secs(u64::from(seconds)),
            Arc::clone(&own_clock),
            inbox.clone(),
        )?;
    }

    anyhow::ensure!(
        inbox.send(Event::ListenRequested),
        "the session stopped before it started"
    );
    {
        let reach = match machine.as_mut().map(platform::Machine::hands) {
            None => Reach::Nothing,
            Some(hands) if request.live => Reach::Act(hands),
            Some(hands) => Reach::Look(hands),
        };
        run_hands(
            &mut Narrated {
                reach,
                out: &mut *out,
            },
            &work,
            &inbox,
            own_clock.as_ref(),
        );
    }

    let tracer = brain
        .join()
        .map_err(|_| anyhow!("the session thread panicked"))?;
    let listened = ears.finish();
    let recorded = tracer.finish();
    // How the session went is told before any error, because a session the
    // microphone ended is exactly the one whose numbers are wanted.
    writeln!(out)?;
    if let Ok(listened) = &listened {
        writeln!(out, "{}", KeptUp(listened))?;
    }
    if let (Some(path), Ok(dropped)) = (&request.trace, &recorded) {
        writeln!(out)?;
        write_trace_report(&read_trace(path)?, out)?;
        writeln!(out)?;
        writeln!(out, "trace written to {}", path.display())?;
        if *dropped > 0 {
            writeln!(
                out,
                "{dropped} entries were dropped because the trace writer fell behind"
            )?;
        }
    }
    let listened = listened?;
    recorded?;
    match listened.failure {
        Some(failure) => Err(anyhow::Error::new(failure).context("listening stopped")),
        None => Ok(ExitCode::SUCCESS),
    }
}

/// The part of this machine the session may use, on the main thread.
///
/// A live session must be able to act. Any other session may only look, and
/// only a model ever asks to: without one, the screen is left alone.
fn machine(
    request: &Request,
    switch: &Arc<KillSwitch>,
    armed: &Arc<AtomicBool>,
    clock: &Arc<MonotonicClock>,
    inbox: &Inbox,
) -> anyhow::Result<Option<platform::Machine>> {
    if request.live {
        return platform::Machine::live(switch, armed, clock, inbox).map(Some);
    }
    if request.reasoning.model.is_none() {
        return Ok(None);
    }
    Ok(platform::Machine::looking(switch, clock)
        .map_err(|reason| narrate(format_args!("the model cannot see the screen: {reason}")))
        .ok())
}

/// Ends the session once `limit` has passed, letting the task in progress finish.
fn stop_after(limit: Duration, clock: Arc<MonotonicClock>, inbox: Inbox) -> io::Result<()> {
    thread::Builder::new()
        .name("highdive-timer".to_owned())
        .spawn(move || {
            let until = clock.now().after(limit);
            loop {
                let now = clock.now();
                if now >= until {
                    break;
                }
                thread::park_timeout(until.since(now));
            }
            inbox.drain();
        })?;
    Ok(())
}

/// Writes a line of commentary to standard error.
fn narrate(message: fmt::Arguments<'_>) {
    if writeln!(io::stderr().lock(), "{message}").is_err() {
        // Standard error is closed; commentary has nowhere to go.
    }
}

/// The thread that turns audio into events.
struct EarsThread {
    control: Control,
    thread: JoinHandle<Listened>,
}

/// Asks the brain to finish when the ears thread ends, however it ends,
/// unwinding from a panic included. The audio is over either way, and
/// nothing else would ever tell the session so.
struct FinishOnExit(Inbox);

impl Drop for FinishOnExit {
    fn drop(&mut self) {
        self.0.drain();
    }
}

impl EarsThread {
    /// Starts the thread and waits until the models are loaded and the audio
    /// source is open, so that a missing model or microphone is reported
    /// before the session starts.
    fn spawn(
        recording: Option<PathBuf>,
        model: SpeechModel,
        endpointing: Endpointing,
        clock: Arc<MonotonicClock>,
        inbox: Inbox,
    ) -> anyhow::Result<Self> {
        let switch = Switch::new();
        let (ready, loaded) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("highdive-ears".to_owned())
            .spawn({
                let switch = switch.clone();
                move || {
                    let _finish = FinishOnExit(inbox.clone());
                    platform::prioritize();
                    hear(
                        recording.as_deref(),
                        &model,
                        endpointing,
                        clock.as_ref(),
                        &switch,
                        &inbox,
                        &ready,
                    )
                }
            })?;
        loaded
            .recv()
            .context("the listening thread stopped while starting")??;
        Ok(Self {
            control: Control::new(switch, thread.thread().clone()),
            thread,
        })
    }

    /// Ends listening and reports how it went. Fails only if the thread
    /// panicked; a failure of the audio is inside the report.
    fn finish(self) -> anyhow::Result<Listened> {
        self.control.finish();
        self.thread
            .join()
            .map_err(|_| anyhow!("the listening thread panicked"))
    }
}

/// The body of the ears thread.
fn hear(
    recording: Option<&Path>,
    model: &SpeechModel,
    endpointing: Endpointing,
    clock: &dyn Clock,
    switch: &Switch,
    inbox: &Inbox,
    ready: &Sender<Result<(), SpeechError>>,
) -> Listened {
    let prepared = prepare(recording, model, endpointing, clock);
    let (mut source, mut recognizer) = match prepared {
        Ok(prepared) if ready.send(Ok(())).is_ok() => prepared,
        Ok(_) => return Listened::default(),
        Err(error) => {
            if ready.send(Err(error)).is_err() {
                // The starter is waiting on this channel. If it has gone, so
                // has the session, and there is no one left to tell.
            }
            return Listened::default();
        }
    };
    listen(
        source.as_mut(),
        &mut recognizer,
        clock,
        switch,
        &mut |event| {
            if !inbox.send(event) {
                // The brain has stopped; this loop ends when it is told to finish.
            }
        },
    )
}

fn prepare<'a>(
    recording: Option<&Path>,
    model: &SpeechModel,
    endpointing: Endpointing,
    clock: &'a dyn Clock,
) -> Result<(Box<dyn AudioSource + 'a>, StreamingRecognizer), SpeechError> {
    let recognizer = StreamingRecognizer::load(model, endpointing, 2)?;
    let source: Box<dyn AudioSource + 'a> = match recording {
        Some(path) => {
            let recording = Recording::open(path)?.with_silence(LEAD_IN, LEAD_OUT);
            Box::new(Paced::new(recording, clock))
        }
        None => platform::microphone()?,
    };
    Ok((source, recognizer))
}

/// Lets the brain open and close the microphone.
struct EarSwitch(Control);

impl Ears for EarSwitch {
    fn start(&mut self) {
        self.0.start();
    }

    fn stop(&mut self) {
        self.0.stop();
    }
}

/// Shows the session in a terminal.
struct Terminal;

impl Interface for Terminal {
    fn state_changed(&mut self, state: SessionState) -> Next {
        // A terminal session is always listening; once it is not, it is over.
        if state == SessionState::Idle {
            narrate(format_args!("stopped"));
            Next::Finish
        } else {
            Next::Continue
        }
    }

    fn notify(&mut self, notice: &Notice) {
        narrate(format_args!("{}", NoticeText(notice)));
    }

    fn hearing(&mut self, text: &str, paused: bool) {
        narrate(format_args!(
            "{} {text}",
            if paused { "paused: " } else { "hearing:" }
        ));
    }

    fn heard(&mut self, text: &str) {
        narrate(format_args!("heard: {text}"));
    }

    /// Asks out loud; the session takes a spoken yes or no as the answer.
    fn confirm(
        &mut self,
        _id: ActionId,
        action: &Action,
        risk: &Risk,
        _inbox: &Inbox,
    ) -> Option<bool> {
        narrate(format_args!("{}", Waiting { action, risk }));
        None
    }
}

/// An action waiting for approval, and how to give it, as one line.
struct Waiting<'a> {
    action: &'a Action,
    risk: &'a Risk,
}

impl fmt::Display for Waiting<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "waiting: `{}` needs your approval ({}); say \"yes\" to run it or \"no\" to skip it",
            Line(self.action),
            describe(self.risk)
        )
    }
}

/// Whether the listening loop kept up with real time, as one line.
struct KeptUp<'a>(&'a Listened);

impl fmt::Display for KeptUp<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Listened {
            audio,
            worst_backlog,
            dropped,
            overloads,
            failure: _,
        } = self.0;
        write!(
            f,
            "audio: {:.1} s heard, never more than {:.0} ms behind, ",
            audio.as_secs_f64(),
            worst_backlog.as_secs_f64() * 1_000.0
        )?;
        if dropped.is_zero() {
            f.write_str("nothing dropped")?;
        } else {
            write!(
                f,
                "{:.0} ms DROPPED because recognition fell behind",
                dropped.as_secs_f64() * 1_000.0
            )?;
        }
        match overloads {
            0 => Ok(()),
            1 => {
                f.write_str(", 1 OVERLOAD: the audio system could not keep up with the device once")
            }
            count => write!(
                f,
                ", {count} OVERLOADS: the audio system could not keep up with the device"
            ),
        }
    }
}

/// A notice as a line of commentary.
struct NoticeText<'a>(&'a Notice);

impl fmt::Display for NoticeText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Notice::Say { text } => write!(f, "{text}"),
            Notice::Ask { question } => write!(f, "question: {question}"),
            Notice::Finished {
                summary: Some(summary),
            } => write!(f, "done: {summary}"),
            Notice::Finished { summary: None } => f.write_str("done"),
            Notice::Busy => f.write_str("busy: still working on the previous request"),
            Notice::Denied { action, risk } => {
                write!(f, "refused: `{}` ({})", Line(action), describe(risk))
            }
            Notice::Declined => f.write_str("not run"),
            Notice::ActionFailed { message } => write!(f, "failed: {message}"),
            Notice::InvalidCommand { message } => write!(f, "invalid command: {message}"),
            Notice::PlanFailed { message } => write!(f, "no plan: {message}"),
            Notice::OutOfSteps { limit } => {
                write!(
                    f,
                    "stopped: still not finished after looking at the screen {limit} times"
                )
            }
            Notice::Incomplete { heard } => {
                write!(f, "incomplete: {heard:?}, so nothing was done")
            }
            Notice::Unclear { heard } => write!(f, "unclear: {heard:?}, so nothing was done"),
            Notice::AudioLost { millis: 0 } => f.write_str(
                "audio lost: the microphone was interrupted, so anything said just then was not heard; say it again",
            ),
            Notice::AudioLost { millis } => write!(
                f,
                "audio lost: {millis} ms of sound never reached recognition, so anything said then was not heard; say it again"
            ),
        }
    }
}

/// How far a session may reach into the machine.
enum Reach<'a> {
    /// It can neither read the screen nor act.
    Nothing,
    /// It may read the screen through these hands, but never act with them.
    Look(&'a mut dyn Hands),
    /// It may read the screen and act.
    Act(&'a mut dyn Hands),
}

/// Hands that report every action on the way through.
///
/// Unless it may act, it reports what would have been done and does nothing.
struct Narrated<'a> {
    reach: Reach<'a>,
    out: &'a mut dyn Write,
}

impl Hands for Narrated<'_> {
    fn execute(&mut self, epoch: Epoch, action: &Action) -> Outcome {
        let (outcome, verb) = match &mut self.reach {
            Reach::Nothing | Reach::Look(_) => (Outcome::Done, "would run"),
            Reach::Act(hands) => {
                let outcome = hands.execute(epoch, action);
                let verb = match &outcome {
                    Outcome::Done => "ran",
                    Outcome::Cancelled => "cancelled",
                    Outcome::Failed { .. } => "failed",
                };
                (outcome, verb)
            }
        };
        match writeln!(self.out, "{verb}: {}", Line(action)).and_then(|()| self.out.flush()) {
            Ok(()) => outcome,
            Err(error) => Outcome::Failed {
                message: format!("could not report the action: {error}"),
            },
        }
    }

    fn observe(&mut self) -> Result<Snapshot, String> {
        match &mut self.reach {
            Reach::Look(hands) | Reach::Act(hands) => hands.observe(),
            Reach::Nothing => Err("this session cannot read the screen".to_owned()),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::{Arc, atomic::AtomicBool};

    use anyhow::Context as _;
    use highdive_core::{
        kill::KillSwitch,
        platform::{Clock, Hands},
    };
    use highdive_macos::{hands::MacHands, monitor::InputMonitor, permission};
    use highdive_proto::Event;
    use highdive_runtime::{Inbox, MonotonicClock};
    use highdive_speech::{AudioSource, Microphone, SpeechError};

    /// This Mac, as far as a session may reach into it.
    ///
    /// The hands can both read the screen and act; whether they may act is
    /// decided by whoever is given them.
    pub(super) struct Machine {
        hands: MacHands,
        /// Only a session that acts needs to notice the user taking over.
        _monitor: Option<InputMonitor>,
    }

    impl Machine {
        /// What a live session needs: hands, and a watch on the user's input.
        ///
        /// Must run on the main thread, where the keyboard layout can be read.
        pub(super) fn live(
            switch: &Arc<KillSwitch>,
            armed: &Arc<AtomicBool>,
            clock: &Arc<MonotonicClock>,
            inbox: &Inbox,
        ) -> anyhow::Result<Self> {
            anyhow::ensure!(
                permission::accessibility_granted(),
                "live actions need the Accessibility permission; run `highdive doctor` to see how to grant it"
            );
            let shared: Arc<dyn Clock> = Arc::<MonotonicClock>::clone(clock);
            let hands = MacHands::new(Arc::clone(switch), Arc::clone(&shared))?;
            let reports = inbox.clone();
            let monitor = InputMonitor::start(
                Arc::clone(switch),
                Arc::clone(armed),
                shared,
                Box::new(move |epoch, cause| {
                    if !reports.offer(Event::Interrupted { epoch, cause }) {
                        // The inbox is full. The kill switch has already
                        // advanced, and the brain checks it before every event.
                    }
                }),
            )
            .context("a live session must be able to notice when you take over")?;
            Ok(Self {
                hands,
                _monitor: Some(monitor),
            })
        }

        /// Hands for a session that only reads the screen, if macOS lets it.
        ///
        /// Must run on the main thread, like [`Self::live`].
        ///
        /// # Errors
        ///
        /// Returns why the screen cannot be read.
        pub(super) fn looking(
            switch: &Arc<KillSwitch>,
            clock: &Arc<MonotonicClock>,
        ) -> Result<Self, String> {
            if !permission::accessibility_granted() {
                return Err("reading it needs the Accessibility permission; run `highdive doctor` to see how to grant it".to_owned());
            }
            let shared: Arc<dyn Clock> = Arc::<MonotonicClock>::clone(clock);
            let hands =
                MacHands::new(Arc::clone(switch), shared).map_err(|error| error.to_string())?;
            Ok(Self {
                hands,
                _monitor: None,
            })
        }

        pub(super) fn hands(&mut self) -> &mut dyn Hands {
            &mut self.hands
        }
    }

    pub(super) fn microphone() -> Result<Box<dyn AudioSource>, SpeechError> {
        Ok(Box::new(Microphone::open(std::thread::current())?))
    }

    /// Asks macOS to treat the calling thread as work the user is waiting on.
    pub(super) fn prioritize() {
        if highdive_macos::priority::make_current_thread_interactive().is_err() {
            // Only how promptly the thread is scheduled depends on this. A
            // thread macOS declines to promote runs exactly as it did before,
            // so there is nothing to recover and nothing worth telling the user.
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::sync::{Arc, atomic::AtomicBool};

    use highdive_core::{kill::KillSwitch, platform::Hands};
    use highdive_runtime::{Inbox, MonotonicClock};
    use highdive_speech::{AudioSource, SpeechError};

    /// This build has no platform layer: it can neither read the screen nor act.
    pub(super) enum Machine {}

    impl Machine {
        pub(super) fn live(
            _switch: &Arc<KillSwitch>,
            _armed: &Arc<AtomicBool>,
            _clock: &Arc<MonotonicClock>,
            _inbox: &Inbox,
        ) -> anyhow::Result<Self> {
            anyhow::bail!(
                "live actions need the macOS platform layer; this build has none for {}",
                std::env::consts::OS
            )
        }

        pub(super) fn looking(
            _switch: &Arc<KillSwitch>,
            _clock: &Arc<MonotonicClock>,
        ) -> Result<Self, String> {
            Err(format!(
                "reading it needs the macOS platform layer, and this build has none for {}",
                std::env::consts::OS
            ))
        }

        pub(super) fn hands(&mut self) -> &mut dyn Hands {
            match *self {}
        }
    }

    pub(super) fn microphone() -> Result<Box<dyn AudioSource>, SpeechError> {
        Err(SpeechError::Audio {
            message: format!(
                "this build cannot open a microphone on {}; pass --recording",
                std::env::consts::OS
            ),
        })
    }

    /// This build knows no way to ask the scheduler for anything.
    pub(super) const fn prioritize() {}
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use highdive_proto::{ElementIndex, Key, KeyChord};
    use serde_json::json;

    use super::*;

    #[test]
    fn without_hands_an_action_is_reported_and_not_carried_out() {
        let mut out = Vec::new();
        let action = Action::Key {
            chord: KeyChord::bare(Key::Return),
        };
        let outcome = Narrated {
            reach: Reach::Nothing,
            out: &mut out,
        }
        .execute(Epoch(0), &action);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(String::from_utf8(out).unwrap(), "would run: key return\n");
    }

    struct Refusing;

    impl Hands for Refusing {
        fn execute(&mut self, _epoch: Epoch, _action: &Action) -> Outcome {
            Outcome::Cancelled
        }

        fn observe(&mut self) -> Result<Snapshot, String> {
            Err("nothing to see".to_owned())
        }
    }

    #[test]
    fn with_hands_the_report_says_how_the_action_ended() {
        let mut out = Vec::new();
        let action = Action::Press {
            target: ElementIndex::new(2).unwrap(),
        };
        let mut hands = Refusing;
        let outcome = Narrated {
            reach: Reach::Act(&mut hands),
            out: &mut out,
        }
        .execute(Epoch(0), &action);
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(String::from_utf8(out).unwrap(), "cancelled: press #2\n");
    }

    /// Hands that count what they are asked to do.
    #[derive(Default)]
    struct Counting {
        executed: usize,
        observed: usize,
    }

    impl Hands for Counting {
        fn execute(&mut self, _epoch: Epoch, _action: &Action) -> Outcome {
            self.executed += 1;
            Outcome::Done
        }

        fn observe(&mut self) -> Result<Snapshot, String> {
            self.observed += 1;
            Err("read by the hands".to_owned())
        }
    }

    #[test]
    fn hands_that_may_only_look_read_the_screen_and_never_act() {
        let mut out = Vec::new();
        let mut hands = Counting::default();
        let mut narrated = Narrated {
            reach: Reach::Look(&mut hands),
            out: &mut out,
        };
        let action = Action::Key {
            chord: KeyChord::bare(Key::Return),
        };
        let outcome = narrated.execute(Epoch(0), &action);
        let reading = narrated.observe();

        assert_eq!(outcome, Outcome::Done);
        assert_eq!(reading, Err("read by the hands".to_owned()));
        assert_eq!(hands.executed, 0, "the action was carried out");
        assert_eq!(hands.observed, 1);
        assert_eq!(String::from_utf8(out).unwrap(), "would run: key return\n");
    }

    #[test]
    fn without_hands_the_screen_cannot_be_read() {
        let mut out = Vec::new();
        let reading = Narrated {
            reach: Reach::Nothing,
            out: &mut out,
        }
        .observe();
        assert_eq!(
            reading,
            Err("this session cannot read the screen".to_owned())
        );
    }

    /// A stand-in for the environment that remembers every variable read.
    struct Environment {
        set: Vec<(&'static str, &'static str)>,
        read: RefCell<Vec<String>>,
    }

    impl Environment {
        fn with(set: &[(&'static str, &'static str)]) -> Self {
            Self {
                set: set.to_vec(),
                read: RefCell::new(Vec::new()),
            }
        }

        fn key(&self, named: &str, wire: Wire, base_url: &str) -> Credential {
            credential(named, wire, base_url, &|name| {
                self.read.borrow_mut().push(name.to_owned());
                self.set
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, value)| (*value).to_owned())
            })
        }

        /// The variables read so far, forgetting them.
        fn read(&self) -> Vec<String> {
            self.read.take()
        }
    }

    const ANTHROPIC: &str = "https://api.anthropic.com";
    const OLLAMA: &str = "http://localhost:11434/v1";

    /// Every variable a credential could be found in, each set.
    fn every_key_is_set() -> Environment {
        Environment::with(&[
            ("HIGHDIVE_API_KEY", "sk-highdive"),
            ("MY_KEY", "sk-mine"),
            ("OPENAI_API_KEY", "sk-openai"),
            ("ANTHROPIC_API_KEY", "sk-anthropic"),
            ("ANTHROPIC_AUTH_TOKEN", "token-anthropic"),
        ])
    }

    fn key(key: &str) -> Credential {
        Credential::ApiKey(key.to_owned())
    }

    fn token(token: &str) -> Credential {
        Credential::Bearer(token.to_owned())
    }

    #[test]
    fn the_key_comes_from_the_variable_the_user_named() {
        let environment = every_key_is_set();
        assert_eq!(
            environment.key("HIGHDIVE_API_KEY", Wire::OpenAi, OLLAMA),
            key("sk-highdive")
        );
        assert_eq!(environment.read(), ["HIGHDIVE_API_KEY"]);
        assert_eq!(
            environment.key("MY_KEY", Wire::Anthropic, ANTHROPIC),
            key("sk-mine"),
            "a named variable comes before Anthropic's own"
        );
        assert_eq!(environment.read(), ["MY_KEY"]);
    }

    #[test]
    fn no_other_variable_is_read_unless_the_endpoint_is_anthropic_itself() {
        let environment = Environment::with(&[
            ("OPENAI_API_KEY", "sk-openai"),
            ("ANTHROPIC_API_KEY", "sk-anthropic"),
            ("ANTHROPIC_AUTH_TOKEN", "token-anthropic"),
        ]);
        for (wire, base_url) in [
            (Wire::OpenAi, OLLAMA),
            (Wire::OpenAi, "https://api.openai.com/v1"),
            (Wire::OpenAi, ANTHROPIC),
            (Wire::Anthropic, "https://gateway.example.com"),
            (Wire::Anthropic, "http://localhost:8080"),
        ] {
            assert_eq!(
                environment.key("HIGHDIVE_API_KEY", wire, base_url),
                Credential::None,
                "{wire:?} at {base_url}"
            );
            assert_eq!(
                environment.read(),
                ["HIGHDIVE_API_KEY"],
                "{wire:?} at {base_url}"
            );
        }
    }

    #[test]
    fn anthropic_itself_also_finds_its_key_where_anthropic_keeps_it() {
        let environment = Environment::with(&[("ANTHROPIC_API_KEY", "sk-anthropic")]);
        for base_url in [ANTHROPIC, "https://api.anthropic.com/"] {
            assert_eq!(
                environment.key("HIGHDIVE_API_KEY", Wire::Anthropic, base_url),
                key("sk-anthropic"),
                "{base_url}"
            );
            assert_eq!(
                environment.read(),
                ["HIGHDIVE_API_KEY", "ANTHROPIC_API_KEY"]
            );
        }
    }

    #[test]
    fn anthropic_itself_takes_a_sign_in_token_only_when_no_key_is_set() {
        let signed_in = Environment::with(&[("ANTHROPIC_AUTH_TOKEN", "token-anthropic")]);
        for base_url in [ANTHROPIC, "https://api.anthropic.com/"] {
            assert_eq!(
                signed_in.key("HIGHDIVE_API_KEY", Wire::Anthropic, base_url),
                token("token-anthropic"),
                "{base_url}"
            );
            assert_eq!(
                signed_in.read(),
                [
                    "HIGHDIVE_API_KEY",
                    "ANTHROPIC_API_KEY",
                    "ANTHROPIC_AUTH_TOKEN"
                ]
            );
        }

        let everything = every_key_is_set();
        assert_eq!(
            everything.key("HIGHDIVE_API_KEY", Wire::Anthropic, ANTHROPIC),
            key("sk-highdive"),
            "the named variable comes first, and holds a key"
        );
        assert_eq!(everything.read(), ["HIGHDIVE_API_KEY"]);
        assert_eq!(
            everything.key("NOT_SET", Wire::Anthropic, ANTHROPIC),
            key("sk-anthropic"),
            "Anthropic's key comes before the token"
        );
        assert_eq!(everything.read(), ["NOT_SET", "ANTHROPIC_API_KEY"]);
    }

    #[test]
    fn a_sign_in_token_is_used_only_for_anthropic_itself() {
        let environment = Environment::with(&[("ANTHROPIC_AUTH_TOKEN", "token-anthropic")]);
        for (wire, base_url) in [
            (Wire::OpenAi, OLLAMA),
            (Wire::OpenAi, ANTHROPIC),
            (Wire::Anthropic, "https://gateway.example.com"),
            (Wire::Anthropic, "http://localhost:8080"),
        ] {
            assert_eq!(
                environment.key("HIGHDIVE_API_KEY", wire, base_url),
                Credential::None,
                "{wire:?} at {base_url}"
            );
            assert_eq!(
                environment.read(),
                ["HIGHDIVE_API_KEY"],
                "{wire:?} at {base_url}"
            );
        }
    }

    #[test]
    fn an_empty_variable_counts_as_unset() {
        let environment = Environment::with(&[("HIGHDIVE_API_KEY", "")]);
        assert_eq!(
            environment.key("HIGHDIVE_API_KEY", Wire::OpenAi, OLLAMA),
            Credential::None
        );
        let environment = Environment::with(&[
            ("HIGHDIVE_API_KEY", ""),
            ("ANTHROPIC_API_KEY", "sk-anthropic"),
        ]);
        assert_eq!(
            environment.key("HIGHDIVE_API_KEY", Wire::Anthropic, ANTHROPIC),
            key("sk-anthropic")
        );
        let environment = Environment::with(&[
            ("HIGHDIVE_API_KEY", ""),
            ("ANTHROPIC_API_KEY", ""),
            ("ANTHROPIC_AUTH_TOKEN", "token-anthropic"),
        ]);
        assert_eq!(
            environment.key("HIGHDIVE_API_KEY", Wire::Anthropic, ANTHROPIC),
            token("token-anthropic")
        );
        let environment =
            Environment::with(&[("ANTHROPIC_API_KEY", ""), ("ANTHROPIC_AUTH_TOKEN", "")]);
        assert_eq!(
            environment.key("HIGHDIVE_API_KEY", Wire::Anthropic, ANTHROPIC),
            Credential::None
        );
    }

    #[test]
    fn extra_request_fields_must_be_a_json_object() {
        let fields = request_fields(r#"{"temperature": 0, "think": false}"#).unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields.get("temperature"), Some(&json!(0)));

        for wrong in ["[1, 2]", "42", r#""text""#, "null", "{temperature: 0}", ""] {
            let message = request_fields(wrong).unwrap_err();
            assert!(
                message.contains(r#"for example --request '{"temperature": 0"#),
                "{wrong}: {message}"
            );
        }
    }

    /// The reasoning options as they are when only a provider is chosen.
    fn reasoning(provider: Provider) -> Reasoning {
        Reasoning {
            model: None,
            provider,
            base_url: None,
            api_key_env: DEFAULT_KEY_VARIABLE.to_owned(),
            extra: None,
            no_speculation: false,
            warm: Warm::Auto,
        }
    }

    #[test]
    fn each_provider_has_an_endpoint_by_default() {
        let nothing = |_: &str| None;
        assert_eq!(
            reasoning(Provider::OpenAi).endpoint("llama3.2", &nothing),
            Endpoint {
                wire: Wire::OpenAi,
                base_url: "http://localhost:11434/v1".to_owned(),
                model: "llama3.2".to_owned(),
                credential: Credential::None,
                extra: Map::new(),
            }
        );
        let anthropic_key = |name: &str| (name == "ANTHROPIC_API_KEY").then(|| "sk-a".to_owned());
        assert_eq!(
            reasoning(Provider::Anthropic).endpoint("some-model", &anthropic_key),
            Endpoint {
                wire: Wire::Anthropic,
                base_url: "https://api.anthropic.com".to_owned(),
                model: "some-model".to_owned(),
                credential: key("sk-a"),
                extra: Map::new(),
            }
        );
    }

    #[test]
    fn the_start_up_line_says_only_whether_a_credential_is_set() {
        let signed_in =
            |name: &str| (name == "ANTHROPIC_AUTH_TOKEN").then(|| "token-very-secret".to_owned());
        let with_key =
            |name: &str| (name == "HIGHDIVE_API_KEY").then(|| "sk-very-secret".to_owned());
        let anthropic = reasoning(Provider::Anthropic);
        let by_token = anthropic.endpoint("some-model", &signed_in);
        let by_key = anthropic.endpoint("some-model", &with_key);
        assert_eq!(by_token.credential, token("token-very-secret"));
        assert_eq!(by_key.credential, key("sk-very-secret"));
        for endpoint in [by_token, by_key] {
            assert_eq!(
                introduction("some-model", &endpoint),
                "reasoning: some-model at https://api.anthropic.com (credential set)",
                "the line is the same for either kind, and holds neither secret"
            );
        }
        let local = reasoning(Provider::OpenAi).endpoint("llama3.2", &|_| None);
        assert_eq!(
            introduction("llama3.2", &local),
            "reasoning: llama3.2 at http://localhost:11434/v1 (no credential)"
        );
    }

    #[test]
    fn the_address_and_extra_fields_given_are_the_ones_used() {
        let extra = request_fields(r#"{"temperature": 0}"#).unwrap();
        let given = Reasoning {
            base_url: Some("https://models.example.com/v1".to_owned()),
            extra: Some(extra.clone()),
            ..reasoning(Provider::OpenAi)
        };
        let endpoint = given.endpoint("some-model", &|_| None);
        assert_eq!(endpoint.base_url, "https://models.example.com/v1");
        assert_eq!(endpoint.extra, extra);
    }

    #[test]
    fn warming_suits_the_endpoint_unless_told_otherwise() {
        let nothing = |_: &str| None;
        let local = reasoning(Provider::OpenAi).endpoint("some-model", &nothing);
        let remote = reasoning(Provider::Anthropic).endpoint("some-model", &nothing);
        let eagerness = |warm, no_speculation, endpoint: &Endpoint| {
            Reasoning {
                no_speculation,
                warm,
                ..reasoning(Provider::OpenAi)
            }
            .eagerness(endpoint)
        };
        let both = Eagerness {
            warm: true,
            speculate: true,
        };
        assert_eq!(eagerness(Warm::Auto, false, &local), both);
        assert!(!eagerness(Warm::Auto, false, &remote).warm);
        assert!(eagerness(Warm::Always, false, &remote).warm);
        assert!(!eagerness(Warm::Never, false, &local).warm);
        assert!(!eagerness(Warm::Auto, true, &local).speculate);
    }

    #[test]
    fn the_closing_line_says_whether_listening_kept_up() {
        let ms = Duration::from_millis;
        let kept = Listened {
            audio: ms(12_400),
            worst_backlog: ms(43),
            ..Listened::default()
        };
        assert_eq!(
            KeptUp(&kept).to_string(),
            "audio: 12.4 s heard, never more than 43 ms behind, nothing dropped"
        );
        let fell = Listened {
            dropped: ms(250),
            ..Listened::default()
        };
        assert!(
            KeptUp(&fell)
                .to_string()
                .ends_with("250 ms DROPPED because recognition fell behind")
        );
        let overloaded = Listened {
            overloads: 3,
            ..Listened::default()
        };
        assert!(
            KeptUp(&overloaded).to_string().ends_with(
                "nothing dropped, 3 OVERLOADS: the audio system could not keep up with the device"
            ),
            "{}",
            KeptUp(&overloaded)
        );
    }

    #[test]
    fn the_brain_is_asked_to_finish_even_when_the_ears_thread_panics() {
        let Channels {
            inbox, messages, ..
        } = channels();
        let ears = thread::spawn(move || {
            let _finish = FinishOnExit(inbox);
            panic!("the recognizer fell over");
        });
        assert!(ears.join().is_err(), "the thread did panic");
        assert!(
            matches!(
                messages.recv_timeout(Duration::from_secs(10)),
                Ok(highdive_runtime::Message::Drain)
            ),
            "nobody asked the session to finish"
        );
    }

    #[test]
    fn a_terminal_session_finishes_once_it_stops_listening() {
        let mut terminal = Terminal;
        assert_eq!(
            terminal.state_changed(SessionState::Listening),
            Next::Continue
        );
        assert_eq!(terminal.state_changed(SessionState::Acting), Next::Continue);
        assert_eq!(terminal.state_changed(SessionState::Idle), Next::Finish);
    }

    #[test]
    fn notices_read_as_commentary() {
        let cases = [
            (Notice::Busy, "busy: still working on the previous request"),
            (Notice::Finished { summary: None }, "done"),
            (
                Notice::Finished {
                    summary: Some("Sent".to_owned()),
                },
                "done: Sent",
            ),
            (
                Notice::PlanFailed {
                    message: "no planner".to_owned(),
                },
                "no plan: no planner",
            ),
            (
                Notice::Incomplete {
                    heard: "press command".to_owned(),
                },
                "incomplete: \"press command\", so nothing was done",
            ),
            (
                Notice::Unclear {
                    heard: "s".to_owned(),
                },
                "unclear: \"s\", so nothing was done",
            ),
            (
                Notice::AudioLost { millis: 2_300 },
                "audio lost: 2300 ms of sound never reached recognition, so anything said then was not heard; say it again",
            ),
            (
                Notice::AudioLost { millis: 0 },
                "audio lost: the microphone was interrupted, so anything said just then was not heard; say it again",
            ),
        ];
        for (notice, expected) in cases {
            assert_eq!(NoticeText(&notice).to_string(), expected);
        }
    }

    #[test]
    fn a_request_for_approval_says_what_waits_why_and_how_to_answer() {
        let action = Action::Key {
            chord: KeyChord::bare(Key::Return),
        };
        assert_eq!(
            Waiting {
                action: &action,
                risk: &Risk::SubmitsText,
            }
            .to_string(),
            format!(
                "waiting: `key return` needs your approval ({}); say \"yes\" to run it or \"no\" to skip it",
                describe(&Risk::SubmitsText)
            )
        );
    }

    #[test]
    fn missing_models_stop_the_session_before_it_starts() {
        let request = Request {
            recording: Some(PathBuf::from("clip.wav")),
            live: false,
            models: PathBuf::from("/nonexistent/models"),
            silence: 700,
            trace: None,
            limit: None,
            reasoning: reasoning(Provider::OpenAi),
        };
        let error = run(&request, &mut Vec::new()).unwrap_err();
        assert!(
            error.to_string().contains("scripts/fetch-speech-model.sh"),
            "{error}"
        );
    }

    #[test]
    fn a_model_at_an_address_that_is_not_a_web_address_stops_the_session_before_it_starts() {
        let request = Request {
            recording: Some(PathBuf::from("clip.wav")),
            live: false,
            models: PathBuf::from("/nonexistent/models"),
            silence: 700,
            trace: None,
            limit: None,
            reasoning: Reasoning {
                model: Some("some-model".to_owned()),
                base_url: Some("localhost:11434".to_owned()),
                ..reasoning(Provider::OpenAi)
            },
        };
        let error = run(&request, &mut Vec::new()).unwrap_err();
        assert!(
            error.to_string().contains("must start with https://"),
            "{error}"
        );
    }
}
