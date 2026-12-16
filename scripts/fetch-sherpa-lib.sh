#!/usr/bin/env bash
# Fetches the prebuilt sherpa-onnx static libraries for this platform into a
# directory, so the build uses an archive with a pinned checksum. Left alone,
# the sherpa-onnx-sys build script downloads the same archive itself and
# verifies nothing.
#
#   Linux x86_64   sherpa-onnx-v2.0.4-linux-x64-static-lib.tar.bz2   25 MB
#   macOS arm64    sherpa-onnx-v2.0.4-osx-arm64-static-lib.tar.bz2   23 MB
#
# The archive stays packed and keeps its upstream name: that is what the build
# script looks for in SHERPA_ONNX_ARCHIVE_DIR, and it unpacks the archive
# itself. The variable needs an absolute path, because a build script runs
# from its own crate's source directory.
#
# Safe to run twice and safe to interrupt: an archive that is present and
# matches its checksum is kept, and a download is prepared beside its
# destination and renamed into place only once it has been verified.
#
# Usage: scripts/fetch-sherpa-lib.sh DIRECTORY
#        SHERPA_ONNX_ARCHIVE_DIR=/absolute/path/to/DIRECTORY cargo build
set -euo pipefail

# Has to equal the sherpa-onnx version pinned in Cargo.toml: the build script
# only looks for the archive of its own version.
version="2.0.4"
release="https://github.com/k2-fsa/sherpa-onnx/releases/download/v${version}"

if [[ $# -ne 1 ]]; then
  {
    echo "error: expected exactly one argument, the directory to put the archive in"
    echo "usage: scripts/fetch-sherpa-lib.sh DIRECTORY"
  } >&2
  exit 2
fi

platform="$(uname -s) $(uname -m)"
case "${platform}" in
  "Linux x86_64")
    archive="sherpa-onnx-v${version}-linux-x64-static-lib.tar.bz2"
    archive_sha256="26b2dcc7d07885bf3d0662c656bd6f8bdd24f83dad024fead68b1571aba052ed"
    ;;
  "Darwin arm64")
    archive="sherpa-onnx-v${version}-osx-arm64-static-lib.tar.bz2"
    archive_sha256="9ad41dac6b0dec78a6750a494eb596c9eadce91e0f232bfe1b361b1ced7cd25e"
    ;;
  *)
    {
      echo "error: no pinned sherpa-onnx archive for this platform (${platform})"
      echo "This script covers Linux x86_64 and macOS arm64 (Darwin arm64)."
      echo "In a container build, pass '--platform linux/amd64' to docker build, as 'make docker' does."
      echo "On any other platform, build with SHERPA_ONNX_ARCHIVE_DIR unset: the sherpa-onnx-sys build script then falls back to its own download, which is not verified against a checksum."
    } >&2
    exit 1
    ;;
esac

mkdir -p -- "$1"
# An exported CDPATH would let cd resolve the relative path somewhere else.
directory="$(CDPATH='' cd -- "$1" && pwd)"
destination="${directory}/${archive}"

checksum() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

if [[ -f "${destination}" ]]; then
  present="$(checksum "${destination}")"
  if [[ "${present}" == "${archive_sha256}" ]]; then
    echo "already present: ${destination}"
    exit 0
  fi
  echo "removing ${destination}: its checksum ${present} is not the pinned ${archive_sha256}" >&2
  rm -f "${destination}"
fi

staging="$(mktemp -d "${directory}/.fetch.XXXXXX")"
trap 'rm -rf "${staging}"' EXIT

echo "downloading ${release}/${archive}" >&2
if ! curl --fail --location --silent --show-error --retry 3 --output "${staging}/${archive}" "${release}/${archive}"; then
  {
    echo "error: could not download ${release}/${archive}"
    echo "Nothing was put in ${directory}. The curl message above says why: usually the network connection, or no disk space left. Run this script again afterwards."
  } >&2
  exit 1
fi

actual="$(checksum "${staging}/${archive}")"
if [[ "${actual}" != "${archive_sha256}" ]]; then
  {
    echo "error: checksum mismatch for ${release}/${archive}"
    echo "  expected ${archive_sha256}"
    echo "  actual   ${actual}"
    echo "The download was discarded. Run this script again."
    echo "If the checksum still differs, the upstream file changed and the pin in this script needs a deliberate update."
  } >&2
  exit 1
fi

mv "${staging}/${archive}" "${destination}"
echo "ready: ${destination}"
