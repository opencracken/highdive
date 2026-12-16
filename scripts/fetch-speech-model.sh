#!/usr/bin/env bash
# Fetches the speech models into a directory (default: ./models).
#
#   silero_vad.onnx                               voice-activity detector, MIT, under 1 MB
#   sherpa-onnx-zipformer-gigaspeech-2023-12-12/  Zipformer transducer trained on GigaSpeech,
#                                                 8-bit weights, Apache-2.0, 74 MB, plus three
#                                                 short recordings that the tests transcribe
#
# Safe to run twice and safe to interrupt: every file is verified against a
# pinned checksum, downloaded beside its destination and renamed into place
# only when complete. A file that is present but does not match is replaced.
#
# Usage: scripts/fetch-speech-model.sh [DIRECTORY]
#   HIGHDIVE_MODEL_CACHE=/path  take files from this directory, laid out like
#                               the destination, instead of the network
set -euo pipefail

detector_source="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models"
transcriber="sherpa-onnx-zipformer-gigaspeech-2023-12-12"
# A commit rather than a branch, so the files cannot change under the checksums.
transcriber_source="https://huggingface.co/k2-fsa/${transcriber}/resolve/a2f45c28636bbb35800af1130ffc724b9d15957e"

directory="${1:-models}"
mkdir -p "${directory}"
staging="$(mktemp -d "${directory}/.fetch.XXXXXX")"
trap 'rm -rf "${staging}"' EXIT

checksum() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# place PATH SHA256 URL: puts a verified copy of URL at DIRECTORY/PATH.
place() {
  local path="$1" expected="$2" url="$3"
  local target="${directory}/${path}"
  if [[ -f "${target}" && "$(checksum "${target}")" == "${expected}" ]]; then
    echo "already present: ${target}"
    return
  fi

  local incoming="${staging}/incoming"
  if [[ -n "${HIGHDIVE_MODEL_CACHE:-}" && -f "${HIGHDIVE_MODEL_CACHE}/${path}" ]]; then
    cp "${HIGHDIVE_MODEL_CACHE}/${path}" "${incoming}"
  else
    echo "downloading ${url}" >&2
    curl --fail --location --silent --show-error --retry 3 --output "${incoming}" "${url}"
  fi

  local actual
  actual="$(checksum "${incoming}")"
  if [[ "${actual}" != "${expected}" ]]; then
    {
      echo "error: checksum mismatch for ${path}"
      echo "  expected ${expected}"
      echo "  actual   ${actual}"
      echo "Run this script again. If it still differs, the upstream file changed and the pin in this script needs a deliberate update."
    } >&2
    exit 1
  fi
  mkdir -p "$(dirname "${target}")"
  mv "${incoming}" "${target}"
  echo "ready: ${target}"
}

place "silero_vad.onnx" \
  "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6" \
  "${detector_source}/silero_vad.onnx"

while read -r file expected; do
  place "${transcriber}/${file}" "${expected}" "${transcriber_source}/${file}"
done <<'FILES'
encoder-epoch-30-avg-1.int8.onnx 62be226a7b28a38e82cc522184ee01c46751df06bdd070dc9e1572a836ebbe78
decoder-epoch-30-avg-1.int8.onnx 2b0580feb757696fa929922670b7126aaee609630349a1809fd5a2aee926d56e
joiner-epoch-30-avg-1.int8.onnx 80160e45cca71dd52f6b0a6d3d12be18126f5308b2d4ba03f001300fea377c64
tokens.txt 0ef7d736bf4de3ef947292e4b119ef13f6808cd5f3aec225a843a7135ac1c2ce
test_wavs/1089-134686-0001.wav 6bc58a4efdf20daac252b6b1502632601a71efe0308f6757dc1eda34891a7e4f
test_wavs/1221-135766-0001.wav 5143a6ba93c4b274e2c4ac22deb75c2c48936c853f0519add1de828b6c79cc5a
test_wavs/1221-135766-0002.wav 65b222837919ccbb924a4e1077413ea7cc6af3e68b663b012a9539d5c05850f0
FILES
