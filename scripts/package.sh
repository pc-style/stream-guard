#!/usr/bin/env bash
# Builds PII Guard for the computer this runs on and packs it as one archive in dist/.
# install.sh and install.ps1 rely on the names and folders used here.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

case "$(uname -s)/$(uname -m)" in
  Darwin/arm64) name=pii-guard-macos-arm64 ;;
  Darwin/x86_64) name=pii-guard-macos-x64 ;;
  Linux/x86_64) name=pii-guard-linux-x64 ;;
  MINGW*/x86_64 | MSYS*/x86_64) name=pii-guard-windows-x64 ;;
  *)
    echo "There is no PII Guard package for $(uname -s) on $(uname -m)." >&2
    exit 1
    ;;
esac

crates=(-p pii-guard-cli -p pii-guard-obs)
app=false
if [[ -f crates/app/Cargo.toml ]]; then
  crates+=(-p pii-guard-app)
  app=true
else
  echo "crates/app does not exist yet, so this package has no app." >&2
fi

case "$name" in
  *macos*) export MACOSX_DEPLOYMENT_TARGET=13.0 ;;
  # Otherwise the programs need a Microsoft runtime that a new Windows PC doesn't have.
  *windows*) export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static" ;;
esac
cargo build --release --locked "${crates[@]}"

built="${CARGO_TARGET_DIR:-target}/release"
out="dist/$name"
rm -rf "$out" "$out.tar.gz" "$out.zip"
mkdir -p "$out"

case "$name" in
  *macos*)
    version="$(cargo pkgid -p pii-guard-cli)"
    version="${version##*[#@]}"
    # Fills in an Info.plist. macOS only accepts numbers in versions, so "-beta.1" is left out.
    plist() { sed "s/@VERSION@/${version%%-*}/" "packaging/macos/$1" >"$2"; }

    install -m 755 "$built/pii-guard" "$out/pii-guard"
    codesign --force --sign - --identifier dev.pcstyle.piiguard.cli "$out/pii-guard"

    plugin="$out/pii_guard_obs.plugin"
    mkdir -p "$plugin/Contents/MacOS"
    install -m 755 "$built/libpii_guard_obs.dylib" "$plugin/Contents/MacOS/pii_guard_obs"
    plist obs-Info.plist "$plugin/Contents/Info.plist"
    codesign --force --sign - "$plugin"

    if $app; then
      bundle="$out/PII Guard.app"
      mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
      install -m 755 "$built/pii-guard-app" "$bundle/Contents/MacOS/pii-guard-app"
      install -m 644 crates/app/icons/pii-guard.icns "$bundle/Contents/Resources/"
      plist Info.plist "$bundle/Contents/Info.plist"
      # macOS remembers a permission together with this requirement. Without -r, an ad-hoc
      # signature requires this exact build, and every update would lose the permissions.
      codesign --force --sign - --identifier dev.pcstyle.piiguard \
        -r='designated => identifier "dev.pcstyle.piiguard"' "$bundle"
    fi
    ;;
  *linux*)
    install -m 755 "$built/pii-guard" "$out/pii-guard"
    if $app; then
      install -m 755 "$built/pii-guard-app" "$out/pii-guard-app"
      install -m 644 crates/app/icons/pii-guard-256.png "$out/pii-guard.png"
    fi
    # OBS 33 loads the first file, older versions the second.
    mkdir -p "$out/pii_guard_obs/bin/64bit"
    install -m 755 "$built/libpii_guard_obs.so" "$out/pii_guard_obs/pii_guard_obs.so"
    ln -s ../../pii_guard_obs.so "$out/pii_guard_obs/bin/64bit/pii_guard_obs.so"
    ;;
  *windows*)
    mkdir -p "$out/PII Guard" "$out/pii_guard_obs/bin/64bit"
    cp "$built/pii-guard.exe" "$out/PII Guard/"
    if $app; then cp "$built/pii-guard-app.exe" "$out/PII Guard/"; fi
    # OBS 33 loads the first file, older versions the second.
    cp "$built/pii_guard_obs.dll" "$out/pii_guard_obs/"
    cp "$built/pii_guard_obs.dll" "$out/pii_guard_obs/bin/64bit/"
    ;;
esac
cp LICENSE "$out/"
# The licences of the libraries, the typeface and the icons ask to be passed on with them.
mkdir "$out/licenses"
cp packaging/THIRD-PARTY.txt "$out/licenses/libraries.txt"
cp crates/app/fonts/OFL.txt "$out/licenses/typeface.txt"
cp crates/app/src/lucide-LICENSE "$out/licenses/icons.txt"

cd dist
if [[ "$name" == *windows* ]]; then
  # Git Bash's own tar can't write zip files. The one that comes with Windows can.
  "$SYSTEMROOT/System32/tar.exe" -a -cf "$name.zip" "$name"
  echo "dist/$name.zip"
else
  # Keeps macOS from adding its extended attributes as extra files.
  COPYFILE_DISABLE=1 tar --no-xattrs -czf "$name.tar.gz" "$name"
  echo "dist/$name.tar.gz"
fi
