#!/usr/bin/env bash
set -euo pipefail

if [[ $OSTYPE != linux* || ( $# != 0 && ( $# != 1 || $1 != --desktop ) ) ]]; then
  echo "Usage: run package-linux.sh [--desktop] on Linux" >&2
  exit 2
fi

cd "$(dirname "$0")/../.."
host=$(rustc --print host-tuple)
target=${CARGO_TARGET_DIR:-target/gpui-native}
profile=debug
build=(cargo build --locked --target "$host" --target-dir "$target")
features=()
if [[ ${1-} == --desktop ]]; then
  [[ $host == x86_64-unknown-linux-gnu ]] || { echo "Desktop packages require Linux x64 (GNU)." >&2; exit 2; }
  profile=release
  build+=(--release)
  features=(--features desktop)
fi
"${build[@]}" -p spark-cli --bin spark
"${build[@]}" --manifest-path apps/spark-gpui/Cargo.toml --bin spark-gpui "${features[@]}"

bin="$target/$host/$profile"
archive="$target/spark-gpui-$host.tar.gz"
folder=spark-gpui
window=spark-gpui
if [[ ${1-} == --desktop ]]; then
  version=$("$bin/spark" --version)
  version=${version#spark }
  [[ $("$bin/spark-gpui" --version) == "spark-desktop $version" ]] || { echo "Version mismatch" >&2; exit 1; }
  archive="$target/spark-gpui-desktop-$version-$host.tar.gz"
  # The shared Linux installer expects this layout for atomic updates.
  folder=spark
  window=spark-desktop
fi
stage=$(mktemp -d "$target/.gpui.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$folder"
install -m 0755 "$bin/spark-gpui" "$stage/$folder/$window"
install -m 0755 "$bin/spark" "$stage/$folder/spark"
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$stage/bundle.tar.gz" "$folder"
mv -T "$stage/bundle.tar.gz" "$archive"
echo "Packaged $archive"
