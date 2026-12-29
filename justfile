set default-list

# Format the source code.
format:
  cargo fmt

[private]
format-staged:
  git-format-staged --formatter 'rustfmt --edition 2024' '*.rs'

# Lint the macOS and Linux code. Mirrors CI.
lint:
  cargo clippy --locked --all-targets \
    --target aarch64-apple-darwin \
    --target x86_64-unknown-linux-musl \
    -- -D warnings

# Lint the staged content rather than the working tree.
[private]
lint-staged:
  rm -rf target/staged
  git checkout-index --all --prefix=target/staged/
  CARGO_TARGET_DIR="$PWD/target" just --justfile target/staged/justfile lint

# Run the tests, which need every tool converto runs.
test:
  cargo test --locked

# Install the developer tools and Git hooks.
tools:
  mise install
  lefthook install
