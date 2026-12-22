#!/usr/bin/env bash
# Installs the latest PII Guard release on macOS or Linux, or updates an older version:
#
#   curl -fsSL https://install.pcstyle.dev/stream-guard.sh | bash
#
# The download is checked before anything is replaced. If a later step fails, the version
# that was installed before is put back.
set -euo pipefail

RELEASES="https://github.com/pc-style/stream-guard/releases"
APPLICATIONS="/Applications"

WORK=""
TARGETS=()
STATE=preparing

fail() {
  printf '%s\n' "$*" >&2
  exit 1
}

# A new version waits next to the old one, so that swapping them only takes two renames.
# The names start with a dot and mean nothing to OBS, in case it looks for plugins meanwhile.
new_path() { printf '%s/.%s.new.%s' "$(dirname "$1")" "$(basename "$1")" "$$"; }
old_path() { printf '%s/.%s.old.%s' "$(dirname "$1")" "$(basename "$1")" "$$"; }

exists() { [[ -e "$1" || -L "$1" ]]; }

cleanup() {
  local status=$? restored=true target new old
  # Putting the old version back must not be interrupted.
  trap '' HUP INT TERM
  set +e
  for target in ${TARGETS[@]+"${TARGETS[@]}"}; do
    new="$(new_path "$target")"
    old="$(old_path "$target")"
    if [[ $STATE == finished ]]; then
      rm -rf "$old" || printf 'Could not delete the previous version at %s. You can delete it yourself.\n' "$old" >&2
    elif [[ $STATE == replacing ]] && exists "$old"; then
      if ! { rm -rf "$target" && mv "$old" "$target"; }; then
        restored=false
        printf 'Could not put back %s. The previous version is at %s.\n' "$target" "$old" >&2
      fi
    elif [[ $STATE == replacing ]] && ! exists "$new"; then
      # There was no previous version, and the new one is already in place.
      rm -rf "$target"
    fi
    rm -rf "$new"
  done
  if [[ $STATE == preparing ]]; then
    printf 'Nothing was changed.\n' >&2
  elif [[ $STATE == replacing ]] && $restored; then
    printf 'The installation did not finish. Everything was put back as it was.\n' >&2
  fi
  if [[ -n "$WORK" ]]; then rm -rf "$WORK"; fi
  exit "$status"
}

fetch() { curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location --retry 3 "$@"; }

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d ' ' -f 1
}

# Makes sure that an item works on this computer. $1 is where it belongs, $2 where it is now.
check() {
  local missing
  case "$1" in
    *.app | *.plugin)
      codesign --verify --deep --strict "$2" || fail "The signature of $(basename "$1") is damaged."
      ;;
    */pii-guard)
      "$2" --version >/dev/null || fail "The pii-guard command does not run on this computer. The message above says why."
      ;;
    */pii-guard-app)
      missing="$(ldd "$2" 2>&1 | grep 'not found' || true)"
      [[ -z "$missing" ]] || fail "PII Guard needs libraries that this computer does not have:"$'\n'"$missing"
      ;;
  esac
}

# Copies a file or folder next to the place where it belongs, and checks the copy.
prepare() {
  TARGETS+=("$2")
  { mkdir -p "$(dirname "$2")" && cp -Rp "$1" "$(new_path "$2")"; } ||
    fail "Could not write to $(dirname "$2")."
  check "$2" "$(new_path "$2")"
}

replace_all() {
  local target
  STATE=replacing
  for target in "${TARGETS[@]}"; do
    if exists "$target" && ! mv "$target" "$(old_path "$target")"; then
      [[ "$target" != *.app ]] || printf '%s\n' "macOS may not let your terminal replace apps. You can allow it in" \
        "System Settings > Privacy & Security > App Management." >&2
      fail "Could not replace $target."
    fi
    mv "$(new_path "$target")" "$target"
  done
  for target in "${TARGETS[@]}"; do check "$target" "$target"; done
  STATE=finished
}

# Closes the app if it is open. The older Swift version called itself PIIGuard.
close_app() {
  local program='PIIGuard|pii-guard-app'
  pkill -x "$program" 2>/dev/null || return 0
  for _ in {1..25}; do
    pgrep -x "$program" >/dev/null 2>&1 || return 0
    sleep 0.2
  done
}

main() {
  local platform latest tag archive expected package app="" obs=false flatpak_obs=false
  local bin="$HOME/.local/bin"
  local config="${XDG_CONFIG_HOME:-$HOME/.config}" data="${XDG_DATA_HOME:-$HOME/.local/share}"
  local flatpak_home="$HOME/.var/app/com.obsproject.Studio"
  local mac_obs="$HOME/Library/Application Support/obs-studio"

  trap cleanup EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM

  case "$(uname -s)" in
    Darwin)
      [[ "$(sw_vers -productVersion | cut -d . -f 1)" -ge 13 ]] || fail "PII Guard needs macOS 13 or newer."
      # In a terminal that runs under Rosetta, uname calls Apple silicon an Intel Mac.
      if [[ "$(sysctl -n hw.optional.arm64 2>/dev/null)" == 1 ]]; then platform=macos-arm64; else platform=macos-x64; fi
      ;;
    Linux)
      [[ "$(uname -m)" == x86_64 ]] || fail "On Linux, PII Guard needs a 64-bit Intel or AMD processor."
      platform=linux-x64
      ;;
    *) fail "This script is for macOS and Linux. For Windows, see $RELEASES" ;;
  esac
  [[ "$EUID" != 0 || -z "${SUDO_USER:-}" ]] || fail "Run this without sudo. PII Guard is installed for your own account."

  latest="$(fetch --output /dev/null --write-out '%{url_effective}' "$RELEASES/latest")" ||
    fail "Could not reach GitHub to find the latest release."
  case "$latest" in
    */releases/tag/*) tag="${latest##*/}" ;;
    # GitHub sends people to the list of releases while no release is published.
    */releases) fail "PII Guard has no published release yet, so there is nothing to install." ;;
    *) fail "GitHub gave an unexpected answer: $latest." ;;
  esac

  package="pii-guard-$platform"
  archive="$package.tar.gz"
  WORK="$(mktemp -d "${TMPDIR:-/tmp}/pii-guard.XXXXXX")"
  printf 'Downloading PII Guard %s...\n' "${tag#v}"
  { fetch --output "$WORK/SHA256SUMS" "$RELEASES/download/$tag/SHA256SUMS" &&
    fetch --output "$WORK/$archive" "$RELEASES/download/$tag/$archive"; } ||
    fail "The download failed."

  expected="$(awk -v name="$archive" '$2 == name || $2 == "*" name { print $1 }' "$WORK/SHA256SUMS")"
  [[ -n "$expected" && "$(sha256 "$WORK/$archive")" == "$expected" ]] ||
    fail "The download does not match the SHA-256 sum of the release, so it was not used."
  tar -xzf "$WORK/$archive" -C "$WORK"
  package="$WORK/$package"

  prepare "$package/pii-guard" "$bin/pii-guard"
  if [[ "$platform" == linux-x64 ]]; then
    if [[ -e "$package/pii-guard-app" ]]; then
      app="$bin/pii-guard-app"
      prepare "$package/pii-guard-app" "$app"
      # Desktops don't always look in ~/.local/bin, so the entry has the full path.
      cat >"$WORK/desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=PII Guard
Comment=Hide private text while you share your screen
Exec="$app"
Icon=dev.pcstyle.piiguard
StartupWMClass=dev.pcstyle.piiguard
Categories=AudioVideo;Video;
DESKTOP
      prepare "$WORK/desktop" "$data/applications/dev.pcstyle.piiguard.desktop"
      prepare "$package/pii-guard.png" "$data/icons/hicolor/256x256/apps/dev.pcstyle.piiguard.png"
    fi
    # OBS 33 loads plugins from the data folder, older versions from the configuration folder.
    if command -v obs >/dev/null || [[ -d "$config/obs-studio" ]]; then
      obs=true
      prepare "$package/pii_guard_obs" "$data/obs-studio/plugins/pii_guard_obs"
      prepare "$package/pii_guard_obs" "$config/obs-studio/plugins/pii_guard_obs"
    fi
    if command -v flatpak >/dev/null && flatpak info com.obsproject.Studio >/dev/null 2>&1; then
      obs=true
      flatpak_obs=true
      prepare "$package/pii_guard_obs" "$flatpak_home/data/obs-studio/plugins/pii_guard_obs"
      prepare "$package/pii_guard_obs" "$flatpak_home/config/obs-studio/plugins/pii_guard_obs"
    fi
  else
    if [[ -e "$package/PII Guard.app" ]]; then
      app="$APPLICATIONS/PII Guard.app"
      prepare "$package/PII Guard.app" "$app"
    fi
    if [[ -d "$APPLICATIONS/OBS.app" || -d "$HOME/Applications/OBS.app" || -d "$mac_obs" ]]; then
      obs=true
      prepare "$package/pii_guard_obs.plugin" "$mac_obs/plugins/pii_guard_obs.plugin"
    fi
  fi

  if [[ -n "$app" ]]; then close_app; fi
  replace_all

  printf '\nPII Guard %s is installed.\n' "${tag#v}"
  if [[ -n "$app" && "$platform" == linux-x64 ]]; then
    printf 'Open it from your list of apps.\n'
  elif [[ -n "$app" ]]; then
    open "$app" || printf 'It could not be opened from here. Open it from the Applications folder.\n'
    cat <<'MAC'

PII Guard can't work without two permissions. macOS asks for them the first time:
  - Accessibility, to find private text in your windows
  - Screen Recording, to make the protected picture. Newer versions of macOS call it
    Screen & System Audio Recording, and ask you to confirm it again about once a month.

If macOS keeps asking although both are switched on, the switches belong to an older version
of PII Guard. Remove it from both lists with the minus button, then open it again.

Apple has not checked this app, because that needs a paid developer account. macOS only warns
about that when an app was downloaded with a browser, so you won't see a warning now.
MAC
  fi
  if $obs; then
    printf '\nOBS: restart it, then choose Sources > + > PII Guard to add the protected picture.\n'
  fi
  if $obs && [[ "$platform" != linux-x64 ]]; then
    printf 'In OBS the permissions belong to OBS, so allow Accessibility and Screen Recording for it too.\n'
  fi
  if $flatpak_obs && [[ "$(flatpak info --show-permissions com.obsproject.Studio 2>/dev/null)" != *at-spi* ]]; then
    printf '%s\n' \
      "OBS from Flathub isn't allowed to read other windows, so PII Guard would cover everything." \
      "To allow it, run this and restart OBS:" \
      "  flatpak override --user --filesystem=xdg-run/at-spi com.obsproject.Studio"
  fi
  printf '\nTo see whether everything works on this computer, run: '
  case ":$PATH:" in
    *":$bin:"*) printf 'pii-guard doctor\n' ;;
    *) printf '%s doctor\nAdd %s to your PATH to run it as just pii-guard.\n' "$bin/pii-guard" "$bin" ;;
  esac
}

# On the last line, so that a download that was cut off does nothing.
main
