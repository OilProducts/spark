set shell := ["bash", "-lc"]

# Run the checkout alongside stable, with its own persistent ~/.spark-preview.
preview:
  cargo build --locked --profile preview -p spark-cli --bin spark
  cargo run --locked --profile preview -p spark-gpui --bin spark-desktop --features preview

# Build and launch the desktop app with the matching CLI.
run-release:
  cargo build --locked --release -p spark-cli --bin spark
  cargo run --locked --release -p spark-gpui --bin spark-desktop --features desktop

test:
  cargo fmt --all -- --check
  {{ if os() == "windows" { "" } else { "ulimit -Sn 4096 && " } }}cargo test --workspace --all-features
  node --test apps/spark-gpui/browser.test.mjs
