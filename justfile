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

# Needs `rustup target add wasm32-unknown-unknown` once.
# Build the workflow crate for wasm32 (not part of check).
wasm:
    cargo build -p workcell-workflow --target wasm32-unknown-unknown

# Use the tracked git hooks in .githooks (run once per clone).
hooks:
    git config core.hooksPath .githooks

# Run all four verification commands in order.
check: build test fmt-check clippy