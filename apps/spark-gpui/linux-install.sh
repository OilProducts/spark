#!/bin/sh
# Per-user installer for Spark Desktop on Linux.
# Validates host shared-library prerequisites before invoking `spark-desktop --install`.
set -efu

if [ "$#" -gt 0 ]; then
  case "$1" in
    -h|--help)
      cat <<'EOF'
Usage: ./install.sh

Installs Spark Desktop and its matching spark CLI into your user directories:
  - Binaries:  ${XDG_DATA_HOME:-$HOME/.local/share}/spark/
  - Launcher:  ${XDG_DATA_HOME:-$HOME/.local/share}/applications/spark-desktop.desktop
  - Icon:      ${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps/spark-desktop.png
  - CLI link:  $HOME/.local/bin/spark (created or updated only if free or Spark-managed)

Existing ~/.spark data, unrelated ~/.local/bin/spark binaries, custom desktop
launchers, and any legacy ~/Applications/Spark.AppImage are left untouched.
EOF
      exit 0
      ;;
    *)
      printf 'Error: unexpected argument: %s\nRun ./install.sh --help for usage.\n' "$1" >&2
      exit 2
      ;;
  esac
fi

APP_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
DESKTOP_BIN="$APP_DIR/spark-desktop"
CLI_BIN="$APP_DIR/spark"

if [ ! -f "$DESKTOP_BIN" ] || [ ! -x "$DESKTOP_BIN" ]; then
  printf 'Error: expected executable spark-desktop at %s\n' "$DESKTOP_BIN" >&2
  exit 1
fi
if [ ! -f "$CLI_BIN" ] || [ ! -x "$CLI_BIN" ]; then
  printf 'Error: expected executable spark CLI at %s\n' "$CLI_BIN" >&2
  exit 1
fi

# Strip inherited AppImage runtime contamination so prerequisite checks test
# the real host libraries even when launched from a legacy 0.2.9 AppImage shell.
if [ -n "${APPDIR:-}" ] && [ -n "${LD_LIBRARY_PATH:-}" ]; then
  CLEAN_LD=""
  OLD_IFS=$IFS
  IFS=:
  for entry in $LD_LIBRARY_PATH; do
    case "$entry" in
      ""|"$APPDIR"|"$APPDIR"/*) ;;
      *) CLEAN_LD="${CLEAN_LD:+$CLEAN_LD:}$entry" ;;
    esac
  done
  IFS=$OLD_IFS
  if [ -n "$CLEAN_LD" ]; then
    export LD_LIBRARY_PATH="$CLEAN_LD"
  else
    unset LD_LIBRARY_PATH
  fi
fi
unset APPIMAGE APPDIR ARGV0 OWD PYTHONHOME PYTHONPATH GTK_PATH GIO_MODULE_DIR GI_TYPELIB_PATH GST_PLUGIN_SYSTEM_PATH

check_shared_libs() {
  bin_path="$1"
  bin_label="$2"
  loader=""
  case "$(uname -m)" in
    x86_64|amd64)
      if [ -x /lib64/ld-linux-x86-64.so.2 ]; then
        loader="/lib64/ld-linux-x86-64.so.2"
      fi
      ;;
    aarch64|arm64)
      if [ -x /lib/ld-linux-aarch64.so.1 ]; then
        loader="/lib/ld-linux-aarch64.so.1"
      fi
      ;;
  esac

  tmp_out=$(mktemp)
  tmp_err=$(mktemp)
  trap 'rm -f "$tmp_out" "$tmp_err"' EXIT INT TERM
  status=0
  if [ -n "$loader" ]; then
    LD_TRACE_LOADED_OBJECTS=1 "$loader" "$bin_path" >"$tmp_out" 2>"$tmp_err" || status=$?
  elif command -v ldd >/dev/null 2>&1; then
    ldd "$bin_path" >"$tmp_out" 2>"$tmp_err" || status=$?
  else
    rm -f "$tmp_out" "$tmp_err"
    trap - EXIT INT TERM
    return 0
  fi

  missing=$(awk '/=>[[:space:]]*not found[[:space:]]*$/ { print $1 }' "$tmp_out" | sort -u | tr '\n' ' ' | sed 's/ $//')
  err_text=$(cat "$tmp_err")
  rm -f "$tmp_out" "$tmp_err"
  trap - EXIT INT TERM

  if [ "$status" -ne 0 ] || [ -n "$missing" ] || [ -n "$err_text" ]; then
    printf 'Spark cannot start on this system (%s failed shared-library checks).\n' "$bin_label" >&2
    if [ -n "$missing" ]; then
      printf 'Missing shared libraries: %s\n' "$missing" >&2
    fi
    if [ -n "$err_text" ]; then
      printf 'Dynamic linker errors:\n%s\n' "$err_text" >&2
    fi
    cat >&2 <<'EOF'

Install the required desktop runtime libraries and re-run ./install.sh:
  Ubuntu 24.04+ / Debian 13+: sudo apt-get update && sudo apt-get install -y libxkbcommon-x11-0 libfontconfig1 libasound2t64
  Ubuntu 22.04 / Debian 12:   sudo apt-get update && sudo apt-get install -y libxkbcommon-x11-0 libfontconfig1 libasound2
  Fedora:                     sudo dnf install libxkbcommon-x11 fontconfig alsa-lib
  Arch:                       sudo pacman -S libxkbcommon-x11 fontconfig alsa-lib
EOF
    exit 1
  fi
}

check_shared_libs "$DESKTOP_BIN" "spark-desktop"
check_shared_libs "$CLI_BIN" "spark"

exec "$DESKTOP_BIN" --install
