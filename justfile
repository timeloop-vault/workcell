set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

# List recipes.
default:
    @just --list

build:
    cargo build --workspace

test:
    cargo test --workspace

fmt:
    cargo fmt

fmt-check:
    cargo fmt --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

# Scan the full git history for leaked secrets (needs gitleaks installed; not part of check).
leaks:
    gitleaks git --log-opts=--all --config .gitleaks.toml --redact --no-banner .

# Check the tracked shell scripts, spikes left out (needs shellcheck installed; not part of check).
shellcheck:
    shellcheck -x -P SCRIPTDIR $(git ls-files 'scripts/*.sh' '.githooks')

# Stub tests of the live bed's shell drivers (needs Linux; not part of check).
driver-test:
    bash scripts/live-e2e/test-drivers.sh

# Run the ignored tests that need git, setsid and AGENTGATEWAY_BIN (not part of check).
outside-tests:
    cargo test --workspace --no-fail-fast --test gateway_headers --test command --test command_step --test git_guard -- --ignored

# Needs `rustup target add wasm32-unknown-unknown` once.
# Build the workflow crate for wasm32 (not part of check).
wasm:
    cargo build -p workcell-workflow --target wasm32-unknown-unknown

# Build, test, fmt check and clippy for the editor crate (outside the workspace; not part of check).
editor-check:
    cargo build --manifest-path crates/workcell-editor/Cargo.toml
    cargo test --manifest-path crates/workcell-editor/Cargo.toml
    cargo fmt --manifest-path crates/workcell-editor/Cargo.toml --check
    cargo clippy --manifest-path crates/workcell-editor/Cargo.toml --all-targets -- -D warnings

# Run the visual workflow editor.
editor:
    cargo run --manifest-path crates/workcell-editor/Cargo.toml

# Use the tracked git hooks in .githooks (run once per clone).
hooks:
    git config core.hooksPath .githooks

# Run every test binary many at a time to catch timing-dependent tests (heavy; not part of check).
stress procs="32" rounds="10":
    cargo run -p workcell-stress -- --procs {{procs}} --rounds {{rounds}}

# Check the size of the Rust files against the file size rule.
file-size:
    cargo run -q -p workcell-file-size

# Run all five verification commands in order.
check: build test fmt-check file-size clippy