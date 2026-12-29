set default-list

# Apart from `target`, or Cargo would take a hook's build of other content as the checkout's own.
hooks_target := justfile_directory() / "target/hooks"

# Update the shell completions, which a test compares with the flags.
completions:
  UPDATE_COMPLETIONS=1 cargo test --locked completions_match_the_flags

# Format the source code.
format:
  cargo fmt

# Check the source code is formatted, without rewriting it. Mirrors CI.
format-check:
  cargo fmt --check

[private]
format-staged:
  git-format-staged --formatter 'rustfmt --edition 2024' '*.rs'

# Lint the macOS and Linux code. Mirrors CI.
lint:
  cargo clippy --locked --all-targets \
    --target aarch64-apple-darwin \
    --target x86_64-unknown-linux-musl \
    -- -D warnings

# Run recipes on a clean copy of a Git tree or commit rather than on the working tree.
[private]
on-copy tree +recipes:
  #!/usr/bin/env bash
  set -euo pipefail
  # Outside the checkout, whose own Cargo and rustfmt settings would otherwise apply.
  copy="$(mktemp -d)"
  trap 'rm -rf "$copy"' EXIT
  # `-m` gives the files new times, since Cargo skips any older than its last build.
  git archive "{{ tree }}" | tar -xmf - -C "$copy"
  CARGO_TARGET_DIR="{{ hooks_target }}" just --justfile "$copy/justfile" {{ recipes }}

# Run the tests, which need every tool converto runs.
test:
  cargo test --locked

# Install the developer tools and Git hooks.
tools:
  mise install
  lefthook install
