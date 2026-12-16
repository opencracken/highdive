# Highdive

Highdive operates a Mac by voice: you speak, and it carries out the request on
your screen. Speech is recognized on the Mac itself by a small model, so a
built-in command such as "scroll down" or "copy" needs no network. Anything
else goes to a reasoning model you choose (bring your own key): a local Ollama
by default, any OpenAI-compatible endpoint, or Anthropic's API. It is an
open-source, latency-first alternative to OpenAI's Skydive, written in Rust,
for developers who want a voice agent they can read, measure and change.

> **Early draft.** Highdive has not yet been run against real applications.
> Nobody has used `--live` (the mode that really acts), and no real reasoning
> model has been called. Read [Status](#status) and [Limits](#limits-to-know-before-using---live)
> before you give it the permissions it asks for.

## Status

| State | What |
|---|---|
| Works, tested (by `make test`; the tests that need the speech models or macOS permissions are ignored by default, and `make speech-test` runs those that need the models) | The command language and its parser; built-in voice commands; the safety rules; the session state machine; the kill switch; the runtime threads, the trace and the latency report; microphone capture; streaming speech recognition; the reasoning-model client against a scripted local endpoint; the `highdive` command (`doctor`, `listen`, `transcribe`, `replay`, `parse`, `reflex`) |
| Verified with real hardware | The microphone path, on one Apple M1. `highdive doctor` saw audio arrive in real time, the first samples 22 ms after start. Five test phrases played from the speakers into the microphone were all heard correctly; recognition never fell more than 75 ms behind and dropped nothing. |
| Written, never run against real applications | The whole macOS layer: reading windows through the accessibility API, pressing controls, synthetic keys, clicks and scrolling, noticing that you take over; and `highdive snapshot`, which depends on it. The development machine's terminal lacks the Accessibility and Input Monitoring permissions, so `--live` has never run. Independent reviewers checked this code against Apple's headers, and the findings they confirmed were fixed; it has still never run against a real application. |
| Never run against a real model | The reasoning-model client has only talked to a scripted endpoint. No provider has been called. |
| Written, never run | CI, the release workflow and the container image. Their linters pass locally (actionlint, hadolint, cargo-deny, typos, the lint canary), but nothing has been pushed and the image has never been built. |
| Not built | Hold-to-talk (planned as the default for sessions that act); the native Swift app (overlay, hotkey, screen capture); code signing and notarization; Windows or Linux desktop support. The Linux container holds only the commands that need no desktop. |

## Requirements

- A Mac. Only an Apple M1 with 8 GB of memory and macOS 14.6.1 has been tried.
- Rust through [rustup](https://rustup.rs): `rustup toolchain install`, run in
  the repository, installs the pinned 1.90.0.
- A network connection: the build downloads the prebuilt sherpa-onnx
  libraries, and `make models` about 75 MB of speech models.

## Quick start

Build, fetch the speech models (checked against pinned checksums), and check
the machine:

```sh
git clone https://github.com/opencracken/highdive.git
cd highdive
make build                       # builds target/debug/highdive
make models                      # speech models into ./models
target/debug/highdive doctor     # permissions, models, a short microphone test
```

The sherpa-onnx build script downloads its libraries without checking them.
To use an archive with a pinned checksum, run `scripts/fetch-sherpa-lib.sh DIR`
and build with `SHERPA_ONNX_ARCHIVE_DIR` set to that directory's absolute path.

**Try it without acting.** Without `--live`, `listen` carries nothing out and
prints each action as `would run: ...`. Without a reasoning model, only
built-in commands work:

```sh
target/debug/highdive reflex scroll down    # what a phrase does; no microphone
target/debug/highdive listen                # speak; Ctrl-C ends the session
target/debug/highdive listen --model MODEL  # with a model on a local Ollama
```

`MODEL` is the name the endpoint knows the model by. If your terminal has the
Accessibility permission, the model is shown the frontmost window even then.

**Act for real** (never run so far; see [Status](#status)). In System Settings >
Privacy & Security, give your terminal **Accessibility** (to read windows and
act on them) and **Input Monitoring** (to notice when you take over, and to
stop on Escape pressed twice within one second). `highdive doctor` shows both.

```sh
target/debug/highdive listen --live --model MODEL
```

## Using a reasoning model

These are the options of `highdive listen` for the reasoning model. Every one
after `--model` is refused unless `--model` is given too.

| Option | Meaning |
|---|---|
| `--model NAME` | The model, as the endpoint names it. Also read from `HIGHDIVE_MODEL`. |
| `--provider openai\|anthropic` | The dialect: chat completions (`openai`, the default) or Anthropic's Messages API. Also `HIGHDIVE_PROVIDER`. |
| `--base-url URL` | Where the endpoint is. Defaults to a local Ollama (`http://localhost:11434/v1`) for `openai` and to `https://api.anthropic.com` for `anthropic`. Also `HIGHDIVE_BASE_URL`. |
| `--api-key-env NAME` | The name of the environment variable that holds the key. Default `HIGHDIVE_API_KEY`. For `anthropic` at its own address, `ANTHROPIC_API_KEY` and then a sign-in token in `ANTHROPIC_AUTH_TOKEN` are also used. |
| `--request JSON` | A JSON object merged into every request, for example `'{"temperature": 0}'`. |
| `--no-speculation` | Ask the model only once the utterance is over, never while you pause. |
| `--warm auto\|always\|never` | Show the model the screen as soon as you start to speak. `auto` (the default) does this only for a model on this machine. |

```sh
# A model on a local Ollama (the default endpoint)
target/debug/highdive listen --model MODEL

# A hosted endpoint that speaks the OpenAI chat-completions dialect
export HIGHDIVE_API_KEY=...        # your key
target/debug/highdive listen --base-url https://PROVIDER/v1 --model MODEL

# Anthropic: sign in to the Claude Console in the browser (no key to create)
ant auth login
export ANTHROPIC_AUTH_TOKEN="$(ant auth print-credentials --access-token)"
# or, with an API key instead:
# export ANTHROPIC_API_KEY=...
target/debug/highdive listen --provider anthropic --model claude-opus-5-5
```

The sign-in token is short-lived: when it expires, requests are refused, and
it has to be exported again with the same command.

When latency matters most, Claude Haiku 5.5 (`claude-haiku-5-5`) is the faster
and cheaper choice.

How keys and sign-in tokens are handled:

- Neither is ever taken from the command line or printed.
- Either is refused if it would travel over plain HTTP to another machine.
  Plain HTTP is accepted only for `localhost`, `127.0.0.1` and `::1`.
- No environment variable is read except the one `--api-key-env` names, and,
  for Anthropic's own service, `ANTHROPIC_API_KEY` and then
  `ANTHROPIC_AUTH_TOKEN`, in that order. The first that is set and not empty
  is used.

## How it works

```text
microphone ──▶ ears ──▶ brain ──▶ hands ──▶ the frontmost application
              (speech    (session   (accessibility API,
               models)    state)     synthetic input)
                          │   ▲
                          ▼   │
                         planner ──▶ your reasoning model
```

The **ears** turn audio into words while you speak, and wait for a silence
that depends on the words: 160 ms after "scroll down", 700 ms after a request
for the model. The **brain**, a pure state machine, turns a built-in command
into an action at once and anything else into a plan request, which the
**planner** sends as soon as you pause. Each line of the model's answer is one
command, checked by local safety rules and carried out by the **hands** while
the model writes the next. A trace records it all, and the latency report is
computed from it. Details: [ARCHITECTURE.md](ARCHITECTURE.md).

## What it measures today

Speech models compared on the same recordings (320 real single-word recordings
and 108 synthesized commands), best setting of each:

| Model | Real single words | Synthesized commands | Mean transcription | Size |
|---|---|---|---|---|
| Parakeet TDT-CTC 110M, CTC head | 75% | 59% | 34 ms | 126 MB |
| Parakeet TDT-CTC 110M, transducer head | 80% | 77% | 39 ms | 136 MB |
| Moonshine base | 74% | 84% | 27 ms | 141 MB |
| Zipformer transducer, GigaSpeech (chosen) | 85% | 83% | 19 ms | 74 MB |

Last word to action, one synthesized five-phrase recording played in real time:

| Spoken | Last word to action |
|---|---|
| scroll down | 194 ms |
| copy | 326 ms |
| press command shift T | 322 ms |
| a request for the model | the utterance closes 708 ms after the last word, with its text already known |

They do not cover live human speech, accents, noisy rooms, real applications
or any real model. Details and how to repeat them: [docs/benchmarks.md](docs/benchmarks.md).

## Safety

**What it will not do without asking.** Local rules check every action just
before it runs. Highdive asks first for key chords that send, delete, quit,
lock or log out (such as Cmd+Return, Cmd+Delete, Cmd+Q); for pressing or
clicking a control whose name contains a word such as "send", "delete", "buy",
"pay", "publish" or "submit"; for text that contains a line break or `sudo`;
and for Return pressed by the model after it typed text. It refuses outright to
type destructive shell commands, such as `rm -rf` aimed at a broad target or a
download piped into a shell. Answer a question by saying "yes" or "no".

**How to stop it.** Say "stop" (or "cancel"; while a task runs, "wait" and "no
no" also stop it). In a `--live` session, pressing Escape twice within one
second stops everything and closes the microphone, and any key press, click,
scroll or burst of pointer movement while a task runs makes the task yield to
you. Ctrl-C ends the session once the current task is over.

**What is sent to the model, and when.** Only the endpoint you configured
receives anything. It gets fixed instructions, the frontmost window as a
numbered list of controls with their names and short values, what you said,
and, on later steps of a task, the commands already carried out. The value of
a password field is never read. The request goes out when you pause, so that
the answer is ready sooner, with the screen as it is at that moment;
`--no-speculation` turns that off. A model on this
machine is also shown the screen as soon as a request starts to form (`--warm`).
An utterance recognized as a built-in command, or one that ends unfinished
("open the report and"), is never sent to the model as a request.

**What a trace contains.** `--trace FILE` records, with times, what was heard,
the model's answers, every action (including text typed), every notice, and
the names of the controls on screen each time the screen was read. Treat it as
private.

## Limits to know before using `--live`

- It has never been run against real applications. Expect it to fail.
- It listens all the time. Hold-to-talk is not built, so speech near the Mac
  (a call, a video) can be taken as a command.
- A pause in the middle of a sentence can still fire a shortcut early or cut a
  request in two. [docs/benchmarks.md](docs/benchmarks.md) measures how often.
- Only English has been tried. The built-in commands are English phrases and
  the shortcuts are the macOS ones.
- The model sees only what the accessibility API exposes. In `listen`, the web
  content of Chrome and Electron applications is not requested.
- One request at a time; a second one while a task runs is refused.
- macOS grants the permissions to your terminal application, so every program
  you run from that terminal has them too.

## Development

```sh
make tools    # the pinned linters, into .tools/bin (macOS arm64)
make check    # fmt-check, lint, test, doc, deny, typos, canary: what CI runs on macOS
```

How to work in this repository: [CONTRIBUTING.md](CONTRIBUTING.md). To report
a security problem: [SECURITY.md](SECURITY.md).

## Licences

Highdive is licensed under the [Apache License 2.0](LICENSE).

The speech models are not part of the repository; `scripts/fetch-speech-model.sh`
(`make models`) downloads them, pinned by checksum. Silero VAD (under 1 MB,
finds speech) is MIT-licensed. The Zipformer transducer trained on GigaSpeech,
8-bit weights (74 MB, turns speech into text), is published as Apache-2.0 by
its authors. Both run on sherpa-onnx (Apache-2.0).
