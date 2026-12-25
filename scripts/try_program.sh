#!/usr/bin/env bash
# Tries finished programs on macOS or Linux, as they are in the package: the command line program records the test signal, and the
# window starts, stays, and ends when it is told to.
# Usage: scripts/try_program.sh <folder with both programs>
set -euo pipefail
dir=$1
out=$(mktemp -d)
gui=
trap '[ -z "$gui" ] || kill "$gui" 2>/dev/null || true; rm -rf "$out"' EXIT
fail() {
  echo "error: $*" >&2
  exit 1
}

"$dir/ntj-tf5-multicoder-cli" drivers
for format in mp3 wav; do
  "$dir/ntj-tf5-multicoder-cli" record --driver "Test signal (no mixer)" --channels 1-34 --format $format \
    --out "$out/$format" --seconds 8 || fail "record failed"
  cat "$out/$format"/*/take.txt
  sizes=$(find "$out/$format" -name "*.$format" -exec wc -c {} \; | awk '{ print $1 }')
  [ "$(echo "$sizes" | wc -l)" -eq 34 ] || fail "not 34 files"
  [ "$(echo "$sizes" | sort -u | wc -l)" -eq 1 ] || fail "the $format files differ in length: $sizes"
  [ "$(echo "$sizes" | head -n 1)" -gt 100000 ] || fail "the $format files are too short"
done

# Without a graphics card a message may take the place of the window. Either way the program must load and stay.
"$dir/ntj-tf5-multicoder" &
gui=$!
sleep 8
kill -0 "$gui" 2>/dev/null || fail "the window program ended by itself"
kill -TERM "$gui"
for _ in $(seq 100); do
  kill -0 "$gui" 2>/dev/null || break
  sleep 0.1
done
if kill -0 "$gui" 2>/dev/null; then fail "the window program does not end"; fi
gui=
echo "both programs work"
