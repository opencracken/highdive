//! The engine: the models, loaded and fed a live stream.
//!
//! Silero VAD (under 1 MB) finds the speech and a Zipformer transducer
//! trained on GigaSpeech (74 MB in 8-bit form) reads it, both run by
//! sherpa-onnx. How they are combined is in [`crate::utterance`].

use std::{
    fmt,
    path::{Path, PathBuf},
};

use sherpa_onnx::LinearResampler;

use crate::{
    detector::{RATE, Silero, WINDOW},
    engine::{Heard, Recognizer, SpeechError},
    transcriber::Zipformer,
    utterance::{Endpointing, Utterances},
};

/// File name of the voice-activity model inside the models directory.
const DETECTOR_FILE: &str = "silero_vad.onnx";

/// Directory name of the transcription model inside the models directory.
const TRANSCRIBER_DIRECTORY: &str = "sherpa-onnx-zipformer-gigaspeech-2023-12-12";

/// The files of the speech models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechModel {
    pub(crate) detector: PathBuf,
    pub(crate) encoder: PathBuf,
    pub(crate) decoder: PathBuf,
    pub(crate) joiner: PathBuf,
    pub(crate) tokens: PathBuf,
}

impl SpeechModel {
    /// Locates the models in the directory `scripts/fetch-speech-model.sh` fills.
    ///
    /// # Errors
    ///
    /// Returns [`SpeechError::ModelFileMissing`] naming the first file that
    /// is not there.
    pub fn in_directory(models: &Path) -> Result<Self, SpeechError> {
        let transcriber = models.join(TRANSCRIBER_DIRECTORY);
        let model = Self {
            detector: models.join(DETECTOR_FILE),
            encoder: transcriber.join("encoder-epoch-30-avg-1.int8.onnx"),
            decoder: transcriber.join("decoder-epoch-30-avg-1.int8.onnx"),
            joiner: transcriber.join("joiner-epoch-30-avg-1.int8.onnx"),
            tokens: transcriber.join("tokens.txt"),
        };
        let missing = [
            &model.detector,
            &model.encoder,
            &model.decoder,
            &model.joiner,
            &model.tokens,
        ]
        .into_iter()
        .find(|path| !path.is_file())
        .cloned();
        match missing {
            Some(path) => Err(SpeechError::ModelFileMissing { path }),
            None => Ok(model),
        }
    }
}

/// Recognizes speech in a live stream, reporting words as they are spoken.
pub struct StreamingRecognizer {
    utterances: Utterances<Silero, Zipformer>,
    /// Converts from the source's rate when it differs from the models'.
    resampler: Option<(u32, LinearResampler)>,
    /// Audio at the models' rate that does not yet fill a detector window.
    pending: Vec<f32>,
}

impl StreamingRecognizer {
    /// Loads both models.
    ///
    /// `threads` is the number of processor threads a transcription may use.
    /// Two is right for a model this size: a command is read in under 20 ms,
    /// and more threads cost more in wake-ups than they save.
    ///
    /// # Errors
    ///
    /// Returns [`SpeechError::ModelRejected`] naming the file the engine
    /// could not load.
    pub fn load(
        model: &SpeechModel,
        endpointing: Endpointing,
        threads: u8,
    ) -> Result<Self, SpeechError> {
        let detector = Silero::load(
            &model.detector,
            endpointing.immediate_silence,
            endpointing.longest_utterance,
        )?;
        let transcriber = Zipformer::load(model, threads)?;
        Ok(Self {
            utterances: Utterances::new(detector, transcriber, endpointing),
            resampler: None,
            pending: Vec::new(),
        })
    }

    /// Appends `samples` to the pending audio, converted to the models' rate.
    fn buffer(&mut self, sample_rate: u32, samples: &[f32]) {
        if sample_rate == RATE {
            self.pending.extend_from_slice(samples);
            return;
        }
        if self
            .resampler
            .as_ref()
            .is_none_or(|(rate, _)| *rate != sample_rate)
        {
            let from = i32::try_from(sample_rate).unwrap_or(i32::MAX);
            let to = i32::try_from(RATE).unwrap_or(i32::MAX);
            self.resampler =
                LinearResampler::create(from, to).map(|resampler| (sample_rate, resampler));
        }
        if let Some((_, resampler)) = &self.resampler {
            self.pending.extend(resampler.resample(samples, false));
        }
    }
}

impl Recognizer for StreamingRecognizer {
    fn accept(&mut self, sample_rate: u32, samples: &[f32]) {
        self.buffer(sample_rate, samples);
        let mut windows = self.pending.chunks_exact(WINDOW);
        for window in &mut windows {
            self.utterances.accept(window);
        }
        let rest = windows.remainder().len();
        self.pending
            .drain(..self.pending.len().saturating_sub(rest));
    }

    fn poll(&mut self) -> Option<Heard> {
        self.utterances
            .poll(u64::try_from(self.pending.len()).unwrap_or(0))
    }

    fn reset(&mut self) {
        self.utterances.reset();
        if let Some((_, resampler)) = &self.resampler {
            resampler.reset();
        }
        self.pending.clear();
    }
}

impl fmt::Debug for StreamingRecognizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamingRecognizer")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// Creates every model file, each holding `contents`.
    fn models_holding(contents: &[u8]) -> tempfile::TempDir {
        let models = tempfile::tempdir().unwrap();
        let transcriber = models.path().join(TRANSCRIBER_DIRECTORY);
        fs::create_dir(&transcriber).unwrap();
        fs::write(models.path().join(DETECTOR_FILE), contents).unwrap();
        for file in [
            "encoder-epoch-30-avg-1.int8.onnx",
            "decoder-epoch-30-avg-1.int8.onnx",
            "joiner-epoch-30-avg-1.int8.onnx",
            "tokens.txt",
        ] {
            fs::write(transcriber.join(file), contents).unwrap();
        }
        models
    }

    #[test]
    fn finds_the_models_in_the_layout_the_fetch_script_creates() {
        let models = models_holding(b"");
        let model = SpeechModel::in_directory(models.path()).unwrap();
        assert_eq!(model.detector, models.path().join(DETECTOR_FILE));
        assert_eq!(
            model.tokens,
            models.path().join(TRANSCRIBER_DIRECTORY).join("tokens.txt")
        );
    }

    #[test]
    fn names_the_first_missing_file_and_how_to_get_it() {
        let models = tempfile::tempdir().unwrap();
        let error = SpeechModel::in_directory(models.path()).unwrap_err();
        assert!(
            matches!(&error, SpeechError::ModelFileMissing { path } if path.ends_with(DETECTOR_FILE)),
            "{error}"
        );

        fs::write(models.path().join(DETECTOR_FILE), b"").unwrap();
        let error = SpeechModel::in_directory(models.path()).unwrap_err();
        assert!(
            matches!(&error, SpeechError::ModelFileMissing { path } if path.ends_with("encoder-epoch-30-avg-1.int8.onnx")),
            "{error}"
        );
        assert!(
            error.to_string().contains("scripts/fetch-speech-model.sh"),
            "{error}"
        );
    }

    #[test]
    fn a_file_that_is_not_a_model_is_rejected_by_name() {
        let models = models_holding(b"not a model");
        let model = SpeechModel::in_directory(models.path()).unwrap();
        let error = StreamingRecognizer::load(&model, Endpointing::default(), 1).unwrap_err();
        assert!(
            matches!(error, SpeechError::ModelRejected { .. }),
            "{error}"
        );
    }
}
