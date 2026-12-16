//! Turning a stretch of audio into text.

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig};

use crate::{detector::RATE, engine::SpeechError, streaming::SpeechModel};

/// The least audio worth transcribing, in samples: a quarter of a second.
/// The model needs a few frames of context before it can say anything.
const SHORTEST_AUDIO: usize = 4_000;

/// Something that reads the words in a stretch of audio.
pub(crate) trait Transcriber {
    /// The words in `audio`, which is mono at [`RATE`] hertz, in lower case.
    /// Empty if there are none.
    fn transcribe(&mut self, audio: &[f32]) -> String;
}

/// A Zipformer transducer that is given a whole stretch at once.
///
/// Chosen by measurement against three other models under 150 MB on real
/// recordings of single words and on synthesized commands: it was the most
/// accurate on the real recordings, twice as fast as the runner-up, about
/// half its size, and never invented repeated words.
pub(crate) struct Zipformer(OfflineRecognizer);

impl Zipformer {
    /// Loads the model. `threads` is the number of processor threads a
    /// transcription may use.
    pub(crate) fn load(model: &SpeechModel, threads: u8) -> Result<Self, SpeechError> {
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer.encoder = Some(model.encoder.to_string_lossy().into_owned());
        config.model_config.transducer.decoder = Some(model.decoder.to_string_lossy().into_owned());
        config.model_config.transducer.joiner = Some(model.joiner.to_string_lossy().into_owned());
        config.model_config.tokens = Some(model.tokens.to_string_lossy().into_owned());
        config.model_config.num_threads = i32::from(threads.max(1));
        OfflineRecognizer::create(&config)
            .map(Self)
            .ok_or_else(|| SpeechError::ModelRejected {
                path: model.encoder.clone(),
            })
    }
}

impl Transcriber for Zipformer {
    fn transcribe(&mut self, audio: &[f32]) -> String {
        if audio.len() < SHORTEST_AUDIO {
            return String::new();
        }
        let stream = self.0.create_stream();
        stream.accept_waveform(i32::try_from(RATE).unwrap_or(i32::MAX), audio);
        self.0.decode(&stream);
        // The model writes in capitals only.
        stream
            .get_result()
            .map(|result| result.text.trim().to_lowercase())
            .unwrap_or_default()
    }
}
