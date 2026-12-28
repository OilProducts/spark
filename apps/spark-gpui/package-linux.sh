#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 0 || $OSTYPE != linux* ]]; then
  echo "Usage: run package-linux.sh on Linux without arguments" >&2
  exit 2
fi

cd "$(dirname "$0")/../.."
host=$(rustc --print host-tuple)
target=${CARGO_TARGET_DIR:-target/gpui-native}
build=(cargo build --locked --target "$host" --target-dir "$target")
"${build[@]}" -p spark-cli --bin spark
"${build[@]}" --manifest-path apps/spark-gpui/Cargo.toml --bin spark-gpui

bin="$target/$host/debug"
archive="$target/spark-gpui-$host.tar.gz"
stage=$(mktemp -d "$target/.gpui.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/spark-gpui"
install -m 0755 "$bin/spark-gpui" "$bin/spark" "$stage/spark-gpui/"
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$stage/bundle.tar.gz" spark-gpui
mv -T "$stage/bundle.tar.gz" "$archive"
echo "Packaged $archive"
