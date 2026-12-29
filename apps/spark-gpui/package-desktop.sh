#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
host=$(rustc --print host-tuple)
feature=desktop
name=Spark
icons=icons
if [[ ${1-} == --preview ]]; then
  feature=preview
  name="Spark Preview"
  icons=icons/preview
  shift
fi
target=${1:-$host}
case "$target" in
  x86_64-unknown-linux-gnu|aarch64-apple-darwin|x86_64-apple-darwin|x86_64-pc-windows-msvc) ;;
  *) echo "Unsupported desktop target $target" >&2; exit 2 ;;
esac

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target/gpui-native}
build=(cargo build --locked --release --target "$target")
"${build[@]}" -p spark-cli --bin spark
"${build[@]}" -p spark-gpui --features "$feature" --bin spark-desktop
bin=$(cd "$CARGO_TARGET_DIR/$target/release" && pwd)
version=$(cargo pkgid --locked -p spark-gpui)
version=${version##*#}
prefix="${name// /-}_$version"
if [[ $target == "$host" ]]; then
  for program in spark spark-desktop; do
    actual=$("$bin/$program" --version)
    [[ ${actual%$'\r'} == "$program $version" ]] || {
      echo "Expected $program $version, got $actual" >&2
      exit 1
    }
  done
fi

cd apps/spark-gpui
out="$bin/bundle"
mkdir -p "$out"
stage=$(mktemp -d "$bin/.package.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
case "$target" in
  *-linux-gnu)
    mkdir "$stage/spark"
    install -m 0755 "$bin/spark" "$bin/spark-desktop" "$stage/spark/"
    if [[ $feature == desktop ]]; then
      install -m 0755 linux-install.sh "$stage/spark/install.sh"
    fi
    archive="${prefix}_linux_x86_64.tar.gz"
    tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$out/$archive" spark
    (cd "$out" && sha256sum "$archive" > "$archive.sha256")
    ;;
  *-apple-darwin)
    app="$stage/$name.app"
    mkdir -p "$app/Contents/"{MacOS,Resources}
    cp "$bin/spark" "$bin/spark-desktop" "$app/Contents/MacOS/"
    cp "$icons/icon.icns" "$app/Contents/Resources/"
    plist="$app/Contents/Info.plist"
    cp Info.plist "$plist"
    plutil -insert CFBundleName -string "$name" "$plist"
    plutil -insert CFBundleIdentifier -string "dev.spark.$feature" "$plist"
    plutil -insert CFBundleShortVersionString -string "$version" "$plist"
    plutil -insert CFBundleVersion -string "$version" "$plist"

    sign=(codesign --force --sign -)
    if [[ -n ${APPLE_CERTIFICATE:-} ]]; then
      keychain="$stage/signing.keychain-db"
      password=$(openssl rand -hex 24)
      security create-keychain -p "$password" "$keychain"
      trap 'security delete-keychain "$keychain" || :; rm -rf "$stage"' EXIT
      security unlock-keychain -p "$password" "$keychain"
      security set-keychain-settings "$keychain"
      security list-keychains -d user | xargs security list-keychains -d user -s "$keychain"
      echo "$APPLE_CERTIFICATE" | base64 -D > "$stage/signing.p12"
      security import "$stage/signing.p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
      security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
      sign=(codesign --force --keychain "$keychain" --sign "${APPLE_SIGNING_IDENTITY:?}" --timestamp --options runtime)
    fi
    "${sign[@]}" "$app/Contents/MacOS/spark"
    "${sign[@]}" --entitlements Entitlements.plist "$app"
    codesign --verify --deep --strict "$app"
    if [[ -n ${APPLE_CERTIFICATE:-} ]]; then
      ditto -c -k --keepParent "$app" "$stage/app.zip"
      xcrun notarytool submit "$stage/app.zip" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
      xcrun stapler staple "$app"
    fi
    COPYFILE_DISABLE=1 tar -C "$stage" -czf "$out/$name.app.tar.gz" "$name.app"
    mkdir "$stage/dmg"
    mv "$app" "$stage/dmg/"
    ln -s /Applications "$stage/dmg/Applications"
    arch=${target%%-*}
    dmg="$out/${prefix}_${arch/x86_64/x64}.dmg"
    hdiutil create -ov -format UDZO -volname "$name" -srcfolder "$stage/dmg" "$dmg"
    if [[ -n ${APPLE_CERTIFICATE:-} ]]; then
      codesign --force --keychain "$keychain" --sign "$APPLE_SIGNING_IDENTITY" --timestamp "$dmg"
      xcrun notarytool submit "$dmg" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
      xcrun stapler staple "$dmg"
    fi
    ;;
  *-windows-msvc)
    PATH="$PATH:/c/Program Files (x86)/NSIS"
    cp "$icons/icon.ico" "$stage/"
    cp windows-installer.nsi "$stage/"
    (cd "$stage" && makensis "-DNAME=$name" "-DVERSION=$version" "-DPREFIX=$prefix" windows-installer.nsi)
    ;;
esac
echo "Packaged $name in $out"
