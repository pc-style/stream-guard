#!/usr/bin/env bash
# Tries install.sh with a package from scripts/package.sh and a local copy of the release page.
# Everything happens in a temporary home folder. Nothing on this computer is replaced or opened.
#
#   packaging/test-install.sh dist/pii-guard-linux-x64.tar.gz
set -euo pipefail

archive="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

root="$(mktemp -d)"
releases="$root/releases"
files="$releases/download/v9.8.7"
mkdir -p "$files" "$root/shims" "$root/home"
python3 packaging/test-server.py "$releases" &
server=$!
trap 'kill $server; rm -rf "$root"' EXIT
until [[ -s "$releases/port" ]]; do sleep 0.1; done

sed -e "s|https://github.com/pc-style/stream-guard/releases|http://127.0.0.1:$(cat "$releases/port")/releases|" \
  -e "s|=https|=http|" -e "s|\"/Applications\"|\"$root/home/Applications\"|" install.sh >"$root/install.sh"

shim() { cat >"$root/shims/$1" && chmod +x "$root/shims/$1"; }
# These would touch the real computer.
shim open <<<'#!/bin/sh'
shim pkill <<<'#!/bin/sh'
# Both kinds of OBS on Linux.
shim obs <<<'#!/bin/sh'
shim flatpak <<<'#!/bin/sh'
# Lets a test stop the installation while it puts the new OBS plugin in place.
shim mv <<'SH'
#!/bin/sh
case "$BREAK $1" in
  fail*/.pii_guard_obs*.new.*) echo "mv: no space left on device" >&2; exit 1 ;;
  stop*/.pii_guard_obs*.new.*) kill -TERM "$PPID" ;;
esac
exec /bin/mv "$@"
SH

# Runs the installer the way people do, and leaves its output in $root/output.
run() {
  env -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u SUDO_USER BREAK="${BREAK:-}" HOME="$root/home" \
    PATH="$root/shims:$PATH" bash <"$root/install.sh" >"$root/output" 2>&1
}

# Every file and what is in it.
snapshot() { (cd "$root/home" && find . ! -type d -exec cksum {} + | sort -k 3); }

problem() {
  printf 'FAILED: %s\n' "$*" >&2
  cat "$root/output" >&2
  exit 1
}

# The installer must stop with this message and leave everything as it was.
refuses() {
  local before
  before="$(snapshot)"
  if run; then problem "$1: it should have stopped"; fi
  grep -q "$2" "$root/output" || problem "$1: it should have said \"$2\""
  [[ "$(snapshot)" == "$before" ]] || problem "$1: files changed"
  printf 'ok: %s\n' "$1"
}

home="$root/home"
if [[ "$archive" == *macos* ]]; then
  mkdir -p "$home/Applications/OBS.app"
  plugins=("$home/Library/Application Support/obs-studio/plugins/pii_guard_obs.plugin/Contents/MacOS/pii_guard_obs")
else
  plugins=(
    "$home/.local/share/obs-studio/plugins/pii_guard_obs/pii_guard_obs.so"
    "$home/.config/obs-studio/plugins/pii_guard_obs/bin/64bit/pii_guard_obs.so"
    "$home/.var/app/com.obsproject.Studio/data/obs-studio/plugins/pii_guard_obs/pii_guard_obs.so"
    "$home/.var/app/com.obsproject.Studio/config/obs-studio/plugins/pii_guard_obs/bin/64bit/pii_guard_obs.so"
  )
fi

installed() {
  local file
  "$home/.local/bin/pii-guard" --version >/dev/null || problem "$1: pii-guard does not run"
  for file in "${plugins[@]}"; do [[ -f "$file" ]] || problem "$1: $file is missing"; done
  [[ -z "$(find "$home" -name '.*.new.*' -o -name '.*.old.*')" ]] || problem "$1: temporary files are left"
  printf 'ok: %s\n' "$1"
}

refuses "no release" "no published release yet"

echo v9.8.7 >"$releases/latest"
cp "$archive" "$files/"
sums() { (cd "$files" && if command -v sha256sum >/dev/null; then sha256sum ./*.gz; else shasum -a 256 ./*.gz; fi) | sed 's|\./||' >"$files/SHA256SUMS"; }
sums
BREAK=fail refuses "first installation fails halfway" "put back as it was"
run || problem "first installation"
installed "first installation"

# What an older version leaves behind, with files that the new one doesn't have.
printf '#!/bin/sh\necho old\n' >"$home/.local/bin/pii-guard"
for file in "${plugins[@]}"; do echo old >"$(dirname "$file")/old-file"; done
swift_app="$home/Applications/PII Guard.app"
if [[ -d "$swift_app" ]]; then
  rm -rf "$swift_app"
  mkdir -p "$swift_app/Contents/MacOS"
  echo old >"$swift_app/Contents/MacOS/PIIGuard"
fi

echo x >>"$files/$(basename "$archive")"
refuses "wrong checksum" "does not match the SHA-256 sum"
cp "$archive" "$files/"
BREAK=fail refuses "update fails halfway" "put back as it was"
BREAK=stop refuses "update is stopped halfway" "put back as it was"

run || problem "update"
installed "update"
[[ "$("$home/.local/bin/pii-guard" --version)" != old ]] || problem "update: the old command is still there"
[[ -z "$(find "$home" -name old-file -o -name PIIGuard)" ]] || problem "update: old files are left"
