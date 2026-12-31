#!/bin/sh
# Installs Evertpad with its icon, on Linux and macOS.
set -eu
cd "$(dirname "$0")"

if [ -x ./evertpad ]; then
    # A downloaded package: the program is already built.
    program="$HOME/.local/bin/evertpad"
    mkdir -p "$HOME/.local/bin"
    # First remove the old one: it can be open now.
    rm -f "$program"
    cp ./evertpad "$program"
else
    cargo install --path . --locked
    program="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin/evertpad"
fi

if [ "$(uname)" = "Darwin" ]; then
    app="$HOME/Applications/Evertpad.app"
    mkdir -p "$HOME/Applications"
    ./assets/make-app.sh "$program" "$app"
    echo "Done. Open Evertpad from $HOME/Applications or Spotlight."
else
    data="${XDG_DATA_HOME:-$HOME/.local/share}"
    mkdir -p "$data/applications" "$data/icons/hicolor/256x256/apps" \
        "$data/icons/hicolor/scalable/apps"
    cp assets/evertpad.png "$data/icons/hicolor/256x256/apps/"
    cp assets/evertpad.svg "$data/icons/hicolor/scalable/apps/"
    # The menu does not always know the folder of cargo, so write the full path.
    sed "s|^Exec=evertpad|Exec=\"$program\"|" assets/evertpad.desktop \
        > "$data/applications/evertpad.desktop"
    update-desktop-database "$data/applications" 2>/dev/null || true
    echo "Done. Evertpad is in your applications menu."
fi
