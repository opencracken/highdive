# Benchmarks

Every measurement made so far, with what it shows and what it does not.

**Machine for every measurement:** Apple M1, 8 GB of memory, macOS 14.6.1.
**Date:** 2026-12-16. **Builds:** debug, unless a section says otherwise.

**What none of this covers:** live human speech (every clip is a recording or
synthesized), accents, noisy rooms, real applications, and any real reasoning
model. Every number comes from the one machine above.

| Measurement | Result | Reproducible from this repository |
|---|---|---|
| [Microphone path](#microphone-path) | first samples 22 ms after start; real time | yes: `highdive doctor` |
| [Through the air](#through-the-air) | 5 of 5 phrases heard; at most 75 ms behind; nothing dropped | no: the phrases are not in it |
| [Speech models compared](#speech-models-compared) | chosen model: 85% real words, 83% synthesized, 19 ms | no: temporary script |
| [Recognizer parts](#what-each-part-of-the-recognizer-contributes) | 61% to 94%; as built 93.1% / 81.5% at 24 times real time | no: recordings and scoring not in it |
| [Last word to action](#last-word-to-action) | 194 ms to 326 ms for built-in commands | the command is; the recording is not |
| [Pauses inside sentences](#pauses-inside-sentences) | see the table | yes: an ignored test |
| [A correct first look garbled](#a-correct-first-look-garbled-by-the-settled-one) | one case, through the microphone | no: not measured beyond the tests |

## Microphone path

**What was measured.** Whether audio from the built-in microphone arrives in
real time, and how soon after the device starts.

**Result.** Audio arrived in real time; the first samples arrived 22 ms after
start.

**How to reproduce.**

```sh
target/debug/highdive doctor
```

It listens to the default microphone briefly and prints when the first audio
arrived, whether it kept up and whether any audio was dropped. It opens the
microphone.

**What it does not show.** Anything about recognition.

## Through the air

**What was measured.** Test phrases played from the Mac's speakers into its
microphone, through the whole listening path.

**Result.** Five of five phrases were heard correctly. Recognition never fell
more than 75 ms behind real time and dropped no audio.

**How to reproduce.** The phrases and the way they were played are not in the
repository. At the end of every session, `highdive listen` prints the same two
quantities: how far behind real time it fell at worst and how much audio was
dropped.

**What it does not show.** A person speaking, other rooms or other
microphones. Five phrases are a smoke test, not an accuracy figure.

## Speech models compared

**What was measured.** Four on-device speech models under 150 MB, each at its
best setting, on the same audio: 320 real single-word recordings from Google's
Speech Commands set (licence CC BY 4.0) and 108 synthesized commands in six
voices.

| Model | Real single words | Synthesized commands | Mean transcription | Size |
|---|---|---|---|---|
| Parakeet TDT-CTC 110M, CTC head | 75% | 59% | 34 ms | 126 MB |
| Parakeet TDT-CTC 110M, transducer head | 80% | 77% | 39 ms | 136 MB |
| Moonshine base | 74% | 84% | 27 ms | 141 MB |
| Zipformer transducer, GigaSpeech (chosen) | 85% | 83% | 19 ms | 74 MB |

Moonshine also repeated words that were not said ("click click click ...").

**Decision.** The Zipformer transducer: the most accurate on real speech, the
fastest, the smallest, and it did not invent repeated words. Moonshine was one
point better on synthesized commands.

**How to reproduce.** These comparisons were made with a temporary script that
is not in the repository, and neither are the recordings.

**What it does not show.** Sentences, or commands spoken by real people.

## What each part of the recognizer contributes

**What was measured.** Real single words transcribed exactly right, out of the
same 320 recordings, with the chosen model, adding one part of the recognizer
at a time.

| Configuration | Right |
|---|---|
| Transcribing exactly the stretch the detector marked | 61% |
| plus 300 ms of audio before it | 78% |
| plus 300 ms of audio after it instead | 81% |
| plus both | 94% |
| plus both, with only 150 ms of the audio after it arrived | 91% |

The detector setting was measured by how many clips it noticed at all.
Accepting bursts of 64 ms instead of 100 ms, with a speech threshold of 0.4
instead of 0.5, raised the clips noticed from 281 to 309 of 320.

The complete streaming recognizer as built scored 93.1% (298 of 320) on the
real words and 81.5% (88 of 108) on the synthesized commands. It ran at 24
times real time, including the repeated transcriptions that produce words
while the speaker is still talking.

These experiments used 300 ms of audio after the speech. The recognizer as
built transcribes 300 ms of audio before the detected speech and up to 256 ms
after it (`PRE_ROLL` and `POST_ROLL` in `crates/speech/src/utterance.rs`).
256 ms was not measured on its own. The second transcription, which settles
the words, takes about 30 ms, and 256 ms is the last whole detector window
from which it still finishes before the shortest wait that uses the settled
words ends, 320 ms, with time to spare. The detector settings are in
`crates/speech/src/detector.rs`.

**How to reproduce.** No script in the repository reproduces this, and the
recordings are not in it. `highdive transcribe` runs WAV files through the
recognizer and prints the text and the speed, but it does not score them.

**What it does not show.** Sentences, noise, or speakers other than those in
the recordings.

## Last word to action

**What was measured.** The time from the last word of each phrase to the
dispatch of its first action, in one synthesized recording of five phrases
played in real time. Not live (`--live` cannot be combined with
`--recording`), so the actions were printed, not carried out.

| Spoken | Class | Last word to action |
|---|---|---|
| scroll down | Immediate | 194 ms |
| copy | Command | 326 ms |
| press command shift T | Command | 322 ms |
| a request for the model | Request | the utterance closes 708 ms after the last word; the text is already known, so nothing is transcribed after that |

Times start where the detector places the end of speech, not at the true last
sample, and stop when the action is dispatched, not when it completes. The
latency report has since gained a `done` column, the moment the hands finished
the first action; in a session that only prints its actions, that is the time
printing took.

With a scripted endpoint that answers at once, the first action of a planned
request was dispatched 5 ms after the utterance closed, because the request had
already been sent at the pause. That was measured when the screen was still
read as speech began; it is now read at the pause, before the request is
sent, and the figure has not been measured again. A real model adds its own
response time, and none has been measured.

**How to reproduce.**

```sh
target/debug/highdive listen --recording FILE --trace FILE
target/debug/highdive replay FILE       # the same table again, from the trace
```

The recording used is not in the repository. Neither is the setup of the
scripted endpoint for the 5 ms figure. The ignored test
`a_spoken_request_is_planned_by_the_model_and_the_session_ends_on_its_own`
(`crates/cli/tests/reasoning.rs`) drives `highdive listen` against a scripted
endpoint on this machine, but it asserts no times. The ignored test
`built_in_commands_are_dispatched_soon_after_the_last_word`
(`crates/cli/tests/voice.rs`, run by `make speech-test`) synthesizes "scroll
down" and "copy" and fails if either is dispatched more than 400 ms or 600 ms
after the last word, about twice the times above.

**What it does not show.** Live speech, a real model's response time, or how
long the action takes on a real application.

## Pauses inside sentences

**What was measured.** How the end-of-utterance waits cope with a speaker who
pauses mid-sentence. 219 clips were synthesized with the macOS `say` command in
three voices (Samantha, Daniel, Karen), with a pause of P milliseconds written
into each sentence, and played through the real models. Each wrong outcome is
counted before → after the class-specific waits.

| Wrong outcome | P=200 | 300 | 450 | 600 | 800 |
|---|---|---|---|---|---|
| A shortcut fired before the rest of the sentence ("copy ... that file to the desktop"), of 15 | 10 → 1 | 15 → 12 | 15 → 15 | 15 → 15 | 15 → 15 |
| A slowly spoken key chord came apart, of 6 | 3 → 0 | 6 → 0 | 6 → 0 | 6 → 0 | 6 → 1 |
| A request was cut in two ("close all tabs ... except this one"), of 15 | 1 → 0 | 12 → 0 | 14 → 2 | 14 → 4 | 14 → 14 |

With the wait for shortcuts at 480 ms instead of the default 320 ms, the first
row after the waits becomes 0, 0, 9, 15, 15.

The synthesized voices add silence of their own at word boundaries, so the
real gap is longer than P. Hold-to-talk, which is not built yet, removes this
trade-off: releasing the key ends the utterance exactly.

**How to reproduce.** It needs the speech models (`make models`) and macOS:

```sh
make bench
```

This is a measurement, not a check. The test asserts only that every clip was
synthesized and read, and that commands said without a pause mostly come out
as one utterance. The table is printed, not checked.

**What it does not show.** Human pauses, which are not silences written into a
synthesizer, and voices other than these three.

## A correct first look garbled by the settled one

**What was seen.** In a run through the microphone on 2026-12-16, the first
look at an utterance, taken when the detector closed it, heard "press command
shift t", and the settled look, taken with more audio after the speech, heard
"press command shifty". The settled look replaced the first, so a correct
built-in command was thrown away and the words went to the reasoning model.

**The response.** Between the two looks no new speech can have arrived, so
they differ only in how the same sound was decoded. When the first look is a
built-in command made of key chords and the settled look is no built-in
command at all, the first look now stands; in every other case the settled
look is used, as before (`settled` in `crates/speech/src/utterance.rs`).

**What it does not show.** This is one case. The rule has not been measured
beyond the scripted tests in `crates/speech/src/utterance.rs`, so how often it
keeps a right command, or keeps a wrong one, is not known.
