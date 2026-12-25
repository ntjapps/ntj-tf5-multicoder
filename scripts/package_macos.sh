#!/usr/bin/env bash
# Builds "TF5 Multicoder.app" and packs it into dist/ntj-tf5-multicoder-<version>-macos-universal.zip.
# One app for both processors, Apple and Intel: a volunteer should not have to know which one is in the Mac.
# Needs both Rust targets: rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -euo pipefail
cd "$(dirname "$0")/.."

# The oldest macOS for Apple processors. The same as in Info.plist; LAME is built for it too.
export MACOSX_DEPLOYMENT_TARGET=11.0
targets="aarch64-apple-darwin x86_64-apple-darwin"
id=io.github.ntjapps.tf5-multicoder
version=$(python3 scripts/version.py)
name="ntj-tf5-multicoder-$version-macos-universal"
dir="dist/$name"
app="$dir/TF5 Multicoder.app"
built="${CARGO_TARGET_DIR:-target}"

for target in $targets; do cargo build --locked --release --target "$target"; done
rm -rf "$dir" "dist/$name.zip"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for program in ntj-tf5-multicoder ntj-tf5-multicoder-cli; do
  lipo -create "$built/aarch64-apple-darwin/release/$program" "$built/x86_64-apple-darwin/release/$program" \
    -output "$app/Contents/MacOS/$program"
done
sed "s/@VERSION@/$version/" assets/macos/Info.plist >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
python3 scripts/icon.py "$app/Contents/Resources/AppIcon.icns"
cp README.md LICENSE THIRD_PARTY_NOTICES.md "$dir"
cp -R licenses "$dir"
# shellcheck disable=SC2086 # two arguments
python3 scripts/third_party.py "$dir/licenses/THIRD-PARTY.txt" $targets
# The app may be moved away from the folder, and the licences must stay with it.
cp -R LICENSE THIRD_PARTY_NOTICES.md "$dir/licenses" "$app/Contents/Resources"

# Signed by nobody ("-"): enough to run on Apple processors, not to pass Gatekeeper without a question. The identifier stays
# the same in every version. No hardened runtime: it is only for notarised apps and would shut off the microphone.
xattr -cr "$dir"
codesign --force --sign - --identifier "$id.cli" "$app/Contents/MacOS/ntj-tf5-multicoder-cli"
codesign --force --sign - --identifier "$id" "$app"
codesign --verify --strict --verbose=2 "$app"

ditto -c -k --keepParent "$dir" "dist/$name.zip"
(cd dist && shasum -a 256 "$name.zip" >"$name.zip.sha256")
echo "dist/$name.zip"
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "name=$name" >>"$GITHUB_OUTPUT"; fi
