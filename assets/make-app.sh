#!/bin/sh
# Makes the macOS app: make-app.sh <program> <folder.app>
set -eu
program="$1"
app="$2"
assets="$(dirname "$0")"

mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$program" "$app/Contents/MacOS/evertpad"
cp "$assets/evertpad.icns" "$app/Contents/Resources/evertpad.icns"
cp "$assets/Info.plist" "$app/Contents/Info.plist"
# The signature must also include the icon.
codesign --force --sign - "$app"
touch "$app" # Finder reads the icon again.
