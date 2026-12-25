#!/usr/bin/env bash
# Builds the programs and packs them into dist/ntj-tf5-multicoder-<version>-linux-<arch>.tar.gz.
# They run on systems with the glibc of this one or a later one. Needs libasound2-dev.
set -euo pipefail
cd "$(dirname "$0")/.."

arch=$(uname -m)
target="$arch-unknown-linux-gnu"
version=$(python3 scripts/version.py)
name="ntj-tf5-multicoder-$version-linux-${arch/x86_64/x64}"
dir="dist/$name"

cargo build --locked --release --target "$target"
rm -rf "$dir"
mkdir -p "$dir"
cp "${CARGO_TARGET_DIR:-target}/$target/release/"{ntj-tf5-multicoder,ntj-tf5-multicoder-cli} "$dir"
cp README.md LICENSE THIRD_PARTY_NOTICES.md assets/linux/ntj-tf5-multicoder.desktop assets/linux/add-to-menu.sh "$dir"
cp -R licenses "$dir"
python3 scripts/icon.py "$dir/ntj-tf5-multicoder.png"
python3 scripts/third_party.py "$dir/licenses/THIRD-PARTY.txt" "$target"

tar -C dist --owner=0 --group=0 --numeric-owner -czf "dist/$name.tar.gz" "$name"
(cd dist && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
echo "dist/$name.tar.gz"
if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "name=$name" >>"$GITHUB_OUTPUT"; fi
