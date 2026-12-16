//! `highdive transcribe`: recordings through the on-device speech models.

use std::{io::Write, path::PathBuf, process::ExitCode, time::Duration};

use clap::Args;
use highdive_core::platform::Clock as _;
use highdive_runtime::MonotonicClock;
use highdive_speech::{
    Endpointing, Recognizer as _, Recording, SpeechModel, StreamingRecognizer, transcribe_recording,
};

/// Arguments of `highdive transcribe`.
#[derive(Debug, Args)]
pub(crate) struct Request {
    /// WAV recordings to transcribe.
    #[arg(required = true)]
    recordings: Vec<PathBuf>,
    /// Directory holding the speech models.
    #[arg(long, value_name = "DIRECTORY", default_value = "models")]
    models: PathBuf,
    /// Silence that ends a request for the reasoning model. Built-in
    /// commands have their own shorter waits.
    #[arg(long, value_name = "MILLISECONDS", default_value_t = 700)]
    silence: u32,
}

/// Prints what was said in each recording and what recognizing it cost.
///
/// Times within a recording are measured on the recording itself, so they
/// are the same on every machine. Only the processing time depends on this one.
pub(crate) fn run(request: &Request, out: &mut dyn Write) -> anyhow::Result<ExitCode> {
    let clock = MonotonicClock::start();
    let model = SpeechModel::in_directory(&request.models)?;
    let endpointing = Endpointing {
        request_silence: Duration::from_millis(u64::from(request.silence)),
        ..Endpointing::default()
    };
    let mut recognizer = StreamingRecognizer::load(&model, endpointing, 2)?;
    writeln!(
        out,
        "models loaded in {}",
        millis(clock.now().since(highdive_proto::Nanos::ZERO))
    )?;

    for path in &request.recordings {
        let mut recording = Recording::open(path)?;
        recognizer.reset();
        let report = transcribe_recording(&mut recording, &mut recognizer, &clock);
        writeln!(
            out,
            "{}: {:.2} s of audio processed in {} ({:.0}x real time)",
            path.display(),
            report.audio.as_secs_f64(),
            millis(report.compute),
            speed(report.real_time_factor()),
        )?;
        if report.utterances.is_empty() {
            writeln!(out, "  nothing was said")?;
        }
        for (text, timing) in &report.utterances {
            writeln!(
                out,
                "  \"{text}\"  spoken {:.2}-{:.2} s, final text {} after the last word",
                seconds(timing.speech_started),
                seconds(timing.speech_ended),
                millis(timing.endpointed.since(timing.speech_ended)),
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn millis(duration: Duration) -> String {
    format!("{:.0} ms", duration.as_secs_f64() * 1_000.0)
}

fn seconds(time: highdive_proto::Nanos) -> f64 {
    time.since(highdive_proto::Nanos::ZERO).as_secs_f64()
}

/// How many times faster than real time a real-time factor is.
fn speed(real_time_factor: f64) -> f64 {
    if real_time_factor > 0.0 {
        1.0 / real_time_factor
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn missing_models_are_reported_with_the_way_to_get_them() {
        let request = Request {
            recordings: vec![Path::new("clip.wav").to_owned()],
            models: Path::new("/nonexistent/models").to_owned(),
            silence: 700,
        };
        let error = run(&request, &mut Vec::new()).unwrap_err();
        assert!(
            error.to_string().contains("scripts/fetch-speech-model.sh"),
            "{error}"
        );
    }

    #[test]
    fn speed_is_the_inverse_of_the_real_time_factor() {
        assert!((speed(0.04) - 25.0).abs() < 1e-9);
        assert!(speed(0.0).abs() < f64::EPSILON);
    }
}
