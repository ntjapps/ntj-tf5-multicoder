#!/bin/sh
# Adds TF5 Multicoder to the menu of your desktop, for you only. Run it again when you have moved this folder.
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
mkdir -p "$data/applications" "$data/icons/hicolor/256x256/apps"
cp "$here/ntj-tf5-multicoder.png" "$data/icons/hicolor/256x256/apps/"
entry="$data/applications/ntj-tf5-multicoder.desktop"
# The format wants quotes around a path with spaces, and a few characters escaped inside them.
quoted=$(printf '%s' "$here/ntj-tf5-multicoder" | sed 's/[\\"`$]/\\\\&/g; s/%/%%/g')
while IFS= read -r line; do
    case $line in
        Exec=*) printf 'Exec="%s"\n' "$quoted" ;;
        *) printf '%s\n' "$line" ;;
    esac
done <"$here/ntj-tf5-multicoder.desktop" >"$entry"
if command -v update-desktop-database >/dev/null; then update-desktop-database "$data/applications" || true; fi
echo "Done: look for TF5 Multicoder in the menu."
