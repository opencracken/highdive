//! End-to-end checks against the real speech models.
//!
//! These load the models that `scripts/fetch-speech-model.sh` installs, so
//! they are ignored by default and run with `cargo test -- --ignored` once
//! the models are present.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use highdive_runtime::MonotonicClock;
use highdive_speech::{
    Endpointing, Recording, RecordingReport, SpeechError, SpeechModel, StreamingRecognizer,
    transcribe_recording,
};

fn models() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models")
}

fn transcribe(recording: &Path, endpointing: Endpointing) -> Result<RecordingReport, SpeechError> {
    let model = SpeechModel::in_directory(&models())?;
    let mut recognizer = StreamingRecognizer::load(&model, endpointing, 2)?;
    let mut recording = Recording::open(recording)?;
    Ok(transcribe_recording(
        &mut recording,
        &mut recognizer,
        &MonotonicClock::start(),
    ))
}

fn sample(name: &str) -> PathBuf {
    models()
        .join("sherpa-onnx-zipformer-gigaspeech-2023-12-12/test_wavs")
        .join(name)
}

fn heard(report: &RecordingReport) -> String {
    report
        .utterances
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
#[ignore = "needs the speech models: run scripts/fetch-speech-model.sh"]
fn hears_real_speech_from_its_first_word_faster_than_real_time() {
    let report = transcribe(&sample("1089-134686-0001.wav"), Endpointing::default()).unwrap();
    let text = heard(&report);
    println!(
        "audio {:.2} s, compute {:.0} ms, real-time factor {:.3}\n  {text}",
        report.audio.as_secs_f64(),
        report.compute.as_secs_f64() * 1_000.0,
        report.real_time_factor()
    );
    assert!(
        text.starts_with("after early nightfall the yellow lamps would light up"),
        "the opening words are the ones a recognizer loses: {text}"
    );
    assert!(
        report.real_time_factor() < 0.5,
        "recognition must be far faster than speech: {}",
        report.real_time_factor()
    );
}

#[test]
#[ignore = "needs the speech models: run scripts/fetch-speech-model.sh"]
fn a_longer_configured_silence_delays_the_endpoint_by_that_much() {
    // The recording is a sentence, not a built-in command, so the silence
    // that ends it is the one for a request.
    let endpoint_with = |millis| {
        let endpointing = Endpointing {
            request_silence: Duration::from_millis(millis),
            ..Endpointing::default()
        };
        let report = transcribe(&sample("1221-135766-0002.wav"), endpointing).unwrap();
        let (text, timing) = report
            .utterances
            .last()
            .expect("at least one utterance")
            .clone();
        println!(
            "silence {millis} ms: speech ended at {} ms, endpointed at {} ms, heard {text:?}",
            timing.speech_ended.as_millis(),
            timing.endpointed.as_millis()
        );
        timing.endpointed
    };

    let (short, long) = (endpoint_with(700), endpoint_with(1_020));
    let delay = long.since(short);
    // Audio arrives in 100 ms slices, so the endpoint is found at slice boundaries.
    assert!(
        (Duration::from_millis(220)..=Duration::from_millis(420)).contains(&delay),
        "320 ms more configured silence moved the endpoint by {delay:?}"
    );
}
