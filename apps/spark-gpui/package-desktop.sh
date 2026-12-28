#!/usr/bin/env bash
# Use Spark's existing icons, microphone permissions and installer tool.
set -euo pipefail
cd "$(dirname "$0")/../.."
host=$(rustc --print host-tuple)
target=${1:-$host}
ext=
case "$target" in
  x86_64-unknown-linux-gnu) exec bash apps/spark-gpui/package-linux.sh --desktop ;;
  aarch64-apple-darwin|x86_64-apple-darwin) bundles=app,dmg ;;
  x86_64-pc-windows-msvc) bundles=nsis; ext=.exe ;;
  *) echo "Unsupported desktop target $target" >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target/gpui-native}
build=(cargo build --locked --release --target "$target")
"${build[@]}" -p spark-cli --bin spark
"${build[@]}" --manifest-path apps/spark-gpui/Cargo.toml --features desktop
CARGO_TARGET_DIR=$(cd "$CARGO_TARGET_DIR" && pwd)
bin="$CARGO_TARGET_DIR/$target/release"
# A Mac cross-build can't assume the host can run the other architecture.
if [[ $target == "$host" ]]; then
  version=$("$bin/spark$ext" --version)
  [[ $("$bin/spark-gpui$ext" --version) == "spark-desktop ${version#spark }" ]] || {
    echo "Desktop and CLI versions differ" >&2
    exit 1
  }
fi

cd apps/spark-desktop
stage=$(mktemp -d .gpui.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
cp "$bin/spark$ext" "$stage/spark-$target$ext"
npx --yes @tauri-apps/cli@2.13.1 bundle --ci --no-binary-patching \
  --target "$target" --bundles "$bundles" --config ../spark-gpui/bundle.json \
  --config "{\"bundle\":{\"externalBin\":[\"$stage/spark\"]}}"

if [[ $target == *-apple-darwin ]]; then
  # Same .app.tar.gz format as the desktop update feed.
  COPYFILE_DISABLE=1 tar -C "$bin/bundle/macos" -czf "$bin/bundle/macos/Spark GPUI.app.tar.gz" "Spark GPUI.app"
fi
