//! How the endpoint timing copes with a speaker who pauses mid-sentence.
//!
//! Sentences are synthesized with the macOS `say` command, with silences
//! written into them, and played through the real models. An early fire is a
//! built-in command carried out although the speaker went on to say more:
//! "harmless" when that command is one its opposite undoes, such as
//! scrolling, and "early" when it is any other key chord, such as pasting. A
//! split is one request cut in two at a hesitation, its first half acted on
//! alone.
//!
//! Cases B and C are heard twice: with the default timings, and again with
//! a longer wait for key chords, so that the price of the shorter one can be
//! read off. Each clip is synthesized once.
//!
//! This is a measurement, not a check. It asserts only what makes the numbers
//! mean something: every clip was synthesized and read, and commands said
//! without a pause mostly come out as one utterance. It asserts nothing about
//! the pauses, because what it finds there is what the next change to the
//! endpoint timing will be judged against.

#![cfg(target_os = "macos")]

use std::{
    error::Error,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use highdive_core::endpoint::{Completeness, completeness};
use highdive_proto::UtteranceTiming;
use highdive_runtime::MonotonicClock;
use highdive_speech::{
    Endpointing, Recognizer as _, Recording, SpeechError, SpeechModel, StreamingRecognizer,
    transcribe_recording,
};

/// Voices with different accents and speaking rates.
const VOICES: [&str; 3] = ["Samantha", "Daniel", "Karen"];

/// The wait for a key chord in the second hearing of cases B and C.
const SLOWER_COMMAND_SILENCE: Duration = Duration::from_millis(480);

/// The classes of utterance, in the order their waits are listed.
const CLASSES: [Completeness; 5] = [
    Completeness::Immediate,
    Completeness::Command,
    Completeness::Phrase,
    Completeness::Request,
    Completeness::Unfinished,
];

/// Pauses inside a sentence, in milliseconds.
const PAUSES: [u64; 5] = [200, 300, 450, 600, 800];

const COMMANDS: [&str; 8] = [
    "copy",
    "paste",
    "scroll down",
    "new tab",
    "select all",
    "go back",
    "press command shift T",
    "open Safari",
];

const CONTINUED_COMMANDS: [[&str; 2]; 6] = [
    ["copy", "that file to the desktop"],
    ["select all", "the text in this paragraph"],
    ["scroll down", "to the bottom"],
    ["go back", "to the inbox"],
    ["paste", "it into the search box"],
    ["new tab", "and open my calendar"],
];

const SLOW_CHORDS: [&[&str]; 2] = [
    &["press", "command", "shift", "T"],
    &["press", "control", "C"],
];

const PAUSED_REQUESTS: [[&str; 2]; 5] = [
    ["close all tabs", "except this one"],
    ["delete the emails", "from last week"],
    ["open Safari and", "search for flights to Lisbon"],
    ["reply to the newsletter", "and say thanks"],
    ["find the report", "I wrote yesterday"],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    CommandAlone,
    CommandContinued,
    SlowChord,
    PausedRequest,
}

/// One synthesized sentence.
#[derive(Debug)]
struct Clip {
    case: Case,
    voice: &'static str,
    /// The silence between consecutive pieces, if there are several.
    pause: Option<u64>,
    pieces: Vec<&'static str>,
    path: PathBuf,
}

impl Clip {
    /// The text given to `say`, silences included.
    fn spoken(&self) -> String {
        match self.pause {
            Some(pause) => self.pieces.join(&format!(" [[slnc {pause}]] ")),
            None => self.pieces.join(" "),
        }
    }

    /// The text as a reader would want it, with each silence shown as "...".
    fn shown(&self) -> String {
        self.pieces.join(" ... ")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Whole,
    Harmless,
    Early,
    Split,
    Nothing,
}

type Utterances = Vec<(String, UtteranceTiming)>;

fn models() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models")
}

/// Every clip of every case, each to be written to its own file in `directory`.
fn clips(directory: &Path) -> Vec<Clip> {
    let mut shapes: Vec<(Case, Option<u64>, Vec<&'static str>)> = COMMANDS
        .iter()
        .map(|command| (Case::CommandAlone, None, vec![*command]))
        .collect();
    for pause in PAUSES {
        shapes.extend(
            CONTINUED_COMMANDS
                .iter()
                .map(|pieces| (Case::CommandContinued, Some(pause), pieces.to_vec())),
        );
        shapes.extend(
            SLOW_CHORDS
                .iter()
                .map(|pieces| (Case::SlowChord, Some(pause), pieces.to_vec())),
        );
        shapes.extend(
            PAUSED_REQUESTS
                .iter()
                .map(|pieces| (Case::PausedRequest, Some(pause), pieces.to_vec())),
        );
    }
    shapes
        .into_iter()
        .flat_map(|(case, pause, pieces)| VOICES.map(|voice| (case, pause, pieces.clone(), voice)))
        .enumerate()
        .map(|(index, (case, pause, pieces, voice))| Clip {
            case,
            voice,
            pause,
            pieces,
            path: directory.join(format!("{index}.wav")),
        })
        .collect()
}

/// Writes `clip` as 16 kHz mono 16-bit audio, the models' own format, so
/// that no resampling stands between the synthesis and the measurement.
fn synthesize(clip: &Clip) -> Result<(), Box<dyn Error>> {
    let output = Command::new("say")
        .arg("-v")
        .arg(clip.voice)
        .arg("-o")
        .arg(&clip.path)
        .arg("--data-format=LEI16@16000")
        .arg(clip.spoken())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "say -v {} {:?} failed with {}: {}",
        clip.voice,
        clip.spoken(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    )
    .into())
}

/// What the recognizer, timed by `endpointing`, makes of each of `clips`.
fn hear(clips: &[&Clip], endpointing: Endpointing) -> Result<Vec<Utterances>, SpeechError> {
    let model = SpeechModel::in_directory(&models())?;
    let mut recognizer = StreamingRecognizer::load(&model, endpointing, 2)?;
    let clock = MonotonicClock::start();
    clips
        .iter()
        .map(|clip| {
            recognizer.reset();
            let mut recording = Recording::open(&clip.path)?;
            Ok(transcribe_recording(&mut recording, &mut recognizer, &clock).utterances)
        })
        .collect()
}

/// Lower case, letters, digits and single spaces only: the recognizer writes
/// no punctuation, and the phrases here are written as a person would.
fn normalized(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|character| character.is_alphanumeric() || character.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn outcome(utterances: &[(String, UtteranceTiming)]) -> Outcome {
    match utterances {
        [] => Outcome::Nothing,
        [_] => Outcome::Whole,
        [(first, _), ..] => match completeness(first) {
            Completeness::Immediate => Outcome::Harmless,
            Completeness::Command => Outcome::Early,
            Completeness::Phrase | Completeness::Request | Completeness::Unfinished => {
                Outcome::Split
            }
        },
    }
}

/// The middle value, or the mean of the two middle ones.
fn median(mut values: Vec<u128>) -> Option<u128> {
    values.sort_unstable();
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        return values.get(middle).copied();
    }
    let below = values.get(middle.checked_sub(1)?)?;
    Some((below + values.get(middle)?) / 2)
}

fn listed(utterances: &[(String, UtteranceTiming)]) -> String {
    let texts: Vec<String> = utterances
        .iter()
        .map(|(text, _)| format!("{text:?}"))
        .collect();
    format!("[{}]", texts.join(", "))
}

/// One line per command with what each voice produced, and how many came
/// out right.
fn commands_alone(results: &[(&Clip, &Utterances)]) -> String {
    let mut lines = vec!["A. Commands alone: transcript and endpoint wait per voice".to_owned()];
    let mut right = 0;
    let mut single = 0;
    let mut waits: Vec<(Completeness, u128)> = Vec::new();
    for command in COMMANDS {
        let mut cells = vec![format!("  {command:<24}")];
        for (clip, utterances) in results.iter().filter(|(clip, _)| clip.pieces == [command]) {
            let heard = match utterances.as_slice() {
                [(text, timing)] => {
                    single += 1;
                    if normalized(text) == normalized(command) {
                        right += 1;
                    }
                    let wait = timing.endpointed.since(timing.speech_ended).as_millis();
                    waits.push((completeness(text), wait));
                    format!("{text:?} {wait} ms")
                }
                other => listed(other),
            };
            cells.push(format!("{}: {heard:<28}", clip.voice));
        }
        lines.push(cells.join(" | ").trim_end().to_owned());
    }
    lines.push(format!(
        "  exactly one utterance: {single} of {}; heard exactly right: {right} of {}",
        results.len(),
        results.len()
    ));
    lines.push("  median endpoint wait, by the class of what was heard:".to_owned());
    for class in CLASSES {
        let of_class: Vec<u128> = waits
            .iter()
            .filter(|(heard, _)| *heard == class)
            .map(|(_, wait)| *wait)
            .collect();
        let count = of_class.len();
        if let Some(middle) = median(of_class) {
            let name = format!("{class:?}");
            lines.push(format!("    {name:<10} {middle:>5} ms  ({count} clips)"));
        }
    }
    lines.join("\n")
}

/// Outcome counts per pause length, then every clip that did not come out whole.
fn paused(title: &str, results: &[(&Clip, &Utterances)]) -> String {
    let mut lines = vec![
        title.to_owned(),
        format!(
            "  {:>8} {:>6} {:>8} {:>6} {:>6} {:>8}",
            "pause", "whole", "harmless", "early", "split", "nothing"
        ),
    ];
    for pause in PAUSES {
        let count = |wanted: Outcome| {
            results
                .iter()
                .filter(|(clip, utterances)| {
                    clip.pause == Some(pause) && outcome(utterances) == wanted
                })
                .count()
        };
        lines.push(format!(
            "  {:>5} ms {:>6} {:>8} {:>6} {:>6} {:>8}",
            pause,
            count(Outcome::Whole),
            count(Outcome::Harmless),
            count(Outcome::Early),
            count(Outcome::Split),
            count(Outcome::Nothing)
        ));
    }
    lines.push("  not whole:".to_owned());
    for (clip, utterances) in results {
        let result = outcome(utterances);
        if result == Outcome::Whole {
            continue;
        }
        lines.push(format!(
            "    {:<8} {:>3} ms {:<8} {:?} -> {}",
            clip.voice,
            clip.pause.unwrap_or_default(),
            format!("{result:?}").to_lowercase(),
            clip.shown(),
            listed(utterances)
        ));
    }
    lines.join("\n")
}

#[test]
#[ignore = "needs the speech models and the macOS `say` command: run scripts/fetch-speech-model.sh"]
fn pauses_inside_a_request_are_measured() {
    let directory = tempfile::tempdir().unwrap();
    let clips = clips(directory.path());
    for clip in &clips {
        synthesize(clip).unwrap();
    }

    let all: Vec<&Clip> = clips.iter().collect();
    let heard = hear(&all, Endpointing::default()).unwrap();
    let of = |case: Case| -> Vec<(&Clip, &Utterances)> {
        clips
            .iter()
            .zip(&heard)
            .filter(|(clip, _)| clip.case == case)
            .collect()
    };
    let alone = of(Case::CommandAlone);
    println!("{}\n", commands_alone(&alone));
    println!(
        "{}\n",
        paused(
            "B. A command, a pause, then more of the sentence",
            &of(Case::CommandContinued)
        )
    );
    println!(
        "{}\n",
        paused("C. A key chord spoken slowly", &of(Case::SlowChord))
    );
    println!(
        "{}\n",
        paused(
            "D. A request for the reasoning model with a pause in it",
            &of(Case::PausedRequest)
        )
    );

    let again: Vec<&Clip> = clips
        .iter()
        .filter(|clip| matches!(clip.case, Case::CommandContinued | Case::SlowChord))
        .collect();
    let slower = Endpointing {
        command_silence: SLOWER_COMMAND_SILENCE,
        ..Endpointing::default()
    };
    let heard_again = hear(&again, slower).unwrap();
    let of_again = |case: Case| -> Vec<(&Clip, &Utterances)> {
        again
            .iter()
            .copied()
            .zip(&heard_again)
            .filter(|(clip, _)| clip.case == case)
            .collect()
    };
    let raised = SLOWER_COMMAND_SILENCE.as_millis();
    println!(
        "{}\n",
        paused(
            &format!(
                "B, with command_silence raised to {raised} ms. A command, a pause, then more of the sentence"
            ),
            &of_again(Case::CommandContinued)
        )
    );
    println!(
        "{}",
        paused(
            &format!("C, with command_silence raised to {raised} ms. A key chord spoken slowly"),
            &of_again(Case::SlowChord)
        )
    );

    let single = alone
        .iter()
        .filter(|(_, utterances)| utterances.len() == 1)
        .count();
    assert!(
        4 * single >= 3 * alone.len(),
        "only {single} of {} commands said alone came out as one utterance, so the \
         synthesized speech is not fit to measure pauses with",
        alone.len()
    );
}
