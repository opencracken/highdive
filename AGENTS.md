# Agents

Instructions for coding agents working in this repository. Read
[ARCHITECTURE.md](ARCHITECTURE.md) before changing code, and
[CONTRIBUTING.md](CONTRIBUTING.md) for the reasons behind these rules.

Run `make check` before you call a change done. It runs every check below that
a tool can run.

| Rule | Enforced by |
|---|---|
| Code is formatted | `make fmt-check` (`rustfmt.toml`) |
| No warnings of any kind | `make lint` (`-D warnings`), `make doc` (`RUSTDOCFLAGS="-D warnings"`) |
| No `#[allow]`; suppress one item with `#[expect(lint, reason = "...")]` | `clippy::allow_attributes`, `clippy::allow_attributes_without_reason` |
| No `unwrap`, `expect`, `panic!`, indexing or `todo!` outside tests | `clippy::unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `todo`, `unimplemented` |
| No `println!`, `eprintln!`, `dbg!` or `process::exit`; write through `io::Write` | `clippy::print_stdout`, `print_stderr`, `dbg_macro`, `exit` |
| No `thread::sleep`, `Instant::now` or `SystemTime::now`; take a `Clock` | `clippy::disallowed_methods` (`clippy.toml`); the one exception is `crates/runtime/src/clock.rs` |
| No `unsafe` outside `crates/macos` | `#![forbid(unsafe_code)]` in every other crate root; `unsafe_code = "deny"` in `Cargo.toml` |
| `proto` and `core` have no I/O, threads or clock | `no_std` in both crate roots; CI job `no-std` (`make no-std`) |
| Every public item is documented | `missing_docs` |
| No wildcard match on an enum | `clippy::wildcard_enum_match_arm` |
| No iteration over hash containers | `clippy::iter_over_hash_type` |
| Every crate takes the workspace lints | `scripts/lint-canary.sh` (`make canary`) |
| The strict lints still fire | `make canary` |
| Dependencies, licences and sources are allowed | `make deny` (`deny.toml`) |
| Spelling | `make typos` (`_typos.toml`) |
| Behaviour | `make test`; `make speech-test` with the models |
| Workflows and shell scripts are valid | CI job `hygiene` (actionlint, shellcheck) |
| Dockerfile is valid | hadolint, in CI job `docker` |

What no tool enforces:

- **Run it and observe it.** "It compiles" is not evidence. Report the
  commands you ran and what they showed, under the Verification heading of
  `.github/pull_request_template.md`. If you could not run something (for
  example `--live`, which needs macOS permissions), say so plainly.
- **Be honest about status.** Do not describe code as working on real
  applications or with a real model unless it has been run that way. The
  current status is in the README.
- **Turn a correction into a check.** When you fix a mistake, add the test,
  lint or script that would have caught it. Name tests as sentences that state
  the behaviour, and make sure each one can fail.
- **Comments say why.** No comments that restate the code, no dead code, no
  placeholders. Remove what a change makes unnecessary before adding to it.

Do not run `highdive listen --live` or `highdive doctor` without the user's
consent: the first acts on the machine, and both open the microphone.
