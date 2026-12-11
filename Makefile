# Makefile for nestoa — mirrors .github/workflows/ci.yml so the same
# checks and builds can be run locally.

CARGO_TERM_COLOR ?= always
RUST_BACKTRACE ?= 1
export CARGO_TERM_COLOR
export RUST_BACKTRACE

.DEFAULT_GOAL := help

.PHONY: help ci check test npm-test smoke build build-debug lint fmt fmt-fix clippy line-limit bench clean

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | \
		awk 'BEGIN {FS = ":.*?## "}; {printf "  \033[36m%-12s\033[0m %s\n", $$1, $$2}'

## --- Everything CI runs ---

ci: check ## Run the full CI suite (lint + test + npm-test + release build + smoke)

check: lint test npm-test build smoke ## Alias for the full CI suite

## --- test job (ci.yml) ---

test: ## Run the test suite (cargo test --workspace --locked)
	cargo test --workspace --locked

npm-test: ## Test the npm packaging scripts (node --test)
	node --test 'npm/test/*.test.js'

## --- smoke job (ci.yml) ---

SMOKE_TAG = $(shell node -p "require('./npm/nestoa/install.js').platformTag()")

smoke: build ## Pack the npm packages for this machine, install them and run the CLI
	node npm/build-platform-packages.js $(SMOKE_TAG) target/release/nestoa$(if $(filter win32%,$(SMOKE_TAG)),.exe)
	node npm/smoke-test.js npm/platforms/$(SMOKE_TAG)

build: ## Build the optimized release binary (cargo build --release --workspace --locked)
	cargo build --release --workspace --locked

build-debug: ## Build the debug binary
	cargo build --workspace --locked

## --- lint job (ci.yml) ---

lint: fmt clippy line-limit ## Run format check + clippy + line limit

fmt: ## Check formatting (cargo fmt --all -- --check)
	cargo fmt --all -- --check

fmt-fix: ## Apply formatting fixes
	cargo fmt --all

clippy: ## Run clippy, denying warnings
	cargo clippy --workspace --all-targets -- -D warnings

MAX_LINES ?= 500

line-limit: ## Fail if a tracked .rs file is over MAX_LINES lines (default 500)
	@# The "!" marker makes a wc failure (e.g. a deleted tracked file) fail awk too, without pipefail.
	@{ git ls-files -z '*.rs' | xargs -0 wc -l -- || echo '!wc failed'; } | awk -v max=$(MAX_LINES) ' \
		/^!/ { failed = 1; next } \
		{ n = $$1; if (!sub(/^ *[0-9]+ /, "") || $$0 == "total") next; files++ } \
		n > max { printf "%s: %d lines (limit %d)\n", $$0, n, max; over++ } \
		END { \
			if (failed) { print "line-limit: could not count every tracked .rs file" > "/dev/stderr"; exit 1 } \
			if (!files) { print "line-limit: no tracked .rs file found" > "/dev/stderr"; exit 1 } \
			if (over) exit 1; \
			printf "line-limit: %d .rs files, all at most %d lines\n", files, max }'

## --- benchmark (benchmark.yml) ---

BENCHMARK_DIR ?= ../nestjs-openapi-generation-benchmark
export BENCHMARK_DIR

bench: build ## Check against the benchmark; BASELINE=<binary> to fail on a regression
	scripts/benchmark.sh target/release/nestoa "$(BASELINE)"

## --- housekeeping ---

clean: ## Remove build artifacts
	cargo clean
