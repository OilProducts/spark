#!/usr/bin/env bash
# Packages a system-linked Linux desktop + matching spark CLI tarball.
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage: package-linux.sh [--preview] --version <semver> --desktop-bin <path> --cli-bin <path> --output-dir <dir>
EOF
  exit 2
}

preview=0
version=""
desktop_bin=""
cli_bin=""
output_dir=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --preview)
      preview=1
      shift
      ;;
    --version)
      version="${2:-}"
      shift 2
      ;;
    --desktop-bin)
      desktop_bin="${2:-}"
      shift 2
      ;;
    --cli-bin)
      cli_bin="${2:-}"
      shift 2
      ;;
    --output-dir)
      output_dir="${2:-}"
      shift 2
      ;;
    *)
      usage
      ;;
  esac
done

[[ -n "$version" && -n "$desktop_bin" && -n "$cli_bin" && -n "$output_dir" ]] || usage

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
install_script="${script_dir}/linux-install.sh"

if [[ ! -f "$desktop_bin" || ! -x "$desktop_bin" ]]; then
  echo "Error: desktop binary not found or not executable: $desktop_bin" >&2
  exit 1
fi
if [[ ! -f "$cli_bin" || ! -x "$cli_bin" ]]; then
  echo "Error: CLI binary not found or not executable: $cli_bin" >&2
  exit 1
fi

if [[ "$preview" -eq 1 ]]; then
  dir_name="spark-preview"
  bin_name="spark-preview"
  archive_name="Spark-Preview_${version}_linux_x86_64.tar.gz"
  expected_desktop_ver="spark-preview ${version}"
else
  dir_name="spark"
  bin_name="spark-desktop"
  archive_name="Spark_${version}_linux_x86_64.tar.gz"
  expected_desktop_ver="spark-desktop ${version}"
  if [[ ! -f "$install_script" ]]; then
    echo "Error: missing linux-install.sh at $install_script" >&2
    exit 1
  fi
fi

actual_desktop_ver="$("$desktop_bin" --version)"
actual_cli_ver="$("$cli_bin" --version)"
if [[ "$actual_desktop_ver" != "$expected_desktop_ver" ]]; then
  echo "Error: desktop --version mismatch: expected '${expected_desktop_ver}', got '${actual_desktop_ver}'" >&2
  exit 1
fi
if [[ "$actual_cli_ver" != "spark ${version}" ]]; then
  echo "Error: spark --version mismatch: expected 'spark ${version}', got '${actual_cli_ver}'" >&2
  exit 1
fi

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/$dir_name" "$output_dir"
install -m 0755 "$desktop_bin" "$stage/$dir_name/$bin_name"
install -m 0755 "$cli_bin" "$stage/$dir_name/spark"
if [[ "$preview" -eq 0 ]]; then
  install -m 0755 "$install_script" "$stage/$dir_name/install.sh"
fi

archive_path="${output_dir}/${archive_name}"
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$archive_path" "$dir_name"

(
  cd "$output_dir"
  sha256sum "$archive_name" > "${archive_name}.sha256"
)

echo "Packaged ${archive_path}"
