"""Writes the licence texts of every library in the program to one file. Run by the packaging.

Usage: python scripts/third_party.py <output file> <target> [<target> ...]
"""

import json
import pathlib
import re
import subprocess
import sys

if len(sys.argv) < 3:
    sys.exit(__doc__)
OUTPUT, TARGETS = sys.argv[1], sys.argv[2:]
NAMES = re.compile(r"^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE|OFL|UFL)", re.IGNORECASE)

packages, linked = {}, set()
for target in TARGETS:
    command = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]
    data = json.loads(subprocess.run(command, check=True, capture_output=True).stdout)
    packages |= {package["id"]: package for package in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}

    # Only what is linked: not the tools of the build, and not those of the tests.
    seen, waiting = set(), [data["resolve"]["root"]]
    while waiting:
        package = waiting.pop()
        if package in seen:
            continue
        seen.add(package)
        for dependency in nodes[package]["deps"]:
            if any(kind["kind"] is None for kind in dependency["dep_kinds"]):
                waiting.append(dependency["pkg"])
    linked |= seen - {data["resolve"]["root"]}

texts, users, missing = {}, {}, []
for package in sorted((packages[id] for id in linked), key=lambda p: (p["name"], p["version"])):
    title = f'{package["name"]} {package["version"]} ({package["license"] or "see its files"})'
    folder = pathlib.Path(package["manifest_path"]).parent
    # LAME comes with a whole source tree; its texts are in `licenses/` by hand.
    pattern = "*" if package["name"] == "mp3lame-sys" else "**/*"
    files = sorted(f for f in folder.glob(pattern) if f.is_file() and NAMES.match(f.name) and f.stat().st_size < 200_000)
    files = [f for f in files if f.suffix.lower() in ("", ".txt", ".md", ".mit", ".apache") or NAMES.match(f.name)]
    if not files:
        missing.append(f'{title}: {package["repository"] or "https://crates.io/crates/" + package["name"]}')
    for file in files:
        text = file.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
        key = " ".join(text.split())
        texts.setdefault(key, text)
        users.setdefault(key, []).append(f"{title}, {file.relative_to(folder).as_posix()}")

assert any("OFL" in user.upper() for names in users.values() for user in names), "the font licences are missing"
with open(OUTPUT, "w", encoding="utf-8", newline="\n") as out:
    out.write("Licence texts of the libraries and fonts in this program.\n\n")
    if missing:
        out.write("These packages come without a text of their own; the licence they name applies:\n")
        out.writelines(f"  {line}\n" for line in missing)
    for key, names in sorted(users.items(), key=lambda item: item[1][0]):
        out.write("\n" + "=" * 100 + "\n" + "\n".join(names) + "\n" + "-" * 100 + "\n" + texts[key] + "\n")
print(f"{len(linked)} libraries, {len(texts)} different texts, {len(missing)} without a text")
