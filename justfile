# Every local and CI entry point. CI, agents, and people call these recipes, never cargo
# directly, so a step runs the same way on every machine. Run `just` to list them.

set shell := ["bash", "-euo", "pipefail", "-c"]

# On Windows, run the recipes with the bash that Git for Windows installs.
set windows-shell := ["bash.exe", "-euo", "pipefail", "-c"]

# A comment inside a recipe is a note for the reviewer, so don't echo it.
set ignore-comments

# List the recipes
default:
    @just --list

# Run every check a change must pass before a pull request
verify: format-check audit deny clippy test

# Format the code
format:
    cargo fmt --all

# Check that the formatter leaves every file unchanged
format-check:
    cargo fmt --all --check

# Lint the workspace, denying every warning
clippy:
    # --keep-going reports every crate's warnings, not only the first crate's.
    CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --all-features --locked --keep-going

# Run the tests, then the doc tests, which nextest can't run
test:
    cargo nextest run --workspace --all-features --locked
    cargo test --doc --workspace --all-features --locked

# Check Cargo.lock against the RustSec Advisory Database
audit:
    cargo audit

# Check the dependencies' advisories, licences, and sources against deny.toml
deny:
    cargo deny check

# Install the Rust tools into ~/.cargo/bin at the versions CI uses
install-tools:
    cargo install --locked cargo-audit@0.23.0 cargo-deny@0.22.3 cargo-nextest@0.9.154
