set default-list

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

# Check the staged content rather than the working tree.
[private]
check-staged:
  #!/usr/bin/env bash
  set -euo pipefail
  # Outside the checkout, whose unstaged Cargo and rustfmt settings would otherwise apply.
  staged="$(mktemp -d)"
  trap 'rm -rf "$staged"' EXIT
  git checkout-index --all --prefix="$staged/"
  CARGO_TARGET_DIR="$PWD/target" just --justfile "$staged/justfile" format-check lint

# Run the tests, which need every tool converto runs.
test:
  cargo test --locked

# Install the developer tools and Git hooks.
tools:
  mise install
  lefthook install
