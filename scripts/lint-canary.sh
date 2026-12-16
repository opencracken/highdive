#!/usr/bin/env bash
# Proves that the workspace's strict lints still fire.
#
# A lint switched off in Cargo.toml fails nothing: code that breaks the rule
# simply starts to pass. This script builds a throwaway workspace from the real
# [workspace.lints] tables, clippy.toml and toolchain pin, adds one crate that
# breaks each rule in the `expected` list below once, and passes only if clippy
# rejects that crate and names every one of those lints. A lint that is in the
# tables but not in that list is not guarded here.
#
# Before that it checks that every crate takes the workspace lints at all: one
# that does not is linted with the compiler's defaults, and nothing says so.
#
# The working tree is left alone. The workspace lives in a temporary directory
# and builds into target/lint-canary, which stays in place so that later runs
# reuse what cargo caches there.
#
# Usage: scripts/lint-canary.sh
#   JOBS=n  limit cargo to n parallel jobs
set -euo pipefail

# An exported CDPATH would let cd resolve the relative path somewhere else.
root="$(CDPATH='' cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="${root}/Cargo.toml"

# Copied at run time, never restated here, so the canary always carries the
# lint levels the real workspace has today.
lint_tables="$(awk '/^\[/ { copying = ($0 ~ /^\[workspace\.lints(\.|\])/) } copying' "${manifest}")"
package_keys="$(awk '/^\[/ { inside = ($0 ~ /^\[workspace\.package\]/) } inside && /^(edition|rust-version)[ \t]*=/' "${manifest}")"
if [[ -z "${lint_tables}" || "${package_keys}" != *edition* || "${package_keys}" != *rust-version* ]]; then
  {
    echo "error: ${manifest} no longer has the layout this script reads"
    echo "It expects 'edition' and 'rust-version' under a [workspace.package] header and the lint levels under [workspace.lints.<tool>] headers, each header starting its own line. Restore that layout, or update the two awk programs in scripts/lint-canary.sh to read the new one."
  } >&2
  exit 1
fi

# Cargo applies [workspace.lints] to a crate only when the crate's own manifest
# asks for it, and the pinned cargo does not warn about one that leaves the
# request out.
unlinted=()
for crate_manifest in "${root}"/crates/*/Cargo.toml; do
  if ! awk '/^\[/ { inside = ($0 ~ /^\[lints\]/) } inside && /^workspace[ \t]*=[ \t]*true/ { found = 1 } END { exit !found }' "${crate_manifest}"; then
    unlinted+=("${crate_manifest}")
  fi
done
if [[ "${#unlinted[@]}" -gt 0 ]]; then
  {
    echo "error: these crates do not take the workspace lints, so none of the strict lints apply to their code:"
    printf '  %s\n' "${unlinted[@]}"
    echo "Add the two lines below to each manifest, written this way so that this script finds them:"
    echo "  [lints]"
    echo "  workspace = true"
  } >&2
  exit 1
fi

workspace="$(mktemp -d)"
trap 'rm -rf "${workspace}"' EXIT

mkdir -p "${workspace}/crates/canary/src"
cp "${root}/clippy.toml" "${root}/rust-toolchain.toml" "${workspace}/"

cat > "${workspace}/Cargo.toml" <<MANIFEST
[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
${package_keys}

${lint_tables}
MANIFEST

cat > "${workspace}/crates/canary/Cargo.toml" <<'MANIFEST'
[package]
name = "canary"
version = "0.0.0"
edition.workspace = true
rust-version.workspace = true
publish = false

[lints]
workspace = true
MANIFEST

# One entry for each function in the source below, and one function for each
# entry: change the two together.
expected=(
  clippy::unwrap_used
  clippy::expect_used
  clippy::panic
  clippy::indexing_slicing
  clippy::wildcard_enum_match_arm
  clippy::disallowed_methods
  clippy::allow_attributes
  clippy::print_stdout
  clippy::print_stderr
  clippy::dbg_macro
  clippy::exit
  unsafe_code
  missing_docs
)

cat > "${workspace}/crates/canary/src/lib.rs" <<'RUST'
//! One function for each lint that `scripts/lint-canary.sh` expects to fire.

/// `clippy::unwrap_used`
pub fn unwrap_used(value: Option<u8>) -> u8 {
    value.unwrap()
}

/// `clippy::expect_used`
pub fn expect_used(value: Option<u8>) -> u8 {
    value.expect("canary")
}

/// `clippy::panic`
pub fn panic() {
    panic!("canary");
}

/// `clippy::indexing_slicing`
pub fn indexing_slicing(values: &[u8]) -> u8 {
    values[0]
}

/// `clippy::wildcard_enum_match_arm`. The wildcard stands for two variants on
/// purpose: clippy reports one that hides a single variant under another lint.
pub fn wildcard_enum_match_arm(ordering: std::cmp::Ordering) -> u8 {
    match ordering {
        std::cmp::Ordering::Less => 0,
        _ => 1,
    }
}

/// `clippy::disallowed_methods`, which takes its list from clippy.toml.
pub fn disallowed_methods() -> std::time::Instant {
    std::time::Instant::now()
}

/// `clippy::allow_attributes`
#[allow(dead_code, reason = "canary")]
pub fn allow_attributes() {}

/// `clippy::print_stdout`
pub fn print_stdout() {
    println!("canary");
}

/// `clippy::print_stderr`
pub fn print_stderr() {
    eprintln!("canary");
}

/// `clippy::dbg_macro`
pub fn dbg_macro(value: u8) -> u8 {
    dbg!(value)
}

/// `clippy::exit`
pub fn exit() -> ! {
    std::process::exit(1)
}

/// `unsafe_code`
pub fn unsafe_code() {
    unsafe {}
}

// `missing_docs`: the one item here without a doc comment.
pub fn missing_docs() {}
RUST

# run_clippy FORMAT: lints the canary workspace and prints all that cargo says.
#
# --keep-going matters under JOBS=1. With --all-targets the library is checked
# twice, as itself and as a test build, and the two need not report the same
# lints. Without the flag cargo stops at whichever of them fails first.
run_clippy() {
  local arguments=(clippy --all-targets --keep-going --message-format "$1")
  if [[ -n "${JOBS:-}" ]]; then
    arguments+=(-j "${JOBS}")
  fi
  arguments+=(-- -D warnings)
  (cd "${workspace}" && CARGO_TARGET_DIR="${root}/target/lint-canary" cargo "${arguments[@]}") 2>&1
}

# The JSON format carries the lint behind each diagnostic in its "code" field.
# The short text format leaves lint names out but reads better, so it is what
# a failing canary shows.
status=0
report="$(run_clippy json)" || status=$?

missing=()
for lint in "${expected[@]}"; do
  if [[ "${report}" != *"\"code\":\"${lint}\""* ]]; then
    missing+=("${lint}")
  fi
done

if [[ "${status}" -ne 0 && "${#missing[@]}" -eq 0 ]]; then
  echo "lint canary: all ${#expected[@]} lints fired"
  exit 0
fi

{
  run_clippy short || true
  echo
  if [[ "${#missing[@]}" -gt 0 ]]; then
    echo "error: ${#missing[@]} of ${#expected[@]} lints did not fire on code that breaks them:"
    printf '  %s\n' "${missing[@]}"
    echo "Each one has to be switched on in the [workspace.lints] tables of Cargo.toml, and clippy::disallowed_methods also needs its list in clippy.toml: restore what was removed. If the rule was dropped on purpose, delete its function and its entry from scripts/lint-canary.sh in the same change. If the output above shows clippy failing for another reason, fix that first."
  else
    echo "error: clippy named every lint but exited 0, so it treated them as warnings"
    echo "This script passes '-D warnings', which makes every warning an error. Something caps lint levels below that: look for --cap-lints in RUSTFLAGS and in the cargo configuration files, and remove it."
  fi
} >&2
exit 1
