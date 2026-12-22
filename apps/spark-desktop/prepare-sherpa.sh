#!/usr/bin/env bash
# Package from verified libraries outside Cargo's cache. The upstream build
# script accepts a cached lib directory even when its .lib files are missing.
set -euo pipefail

case "$1" in
  x86_64-unknown-linux-gnu) platform=linux-x64-static; sha=26b2dcc7d07885bf3d0662c656bd6f8bdd24f83dad024fead68b1571aba052ed ;;
  aarch64-apple-darwin) platform=osx-arm64-static; sha=9ad41dac6b0dec78a6750a494eb596c9eadce91e0f232bfe1b361b1ced7cd25e ;;
  x86_64-apple-darwin) platform=osx-x64-static; sha=70a47de34c8a1708d80720940b3f197fefef690fd6837e1cbb1772527041a9a2 ;;
  x86_64-pc-windows-msvc) platform=win-x64-static-MT-Release; sha=e20324f24f74efd6977b7b17bd21f0304e019c49f57f03fc81b40302c29a2be3 ;;
  *) echo "Unsupported sherpa-onnx target $1" >&2; exit 1 ;;
esac

version=v2.0.4
bundle="sherpa-onnx-$version-$platform-lib"
cd "$RUNNER_TEMP"
curl -fLsS "https://github.com/k2-fsa/sherpa-onnx/releases/download/$version/$bundle.tar.bz2" -o "$bundle.tar.bz2"
if command -v sha256sum >/dev/null; then
  echo "$sha  $bundle.tar.bz2" | sha256sum -c -
else
  echo "$sha  $bundle.tar.bz2" | shasum -a 256 -c -
fi
tar -xjf "$bundle.tar.bz2"
test -f "$bundle/lib/sherpa-onnx-c-api.lib" || test -f "$bundle/lib/libsherpa-onnx-c-api.a"
printf 'SHERPA_ONNX_LIB_DIR=%s/%s/lib\n' "$RUNNER_TEMP" "$bundle" >> "$GITHUB_ENV"
