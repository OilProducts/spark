#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
target=${CARGO_TARGET_DIR:-target/gpui-web}
fonts=${DEJAVU_DIR:-/usr/share/fonts/truetype/dejavu}
test -f frontend/dist/index.html || { echo "Run npm --prefix frontend run build first." >&2; exit 1; }
cargo build --locked --release --target wasm32-unknown-unknown --target-dir "$target" \
  --manifest-path apps/spark-gpui/Cargo.toml

# Stage a separate --ui-dir, keeping the embedded client and / unchanged.
ui=$(mktemp -d "$target/ui.XXXXXXXX")
cp -R frontend/dist/. "$ui/"
out="$ui/assets/spark-gpui"
wasm-bindgen --target web --out-dir "$out" --out-name spark \
  "$target/wasm32-unknown-unknown/release/spark-gpui.wasm"
cp "$fonts"/DejaVuSans{,-Bold,Mono}.ttf "$out/"
cp apps/spark-gpui/gpui.html "$out/index.html"
echo "$ui"
