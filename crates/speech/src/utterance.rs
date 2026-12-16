//! One utterance at a time, from its first sound to its final text.
//!
//! The detector says where speech is and the transcriber says what a stretch
//! of audio contains. This module decides what to transcribe and when, and
//! when an utterance is over.
//!
//! Words are reported while the speaker is still talking: the utterance so
//! far is transcribed again each time enough new audio has arrived. The
//! model is fast enough for that, and hearing a growing stretch again is far
//! more accurate than committing to each word as it goes past.
//!
//! The end is decided in steps. The detector closes a stretch of speech after
//! a short silence, and what was said is transcribed then. A harmless command
//! that its opposite undoes, such as "scroll down", is final at once. Anything
//! else is held. Once a quarter of a second of audio after the speech has
//! arrived, the words are transcribed once more, because the first look had
//! less of the sound after the last word and is usually the less reliable.
//! That settled text replaces the first look, with one exception: when the
//! first look was a built-in command made of key chords and the settled text
//! is no built-in command at all, the first look stands. No new speech can
//! have arrived between the two looks, so they differ only in how the same
//! sound was decoded, and a decoding error rarely lands on an exact command by
//! chance; through a real microphone "press command shift t" once settled into
//! "press command shifty". The text that stands is reported as a pause, and
//! its kind decides how much more silence to wait for: the more it costs to
//! act on too soon, and the likelier the speaker is to go on, the longer. If
//! the speaker goes on, so does the utterance. A sound that adds no words,
//! such as a breath or a cough, leaves the end of the speech and the wait
//! where they were, so noise cannot put a decision off. The text is therefore
//! known before the wait is over and nothing is transcribed after it.
//!
//! Time here is counted in samples of the stream, never read from a clock,
//! so the same audio always produces the same reports.

use std::{collections::VecDeque, mem, time::Duration};

use highdive_core::endpoint::{self, Completeness};

use crate::{
    detector::{DETECTION_DELAY, Detector, Span},
    engine::Heard,
    transcriber::Transcriber,
};

/// Audio transcribed from before the detected start of speech: 300 ms.
///
/// The detector fires on the first loud sound, which comes after the first
/// sound, and it stops at the last loud one. Measured on 320 recordings of
/// single words, with 300 ms wherever audio after the speech was added: 61%
/// transcribed right from the detected stretch alone, 78% with 300 ms before
/// it, 81% with 300 ms after it instead, and 94% with both.
const PRE_ROLL: u64 = 4_800;

/// Audio transcribed from after the detected end of speech, as far as it has
/// arrived: 256 ms. The words are settled once this much has arrived.
///
/// The measurement behind [`PRE_ROLL`] used 300 ms here: with 300 ms before
/// and after, 94% of the 320 single words were right, and 91% when only
/// 150 ms after the speech had arrived. The first look at the words, taken
/// when the detector closes the stretch, has about that little behind it.
/// 256 ms itself was not measured. The settled words must be known before
/// the shortest wait that uses them ends, the 320 ms of a key-chord command,
/// and the second transcription that settles them takes about 30 ms. 256 ms
/// is the last whole detector window from which it still finishes before
/// that deadline with time to spare; from the next one, 288 ms, it would end
/// at about 318 ms, with none.
const POST_ROLL: u64 = 4_096;

/// Audio kept while nobody is speaking: enough to reach from the moment the
/// detector reports speech back to [`PRE_ROLL`] before the speech began.
const QUIET_HISTORY: u64 = 8_000;

/// New audio needed before the words so far are transcribed again: 150 ms.
const PARTIAL_EVERY: u64 = 2_400;

/// A long utterance is transcribed again only after this fraction of its
/// length has arrived as new audio, so the work stays a fixed share of real
/// time however long someone speaks.
const PARTIAL_SHARE: u64 = 8;

/// The length of one sample at the models' rate, in nanoseconds.
const SAMPLE_NANOS: u64 = 62_500;

/// When an utterance is considered over.
///
/// Every wait is silence the speaker has to sit through before anything
/// happens, and every wait that is too short acts on half a sentence. So
/// each kind of utterance, as [`endpoint::completeness`] classes its words,
/// waits as long as being wrong about it costs. All waits are measured from
/// the end of the detected speech. Apart from the first, none ends before
/// the words have settled, 256 ms after the speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpointing {
    /// Silence that ends a harmless command its opposite undoes: "scroll
    /// down", "zoom in", "stop". Acting on one too soon costs little, as the
    /// speaker can say the rest and the command is easily reversed.
    ///
    /// It is also the silence after which the detector closes a stretch of
    /// speech, the first moment the words are looked at, so every other wait
    /// is at least this long.
    pub immediate_silence: Duration,
    /// Silence that ends any other built-in command made of key chords:
    /// "copy", "new tab", "press command shift T". Protects against pressing
    /// keys before the speaker has finished: "copy ... that file to the
    /// desktop" copying at once, or a chord spoken one key at a time coming
    /// apart. Costs that much delay on every shortcut.
    pub command_silence: Duration,
    /// Silence that ends a built-in command that takes an object: "open
    /// safari", "type hello", "click". Protects against acting before the
    /// object, or the rest of the request, has been said. Costs that much
    /// delay on every such command.
    pub phrase_silence: Duration,
    /// Silence that ends a request for the reasoning model. Protects against
    /// cutting a request spoken with a pause in it in two and planning the
    /// first half alone. Costs that much delay before the request is final,
    /// although the reasoning model can start on the settled words sooner.
    pub request_silence: Duration,
    /// Silence that ends an utterance whose words promise more: the start of
    /// a command, a last word that joins or introduces what follows, a
    /// hesitation, or a retraction. Protects against reporting as incomplete
    /// a speaker who is only thinking of the next word. Costs this long a
    /// wait before a speaker who really stopped there hears that nothing was
    /// done.
    pub unfinished_silence: Duration,
    /// Longest utterance before it is cut regardless of silence.
    pub longest_utterance: Duration,
}

impl Default for Endpointing {
    fn default() -> Self {
        Self {
            immediate_silence: Duration::from_millis(160),
            command_silence: Duration::from_millis(320),
            phrase_silence: Duration::from_millis(480),
            request_silence: Duration::from_millis(700),
            unfinished_silence: Duration::from_millis(1_500),
            longest_utterance: Duration::from_secs(20),
        }
    }
}

impl Endpointing {
    /// The silence that ends an utterance of `class`.
    const fn silence(&self, class: Completeness) -> Duration {
        match class {
            Completeness::Immediate => self.immediate_silence,
            Completeness::Command => self.command_silence,
            Completeness::Phrase => self.phrase_silence,
            Completeness::Request => self.request_silence,
            Completeness::Unfinished => self.unfinished_silence,
        }
    }
}

/// The audio given to the detector, addressable by its position in the stream.
///
/// The detector reports where speech is as sample counts since it was last
/// reset. Keeping a copy under the same numbering is what lets an utterance
/// be transcribed with the audio around it.
#[derive(Debug, Default)]
struct History {
    samples: Vec<f32>,
    /// Stream position of the first sample held.
    origin: u64,
    /// Where the previous utterance ended. Nothing before it is transcribed
    /// again, so one utterance cannot begin with the end of the last.
    floor: u64,
}

impl History {
    /// The stream position just past the newest sample.
    fn end(&self) -> u64 {
        self.origin
            .saturating_add(u64::try_from(self.samples.len()).unwrap_or(u64::MAX))
    }

    fn push(&mut self, samples: &[f32]) {
        self.samples.extend_from_slice(samples);
    }

    /// The audio of `span` with up to `before` samples ahead of it and up to
    /// `after` behind it, as far as that audio is held and belongs to this
    /// utterance.
    fn around(&self, span: Span, before: u64, after: u64) -> &[f32] {
        let from = span
            .start
            .saturating_sub(before)
            .max(self.floor)
            .max(self.origin);
        let to = span.end.saturating_add(after).min(self.end());
        let index = |position: u64| {
            usize::try_from(position.saturating_sub(self.origin)).unwrap_or(usize::MAX)
        };
        self.samples.get(index(from)..index(to)).unwrap_or_default()
    }

    /// Drops audio before `position`.
    fn forget_before(&mut self, position: u64) {
        let position = position.min(self.end());
        let Some(count) = position
            .checked_sub(self.origin)
            .and_then(|n| usize::try_from(n).ok())
        else {
            return;
        };
        self.samples.drain(..count);
        self.origin = position;
    }

    /// Marks an utterance as having ended at `position`.
    fn finish_utterance(&mut self, position: u64) {
        self.floor = position;
        self.forget_before(position);
    }

    /// Keeps only what a new utterance could still need.
    fn trim_while_quiet(&mut self) {
        self.forget_before(self.end().saturating_sub(QUIET_HISTORY));
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// An utterance the speaker has paused in.
#[derive(Debug)]
struct Held {
    /// From the start of the utterance to the end of its words.
    span: Span,
    /// Where its last sound ended: later than `span` when a sound that added
    /// no words followed them.
    through: u64,
    /// What it says.
    text: String,
    /// The stream position at which it is final unless speech resumes. None
    /// until the words have settled, because no deadline is acted on before.
    until: Option<u64>,
}

/// Where things stand within an utterance.
#[derive(Debug)]
enum Stage {
    /// Nobody is speaking.
    Quiet,
    /// Someone is speaking.
    Speaking {
        /// Where the utterance began.
        start: u64,
        /// The stream position the words were last transcribed up to.
        heard_to: u64,
        /// The words last reported.
        text: String,
        /// The utterance as it stood when the speaker went on after a pause.
        held: Option<Held>,
    },
    /// The speaker has paused and may be finished.
    Holding {
        /// The utterance so far.
        held: Held,
        /// The words last reported.
        reported: String,
    },
}

/// Something to report, placed in the stream rather than in time: how long
/// ago it happened depends on how much audio has arrived by the time it is
/// collected.
#[derive(Debug)]
enum Report {
    Started { at: u64 },
    Partial(String),
    Paused(String),
    Ended { at: u64 },
    Final(String),
    Dismissed,
}

/// Follows a stream of audio and reports the utterances in it.
#[derive(Debug)]
pub(crate) struct Utterances<D, T> {
    detector: D,
    transcriber: T,
    endpointing: Endpointing,
    history: History,
    stage: Stage,
    ready: VecDeque<Report>,
}

impl<D: Detector, T: Transcriber> Utterances<D, T> {
    pub(crate) fn new(detector: D, transcriber: T, endpointing: Endpointing) -> Self {
        Self {
            detector,
            transcriber,
            endpointing,
            history: History::default(),
            stage: Stage::Quiet,
            ready: VecDeque::new(),
        }
    }

    /// Takes the next window of the stream.
    pub(crate) fn accept(&mut self, window: &[f32]) {
        self.detector.accept(window);
        self.history.push(window);
        while let Some(closed) = self.detector.closed() {
            self.close(closed);
        }
        self.advance();
    }

    /// Reports one thing noticed since the last call, oldest first.
    ///
    /// `unseen` is how many samples the caller holds that have arrived but do
    /// not yet fill a window. They count towards how long ago things happened.
    ///
    /// The words so far are transcribed here rather than in
    /// [`accept`](Self::accept), so that happens once the caller has handed
    /// over all the audio it has, and never in the middle of catching up.
    pub(crate) fn poll(&mut self, unseen: u64) -> Option<Heard> {
        let newest = self.history.end().saturating_add(unseen);
        let ago = |at: u64| duration(newest.saturating_sub(at));
        match self.ready.pop_front() {
            Some(Report::Started { at }) => Some(Heard::Started { ago: ago(at) }),
            Some(Report::Partial(text)) => Some(Heard::Partial(text)),
            Some(Report::Paused(text)) => Some(Heard::Paused(text)),
            Some(Report::Ended { at }) => Some(Heard::Ended { silence: ago(at) }),
            Some(Report::Final(text)) => Some(Heard::Final(text)),
            Some(Report::Dismissed) => Some(Heard::Dismissed),
            None => self.hypothesis().map(Heard::Partial),
        }
    }

    /// Discards the utterance in progress and restarts the stream.
    pub(crate) fn reset(&mut self) {
        self.detector.reset();
        self.history.clear();
        self.stage = Stage::Quiet;
        self.ready.clear();
    }

    /// The detector has closed a stretch of speech.
    fn close(&mut self, closed: Span) {
        let (start, reported, held) = match mem::replace(&mut self.stage, Stage::Quiet) {
            Stage::Speaking {
                start, text, held, ..
            } => (start.min(closed.start), text, held),
            Stage::Holding { held, reported } => (held.span.start, reported, Some(held)),
            Stage::Quiet => {
                self.ready.push_back(Report::Started { at: closed.start });
                (closed.start, String::new(), None)
            }
        };
        let utterance = Span {
            start,
            end: closed.end,
        };
        let text = self.transcribe(utterance);
        match held {
            // The sound added no words: a breath, a click, a cough. It moves
            // neither the end of the speech nor the deadline, which may
            // already have passed.
            Some(held) if held.text == text => {
                self.stage = Stage::Holding {
                    held: Held {
                        through: held.through.max(closed.end),
                        ..held
                    },
                    reported,
                };
            }
            Some(_) | None => self.look(utterance, text, reported),
        }
    }

    /// Follows the stage through one more window.
    fn advance(&mut self) {
        let now = self.history.end();
        let speaking = self.detector.speaking();
        match mem::replace(&mut self.stage, Stage::Quiet) {
            Stage::Quiet if speaking => {
                let start = now.saturating_sub(DETECTION_DELAY);
                self.ready.push_back(Report::Started { at: start });
                self.stage = Stage::Speaking {
                    start,
                    heard_to: now,
                    text: String::new(),
                    held: None,
                };
            }
            Stage::Quiet => self.history.trim_while_quiet(),
            Stage::Holding { held, reported } if speaking => {
                self.stage = Stage::Speaking {
                    start: held.span.start,
                    heard_to: now,
                    text: reported,
                    held: Some(held),
                };
            }
            Stage::Holding {
                held:
                    Held {
                        span,
                        through,
                        text,
                        until: Some(until),
                    },
                ..
            } if now >= until => self.finish(span, through, text),
            Stage::Holding {
                held:
                    Held {
                        span,
                        through,
                        text: first,
                        until: None,
                    },
                ..
            } if now >= span.end.saturating_add(POST_ROLL) => {
                let second = self.transcribe(span);
                self.settle(span, through, settled(first, second));
            }
            stage @ (Stage::Speaking { .. } | Stage::Holding { .. }) => self.stage = stage,
        }
    }

    /// Takes the first look at an utterance the speaker has just paused in,
    /// which `text` is a transcription of.
    fn look(&mut self, span: Span, text: String, reported: String) {
        if self.history.end() >= span.end.saturating_add(POST_ROLL) {
            // All the audio after the speech that a transcription uses had
            // already arrived: these words have settled.
            self.settle(span, span.end, text);
            return;
        }
        if !text.is_empty()
            && (endpoint::completeness(&text) == Completeness::Immediate || self.too_long(span))
        {
            self.finish(span, span.end, text);
            return;
        }
        let reported = if text.is_empty() || text == reported {
            reported
        } else {
            self.ready.push_back(Report::Partial(text.clone()));
            text.clone()
        };
        self.stage = Stage::Holding {
            held: Held {
                span,
                through: span.end,
                text,
                until: None,
            },
            reported,
        };
    }

    /// Decides what to do with an utterance the speaker has paused in, now
    /// that its words, `text`, have settled.
    fn settle(&mut self, span: Span, through: u64, text: String) {
        if text.is_empty() {
            self.history.finish_utterance(through);
            self.ready.push_back(Report::Dismissed);
            self.stage = Stage::Quiet;
            return;
        }
        let class = endpoint::completeness(&text);
        let until = span
            .end
            .saturating_add(samples(self.endpointing.silence(class)));
        if class == Completeness::Immediate || self.too_long(span) || self.history.end() >= until {
            self.finish(span, through, text);
            return;
        }
        self.ready.push_back(Report::Paused(text.clone()));
        self.stage = Stage::Holding {
            held: Held {
                span,
                through,
                text: text.clone(),
                until: Some(until),
            },
            reported: text,
        };
    }

    /// Declares the utterance over. Its speech ended with `span`, and its
    /// last sound at `through`.
    fn finish(&mut self, span: Span, through: u64, text: String) {
        self.history.finish_utterance(through);
        self.ready.push_back(Report::Ended { at: span.end });
        self.ready.push_back(Report::Final(text));
        self.stage = Stage::Quiet;
    }

    /// The words in `span`, with the audio around it.
    fn transcribe(&mut self, span: Span) -> String {
        self.transcriber
            .transcribe(self.history.around(span, PRE_ROLL, POST_ROLL))
    }

    fn too_long(&self, span: Span) -> bool {
        span.len() >= samples(self.endpointing.longest_utterance)
    }

    /// Transcribes the words so far if enough new audio has arrived, and
    /// reports them if they changed.
    fn hypothesis(&mut self) -> Option<String> {
        let now = self.history.end();
        let Stage::Speaking {
            start,
            heard_to,
            text,
            ..
        } = &mut self.stage
        else {
            return None;
        };
        let due = (now.saturating_sub(*start) / PARTIAL_SHARE).max(PARTIAL_EVERY);
        if now.saturating_sub(*heard_to) < due {
            return None;
        }
        *heard_to = now;
        let so_far = Span {
            start: *start,
            end: now,
        };
        let words = self
            .transcriber
            .transcribe(self.history.around(so_far, PRE_ROLL, 0));
        if words.is_empty() || words == *text {
            return None;
        }
        text.clone_from(&words);
        Some(words)
    }
}

/// Which of two looks at the same speech stands: `first`, taken when the
/// detector closed it, or `second`, taken once the audio after it had arrived.
///
/// The second is usually the better, as it heard more of the last word. But a
/// first look that is a built-in command of key chords is strong evidence:
/// between the two looks no new speech arrived, so a second look that is no
/// built-in command at all is far likelier a decoding error than the words
/// the speaker meant.
fn settled(first: String, second: String) -> String {
    let first_is_a_command = endpoint::completeness(&first) == Completeness::Command;
    match endpoint::completeness(&second) {
        Completeness::Request | Completeness::Unfinished if first_is_a_command => first,
        Completeness::Immediate
        | Completeness::Command
        | Completeness::Phrase
        | Completeness::Request
        | Completeness::Unfinished => second,
    }
}

/// The length of `samples` of audio.
const fn duration(samples: u64) -> Duration {
    Duration::from_nanos(samples.saturating_mul(SAMPLE_NANOS))
}

/// The number of samples in `duration` of audio.
fn samples(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos() / u128::from(SAMPLE_NANOS)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::detector::WINDOW;

    /// What a scripted detector does after a given window.
    #[derive(Debug, Clone, Copy)]
    enum Change {
        Starts,
        Closes(Span),
    }

    /// A detector that follows a script, counted in windows.
    #[derive(Debug, Default)]
    struct Scripted {
        windows: u64,
        speaking: bool,
        closed: VecDeque<Span>,
        script: Vec<(u64, Change)>,
        resets: u32,
    }

    impl Detector for Scripted {
        fn accept(&mut self, window: &[f32]) {
            assert_eq!(window.len(), WINDOW);
            self.windows += 1;
            for (at, change) in &self.script {
                if *at != self.windows {
                    continue;
                }
                match change {
                    Change::Starts => self.speaking = true,
                    Change::Closes(span) => {
                        self.speaking = false;
                        self.closed.push_back(*span);
                    }
                }
            }
        }

        fn speaking(&self) -> bool {
            self.speaking
        }

        fn closed(&mut self) -> Option<Span> {
            self.closed.pop_front()
        }

        fn reset(&mut self) {
            self.resets += 1;
            self.speaking = false;
            self.closed.clear();
        }
    }

    /// A transcriber whose answer depends only on how much audio it is given,
    /// and which records each amount.
    struct ByLength {
        answer: Box<dyn Fn(usize) -> &'static str>,
        asked: Rc<RefCell<Vec<usize>>>,
    }

    impl Transcriber for ByLength {
        fn transcribe(&mut self, audio: &[f32]) -> String {
            self.asked.borrow_mut().push(audio.len());
            (self.answer)(audio.len()).to_owned()
        }
    }

    type Rig = (Utterances<Scripted, ByLength>, Rc<RefCell<Vec<usize>>>);

    fn rig(script: Vec<(u64, Change)>, answer: impl Fn(usize) -> &'static str + 'static) -> Rig {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let detector = Scripted {
            script,
            ..Scripted::default()
        };
        let transcriber = ByLength {
            answer: Box::new(answer),
            asked: Rc::clone(&asked),
        };
        (
            Utterances::new(detector, transcriber, Endpointing::default()),
            asked,
        )
    }

    /// Feeds `windows` windows and returns what was reported after each.
    fn run(utterances: &mut Utterances<Scripted, ByLength>, windows: u64) -> Vec<(u64, Heard)> {
        let mut reported = Vec::new();
        for _ in 0..windows {
            utterances.accept(&[0.0; WINDOW]);
            let window = utterances.detector.windows;
            while let Some(heard) = utterances.poll(0) {
                reported.push((window, heard));
            }
        }
        reported
    }

    /// A stretch of the stream given in milliseconds.
    const fn span(start: u64, end: u64) -> Span {
        Span {
            start: start * 16,
            end: end * 16,
        }
    }

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn partial(text: &str) -> Heard {
        Heard::Partial(text.to_owned())
    }

    fn paused(text: &str) -> Heard {
        Heard::Paused(text.to_owned())
    }

    fn final_(text: &str) -> Heard {
        Heard::Final(text.to_owned())
    }

    /// Speech from 192 ms to 800 ms: reported 128 ms after it starts, which
    /// is after window 10, and closed 160 ms after it ends, after window 30.
    /// The words settle 256 ms after it ends, after window 33.
    fn one_stretch() -> Vec<(u64, Change)> {
        vec![(10, Change::Starts), (30, Change::Closes(span(192, 800)))]
    }

    /// How much audio the first look at [`one_stretch`] is given: all of it
    /// up to window 30.
    const FIRST_LOOK: usize = 960 * 16;

    /// How much audio the settled words of [`one_stretch`] are heard from.
    const SETTLED: usize = 800 * 16 + 4_096;

    /// What is reported from the moment the detector closes [`one_stretch`],
    /// when every transcription of it reads `text`.
    fn after_the_speech(text: &'static str) -> Vec<(u64, Heard)> {
        let (mut utterances, _) = rig(one_stretch(), move |_| text);
        run(&mut utterances, 100)
            .into_iter()
            .filter(|(window, _)| *window >= 30)
            .collect()
    }

    #[test]
    fn words_are_reported_while_the_speaker_is_still_talking() {
        let (mut utterances, _) = rig(one_stretch(), |length| {
            if length < 9_000 {
                "scroll"
            } else {
                "scroll down"
            }
        });
        let reported = run(&mut utterances, 29);
        assert_eq!(
            reported,
            [
                (10, Heard::Started { ago: ms(128) }),
                (15, partial("scroll")),
                (20, partial("scroll down")),
            ],
            "unchanged words are not reported again"
        );
    }

    #[test]
    fn a_harmless_command_is_final_as_soon_as_the_detector_closes_it() {
        assert_eq!(
            after_the_speech("scroll down"),
            [
                (30, Heard::Ended { silence: ms(160) }),
                (30, final_("scroll down")),
            ]
        );
    }

    #[test]
    fn a_command_made_of_key_chords_is_final_after_the_command_silence() {
        assert_eq!(
            after_the_speech("copy"),
            [
                (33, paused("copy")),
                (35, Heard::Ended { silence: ms(320) }),
                (35, final_("copy")),
            ]
        );
    }

    #[test]
    fn a_command_that_takes_an_object_is_final_after_the_phrase_silence() {
        assert_eq!(
            after_the_speech("open safari"),
            [
                (33, paused("open safari")),
                (40, Heard::Ended { silence: ms(480) }),
                (40, final_("open safari")),
            ]
        );
    }

    #[test]
    fn a_request_for_the_reasoning_model_is_final_after_the_request_silence() {
        // 700 ms after 800 ms falls inside window 47, which ends at 1504 ms.
        assert_eq!(
            after_the_speech("close all tabs"),
            [
                (33, paused("close all tabs")),
                (47, Heard::Ended { silence: ms(704) }),
                (47, final_("close all tabs")),
            ]
        );
    }

    #[test]
    fn words_that_promise_more_are_final_only_after_the_longest_silence() {
        // 1500 ms after 800 ms falls inside window 72, which ends at 2304 ms.
        assert_eq!(
            after_the_speech("open safari and"),
            [
                (33, paused("open safari and")),
                (72, Heard::Ended { silence: ms(1_504) }),
                (72, final_("open safari and")),
            ]
        );
    }

    #[test]
    fn nothing_is_transcribed_when_the_wait_is_over() {
        let (mut utterances, asked) = rig(one_stretch(), |_| "close all tabs");
        run(&mut utterances, 100);
        // Three times while speaking, once when the detector closed the
        // stretch, and once more when the words settled.
        assert_eq!(asked.borrow().len(), 5);
        assert_eq!(asked.borrow().last(), Some(&SETTLED));
    }

    #[test]
    fn a_request_that_settles_into_a_harmless_command_is_final_when_it_settles() {
        let (mut utterances, _) = rig(one_stretch(), |length| match length {
            FIRST_LOOK => "crawl down",
            SETTLED => "scroll down",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (30, partial("crawl down")),
                (33, Heard::Ended { silence: ms(256) }),
                (33, final_("scroll down")),
            ]
        );
    }

    #[test]
    fn a_first_look_that_is_a_harmless_command_does_not_wait_to_settle() {
        let (mut utterances, asked) = rig(one_stretch(), |length| match length {
            FIRST_LOOK => "scroll down",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (30, Heard::Ended { silence: ms(160) }),
                (30, final_("scroll down")),
            ]
        );
        assert_eq!(asked.borrow().last(), Some(&FIRST_LOOK));
    }

    #[test]
    fn a_pause_is_reported_once_when_the_words_settle_and_with_the_settled_words() {
        let (mut utterances, _) = rig(one_stretch(), |length| match length {
            FIRST_LOOK => "cop",
            SETTLED => "copy",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (30, partial("cop")),
                (33, paused("copy")),
                (35, Heard::Ended { silence: ms(320) }),
                (35, final_("copy")),
            ]
        );
    }

    #[test]
    fn a_command_the_second_look_garbles_stands_as_the_first_look_heard_it() {
        let (mut utterances, _) = rig(one_stretch(), |length| match length {
            FIRST_LOOK => "press command shift t",
            SETTLED => "press command shifty",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (30, partial("press command shift t")),
                (33, paused("press command shift t")),
                (35, Heard::Ended { silence: ms(320) }),
                (35, final_("press command shift t")),
            ]
        );
    }

    #[test]
    fn of_two_different_commands_the_settled_one_wins() {
        let (mut utterances, _) = rig(one_stretch(), |length| match length {
            FIRST_LOOK => "paste",
            SETTLED => "copy",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (30, partial("paste")),
                (33, paused("copy")),
                (35, Heard::Ended { silence: ms(320) }),
                (35, final_("copy")),
            ]
        );
    }

    #[test]
    fn a_command_that_takes_an_object_gives_way_to_the_settled_words() {
        // 700 ms after 800 ms falls inside window 47, which ends at 1504 ms.
        let (mut utterances, _) = rig(one_stretch(), |length| match length {
            FIRST_LOOK => "open safari",
            SETTLED => "open safari and search for flights",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (30, partial("open safari")),
                (33, paused("open safari and search for flights")),
                (47, Heard::Ended { silence: ms(704) }),
                (47, final_("open safari and search for flights")),
            ]
        );
    }

    #[test]
    fn a_first_look_with_no_words_waits_for_the_settled_words() {
        let (mut utterances, _) = rig(one_stretch(), |length| match length {
            SETTLED => "copy",
            _ => "",
        });
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (33, paused("copy")),
                (35, Heard::Ended { silence: ms(320) }),
                (35, final_("copy")),
            ]
        );
    }

    #[test]
    fn a_sound_with_no_words_in_it_is_dismissed_once_it_has_settled() {
        let (mut utterances, asked) = rig(one_stretch(), |_| "");
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (33, Heard::Dismissed)
            ]
        );
        assert_eq!(asked.borrow().last(), Some(&SETTLED));
    }

    #[test]
    fn a_sound_that_adds_no_words_does_not_put_the_end_off() {
        // A cough from 1056 ms to 1152 ms, while "close all tabs" waits for
        // the 700 ms after 800 ms that end it.
        let script = vec![
            (10, Change::Starts),
            (30, Change::Closes(span(192, 800))),
            (37, Change::Starts),
            (41, Change::Closes(span(1_056, 1_152))),
        ];
        let (mut utterances, _) = rig(script, |_| "close all tabs");
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (15, partial("close all tabs")),
                (33, paused("close all tabs")),
                (47, Heard::Ended { silence: ms(704) }),
                (47, final_("close all tabs")),
            ]
        );
    }

    #[test]
    fn a_sound_that_adds_no_words_ends_at_once_an_utterance_whose_wait_ran_out_meanwhile() {
        // "copy" would have been final in window 35, 320 ms after 800 ms, but
        // a cough from 960 ms to 1120 ms is only closed in window 40.
        let script = vec![
            (10, Change::Starts),
            (30, Change::Closes(span(192, 800))),
            (34, Change::Starts),
            (40, Change::Closes(span(960, 1_120))),
        ];
        let (mut utterances, _) = rig(script, |_| "copy");
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (15, partial("copy")),
                (33, paused("copy")),
                (40, Heard::Ended { silence: ms(480) }),
                (40, final_("copy")),
            ]
        );
    }

    #[test]
    fn speech_that_resumes_with_more_words_continues_the_utterance_and_restarts_the_wait() {
        let script = vec![
            (10, Change::Starts),
            (30, Change::Closes(span(192, 800))),
            (34, Change::Starts),
            (55, Change::Closes(span(960, 1_600))),
        ];
        let (mut utterances, asked) = rig(script, |length| {
            if length < 20_000 {
                "open safari"
            } else {
                "open safari and search for flights"
            }
        });
        let whole = "open safari and search for flights";
        // The words settle 256 ms after 1600 ms, at the end of window 58, and
        // the request is final 700 ms after 1600 ms, inside window 72.
        assert_eq!(
            run(&mut utterances, 100),
            [
                (10, Heard::Started { ago: ms(128) }),
                (15, partial("open safari")),
                (33, paused("open safari")),
                (44, partial(whole)),
                (58, paused(whole)),
                (72, Heard::Ended { silence: ms(704) }),
                (72, final_(whole)),
            ]
        );
        assert_eq!(
            asked.borrow().last(),
            Some(&(1_600 * 16 + 4_096)),
            "the final text is transcribed from the start of the first stretch"
        );
    }

    #[test]
    fn an_utterance_never_includes_audio_from_the_one_before() {
        let script = vec![
            (10, Change::Starts),
            (30, Change::Closes(span(192, 800))),
            (37, Change::Starts),
            (52, Change::Closes(span(1_056, 1_504))),
        ];
        let (mut utterances, asked) = rig(script, |_| "scroll down");
        let reported = run(&mut utterances, 55);
        assert_eq!(
            reported
                .iter()
                .filter(|(_, heard)| matches!(heard, Heard::Final(_)))
                .count(),
            2
        );
        // 300 ms before the second stretch would reach back to 756 ms, inside
        // the first utterance, which ended at 800 ms.
        let from_the_first_end = (1_504 - 800) * 16 + (1_664 - 1_504) * 16;
        assert_eq!(asked.borrow().last(), Some(&from_the_first_end));
    }

    #[test]
    fn a_long_utterance_is_transcribed_again_less_and_less_often() {
        let (mut utterances, asked) = rig(vec![(10, Change::Starts)], |_| "and so on");
        run(&mut utterances, 322);
        let times = asked.borrow().len();
        assert!(
            (15..=35).contains(&times),
            "{times} transcriptions in ten seconds of speech"
        );
    }

    #[test]
    fn quiet_audio_is_kept_only_as_far_back_as_an_utterance_could_need() {
        let (mut utterances, _) = rig(Vec::new(), |_| "");
        run(&mut utterances, 100);
        assert_eq!(utterances.history.end(), 100 * 512);
        assert_eq!(utterances.history.origin, 100 * 512 - QUIET_HISTORY);
    }

    #[test]
    fn resetting_drops_the_utterance_in_progress() {
        let (mut utterances, _) = rig(one_stretch(), |_| "scroll down");
        run(&mut utterances, 20);
        utterances.reset();
        assert_eq!(utterances.detector.resets, 1);
        assert_eq!(utterances.history.end(), 0);
        assert!(utterances.poll(0).is_none());
    }
}
