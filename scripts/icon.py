"""Takes the large picture out of assets/app.ico, as a .png or as a .icns for macOS.

Usage: python scripts/icon.py <output file>
"""

import pathlib
import struct
import sys

data = (pathlib.Path(__file__).parent.parent / "assets/app.ico").read_bytes()
count = struct.unpack_from("<H", data, 4)[0]
images = [struct.unpack_from("<II", data, 6 + 16 * index + 8) for index in range(count)]
pngs = [data[start : start + size] for size, start in images if data[start:].startswith(b"\x89PNG")]
assert len(pngs) == 1 and struct.unpack_from(">II", pngs[0], 16) == (256, 256), "one PNG of 256 pixels was expected"

target = pathlib.Path(sys.argv[1])
if target.suffix == ".icns":
    # 256 points, and 128 points on a sharp screen. macOS makes the smaller ones from them.
    parts = [kind + struct.pack(">I", 8 + len(pngs[0])) + pngs[0] for kind in (b"ic08", b"ic13")]
    body = b"".join(parts)
    target.write_bytes(b"icns" + struct.pack(">I", 8 + len(body)) + body)
else:
    target.write_bytes(pngs[0])
