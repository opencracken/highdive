# The `highdive` command for Linux in a small container: everything it does
# without a Mac, such as parsing commands, replaying recorded sessions and
# transcribing recordings.
#
#   docker build --platform linux/amd64 -t highdive:dev .
#   docker run --rm -v "$PWD/models:/models:ro" -v "$PWD:/work:ro" highdive:dev transcribe --models /models /work/clip.wav
#
# linux/amd64 only: scripts/fetch-sherpa-lib.sh pins the prebuilt speech
# libraries for that platform and not for arm64 Linux. The cache mounts need
# BuildKit, the default builder since Docker 23. The models directory is
# filled by scripts/fetch-speech-model.sh.

FROM rust:1.90.0-slim-trixie@sha256:7fa728f3678acf5980d5db70960cf8491aff9411976789086676bdf0c19db39e AS builder

# g++ is here for libstdc++: the prebuilt sherpa-onnx libraries are C++, and
# linking them into the binary needs the C++ runtime. curl is for
# scripts/fetch-sherpa-lib.sh. Nothing here unpacks the archive it fetches:
# the sherpa-onnx-sys build script does that with its own code.
#
# Versions are left open because Debian removes a package version from its
# archive once a newer one replaces it, so a pin would stop installing. The
# image digest above already fixes the Debian release.
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        g++ \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# The image carries the toolchain that rust-toolchain.toml names, but not the
# clippy and rustfmt components listed there, and rustup would download those
# at the start of every build. Installed here, they stay in a layer that is
# reused until the file changes. Should the tag above ever disagree with the
# file, the file wins: rustup installs the toolchain it names.
COPY rust-toolchain.toml ./
RUN rustup toolchain install

# Fetched before the sources are copied, so the download is reused until the
# script itself changes.
ENV SHERPA_ONNX_ARCHIVE_DIR=/opt/sherpa-onnx
COPY scripts/fetch-sherpa-lib.sh scripts/
RUN scripts/fetch-sherpa-lib.sh "${SHERPA_ONNX_ARCHIVE_DIR}"

COPY . .
# `make docker JOBS=n` passes this to limit cargo to n parallel jobs. Left
# out, as in CI, cargo uses every core the build is given.
ARG JOBS
# The target directory is a cache mount, which is not part of the image, so the
# binary has to be copied out before this instruction ends.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --profile dist -p highdive-cli --locked ${JOBS:+-j "${JOBS}"} \
    && cp target/dist/highdive /usr/local/bin/highdive

# The cc variant of distroless, not static or base: sherpa-onnx is linked in
# statically, but the C++ runtime under it is not, so the binary loads
# libstdc++ and libgcc when it starts.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd

LABEL org.opencontainers.image.title="Highdive" \
    org.opencontainers.image.description="The highdive command without its macOS-only parts: parses commands, replays recorded sessions and transcribes recordings." \
    org.opencontainers.image.source="https://github.com/opencracken/highdive" \
    org.opencontainers.image.licenses="Apache-2.0"

COPY --from=builder /usr/local/bin/highdive /usr/local/bin/highdive

# The `nonroot` base already runs as this user. Naming it keeps the image
# unprivileged if the base is ever swapped, and it is what image scanners read.
USER 65532:65532

# Running the binary once makes the build fail, rather than the first user, if
# this image ever lacks a library version that the builder linked against.
RUN ["/usr/local/bin/highdive", "--version"]

ENTRYPOINT ["/usr/local/bin/highdive"]
CMD ["--help"]
