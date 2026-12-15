#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
binary=${1:-"./rusfty-macos-$(uname -m)"}
test -f "$binary"
icon=./rusfty.icns
if [[ ! -f "$icon" ]]; then
  icon=../assets/rusfty.icns
fi
test -f "$icon"
apps="$HOME/Applications"
app="$apps/Rusfty.app"
mkdir -p "$apps"
if [[ -e "$app" || -L "$app" ]]; then
  printf 'Já existe um bundle em %s\n' "$app" >&2
  exit 1
fi
tmp=$(mktemp -d "$apps/.rusfty.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
mkdir -p "$tmp/Rusfty.app/Contents/MacOS" "$tmp/Rusfty.app/Contents/Resources"
install -m 755 -- "$binary" "$tmp/Rusfty.app/Contents/MacOS/rusfty"
install -m 644 -- "$icon" "$tmp/Rusfty.app/Contents/Resources/rusfty.icns"
cat > "$tmp/Rusfty.app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>io.github.eduardoaugustolb.rusfty</string>
<key>CFBundleName</key><string>Rusfty</string>
<key>CFBundleExecutable</key><string>rusfty</string>
<key>CFBundleIconFile</key><string>rusfty.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
mv -n "$tmp/Rusfty.app" "$apps/"
test ! -e "$tmp/Rusfty.app"
if [[ -d "$HOME/Desktop" && ! -e "$HOME/Desktop/Rusfty.app" && ! -L "$HOME/Desktop/Rusfty.app" ]]; then
  ln -s "$app" "$HOME/Desktop/Rusfty.app"
fi
