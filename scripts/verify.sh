#!/usr/bin/env bash
# Proves that the built `highdive` command works end to end, without a
# microphone and without acting on this machine, and keeps what it observed.
#
# The steps, in order:
#   1. build      cargo build -p highdive-cli
#   2. models     the speech models are in ./models (if not, the script stops)
#   3. version    highdive --version
#   4. parse      two valid command lines and one invalid one on standard
#                 input: the valid ones come out as JSON, the invalid one is
#                 reported, and the command fails
#   5. reflex     highdive reflex scroll down prints "scroll down 5"
#   6. transcribe a recording that comes with the models is heard right
#   7. end-to-end the ignored tests of highdive-cli, which play recordings
#                 through `highdive listen --recording`
#   8. replay     the latency table of a trace that `highdive listen
#                 --recording` made of the recording from step 6
#
# Each step is recorded as passed or failed in target/verify/summary.txt, and
# what it printed is kept beside it, in target/verify/NN-STEP.txt. Every step
# runs even when an earlier one failed, except after missing models; the
# script exits non-zero if any failed, after printing the summary.
#
# It never runs `highdive listen` without `--recording`, never passes
# `--live`, and never runs `highdive doctor`: those open the microphone or act
# on the machine. Variables named HIGHDIVE_* are removed from the environment
# of every `highdive` it runs, so local settings cannot change what it does.
#
# Usage: scripts/verify.sh
#   JOBS=n  limit cargo to n parallel jobs
set -euo pipefail

# An exported CDPATH would let cd resolve the relative path somewhere else.
root="$(CDPATH='' cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
evidence="${root}/target/verify"
summary="${evidence}/summary.txt"
highdive="${root}/target/debug/highdive"
models="${root}/models"
transcriber="${models}/sherpa-onnx-zipformer-gigaspeech-2023-12-12"
recording="${transcriber}/test_wavs/1089-134686-0001.wav"
trace="${evidence}/listen-trace.jsonl"

rm -rf "${evidence}"
mkdir -p "${evidence}"
: >"${summary}"

# `env -u NAME` for every HIGHDIVE_* variable. The array always holds `env`
# itself, so it is never empty, which bash 3.2 would reject under `set -u`.
clean_env=(env)
for name in $(compgen -e); do
  case "${name}" in
    HIGHDIVE_*) clean_env+=(-u "${name}") ;;
    *) ;;
  esac
done

# run_highdive ARGUMENTS...: the built command, without HIGHDIVE_* settings.
run_highdive() {
  "${clean_env[@]}" "${highdive}" "$@"
}

# run_cargo SUBCOMMAND ARGUMENTS...: cargo, limited to JOBS jobs when set.
run_cargo() {
  local subcommand="$1"
  shift
  if [[ -n "${JOBS:-}" ]]; then
    "${clean_env[@]}" cargo "${subcommand}" -j "${JOBS}" "$@"
  else
    "${clean_env[@]}" cargo "${subcommand}" "$@"
  fi
}

failures=0
number=0
last_status=0

# step NAME CHECK: runs the function CHECK with its output kept in
# NN-NAME.txt, records whether it passed, and leaves its exit status in
# last_status.
#
# CHECK runs in a subshell with `set -e`, so a check that fails halfway stops
# there and counts as failed. That holds only because neither the subshell
# nor `step` itself is ever run as a condition (`if step`, `step || ...`):
# bash ignores `set -e` in everything such a condition runs, even where it is
# set again. So `step` always returns 0 and callers read last_status.
step() {
  local name="$1" check="$2"
  number=$((number + 1))
  local log
  log="$(printf '%02d-%s.txt' "${number}" "${name}")"
  echo "==> ${number}. ${name}"
  set +e
  (
    set -e
    "${check}"
  ) >"${evidence}/${log}" 2>&1
  last_status=$?
  set -e
  if [[ "${last_status}" -eq 0 ]]; then
    printf 'passed  %-11s %s\n' "${name}" "${log}" >>"${summary}"
  else
    printf 'FAILED  %-11s %s (exit status %s)\n' "${name}" "${log}" "${last_status}" >>"${summary}"
    failures=$((failures + 1))
    tail -n 20 "${evidence}/${log}" >&2
  fi
}

# finish: prints the summary and exits with the verdict.
finish() {
  if [[ "${failures}" -eq 0 ]]; then
    echo "all ${number} steps passed" >>"${summary}"
  else
    echo "${failures} of ${number} steps failed; their output is in ${evidence}" >>"${summary}"
  fi
  echo
  cat "${summary}"
  if [[ "${failures}" -ne 0 ]]; then
    exit 1
  fi
}

check_build() {
  cd "${root}"
  run_cargo build -p highdive-cli --locked
  test -x "${highdive}"
}

check_models() {
  local missing=0 file
  for file in \
    "${models}/silero_vad.onnx" \
    "${transcriber}/encoder-epoch-30-avg-1.int8.onnx" \
    "${transcriber}/decoder-epoch-30-avg-1.int8.onnx" \
    "${transcriber}/joiner-epoch-30-avg-1.int8.onnx" \
    "${transcriber}/tokens.txt" \
    "${recording}"; do
    if [[ -f "${file}" ]]; then
      echo "present: ${file}"
    else
      echo "missing: ${file}"
      missing=1
    fi
  done
  if [[ "${missing}" -ne 0 ]]; then
    echo "error: the speech models are not all in ${models}. Run 'make models' to fetch them, then run this script again."
    return 1
  fi
}

check_version() {
  local version
  version="$(run_highdive --version)"
  echo "${version}"
  if [[ "${version}" != "highdive "* ]]; then
    echo "error: expected 'highdive VERSION', got '${version}'. The binary at ${highdive} is not the one this repository builds: rebuild it with 'cargo build -p highdive-cli'."
    return 1
  fi
}

check_parse() {
  local input="${evidence}/parse-input.txt"
  local out="${evidence}/parse-stdout.txt"
  local err="${evidence}/parse-stderr.txt"
  printf 'press #3\nkey cmd+t\nfly to the moon\n' >"${input}"
  local status=0
  run_highdive parse <"${input}" >"${out}" 2>"${err}" || status=$?
  echo "input:"
  cat "${input}"
  echo "standard output:"
  cat "${out}"
  echo "standard error:"
  cat "${err}"
  echo "exit status: ${status}"

  local expected
  expected="$(printf '%s\n' '{"verb":"press","target":3}' '{"verb":"key","chord":"cmd+t"}')"
  if [[ "$(cat "${out}")" != "${expected}" ]]; then
    echo "error: the two valid lines did not come out as this JSON:"
    echo "${expected}"
    echo "The command language or its JSON form changed: see crates/core/src/command.rs and crates/proto/src/action.rs."
    return 1
  fi
  if ! grep -q '^command 3: ' "${err}"; then
    echo "error: the invalid third line was not reported as 'command 3: ...' on standard error. See crates/cli/src/commands/parse.rs."
    return 1
  fi
  if [[ "${status}" -eq 0 ]]; then
    echo "error: 'highdive parse' exited 0 although a line was invalid. It must fail: see crates/cli/src/commands/parse.rs."
    return 1
  fi
}

check_reflex() {
  local out
  out="$(run_highdive reflex scroll down)"
  echo "${out}"
  if [[ "${out}" != *"scroll down 5"* ]]; then
    echo "error: expected 'scroll down 5'. The built-in phrase changed: see crates/core/src/reflex.rs."
    return 1
  fi
}

check_transcribe() {
  local out
  out="$(run_highdive transcribe "${recording}")"
  echo "${out}"
  if ! grep -qi '"after early nightfall' <<<"${out}"; then
    echo "error: the text of ${recording} does not start with \"after early nightfall\". If the models changed, run 'make models'; otherwise the recognizer has regressed: run 'make speech-test'."
    return 1
  fi
}

check_end_to_end() {
  cd "${root}"
  run_cargo test -p highdive-cli --locked -- --ignored --nocapture
}

check_replay() {
  # The tests of step 7 keep no trace, so one is made here from the same
  # recording. Without --model, nothing leaves this machine.
  run_highdive listen --recording "${recording}" --models "${models}" --trace "${trace}"
  echo
  echo "highdive replay ${trace}:"
  local out
  out="$(run_highdive replay "${trace}")"
  echo "${out}"
  if ! grep -q '^utterance ' <<<"${out}" || ! grep -q '^median ' <<<"${out}"; then
    echo "error: replay printed no latency table. See crates/cli/src/commands/replay.rs and the trace at ${trace}."
    return 1
  fi
}

step build check_build
step models check_models
if [[ "${last_status}" -ne 0 ]]; then
  echo "the remaining steps need the speech models and were not run" >>"${summary}"
  finish
fi
step version check_version
step parse check_parse
step reflex check_reflex
step transcribe check_transcribe
step end-to-end check_end_to_end
step replay check_replay
finish
