#!/usr/bin/env bash
# Builds Rusty Jira.app and a DMG from the release binary for Apple silicon. The Homebrew cask
# (bovinemagnet/tap/rusty-jira) installs the app from that DMG.
#
# usage: packaging/macos/bundle.sh <binary> <version> <output-dir>
#
# With APPLE_SIGNING_IDENTITY set (a Developer ID Application identity in a keychain), the app
# is signed with the hardened runtime and a secure timestamp; with APPLE_ID, APPLE_TEAM_ID and
# APPLE_APP_PASSWORD set too, the app and then the DMG are notarised and the tickets stapled to
# both, so Gatekeeper accepts them offline. Without an identity the bundle is signed ad hoc,
# which Apple silicon needs to run it.
#
# The last line printed is the DMG's path.
set -euo pipefail

binary="$1"
version="$2"
out="$3"
here="$(cd "$(dirname "$0")" && pwd)"

mkdir -p "$out"
app="$out/Rusty Jira.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/rusty-jira"
chmod +x "$app/Contents/MacOS/rusty-jira"
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"
# The app's licence and the third-party licence notices, which the About dialog also shows.
cp "$here/../../LICENSE" "$here/../../THIRD-PARTY-LICENSES.txt" "$app/Contents/Resources/"

# An .icns from the 1024-pixel icon, at every size macOS asks for.
master="$here/../icons/rusty-jira.png"
iconset="$out/RustyJira.iconset"
rm -rf "$iconset" && mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$master" --out "$iconset/icon_${size}x${size}.png" > /dev/null
  sips -z "$((size * 2))" "$((size * 2))" "$master" --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/RustyJira.icns"
rm -rf "$iconset"

# Submits $1 for notarisation and waits; fails unless Apple accepts it, printing the log.
notarise() {
  local result status id
  result="$(xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
    --password "$APPLE_APP_PASSWORD" --wait --output-format json)"
  status="$(python3 -c 'import json, sys; print(json.load(sys.stdin).get("status", ""))' <<< "$result")"
  if [[ "$status" != "Accepted" ]]; then
    id="$(python3 -c 'import json, sys; print(json.load(sys.stdin).get("id", ""))' <<< "$result")"
    echo "notarisation of $1: ${status:-no status}" >&2
    [[ -n "$id" ]] && xcrun notarytool log "$id" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
      --password "$APPLE_APP_PASSWORD" >&2
    return 1
  fi
}

# Staples $1's notarisation ticket, which stapler fetches from Apple, trying again when that
# fails, since a dropped connection would otherwise fail the whole release.
staple() {
  local attempt
  for attempt in 1 2 3 4 5; do
    if xcrun stapler staple "$1"; then
      return 0
    fi
    echo "stapling $1 failed (attempt $attempt of 5)" >&2
    [[ "$attempt" -lt 5 ]] && sleep 30
  done
  return 1
}

notarising=""
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" && -n "${APPLE_ID:-}" ]]; then
  notarising=1
fi

# The tools report on stdout, which is kept for the DMG's path.
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$app" >&2
  codesign --verify --strict --deep --verbose=2 "$app" >&2
  if [[ -n "$notarising" ]]; then
    zip="$out/RustyJira-notarise.zip"
    ditto -c -k --keepParent "$app" "$zip"
    notarise "$zip"
    rm -f "$zip"
    # Stapled to the app too, so a copy dragged out of the DMG opens offline.
    staple "$app" >&2
  fi
else
  codesign --force --deep --sign - "$app" >&2
fi

dmg="$out/rusty-jira-$version-macos-aarch64.dmg"
rm -f "$dmg"
hdiutil create -volname "Rusty Jira" -srcfolder "$app" -ov -format UDZO "$dmg" >&2

if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$dmg" >&2
  if [[ -n "$notarising" ]]; then
    notarise "$dmg"
    staple "$dmg" >&2
  fi
fi
echo "$dmg"
