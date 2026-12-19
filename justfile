set shell := ["bash", "-lc"]

# Build and launch the desktop app with production frontend assets and release optimizations.
run-release: frontend-deps
  npm --prefix frontend run build
  cargo build --release -p spark-cli --bin spark
  if [[ "$(uname -s)" == Linux ]]; then just install-linux-desktop-entry; fi
  cargo run --release -p spark-desktop --bin spark-desktop --all-features

[private]
install-linux-desktop-entry:
  #!/usr/bin/env bash
  set -eu
  applications="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
  mkdir -p "$applications"
  # Load the developer's shell setup for tools such as nvm and rustup.
  repo=${PWD//\\/\\\\}
  cat > "$applications/spark-development.desktop" <<EOF
  [Desktop Entry]
  Type=Application
  Name=Spark (Development)
  Exec=bash -ic "exec just run-release"
  Path=$repo
  Icon=$repo/apps/spark-desktop/icons/icon.png
  EOF

# Repository validation gate: fmt check, all Rust tests, frontend unit tests, frontend build.
[parallel]
test: rust-tests frontend-tests
  npm --prefix frontend run build

[private]
rust-tests:
  cargo fmt --all -- --check
  {{ if os() == "windows" { "" } else { "ulimit -Sn 4096 && " } }}cargo test --workspace --all-features

[private]
frontend-tests: frontend-deps
  npm --prefix frontend run test:unit

[private]
frontend-deps:
  if [[ ! -x frontend/node_modules/.bin/tsc || ! -x frontend/node_modules/.bin/vite || ! -x frontend/node_modules/.bin/vitest ]] || ! npm --prefix frontend ls --depth=0 >/dev/null 2>&1; then echo "Installing frontend dependencies with npm ci..." >&2; npm --prefix frontend ci; fi
