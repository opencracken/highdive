# Contributing

Thank you for helping. This page says how to set up, which checks a change
must pass, and the principles behind them. Read [ARCHITECTURE.md](ARCHITECTURE.md)
before changing code.

## Setup

```sh
make tools     # pinned typos, cargo-deny, actionlint and hadolint, into .tools/bin
make models    # the speech models, into ./models, checked against pinned checksums
make check     # everything CI checks, in the same order
```

`rust-toolchain.toml` pins Rust 1.90.0 with clippy and rustfmt; run
`rustup toolchain install` in the repository to install it, as CI does. `make tools` has pinned
downloads for macOS on Apple silicon only. On any other platform it stops and
prints the versions to install yourself.

## Make targets

`make` with no target prints this list. `JOBS=n` limits cargo to n parallel
jobs, for example `make check JOBS=2` on a machine with little memory.

| Target | What it does |
|---|---|
| `check` | Runs `fmt-check`, `lint`, `test`, `doc`, `deny`, `typos` and `canary`, in that order |
| `fmt` | Formats the Rust code in place |
| `fmt-check` | Fails if any Rust code is not formatted |
| `lint` | Runs clippy on every crate and target, warnings as errors |
| `test` | Runs the tests, except those that need the speech models |
| `doc` | Builds the API documentation, warnings as errors |
| `deny` | Checks the dependency tree against `deny.toml` |
| `typos` | Checks spelling across the repository |
| `canary` | Proves the strict lints still fire on code that breaks them |
| `no-std` | Checks `proto` and `core` without `std` (needs `rustup target add thumbv7em-none-eabihf`) |
| `models` | Fetches the speech models into `./models`, verified by checksum |
| `speech-test` | Runs every test that loads the speech models, except the benchmark (needs `make models`) |
| `bench` | Runs the pause measurement and prints its tables (needs macOS and `make models`; about four minutes) |
| `verify` | Builds the CLI and drives it end to end on macOS without a microphone and without acting on the machine (`scripts/verify.sh`). Each step's result is in `target/verify/summary.txt`, with its output beside it. |
| `build` | Builds every crate with the dev profile |
| `dist` | Builds the release CLI with the `dist` profile, into `target/dist/highdive` |
| `docker` | Builds the linux/amd64 container image, tagged `highdive:dev` (never built so far) |
| `tools` | Installs the pinned linters into `.tools/bin` (macOS arm64) |

CI (`.github/workflows/ci.yml`) runs these same targets: `make check` on
macOS, `make lint test doc` on Linux, `make no-std`, `make speech-test`, and
`make verify`, plus a Docker build and lints for the workflows and shell
scripts. None of it has run on GitHub yet.

## Principles

The project follows the engineering principles Lauren Tan ("poteto") has
written about. This is how they apply here, each with the thing that enforces
it.

**The codebase teaches more than any prose.** Make a mistake impossible
rather than documenting it. `proto` and `core` cannot do I/O because they
build without the standard library, and CI proves it with `make no-std` on a
target with no operating system. Every crate except `macos` has
`#![forbid(unsafe_code)]`.

**Every correction becomes a deterministic check.** When a review finds a
mistake, the fix comes with a lint, a test or a script that would have caught
it, not a sentence in a document. Examples: `scripts/lint-canary.sh` fails if a
crate does not take the workspace lints; a test parses every command the model
is taught (`crates/planner/src/prompt.rs`); tests keep the shortcut and
safety word tables sorted and normalized.

**Strict lints, and suppressions must not spread.** The lint levels live in
`[workspace.lints]` in `Cargo.toml`; `make lint` turns every warning into an
error. `#[allow]` is itself a lint error (`clippy::allow_attributes`). A
suppression must be `#[expect(lint, reason = "...")]` on one item: it says why,
and it becomes a warning as soon as it is no longer needed.

**Nuance-heavy APIs are banned outside the one wrapper that owns them.**
`clippy.toml` disallows `std::thread::sleep`, `std::time::Instant::now` and
`std::time::SystemTime::now`. The clock is read only in
`crates/runtime/src/clock.rs`; everything else takes a `Clock`, which is what
lets tests and replays run on recorded time. `unsafe` is allowed only in
`crates/macos`.

**Error and lint messages say how to fix the problem.** The reasons in
`clippy.toml` name the alternative. The Makefile and the scripts end each
error with the remedy. User-facing errors do the same, for example "refusing
to send an API key ... over plain HTTP ...; use an https:// address".

**One command runs the same checks locally and in CI:** `make check`. CI calls
Makefile targets, so a CI failure reproduces with the same command.

**A check must be shown to fail.** A lint switched off fails nothing.
`make canary` builds a throwaway crate that breaks each guarded lint once and
passes only if clippy rejects it and names every one of them.

**"It compiles" is not evidence.** A change is done when it has been run and
its behaviour observed, and the pull request lists the commands that were run
and what they showed. The author of a change is not its verifier: someone else
reviews it, and a claim nobody else has checked is stated as unchecked.

**Tests assert behaviour, are named as sentences, and must be able to fail.**
For example `a_destructive_command_is_never_dispatched` or
`an_answer_to_an_abandoned_request_is_ignored_however_late_it_arrives`. Before
trusting a new test, break the code it covers and watch it fail. Where an
invariant exists, write a property test with `proptest`, as the command parser
and the session do. Tests that need the models or a macOS permission are
marked `#[ignore = "..."]` with the reason.

**Comments say why, never what.** No dead code, placeholders or TODOs: unused
code fails `make lint`, and `todo!` and `unimplemented!` are lint errors.

**Subtract before adding.** Remove what a change makes unnecessary before
adding to it. Each new dependency is a cost: justify it in the dependency
table of [ARCHITECTURE.md](ARCHITECTURE.md#direct-dependencies). `cargo deny`
warns about a licence that no crate needs any more, and that is the time to
remove it from `deny.toml`.

## Running the benchmarks

Measurements and how each was made are in [docs/benchmarks.md](docs/benchmarks.md).
The ones the repository can repeat:

```sh
target/debug/highdive doctor                                       # microphone path
target/debug/highdive transcribe FILE.wav                          # recognition speed on WAV files
target/debug/highdive listen --recording FILE.wav --trace TRACE    # last word to action
target/debug/highdive replay TRACE                                 # the latency table of a trace
make bench                                                         # pauses inside sentences
```

`doctor` and `listen` without `--recording` open the microphone. The pause
measurement needs `make models` and macOS. `make speech-test` includes a check
that "scroll down" and "copy" are dispatched within about twice the time
measured in [docs/benchmarks.md](docs/benchmarks.md#last-word-to-action). When you add a measurement to
`docs/benchmarks.md`, give the date, the machine, what was measured, the
result, how to reproduce it, and what it does not show.

## Pull requests

Use the headings of `.github/pull_request_template.md`:

- **Why**: the problem or goal; link the issue if there is one.
- **What changed**: the change in a few sentences, so a reviewer knows what to
  look for.
- **Scope**: what the pull request deliberately leaves out or defers.
- **Tradeoffs**: what it costs (latency, memory, complexity, dependencies) and
  the alternatives you rejected.
- **Blast Radius**: what could break if it is wrong, who would notice, and how
  to undo it.
- **Verification**: the commands you actually ran and their results.

## Security problems

Do not open a public issue. See [SECURITY.md](SECURITY.md).
