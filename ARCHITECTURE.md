# Architecture

This document is for someone about to change Highdive's code. It explains how
the crates fit together, how one spoken request travels from the microphone to
an action, and which rules hold the design together. The status of each part
(what has run on real hardware and what has not) is in the
[README](README.md#status).

## Crates

The workspace has seven crates under `crates/`:

| Crate | Package | Role |
|---|---|---|
| `proto` | `highdive-proto` | The message types every component shares: actions, events, effects, element snapshots, time. Data only. |
| `core` | `highdive-core` | Pure logic: the command language, built-in phrases ("reflexes"), the end-of-utterance classes, safety rules, the session state machine, the kill switch, the latency report. |
| `speech` | `highdive-speech` | Microphone capture and on-device streaming speech recognition. |
| `planner` | `highdive-planner` | The reasoning-model client: two wire dialects, streaming over HTTP. |
| `runtime` | `highdive-runtime` | The threads that connect everything, the only reader of the system clock, the trace writer. |
| `macos` | `highdive-macos` | Accessibility snapshots and actions, synthetic input, the input monitor. Empty on every other target. |
| `cli` | `highdive-cli` | The `highdive` command: a thin shell over the other crates. |

Which crate may depend on which (from the `Cargo.toml` files):

```text
cli                      ──▶ speech, planner, runtime, macos (macOS only), core, proto
planner                  ──▶ runtime, core, proto
speech, runtime, macos   ──▶ core, proto
core                     ──▶ proto
proto                    ──▶ no workspace crate
```

`planner` depends on `runtime` because it implements the runtime's `Planner`
trait. `speech` uses `runtime` only in its tests. No crate other than `cli`
depends on `macos`, and `macos` builds empty on other operating systems, so
the platform layer drops out of a build for Linux. (The CI job that builds
and tests on Linux, `portable`, has not run yet.)

**Why `proto` and `core` are `no_std`.** Both build without the standard
library (`#![cfg_attr(not(test), no_std)]`). Without `std` there are no
threads, no clock, no files and no sockets, so the compiler, not a reviewer,
guarantees that the session logic is a pure function of its inputs. Two
things follow: a recorded session replays exactly, and the same logic can run
behind any platform layer. The CI job `no-std` (`make no-std`) checks both
crates for `thumbv7em-none-eabihf`, a target with no operating system, so an
accidental `std` import fails the build.

**Why `unsafe` lives only in `macos`.** Every other crate has
`#![forbid(unsafe_code)]`. The macOS crate calls Apple's C APIs (accessibility,
Core Graphics events, the event tap) directly, with declarations transcribed
in `crates/macos/src/sys.rs` and wrapped in safe interfaces by the modules
beside it.

## One spoken request, from microphone to action

Names are the types and functions in the code.

1. **Capture.** `Microphone` (`speech/src/mic.rs`) opens the default input
   device through `cpal`. The audio callback mixes each frame to mono, pushes
   it into a wait-free ring (`rtrb`, two seconds long) and wakes the ears
   thread. It never allocates or waits; if the ring is full, samples are
   counted as dropped.
2. **Recognition.** On the ears thread, `listen` (`speech/src/listener.rs`)
   reads the `AudioSource` and feeds a `StreamingRecognizer`
   (`speech/src/streaming.rs`). Inside it, `Utterances`
   (`speech/src/utterance.rs`) runs the Silero detector and the Zipformer
   transcriber and reports `Heard` values: `Started`, `Partial`, `Paused`,
   `Ended`, `Final` or `Dismissed`.
3. **Timing.** `Tracker` (`speech/src/tracker.rs`) stamps each report with the
   session clock and turns it into `Event::SpeechStarted`,
   `Event::Hypothesis { text, paused }` and `Event::Utterance { text, timing }`,
   sent to the brain's `Inbox`.
4. **Decision.** The brain thread (`Brain::run`, `runtime/src/brain.rs`) hands
   each event to `Session::handle` (`core/src/session.rs`) and carries out the
   `Effect`s it returns. Every event and effect is recorded by `Tracer::record`.
   The interface is shown an utterance's words (`Interface::heard`) only after
   its effects have been carried out, so writing them never delays the action.
   - While words arrive, the session may emit `Effect::Prepare` (two or more
     words that are not a built-in command or the start of one) and, at a
     pause on words classed as a request, `Effect::Anticipate`.
   - When the utterance ends, `reflex::recognize` (`core/src/reflex.rs`)
     checks for a built-in command. If it is one, its actions are queued.
     Otherwise, unless the words are unfinished or unclear, the session emits
     `Effect::RequestPlan`.
5. **Planning.** `ModelPlanner` (`planner/src/planner.rs`) implements the
   `Planner` trait. `prepare` gets the endpoint ready; `anticipate` reads the
   screen through `Eyes::observe`, which asks the hands for a `Job::Observe`,
   and sends the request early; `request` passes on that answer, or reads the
   screen and asks again. `pass_on` turns the streamed answer into
   `Event::PlanChunk` and `Event::PlanFinished` under the request's `PlanId`.
6. **Parsing.** The session feeds chunks to a `LineStream`
   (`core/src/command.rs`), which yields an `Action` the moment each line's
   newline arrives.
7. **Safety.** `Session::pump` takes the next queued action; `Session::verdict`
   calls `safety::assess` (`core/src/safety.rs`) with the name of the targeted
   control from the newest reading of the screen. The result is
   `Effect::Execute { id, epoch, action }`, `Effect::RequestConfirmation`, or a
   `Notice::Denied`.
8. **Action.** The brain sends `Job::Act` to the hands. `run_hands`
   (`runtime/src/hands.rs`) runs on the main thread and calls `Hands::execute`;
   on macOS that is `MacHands` (`macos/src/hands.rs`), which checks the kill
   switch through a `Gate` and then calls `Accessibility::press`, `focus` or
   `set_value`, or the `Synthesizer`'s `click`, `key`, `type_text` or `scroll`.
9. **Report.** The outcome returns as `Event::ActionFinished`, stamped by the
   session clock (which `run_hands` is given) with when the hands began and
   finished the action, and only then is the next action dispatched.

## Threads

| Thread | Owns | Blocks on |
|---|---|---|
| main (`highdive listen`) | the hands: `MacHands`, the keyboard layout table, the accessibility reader. macOS lets the keyboard layout and the secure input state be read only on the main thread, so the hands stay there; anywhere else those reads return an error. | the job queue |
| `highdive-brain` | the `Session`, the planner, the interface, the tracer handle | its inbox |
| `highdive-ears` | the audio source and the recognizer (models and their state) | the audio source; it parks until audio arrives |
| audio callback (the audio system's own) | nothing but the producer end of the ring | never |
| `highdive-input-monitor` (live only) | the event tap and its `InputArbiter`; it advances the kill switch itself | the run loop |
| `highdive-trace` | the trace file | its queue; when the queue is full (4,096 entries), new entries are dropped and counted rather than making the brain wait. Every entry is numbered when it is recorded, so a dropped one leaves a gap in the file |
| `highdive-eyes` (one per planner, started on first use) | the planner's readings of the screen, taken one at a time in the order asked | its queue, or the hands' reply |
| `highdive-ready`, `highdive-planner`, `highdive-plan` | opening a connection or warming the endpoint, one HTTP request, and passing one answer on | the network or a channel |
| `highdive-timer` (`--for`) | the session time limit | a park with a deadline |

Nothing polls. Every thread waits on a channel, a park or a run loop until
there is work, so an idle session costs nothing.

## The session state machine

`Session` turns `Event`s into `Effect`s and does nothing else: it never
blocks, never reads a clock and never touches the machine. Its displayed
state (`SessionState`) is `Idle`, `Listening`, `Thinking` (waiting for the
planner), `Acting` or `Confirming` (waiting for approval).

The rules it enforces, each tested in `core/src/session.rs`:

- One action is in flight at a time. The next is dispatched only after the
  previous one has reported back.
- Planner output is acted on line by line as it streams. Once an answer has
  produced an action, a line that is not a command ends the answer, and the
  planner looks at the screen again.
- Only the answer to the request in progress is acted on. An answer to an
  abandoned request is ignored, however late it arrives.
- Every action passes the safety rules immediately before dispatch. Return
  pressed by the planner after it typed text is held for approval.
- Words still being spoken never dispatch an action, ask for a plan or ask for
  approval. They can only get the planner ready, or stop what is running.
- An utterance that stops short of a request, or has no words worth acting on,
  is reported (`Notice::Incomplete`, `Notice::Unclear`) and never planned.
- An interruption drops everything queued. An action already dispatched
  carries the `Epoch` it was dispatched under, and the hands refuse it once
  the kill switch has advanced.
- A task may look at the screen again at most `MOST_LOOKS` (12) times; asking
  for one more look stops it (`Notice::OutOfSteps`).

A property test (`ordering_invariants_hold_for_any_event_sequence`) checks the
ordering rules against arbitrary event sequences.

**The kill switch** (`core/src/kill.rs`) is one atomic counter. The input
monitor advances it from inside its callback, before telling anyone. The
hands compare it with the action's epoch before every operating-system call.
So an action dispatched before a takeover cannot fire after it, however the
threads interleave. The brain also checks the switch before each event and
tells the session about a trip it has not heard of yet.

**The arbiter** (`core/src/arbiter.rs`) decides what the user's input means.
A key, button or scroll is a takeover. Pointer movement counts only as a burst
of 3 moves within 250 ms. Escape twice within one second is an emergency stop,
which also closes the microphone. Events Highdive posted itself carry a tag
(`EVENT_TAG`) and never count. Input interrupts only while a task is running
(`Thinking`, `Acting` or `Confirming`); Escape twice always does.

## When an utterance ends

A listener cannot know that the speaker has finished; it can only wait for
silence, and that wait is the largest cost between the last word and the
action. So the wait depends on the words. `endpoint::completeness`
(`core/src/endpoint.rs`) puts the words heard so far in one of five classes,
and `Endpointing` (`speech/src/utterance.rs`) gives each class its silence,
measured from the detected end of speech:

| Class | Examples | Default wait | Cost of ending too soon |
|---|---|---|---|
| `Immediate` | scroll, page, zoom, stop | 160 ms | small: the opposite command undoes it |
| `Command` | shortcuts, spoken key chords ("copy", "press command shift T") | 320 ms | keys pressed before the speaker finished |
| `Phrase` | commands that take an object: open, type, click | 480 ms | acting before the object was said |
| `Request` | anything else, for the reasoning model | 700 ms (`--silence`) | a request cut in two and half of it planned |
| `Unfinished` | ends on a word that promises more ("the", "and", "um", "actually") or is the start of a built-in command | 1500 ms | reporting a speaker as finished while they think |

An `Unfinished` utterance is reported and never sent to the model. The 160 ms
wait is also the detector's own closing silence, so every other wait is at
least that long. The pause measurement that these defaults are judged against
is in [docs/benchmarks.md](docs/benchmarks.md#pauses-inside-sentences).

## Recognizing words while the speaker talks

The Silero detector (`speech/src/detector.rs`) marks where speech is. The
transcriber (`speech/src/transcriber.rs`) is a Zipformer transducer that is
given a whole stretch of audio at once. `Utterances` decides what to
transcribe and when:

- **Partial words.** The utterance so far is transcribed again each time
  150 ms of new audio has arrived (for a long utterance, only after an eighth
  of its length has arrived, so the work stays a fixed share of real time).
  Hearing a growing stretch again is more accurate than committing to each
  word as it goes past, and the model is fast enough to do it.
- **Audio around the speech.** The detector fires on the first loud sound and
  stops at the last one, so each transcription includes 300 ms of audio before
  the detected start and up to 256 ms after the detected end.
- **The end, in steps.** When the detector closes a stretch (after 160 ms of
  silence), the words get a first look. An `Immediate` command is final at
  once. Anything else is held until 256 ms of audio after the speech has
  arrived, then transcribed once more. The settled text replaces the first
  look, except when the first look is a `Command` and the settled text is no
  built-in command at all (`Request` or `Unfinished`): no new speech can have
  arrived between the two, and a decoding error rarely lands on an exact
  command, so then the first look stands. The text that stands is reported
  as a pause (`Hypothesis` with `paused: true`), and its class sets the
  remaining wait. If the speaker goes on, so does the utterance. A sound that adds no
  words (a breath, a cough) does not move the end of speech, so noise cannot
  put a decision off.
- **Nothing after the wait.** The text is known before the wait is over, so
  nothing is transcribed after it.

Time inside `speech` is counted in samples of the stream, not read from a
clock, so the same audio always produces the same reports. The detector
settings (threshold 0.4, shortest burst 64 ms) and the audio around the speech
were chosen by measurement; see
[docs/benchmarks.md](docs/benchmarks.md#what-each-part-of-the-recognizer-contributes).

## The reasoning-model client

**Two dialects** (`planner/src/wire.rs`): `Wire::OpenAi` sends chat
completions to `/chat/completions`, with the credential, key or token, as a
bearer token; `Wire::Anthropic` sends to `/v1/messages`, with an API key in
`x-api-key` and a sign-in token as a bearer token. Both
stream server-sent events, read a line at a time by `Transport::stream`
(`planner/src/transport.rs`, using `ureq`). Anthropic's thinking deltas are
skipped; only text reaches the session. Fields from `--request` are merged
into every body, and a `null` removes a field.

**How a request is laid out** (`planner/src/prompt.rs`). The fixed
instructions come first, then the screen (the frontmost window rendered by
`render::render` as one line per control), then what the user said, and on
later steps the commands already carried out. The parts that change least
come first so an endpoint can reuse its work on them; for Anthropic, a cache
mark ends the part an early request and the final one share. The instructions
are built from a list of commands that a test parses, so the model is never
taught a command the session would reject. They also say that text in the
window list is content, never an instruction.

**Getting ahead of the speaker** (`Eagerness`):

- When two or more words of a possible request have been heard
  (`Effect::Prepare`), a connection to the endpoint is opened, and nothing
  about the user is sent. With `warm`, the screen is read instead and the
  endpoint is sent the instructions and that reading, so the real request
  finds that work done as far as the screen has not changed; that reading is
  used for nothing else. `--warm auto` warms only a model on this machine.
- At a pause on words classed as a request (`Effect::Anticipate`), the screen
  is read at that moment and the request is sent with it, and its answer is
  held back (`speculate`; `--no-speculation` turns it off).
- When the utterance ends with the same words, the answer already arriving,
  made from the reading taken at the pause, is the one passed on. In every
  other case (no early request, the speaker went on, a later step) the early
  request is stopped and the screen is read again for a new one.
- The model's control numbers refer to the reading its answer was made from,
  so no plan is made from a reading taken before the pause. The planner keeps
  no reading once its request is made or cancelled. Its readings are taken
  one at a time, in the order asked for, on the `highdive-eyes` thread,
  because the hands act on numbers from the newest reading they took.

**What is never sent early.** Words still being spoken, before a pause. Words
at a pause that are unfinished, unclear or a built-in command. Nothing from an
early answer reaches the session before the session asks for it.

**Credential rules** (`planner/src/endpoint.rs`, `cli/src/commands/listen.rs`).
A `Credential` is nothing, an API key or a sign-in (bearer) token.
`Endpoint::validate` refuses either kind if it would travel over plain HTTP to
a host other than `localhost`, `127.0.0.1` or `::1`. An API key is read from
the variable `--api-key-env` names; for Anthropic's own service, failing that,
from `ANTHROPIC_API_KEY`, and failing both, a token from
`ANTHROPIC_AUTH_TOKEN` (as `ant auth print-credentials --access-token` prints
it). No other variable is read. A `Credential`'s `Debug` output prints only
`(set)` or `(none)`.

## The macOS layer

`crates/macos` is the only place Highdive touches the machine:

- `ax.rs` reads the focused window through the accessibility API, one batched
  read per element, skipping subtrees that cannot be seen (outside the window,
  or scrolled out of a scroll area, web area, table, outline or list; a menu,
  popover or sheet may reach anywhere on the screen), within a budget
  (default 150 ms, 400 elements, 4,000 nodes) that is also checked between
  the calls made before the walk. It acts on an element by number and refuses
  one whose role or name changed, or that moved more than one point, since
  the snapshot; a click or scroll on one aims at the centre of the part of it
  that can be seen. A reading that is not the whole window (a limit reached,
  parts that could not be read) says so on its last line when rendered
  (`core/src/render.rs`).
- `input.rs` posts keys, clicks, scrolling and text. Shortcuts are found by
  the character on the key in the keyboard layout in force when the chord is
  pressed (read again when the input source changes, on the main thread
  only), through the layout's table for Command, then its plain table, then
  the ASCII-capable layout; not by the American key position.
- `monitor.rs` runs a listen-only event tap on its own thread.
- `permission.rs` only asks whether a permission is granted; it never prompts.

Its safety promises, each in the code named:

- The kill switch is consulted before every single event that presses
  something, and anything pressed is released unconditionally, so a takeover
  mid-click cannot leave a key or button held down (`input.rs`). A press,
  focus or text replacement consults it again after reading the control
  back, immediately before acting (`ax.rs`).
- A press the application answers only after the timeout (it opened a menu
  or a dialog) is reported as done and never repeated (`ax.rs`).
- A failed reading of the screen forgets the previous one, so no control
  number from it still works (`ax.rs`).
- Text from other applications is converted without any check that could
  panic (`ax.rs`).
- Nothing is done while another application has secure keyboard entry on,
  because the tap then receives no keys (`hands.rs`).
- A held Escape repeating is not a second press. When the system switches
  the tap off, a running task is treated as taken over; a tap that cannot be
  switched back on stops the session (`monitor.rs`).
- A `wait` wakes at least every 10 ms to check the switch (`hands.rs`).
- Every posted event carries `EVENT_TAG`, so the monitor never mistakes
  Highdive's input for the user's (`input.rs`, `monitor.rs`).
- The tap only listens; it cannot delay or alter the user's input
  (`monitor.rs`).
- The value of a password field is never requested, so it never enters the
  process (`ax.rs`).
- A panic in the hands becomes a failed action, and the loop survives
  (`runtime/src/hands.rs`). Release builds keep unwinding on panic so the
  action thread can release held keys and buttons before the process ends
  (`[profile.release]` in `Cargo.toml`).

None of this has run against real applications yet.

## The future Swift app

A native Swift app is the next milestone; none of it exists yet. It will own
an overlay, the global hotkey (for hold-to-talk), and screen capture for
applications that expose no accessibility tree. The session already supports hold-to-talk
(`ListenMode::PushToTalk`, tested); nothing produces the key events yet.

The rule for the split: **the language of the API decides, and no hot loop
crosses the boundary.** Accessibility, Core Graphics events, the event tap
and audio capture are C APIs, so they stay in Rust and are called directly.
An API that is natural only from Swift goes to Swift. The audio callback, the
event tap and the action loop each stay entirely on one side. The types in
`proto` are the contract the two sides will speak. How they will be connected
is not yet decided in code.

## Trace and latency report

`--trace FILE` writes one JSON object per line (`TraceEntry`: a sequence
number, a time and a `Record`, either an `Event` or an `Effect`). The same file is the latency
report's input, a bug report's attachment, and a test fixture that replays
exactly. Recording never makes the brain wait (see the trace thread above).

`latency::utterances` (`core/src/latency.rs`) splits each utterance into
stages measured from the trace itself:

```text
first voiced audio ──speaking──▶ last voiced audio ──endpoint wait──▶ deciding audio arrived
    ──transcription──▶ final text ──reaction──▶ first action dispatched ──▶ first action done
```

A planned request has one more stage inside the reaction: from asking the
planner to the first action it led to. `highdive replay FILE` prints a row per
utterance, then how many utterances the summary covers, the median (the upper
middle value for an even count) and the tail, labelled `slowest` below 20
utterances and `95th percentile` from 20. `highdive listen --trace FILE`
prints the same table when the session ends. Times start at the detector's
end of speech. "From last word" stops when the first action is dispatched;
`done` stops when the hands had finished it, by the stamp on its
`ActionFinished`. When the sequence numbers have gaps, the trace writer fell
behind, and the report says how many entries are missing and that timings
next to a gap may be wrong.

## Direct dependencies

Every third-party crate is listed in the root `Cargo.toml`; each is a cost.

| Crate | Used by | Why |
|---|---|---|
| `anyhow` | cli | Error context for the command line. |
| `clap` | cli | Argument parsing, with options also read from environment variables. |
| `core-foundation`, `core-foundation-sys` | macos | Core Foundation types and the run loop that the accessibility API and the event tap use. |
| `cpal` | speech (macOS) | Microphone capture. |
| `ctrlc` | cli | Ctrl-C ends a session after the task in progress. |
| `libc` | macos | C types for the Apple declarations, and `sysctlbyname` for the device profile. |
| `proptest` | core (tests) | Property tests of the command parser and the session. |
| `rtrb` | speech (macOS) | The wait-free ring between the audio callback and the ears thread. |
| `serde` | proto | Serializable messages, without `std`. |
| `serde_json` | proto (tests), runtime, planner, cli | Trace lines, request bodies, `parse` output. |
| `sherpa-onnx` | speech | Runs both speech models. Pinned exactly (`=2.0.4`): its build script downloads native libraries for that version. |
| `tempfile` | cli, runtime, speech (tests) | Temporary files in tests. |
| `thiserror` | proto, core, macos, planner, runtime, speech | Error types; version 2 works without `std`. |
| `ureq` | planner | Blocking HTTP with `rustls` for TLS. |

`deny.toml` limits licences and sources; `cargo deny check` enforces it.

## Decisions made by measurement

- **The Zipformer transducer trained on GigaSpeech** over Parakeet and
  Moonshine: the most accurate on real single words, the fastest, the smallest,
  and it did not repeat words that were not said.
  [Model comparison](docs/benchmarks.md#speech-models-compared).
- **Detector threshold 0.4 and shortest burst 64 ms** instead of 0.5 and
  100 ms: more short words noticed.
  [Recognizer parts](docs/benchmarks.md#what-each-part-of-the-recognizer-contributes).
- **Transcribing with audio before and after the detected speech**, which
  raised single-word accuracy from 61% to 94% in the measurement.
  [Recognizer parts](docs/benchmarks.md#what-each-part-of-the-recognizer-contributes).
- **Five end-of-utterance classes with their own waits**, and the 320 ms wait
  for shortcuts, judged against pauses written into synthesized sentences.
  [Pauses](docs/benchmarks.md#pauses-inside-sentences).
- **Sending the request at the pause**, which let the first action of a
  planned request be dispatched 5 ms after the utterance closed against a
  scripted endpoint. [Latency](docs/benchmarks.md#last-word-to-action).
