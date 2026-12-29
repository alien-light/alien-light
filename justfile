# Every local and CI entry point. CI, agents, and people call these recipes, never cargo
# directly, so a step runs the same way on every machine. Run `just` to list them.

set shell := ["bash", "-euo", "pipefail", "-c"]

# On Windows, run the recipes with the bash that Git for Windows installs.
set windows-shell := ["bash.exe", "-euo", "pipefail", "-c"]

# A comment inside a recipe is a note for the reviewer, so don't echo it.
set ignore-comments

# The Rust tools the checks need. CI reads this list too, so each version is only here.
check_tools := "cargo-audit@0.23.0 cargo-deny@0.22.3 cargo-nextest@0.9.154"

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
    cargo install --locked {{ check_tools }}

# Teach your shells to complete `alien-light` when you press Tab, by asking the installed program
install-completions:
    #!/usr/bin/env bash
    set -euo pipefail
    # An older alien-light answers with its help, and a shell would show that at every start.
    script="$(ALIEN_LIGHT_COMPLETE=fish alien-light 2>/dev/null || true)"
    if [[ "$script" != *ALIEN_LIGHT_COMPLETE* ]]; then
        echo "install-completions: no alien-light on your PATH can complete. Run \`cargo install --locked --path crates/alien-light\` first" >&2
        exit 1
    fi
    # Each line asks alien-light for its completions when the shell loads it, so it never goes stale.
    write() {
        if { [ -e "$1" ] || [ -L "$1" ]; } && [ "$(cat "$1" 2>/dev/null)" != "$2" ]; then
            echo "left $1 as it is, because this recipe didn't write it"
            return
        fi
        mkdir -p "$(dirname "$1")"
        echo "$2" > "$1"
        echo "installed $1"
    }
    if command -v fish >/dev/null; then
        write "${XDG_CONFIG_HOME:-$HOME/.config}/fish/completions/alien-light.fish" 'ALIEN_LIGHT_COMPLETE=fish alien-light | source'
    fi
    bash_line='eval "$(ALIEN_LIGHT_COMPLETE=bash alien-light)"'
    # bash-completion 2 loads a command's file from its user folder at the first Tab. Without it,
    # as on macOS's own bash and Git for Windows, nothing reads that folder.
    loader=""
    for prefix in /usr/share /usr/local/share /opt/homebrew/share; do
        if [ -f "$prefix/bash-completion/bash_completion" ]; then loader="$prefix"; fi
    done
    if [ -n "$loader" ]; then
        write "${BASH_COMPLETION_USER_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/bash-completion}/completions/alien-light" "$bash_line"
    else
        echo "bash: add this line to ~/.bashrc: $bash_line"
    fi
    echo 'zsh: add this line to ~/.zshrc, after compinit: source <(ALIEN_LIGHT_COMPLETE=zsh alien-light)'
    echo 'PowerShell: add this line to the file $PROFILE names: $env:ALIEN_LIGHT_COMPLETE = "powershell"; alien-light | Out-String | Invoke-Expression; Remove-Item Env:ALIEN_LIGHT_COMPLETE'
