#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
target=${CARGO_TARGET_DIR:-target}
fonts=${DEJAVU_DIR:-/usr/share/fonts/truetype/dejavu}
cargo build --locked --release --target wasm32-unknown-unknown --target-dir "$target" \
  -p spark-gpui

ui=apps/spark-gpui/dist
out="$ui/assets"
rm -rf "$ui"
mkdir -p "$out"
cp apps/spark-gpui/icons/128x128@2x.png "$out/spark-app-icon.png"
wasm-bindgen --target web --no-typescript --out-dir "$out" --out-name spark \
  "$target/wasm32-unknown-unknown/release/spark-desktop.wasm"

# Hash the final bytes, including the Wasm URL in the generated module.
hash() { sha256sum < "$1" | cut -c1-12; }
wasm="spark-$(hash "$out/spark_bg.wasm")_bg.wasm"
mv "$out/spark_bg.wasm" "$out/$wasm"
sed -i "s/spark_bg[.]wasm/$wasm/g" "$out/spark.js"
js="spark-$(hash "$out/spark.js").js"
mv "$out/spark.js" "$out/$js"
sed "s/spark[.]js/$js/g" apps/spark-gpui/gpui.html > "$ui/index.tmp"
for font in DejaVuSans DejaVuSans-Bold DejaVuSansMono; do
  file="$font-$(hash "$fonts/$font.ttf").ttf"
  cp "$fonts/$font.ttf" "$out/$file"
  sed -i "s/$font[.]ttf/$file/g" "$ui/index.tmp"
done
mv "$ui/index.tmp" "$ui/index.html"
echo "$ui"
