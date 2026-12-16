# The single entry point for every check. CI runs these same targets, so a
# failure there reproduces here with the same command. `make` lists them.

SHELL := /bin/bash
# GNU Make 3.81, the version macOS ships, ignores .SHELLFLAGS. A recipe line
# must therefore not rely on them: no pipelines, no unchecked command lists.
.SHELLFLAGS := -euo pipefail -c
.DEFAULT_GOAL := help

# One cargo at a time, and `check` in its listed order, even under `make -j`.
.NOTPARALLEL:

# Linters installed by `make tools` are found before any on the system.
export PATH := $(CURDIR)/.tools/bin:$(PATH)

# JOBS=n limits cargo to n parallel jobs. The flag carries its own leading
# space, so a recipe reads the same as its plain command when JOBS is not set.
# The scripts see JOBS too: make passes a command-line variable on to them
# through the environment.
jobs := $(if $(JOBS), -j $(JOBS))

# $(call need,COMMAND) stops with the remedy when a linter is not installed.
need = @$(1) --version >/dev/null 2>&1 || { echo "error: '$(1)' failed to run. If it is not installed, run 'make tools'." >&2; exit 1; }

.PHONY: help check fmt fmt-check lint test doc deny typos canary
.PHONY: no-std models speech-test bench verify build dist docker tools

help: ## Show this list
	@echo "usage: make TARGET [JOBS=n]    JOBS limits cargo to n parallel jobs"
	@awk -F ':.*## ' '/^[a-z-]+:.*## / { printf "  %-12s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)

check: fmt-check lint test doc deny typos canary ## Run fmt-check, lint, test, doc, deny, typos and canary, in that order

fmt: ## Format the Rust code in place
	cargo fmt --all

fmt-check: ## Fail if any Rust code is not formatted
	cargo fmt --all --check

lint: ## Run clippy on every crate and target, warnings as errors
	cargo clippy --workspace --all-targets --locked$(jobs) -- -D warnings

test: ## Run the tests, except those that need the speech models
	cargo test --workspace --locked$(jobs)

doc: ## Build the API documentation, warnings as errors
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked$(jobs)

deny: ## Check the dependency tree against deny.toml
	$(call need,cargo deny)
	cargo deny check

# A recipe line with no shell syntax is run by make itself, and GNU Make
# 3.81 (the one macOS ships) looks its program up in the PATH make started
# with, not the PATH exported above, so a bare `typos` is not found in
# .tools/bin. Run through the shell, it is looked up in the exported PATH,
# under 3.81 and 4.x alike. Every other recipe names its program by a path
# or runs `cargo`, which is in the PATH make started with.
typos: ## Check spelling across the repository
	$(call need,typos)
	$(SHELL) -c typos

canary: ## Prove the strict lints still fire on code that breaks them
	scripts/lint-canary.sh

no-std: ## Check proto and core without std (needs 'rustup target add aarch64-unknown-none')
	cargo check -p highdive-proto -p highdive-core --target aarch64-unknown-none --locked$(jobs)

models: ## Fetch the speech models into ./models, verified by checksum
	scripts/fetch-speech-model.sh

# Every ignored test of these two crates needs the speech models. The pause
# measurement is left to `bench`: it takes minutes and checks nothing. One
# test at a time, because two recognizers sharing the processor make each
# other look slower than real time.
speech-test: ## Run every test that loads the speech models, except the benchmark (needs 'make models')
	cargo test -p highdive-speech -p highdive-cli --locked$(jobs) -- --ignored --test-threads 1 --skip pauses_inside_a_request_are_measured

bench: ## Measure pauses inside sentences (needs macOS and 'make models'; about four minutes)
	cargo test -p highdive-speech --test pauses --locked$(jobs) -- --ignored --nocapture pauses_inside_a_request_are_measured

verify: ## Build the CLI, drive it end to end on macOS, keep evidence in target/verify/
	scripts/verify.sh

build: ## Build every crate with the dev profile
	cargo build --workspace --locked$(jobs)

dist: ## Build the release CLI with the dist profile, into target/dist/highdive
	cargo build --profile dist -p highdive-cli --locked$(jobs)

# Without --platform an Apple silicon host builds for linux/arm64, which the
# Dockerfile cannot serve: it has pinned speech libraries for amd64 only.
# JOBS reaches the cargo that runs inside the build as a build argument, which
# the Dockerfile turns into the same -j flag.
docker: ## Build the linux/amd64 container image, tagged highdive:dev
	docker build --platform linux/amd64$(if $(JOBS), --build-arg JOBS=$(JOBS)) --tag highdive:dev .

tools: ## Install the pinned linters into .tools/bin (macOS arm64)
	scripts/dev-tools.sh
