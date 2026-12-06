#!/usr/bin/env python3
"""Build the Windows app icon from assets/icon/win*.svg.

Usage: scripts/make-icons.py [--chrome PATH]

Renders each SVG with headless Chrome at the sizes Windows asks for, and writes
apps/windows/assets/osprey.ico. The output is committed, so a build needs neither Chrome nor this
script; run it after changing an SVG, and read the output before committing it. Standard library
only. Every entry is PNG data, which Windows Vista and later read in every ICO entry.

Sizes up to 64 px take `win-small.svg`, which drops the wing's primaries and thickens the rest,
because the fine gaps between feathers turn grey below about 100 px.

The macOS icon is an Icon Composer document, built by scripts/make-mac-icon.sh.
"""

import argparse
import os
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCES = ROOT / "assets" / "icon"
ICO = ROOT / "apps" / "windows" / "assets" / "osprey.ico"

# The sizes Windows asks for at 100% to 250% scale: small icons, the taskbar, Explorer's views.
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]

# The layout width for sizes above 64 px: the SVGs' viewBox, wider than Chrome's smallest window.
VIEWPORT = 1024

CHROME_DEFAULTS = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
]


def find_chrome(given):
    if given:
        return given
    for path in CHROME_DEFAULTS:
        if os.path.exists(path):
            return path
    sys.exit("make-icons: no Chrome found; pass --chrome PATH")


def png_size(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise ValueError("not a PNG")
    return struct.unpack(">II", data[16:24])


def render(chrome, svg, size, scratch):
    out = Path(scratch) / f"{svg.stem}-{size}.png"
    # Headless Chrome keeps a window wider than about 500 px and lays a page out at that width, so
    # a 256 px window shifted the icon right and cut it. Above 64 px the page is laid out at
    # VIEWPORT px and scaled down; the small sizes keep the 1:1 render their entries came from.
    viewport, scale = (size, 1) if size <= 64 else (VIEWPORT, size / VIEWPORT)
    subprocess.run(
        [
            chrome,
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--default-background-color=00000000",
            f"--force-device-scale-factor={scale:g}",
            f"--window-size={viewport},{viewport}",
            f"--screenshot={out}",
            svg.resolve().as_uri(),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    data = out.read_bytes()
    if png_size(data) != (size, size):
        sys.exit(f"make-icons: {svg.name} at {size} came out {png_size(data)}")
    return data


def ico(images):
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = len(header) + 16 * len(images)
    entries, blobs = b"", b""
    for size, data in images:
        side = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(data), offset)
        blobs += data
        offset += len(data)
    return header + entries + blobs


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--chrome", help="path to Chrome or Edge")
    chrome = find_chrome(parser.parse_args().chrome)

    with tempfile.TemporaryDirectory() as scratch:
        cache = {}

        def image(name, size):
            if (name, size) not in cache:
                cache[(name, size)] = render(chrome, SOURCES / f"{name}.svg", size, scratch)
            return cache[(name, size)]

        win = [(size, image("win-small" if size <= 64 else "win", size)) for size in ICO_SIZES]

    ICO.write_bytes(ico(win))
    print(f"make-icons: {ICO.relative_to(ROOT)}, {ICO.stat().st_size} bytes")


if __name__ == "__main__":
    main()
