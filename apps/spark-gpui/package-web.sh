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
wasm-bindgen --target web --no-typescript --out-dir "$out" --out-name spark \
  "$target/wasm32-unknown-unknown/release/spark-gpui.wasm"

# Hash the final bytes, including the Wasm URL in the generated module.
hash() { sha256sum < "$1" | cut -c1-12; }
wasm="spark-$(hash "$out/spark_bg.wasm")_bg.wasm"
mv "$out/spark_bg.wasm" "$out/$wasm"
sed -i "s/spark_bg[.]wasm/$wasm/g" "$out/spark.js"
js="spark-$(hash "$out/spark.js").js"
mv "$out/spark.js" "$out/$js"
sed "s/spark[.]js/$js/g" apps/spark-gpui/gpui.html > "$out/index.html"
for font in DejaVuSans DejaVuSans-Bold DejaVuSansMono; do
  file="$font-$(hash "$fonts/$font.ttf").ttf"
  cp "$fonts/$font.ttf" "$out/$file"
  sed -i "s/$font[.]ttf/$file/g" "$out/index.html"
done
echo "$ui"
