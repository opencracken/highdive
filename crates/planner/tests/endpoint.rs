//! The planner against a stand-in endpoint on this machine: real sockets and
//! real HTTP, with the answers scripted.

use std::{
    collections::VecDeque,
    error::Error,
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

use highdive_core::platform::{Hands, ManualClock};
use highdive_planner::{Credential, Eagerness, Endpoint, ModelPlanner, Wire};
use highdive_proto::{Action, Epoch, Event, Nanos, Outcome, PlanId, Snapshot, SnapshotStats};
use highdive_runtime::{
    Channels, Eyes, Inbox, Message, PlanRequest, Planner as _, channels, run_hands,
};
use serde_json::{Map, Value, json};

/// Long enough for anything on this machine, short enough to fail a test.
const PATIENCE: Duration = Duration::from_secs(10);

/// One request the stand-in received.
#[derive(Debug)]
struct Received {
    /// The request line and headers, in lower case.
    head: String,
    body: Value,
}

impl Received {
    fn is_a_plan_request(&self) -> bool {
        self.body.get("stream") == Some(&json!(true))
    }

    /// The text the model was shown as the user's turn.
    fn shown(&self) -> String {
        let content = self
            .body
            .pointer("/messages/0/content")
            .filter(|c| c.is_array());
        match content {
            Some(blocks) => blocks
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n\n"),
            None => self
                .body
                .pointer("/messages/1/content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }
    }
}

/// How the stand-in answers one plan request.
enum Script {
    /// Server-sent events, each written and flushed on its own.
    Events(Vec<Value>),
    /// One event, then nothing more until the test says so.
    Held {
        first: Value,
        rest: Vec<Value>,
        release: Receiver<()>,
    },
    /// A refusal.
    Refusal(u16, Value),
}

/// Starts the stand-in and returns its address and what it receives.
fn endpoint_answering(scripts: Vec<Script>) -> io::Result<(String, Receiver<Received>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", listener.local_addr()?);
    let (seen, received) = mpsc::channel();
    let scripts = Arc::new(Mutex::new(VecDeque::from(scripts)));
    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(connection) = connection else { break };
            let (seen, scripts) = (seen.clone(), Arc::clone(&scripts));
            // A connection the stand-in cannot read shows up in the test as
            // a request that never arrived.
            thread::spawn(move || serve(connection, &seen, &scripts));
        }
    });
    Ok((address, received))
}

fn serve(
    mut connection: TcpStream,
    seen: &Sender<Received>,
    scripts: &Mutex<VecDeque<Script>>,
) -> io::Result<()> {
    let mut reader = BufReader::new(connection.try_clone()?);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        head.push_str(&line.to_lowercase());
    }
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(Ok(0), |value| value.trim().parse::<usize>())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let received = Received {
        head,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    let wants_a_plan = received.is_a_plan_request();
    let _ = seen.send(received);

    if !wants_a_plan {
        respond(&mut connection, 200, &json!({}));
        return Ok(());
    }
    let script = scripts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop_front();
    match script {
        Some(Script::Events(events)) => {
            begin_stream(&mut connection);
            for event in &events {
                send_event(&mut connection, event);
            }
        }
        Some(Script::Held {
            first,
            rest,
            release,
        }) => {
            begin_stream(&mut connection);
            send_event(&mut connection, &first);
            let _ = release.recv();
            for event in &rest {
                send_event(&mut connection, event);
            }
        }
        Some(Script::Refusal(status, body)) => respond(&mut connection, status, &body),
        None => respond(
            &mut connection,
            500,
            &json!({"error": "no answer was scripted"}),
        ),
    }
    Ok(())
}

fn begin_stream(connection: &mut TcpStream) {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    let _ = connection.write_all(head.as_bytes());
}

fn send_event(connection: &mut TcpStream, event: &Value) {
    let data = event
        .as_str()
        .map_or_else(|| event.to_string(), str::to_owned);
    let _ = write!(connection, "data: {data}\n\n");
    let _ = connection.flush();
}

fn respond(connection: &mut TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    let _ = write!(
        connection,
        "HTTP/1.1 {status} Scripted\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// What is on the stand-in screen: a window, or nothing that can be read.
/// The test may change it between two looks.
type Screen = Arc<Mutex<Option<Snapshot>>>;

/// Hands that can only look, and see whatever the screen shows when they do.
struct Looking(Screen);

impl Hands for Looking {
    fn execute(&mut self, _epoch: Epoch, _action: &Action) -> Outcome {
        Outcome::Cancelled
    }

    fn observe(&mut self) -> Result<Snapshot, String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| "permission was not granted".to_owned())
    }
}

fn window(title: &str) -> Snapshot {
    Snapshot {
        id: 1,
        taken_at: Nanos::ZERO,
        pid: 1,
        window_title: title.to_owned(),
        window_frame: None,
        elements: Vec::new(),
        stats: SnapshotStats::default(),
    }
}

fn inbox_window() -> Snapshot {
    window("Inbox")
}

/// A planner wired to the stand-in, and the session's side of the inbox.
struct Rig {
    planner: ModelPlanner,
    inbox: Inbox,
    messages: Receiver<Message>,
    received: Receiver<Received>,
    screen: Screen,
}

impl Rig {
    /// A rig whose planner authorizes with the API key `secret`.
    fn new(
        wire: Wire,
        eagerness: Eagerness,
        screen: Option<Snapshot>,
        scripts: Vec<Script>,
    ) -> Result<Self, Box<dyn Error>> {
        let key = Credential::ApiKey("secret".to_owned());
        Self::authorized_by(key, wire, eagerness, screen, scripts)
    }

    fn authorized_by(
        credential: Credential,
        wire: Wire,
        eagerness: Eagerness,
        screen: Option<Snapshot>,
        scripts: Vec<Script>,
    ) -> Result<Self, Box<dyn Error>> {
        let (address, received) = endpoint_answering(scripts)?;
        let Channels {
            inbox,
            messages,
            jobs,
            work,
        } = channels();
        let hands_inbox = inbox.clone();
        let screen = Arc::new(Mutex::new(screen));
        let seen = Arc::clone(&screen);
        thread::spawn(move || {
            run_hands(
                &mut Looking(seen),
                &work,
                &hands_inbox,
                &ManualClock::new(Nanos::ZERO),
            );
        });
        let endpoint = Endpoint {
            wire,
            base_url: address,
            model: "test-model".to_owned(),
            credential,
            extra: Map::new(),
        };
        let planner = ModelPlanner::new(endpoint, Eyes::new(&jobs), eagerness)?;
        Ok(Self {
            planner,
            inbox,
            messages,
            received,
            screen,
        })
    }

    /// Puts a window titled `title` on the screen, in place of what was there.
    fn screen_shows(&self, title: &str) {
        *self.screen.lock().unwrap_or_else(PoisonError::into_inner) = Some(window(title));
    }

    /// The next request the stand-in received that is not a plan request:
    /// the connection being opened, or a warm-up.
    fn getting_ready(&self) -> Option<Received> {
        loop {
            let received = self.received.recv_timeout(PATIENCE).ok()?;
            if !received.is_a_plan_request() {
                return Some(received);
            }
        }
    }

    fn request(&mut self, plan: u64, utterance: &str, step: u32) -> Result<(), String> {
        let request = PlanRequest {
            plan: PlanId(plan),
            utterance,
            step,
        };
        self.planner.request(request, &self.inbox)
    }

    /// The next message for the session that is not the hands reporting a
    /// reading of the screen, if one arrives within `wait` of the last.
    ///
    /// The hands tell the session what they read, through the same inbox,
    /// whenever the planner asks them to look. That is not the planner
    /// speaking to the session, which is what these tests are about.
    fn planner_message(&self, wait: Duration) -> Option<Message> {
        loop {
            match self.messages.recv_timeout(wait).ok()? {
                Message::Event(Event::ScreenRead { .. }) => {}
                message @ (Message::Event(_) | Message::Drain | Message::Shutdown) => {
                    return Some(message);
                }
            }
        }
    }

    /// The next event the planner sent to the session, if it sent one in time.
    fn event(&self) -> Option<Event> {
        match self.planner_message(PATIENCE)? {
            Message::Event(event) => Some(event),
            Message::Drain | Message::Shutdown => None,
        }
    }

    /// The next `count` events, or as many as arrived in time.
    fn events(&self, count: usize) -> Vec<Event> {
        (0..count).map_while(|_| self.event()).collect()
    }

    /// The next plan request the stand-in received, if one arrived in time.
    fn plan_request(&self) -> Option<Received> {
        loop {
            let received = self.received.recv_timeout(PATIENCE).ok()?;
            if received.is_a_plan_request() {
                return Some(received);
            }
        }
    }

    /// Whether the stand-in gets another plan request within a short while.
    fn another_plan_request_arrives(&self) -> bool {
        loop {
            match self.received.recv_timeout(Duration::from_millis(300)) {
                Ok(received) if received.is_a_plan_request() => return true,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}

const PATIENT: Eagerness = Eagerness {
    warm: false,
    speculate: false,
};
const EAGER: Eagerness = Eagerness {
    warm: false,
    speculate: true,
};

/// An OpenAI-style event carrying `text`.
fn says(text: &str) -> Value {
    json!({"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]})
}

fn done() -> Value {
    json!("[DONE]")
}

fn chunk(plan: u64, text: &str) -> Event {
    Event::PlanChunk {
        plan: PlanId(plan),
        text: text.to_owned(),
    }
}

fn finished(plan: u64) -> Event {
    Event::PlanFinished { plan: PlanId(plan) }
}

#[test]
fn a_plan_streams_to_the_session_under_the_identifier_it_was_asked_with() {
    let script = Script::Events(vec![says("press #1\n"), says("done\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, PATIENT, Some(inbox_window()), vec![script]).unwrap();
    rig.request(7, "archive it", 0).unwrap();

    assert_eq!(
        rig.events(3),
        [chunk(7, "press #1\n"), chunk(7, "done\n"), finished(7)]
    );

    let sent = rig.plan_request().unwrap();
    assert!(
        sent.head.starts_with("post /chat/completions "),
        "{}",
        sent.head
    );
    assert!(
        sent.head.contains("authorization: bearer secret"),
        "{}",
        sent.head
    );
    assert_eq!(sent.body.get("model"), Some(&json!("test-model")));
    let shown = sent.shown();
    assert!(
        shown.contains("window \"Inbox\""),
        "the screen comes first: {shown}"
    );
    assert!(
        shown.ends_with("The user said: archive it\n"),
        "the words come last: {shown}"
    );
}

#[test]
fn the_session_hears_what_was_on_screen_before_the_plan_made_from_it() {
    let script = Script::Events(vec![says("press #1\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, PATIENT, Some(inbox_window()), vec![script]).unwrap();
    rig.request(4, "archive it", 0).unwrap();

    let first = rig.messages.recv_timeout(PATIENCE).unwrap();
    assert!(
        matches!(first, Message::Event(Event::ScreenRead { .. })),
        "{first:?}"
    );
    assert_eq!(rig.events(2), [chunk(4, "press #1\n"), finished(4)]);
}

#[test]
fn an_anthropic_answer_passes_on_its_text_and_keeps_its_thinking() {
    let script = Script::Events(vec![
        json!({"type": "message_start", "message": {"id": "msg_1", "type": "message"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "the archive button"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "press #1\n"}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "done\n"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 9}}),
        json!({"type": "message_stop"}),
    ]);
    let mut rig = Rig::new(Wire::Anthropic, PATIENT, Some(inbox_window()), vec![script]).unwrap();
    rig.request(2, "archive it", 0).unwrap();

    assert_eq!(
        rig.events(3),
        [chunk(2, "press #1\n"), chunk(2, "done\n"), finished(2)]
    );

    let sent = rig.plan_request().unwrap();
    assert!(sent.head.starts_with("post /v1/messages "), "{}", sent.head);
    assert!(sent.head.contains("x-api-key: secret"), "{}", sent.head);
    assert!(
        sent.head.contains("anthropic-version: 2026-10-21"),
        "{}",
        sent.head
    );
    let instructions = sent
        .body
        .pointer("/system/0/text")
        .and_then(Value::as_str)
        .unwrap();
    assert!(instructions.contains("Commands:"), "{instructions}");
    assert_eq!(
        sent.body.pointer("/messages/0/content/0/cache_control"),
        Some(&json!({"type": "ephemeral"})),
        "the screen is marked as reusable"
    );
}

#[test]
fn anthropic_is_sent_a_sign_in_token_as_a_bearer_and_no_key() {
    let script = Script::Events(vec![json!({"type": "message_stop"})]);
    let token = Credential::Bearer("token".to_owned());
    let mut rig = Rig::authorized_by(
        token,
        Wire::Anthropic,
        PATIENT,
        Some(inbox_window()),
        vec![script],
    )
    .unwrap();
    rig.request(2, "archive it", 0).unwrap();
    assert_eq!(rig.event(), Some(finished(2)));

    let sent = rig.plan_request().unwrap();
    assert!(
        sent.head.contains("authorization: bearer token"),
        "{}",
        sent.head
    );
    assert!(!sent.head.contains("x-api-key"), "{}", sent.head);
}

#[test]
fn a_refused_request_tells_the_session_what_the_endpoint_said() {
    let refusal = Script::Refusal(401, json!({"error": {"message": "that key is not valid"}}));
    let mut rig = Rig::new(Wire::OpenAi, PATIENT, None, vec![refusal]).unwrap();
    rig.request(5, "archive it", 0).unwrap();

    let Some(Event::PlanFailed { plan, message }) = rig.event() else {
        panic!("expected a failure");
    };
    assert_eq!(plan, PlanId(5));
    assert!(
        message.contains("401") && message.contains("that key is not valid"),
        "{message}"
    );

    let shown = rig.plan_request().unwrap().shown();
    assert!(
        shown.contains("The screen could not be read (permission was not granted)"),
        "a planner that cannot see says so to the model: {shown}"
    );
}

#[test]
fn cancelling_stops_the_answer_where_it_is() {
    let (release, held) = mpsc::channel();
    let script = Script::Held {
        first: says("press #1\n"),
        rest: vec![says("key cmd+q\n"), done()],
        release: held,
    };
    let mut rig = Rig::new(Wire::OpenAi, PATIENT, None, vec![script]).unwrap();
    rig.request(1, "archive it", 0).unwrap();
    assert_eq!(rig.event(), Some(chunk(1, "press #1\n")));

    rig.planner.cancel();
    release.send(()).unwrap();

    let after = rig.planner_message(Duration::from_millis(400));
    assert!(
        after.is_none(),
        "nothing may follow a cancellation, but {after:?} did"
    );
}

#[test]
fn an_answer_started_while_the_speaker_paused_is_the_one_passed_on() {
    let script = Script::Events(vec![says("press #1\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, EAGER, Some(inbox_window()), vec![script]).unwrap();

    rig.planner.prepare();
    rig.planner.anticipate("archive it");
    let early = rig.plan_request().unwrap();
    assert!(early.shown().ends_with("The user said: archive it\n"));
    assert!(
        rig.planner_message(Duration::from_millis(300)).is_none(),
        "an early answer is held back until it is asked for"
    );

    rig.request(3, "archive it", 0).unwrap();
    assert_eq!(rig.events(2), [chunk(3, "press #1\n"), finished(3)]);
    assert!(
        !rig.another_plan_request_arrives(),
        "the early request was the only one"
    );
}

#[test]
fn going_on_after_a_pause_discards_the_early_answer() {
    let (_never_released, held) = mpsc::channel();
    let early = Script::Held {
        first: says("press #9\n"),
        rest: vec![done()],
        release: held,
    };
    let real = Script::Events(vec![says("press #2\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, EAGER, Some(inbox_window()), vec![early, real]).unwrap();

    rig.planner.prepare();
    rig.planner.anticipate("archive");
    assert!(
        rig.plan_request()
            .unwrap()
            .shown()
            .ends_with("The user said: archive\n")
    );

    rig.request(4, "archive it and reply", 0).unwrap();
    assert!(
        rig.plan_request()
            .unwrap()
            .shown()
            .ends_with("The user said: archive it and reply\n")
    );
    assert_eq!(
        rig.events(2),
        [chunk(4, "press #2\n"), finished(4)],
        "only the answer to what was finally said is passed on"
    );
}

#[test]
fn a_later_step_tells_the_model_what_it_has_already_carried_out() {
    let first = Script::Events(vec![
        says("open \"Mail\"\n"),
        says("look\n"),
        says("press #9\n"),
        done(),
    ]);
    let second = Script::Events(vec![says("done\n"), done()]);
    let mut rig = Rig::new(
        Wire::OpenAi,
        PATIENT,
        Some(inbox_window()),
        vec![first, second],
    )
    .unwrap();

    rig.request(0, "reply to the newsletter", 0).unwrap();
    assert_eq!(
        rig.events(2),
        [chunk(0, "open \"Mail\"\n"), chunk(0, "look\n")]
    );
    let _first = rig.plan_request().unwrap();

    // What the session does when it reads `look`.
    rig.planner.cancel();
    rig.request(1, "reply to the newsletter", 1).unwrap();

    let shown = rig.plan_request().unwrap().shown();
    assert!(
        shown.contains("You have already carried out:\n  open \"Mail\"\n"),
        "{shown}"
    );
    assert!(
        !shown.contains("press #9"),
        "what followed the look was never carried out: {shown}"
    );
    // The first answer had usually arrived in full before it was cancelled,
    // so what is left of it may still be queued: the session tells the two
    // apart by their identifiers.
    loop {
        let event = rig.event();
        if event == Some(finished(1)) {
            break;
        }
        assert!(
            matches!(
                event,
                Some(Event::PlanChunk { plan, .. } | Event::PlanFinished { plan }) if plan <= PlanId(1)
            ),
            "unexpected {event:?}"
        );
    }
}

#[test]
fn a_model_on_this_machine_is_shown_the_screen_as_soon_as_someone_speaks() {
    let warm = Eagerness {
        warm: true,
        speculate: false,
    };
    let mut rig = Rig::new(Wire::OpenAi, warm, Some(inbox_window()), Vec::new()).unwrap();
    rig.planner.prepare();

    let warming = rig.received.recv_timeout(PATIENCE).unwrap();
    assert!(!warming.is_a_plan_request());
    assert_eq!(
        warming.body.get("max_tokens"),
        Some(&json!(1)),
        "it is asked for next to nothing"
    );
    let shown = warming
        .body
        .pointer("/messages/1/content")
        .and_then(Value::as_str)
        .unwrap();
    assert!(shown.contains("window \"Inbox\""), "{shown}");
    assert!(
        !shown.contains("The user said"),
        "nobody has said anything yet: {shown}"
    );
}

#[test]
fn an_early_request_shows_the_screen_as_it_was_at_the_pause_not_when_speech_began() {
    let script = Script::Events(vec![says("press #1\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, EAGER, Some(inbox_window()), vec![script]).unwrap();

    rig.planner.prepare();
    // Once the connection is open, anything read when speech began has been.
    let opened = rig.getting_ready().unwrap();
    assert!(opened.head.starts_with("get "), "{}", opened.head);
    rig.screen_shows("Drafts");

    rig.planner.anticipate("archive it");
    let shown = rig.plan_request().unwrap().shown();
    assert!(shown.contains("window \"Drafts\""), "{shown}");
    assert!(!shown.contains("Inbox"), "{shown}");

    rig.request(3, "archive it", 0).unwrap();
    assert_eq!(rig.events(2), [chunk(3, "press #1\n"), finished(3)]);
    assert!(
        !rig.another_plan_request_arrives(),
        "the early request, made from the reading at the pause, was the one used"
    );
}

#[test]
fn a_request_after_a_built_in_command_shows_the_screen_as_it_is_at_the_request() {
    let script = Script::Events(vec![says("press #1\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, EAGER, Some(inbox_window()), vec![script]).unwrap();

    // Words began to form, then turned out to be a built-in command: no
    // pause on a request, no early request.
    rig.planner.prepare();
    let _opened = rig.getting_ready().unwrap();
    rig.screen_shows("Drafts");

    rig.request(5, "reply to the newsletter", 0).unwrap();
    let shown = rig.plan_request().unwrap().shown();
    assert!(shown.contains("window \"Drafts\""), "{shown}");
    assert!(!shown.contains("Inbox"), "{shown}");
}

#[test]
fn a_warm_up_reading_is_never_the_one_a_plan_is_made_from() {
    let both = Eagerness {
        warm: true,
        speculate: true,
    };
    let script = Script::Events(vec![says("press #1\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, both, Some(inbox_window()), vec![script]).unwrap();

    rig.planner.prepare();
    let warming = rig.getting_ready().unwrap();
    let warmed_with = warming
        .body
        .pointer("/messages/1/content")
        .and_then(Value::as_str)
        .unwrap();
    assert!(warmed_with.contains("window \"Inbox\""), "{warmed_with}");
    rig.screen_shows("Drafts");

    rig.planner.anticipate("archive it");
    let shown = rig.plan_request().unwrap().shown();
    assert!(shown.contains("window \"Drafts\""), "{shown}");
    assert!(!shown.contains("Inbox"), "{shown}");
}

#[test]
fn no_reading_outlives_a_cancelled_request() {
    let early = Script::Events(vec![says("press #1\n"), done()]);
    let real = Script::Events(vec![says("press #2\n"), done()]);
    let mut rig = Rig::new(Wire::OpenAi, EAGER, Some(inbox_window()), vec![early, real]).unwrap();

    rig.planner.anticipate("archive it");
    let early = rig.plan_request().unwrap().shown();
    assert!(early.contains("window \"Inbox\""), "{early}");

    rig.planner.cancel();
    rig.screen_shows("Drafts");
    rig.request(6, "archive it", 0).unwrap();
    let shown = rig.plan_request().unwrap().shown();
    assert!(shown.contains("window \"Drafts\""), "{shown}");
    assert_eq!(rig.events(2), [chunk(6, "press #2\n"), finished(6)]);
}
