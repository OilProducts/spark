set shell := ["bash", "-lc"]

# Run the checkout alongside stable, with its own persistent ~/.spark-preview.
preview:
  cargo build --locked --profile preview -p spark-cli --bin spark
  cargo run --locked --profile preview -p spark-gpui --bin spark-desktop --features preview

# Build and launch the desktop app with the matching CLI.
run-release:
  cargo build --locked --release -p spark-cli --bin spark
  cargo run --locked --release -p spark-gpui --bin spark-desktop --features desktop

# Repository validation gate: fmt, Rust, GPUI browser, frontend unit tests and build.
[parallel]
test: rust-tests frontend-tests
  npm --prefix frontend run build

[private]
rust-tests:
  cargo fmt --all -- --check
  {{ if os() == "windows" { "" } else { "ulimit -Sn 4096 && " } }}cargo test --workspace --all-features
  node --test apps/spark-gpui/browser.test.mjs

[private]
frontend-tests: frontend-deps
  npm --prefix frontend run test:unit

[private]
frontend-deps:
  if [[ ! -x frontend/node_modules/.bin/tsc || ! -x frontend/node_modules/.bin/vite || ! -x frontend/node_modules/.bin/vitest ]] || ! npm --prefix frontend ls --depth=0 >/dev/null 2>&1; then echo "Installing frontend dependencies with npm ci..." >&2; npm --prefix frontend ci; fi
