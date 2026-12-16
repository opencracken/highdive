#!/usr/bin/env bash
# Installs the pinned linters into ./.tools/bin, where the Makefile looks
# before anything on the system.
#
#   typos       checks spelling
#   cargo-deny  checks the dependency tree against deny.toml
#   actionlint  lints the GitHub Actions workflows
#   hadolint    lints the Dockerfile; a single binary of about 105 MB
#
# Safe to run twice and safe to interrupt: a tool whose installed binary
# already reports its pinned version is skipped, a download is verified
# against a pinned checksum before it is unpacked, and a binary is renamed
# into place only once it is complete.
#
# Usage: scripts/dev-tools.sh [TOOL...]
#   With no TOOL, installs all four, hadolint last because of its size.
set -euo pipefail

# CI installs the same typos, cargo-deny and actionlint versions in
# .github/workflows/ci.yml: raise a version there and here together.
typos_version="1.53.0"
cargo_deny_version="0.22.3"
actionlint_version="1.7.12"
hadolint_version="2.16.1"

for tool in "$@"; do
  case "${tool}" in
    typos | cargo-deny | actionlint | hadolint) ;;
    *)
      {
        echo "error: unknown tool '${tool}'"
        echo "usage: scripts/dev-tools.sh [typos] [cargo-deny] [actionlint] [hadolint]"
      } >&2
      exit 2
      ;;
  esac
done

platform="$(uname -s) $(uname -m)"
if [[ "${platform}" != "Darwin arm64" ]]; then
  {
    echo "error: no pinned downloads for this platform (${platform})"
    echo "This script covers macOS arm64 (Darwin arm64). Anywhere else, install the same versions yourself and put them on PATH:"
    echo "  cargo install --locked typos-cli@${typos_version} cargo-deny@${cargo_deny_version}"
    echo "  actionlint ${actionlint_version} from https://github.com/rhysd/actionlint/releases/tag/v${actionlint_version}"
    echo "  hadolint ${hadolint_version} from https://github.com/hadolint/hadolint/releases/tag/v${hadolint_version}"
  } >&2
  exit 1
fi

# An exported CDPATH would let cd resolve the relative path somewhere else.
root="$(CDPATH='' cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tools="${root}/.tools"

checksum() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# reports_version PROGRAM VERSION: whether PROGRAM runs and says it is VERSION.
reports_version() {
  [[ -x "$1" ]] || return 1
  local output
  output="$("$1" --version 2>&1)" || return 1
  local pattern="(^|[^0-9.])${2//./[.]}(\$|[^0-9.])"
  [[ "${output}" =~ ${pattern} ]]
}

# install_tool NAME VERSION SHA256 URL: installs the release asset at URL as
# .tools/bin/NAME, unless the binary already there reports VERSION.
install_tool() {
  local name="$1" version="$2" expected="$3" url="$4"
  local target="${tools}/bin/${name}"
  if reports_version "${target}" "${version}"; then
    echo "already installed: ${name} ${version}"
    return
  fi

  local download="${staging}/${name}.download"
  echo "downloading ${url}" >&2
  if ! curl --fail --location --silent --show-error --retry 3 --output "${download}" "${url}"; then
    {
      echo "error: could not download ${url}"
      echo "${name} was not installed. The curl message above says why: usually the network connection, or no disk space left. Run this script again afterwards: tools that are already installed are skipped."
    } >&2
    exit 1
  fi

  local actual
  actual="$(checksum "${download}")"
  if [[ "${actual}" != "${expected}" ]]; then
    {
      echo "error: checksum mismatch for ${url}"
      echo "  expected ${expected}"
      echo "  actual   ${actual}"
      echo "The download was discarded and ${name} was not installed. Run this script again. If the checksum still differs, the release asset changed: confirm the new digest on the project's release page before updating the pin in this script."
    } >&2
    exit 1
  fi

  local binary="${download}"
  if [[ "${url}" == *.tar.gz ]]; then
    local unpacked="${staging}/${name}.unpacked"
    mkdir "${unpacked}"
    tar -xzf "${download}" -C "${unpacked}"
    binary="$(find "${unpacked}" -type f -name "${name}" -print -quit)"
    if [[ -z "${binary}" ]]; then
      {
        echo "error: no file named ${name} in ${url}"
        echo "The archive matches its pinned checksum, so this release is packed differently from what this script expects. List it with 'tar -tzf' and adjust install_tool to find the binary."
      } >&2
      exit 1
    fi
  fi

  chmod 755 "${binary}"
  mv "${binary}" "${target}"
  if ! reports_version "${target}" "${version}"; then
    {
      echo "error: ${name} came from a download that matches its pinned checksum, but the installed binary does not report version ${version}"
      echo "Run '${target} --version' to see what it does. If it cannot start, macOS is refusing the binary. If it prints the version in a form this script does not recognise, adjust reports_version, or every run will download ${name} again."
    } >&2
    exit 1
  fi
  echo "installed: ${name} ${version}"
}

if [[ $# -eq 0 ]]; then
  set -- typos cargo-deny actionlint hadolint
fi

mkdir -p "${tools}/bin"
staging="$(mktemp -d "${tools}/.fetch.XXXXXX")"
trap 'rm -rf "${staging}"' EXIT

for tool in "$@"; do
  case "${tool}" in
    typos)
      install_tool typos "${typos_version}" \
        "a4877e9ec7062dcd4115a65184c31452dbdc59f06e42c81e13a2230710d92717" \
        "https://github.com/crate-ci/typos/releases/download/v${typos_version}/typos-v${typos_version}-aarch64-apple-darwin.tar.gz"
      ;;
    cargo-deny)
      install_tool cargo-deny "${cargo_deny_version}" \
        "be9bf38764d7b87998a27cd1897e507161bd6ac18fca12609cb292b6853ba4c9" \
        "https://github.com/EmbarkStudios/cargo-deny/releases/download/${cargo_deny_version}/cargo-deny-${cargo_deny_version}-aarch64-apple-darwin.tar.gz"
      ;;
    actionlint)
      install_tool actionlint "${actionlint_version}" \
        "aba9ced2dee8d27fecca3dc7feb1a7f9a52caefa1eb46f3271ea66b6e0e6953f" \
        "https://github.com/rhysd/actionlint/releases/download/v${actionlint_version}/actionlint_${actionlint_version}_darwin_arm64.tar.gz"
      ;;
    hadolint)
      install_tool hadolint "${hadolint_version}" \
        "9c04539bd0eb6306b07bb42431013ddc2099f3d3e2363449df11709008d61712" \
        "https://github.com/hadolint/hadolint/releases/download/v${hadolint_version}/hadolint-macos-arm64"
      ;;
  esac
done
