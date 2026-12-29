set default-list

# Apart from `target`, or Cargo would take a hook's build of other content as the checkout's own.
hooks_target := justfile_directory() / "target/hooks"

# Check the staged content rather than the working tree.
[private]
check-staged:
  #!/usr/bin/env bash
  set -euo pipefail
  # Outside the checkout, whose unstaged Cargo and rustfmt settings would otherwise apply.
  staged="$(mktemp -d)"
  trap 'rm -rf "$staged"' EXIT
  git checkout-index --all --prefix="$staged/"
  CARGO_TARGET_DIR="{{ hooks_target }}" just --justfile "$staged/justfile" format-check lint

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

# Run the tests, which need every tool converto runs.
test:
  cargo test --locked

# Test the current commit rather than the working tree.
[private]
test-committed:
  #!/usr/bin/env bash
  set -euo pipefail
  committed="$(mktemp -d)"
  trap 'rm -rf "$committed"' EXIT
  # `-m` gives the files new times, since Cargo skips any older than its last build.
  git archive HEAD | tar -xmf - -C "$committed"
  CARGO_TARGET_DIR="{{ hooks_target }}" just --justfile "$committed/justfile" test

# Install the developer tools and Git hooks.
tools:
  mise install
  lefthook install
