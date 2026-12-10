#!/usr/bin/env python3
"""Rasterize a TrueType font into BarOS's proportional alpha-glyph format.

Usage: python tools/mkfont.py <font.ttf> <pixel-size> <weight> <charset> <out.bin>
  charset: "ascii" (0x20..0x7E) or "clock" (0x30..0x3A: digits and ':')
Example:
  python tools/mkfont.py Inter.ttf 15 400 ascii assets/fonts/ui.bin

Requires Pillow (only for regenerating fonts; building BarOS does not need it).
For variable fonts with an "Optical size" axis (like Inter), opsz is set to
the pixel size (clamped to the font's range); `weight` sets the Weight axis.

Format (little-endian), read by src/font.rs:
  0   4  magic b"BFN2"
  4   2  cell height (px)          6  2  baseline (px from top)
  8   1  first char code           9  1  glyph count     10  2  reserved
  12  count * 8: glyph table (u32 bitmap offset, u16 width = advance, u16 0)
  ..  bitmaps: per glyph width*height bytes of 8-bit coverage, row-major
"""

import struct
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

CHARSETS = {"ascii": (0x20, 0x7E), "clock": (0x30, 0x3A)}


def main(argv) -> int:
    if len(argv) != 6 or argv[4] not in CHARSETS:
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        return 2
    path, size, weight, (first, last), out = argv[1], int(argv[2]), int(argv[3]), CHARSETS[argv[4]], Path(argv[5])
    font = ImageFont.truetype(path, size)
    try:
        axes = font.get_variation_axes()
    except OSError:
        axes = []
    if axes:
        values = []
        for axis in axes:
            name = axis["name"]
            if name in (b"Weight", "Weight"):
                values.append(weight)
            elif name in (b"Optical size", "Optical size"):
                values.append(min(max(size, axis["minimum"]), axis["maximum"]))
            else:
                values.append(axis["default"])
        font.set_variation_by_axes(values)

    ascent, descent = font.getmetrics()
    height = ascent + descent
    table, bitmaps = bytearray(), bytearray()
    for code in range(first, last + 1):
        width = max(1, round(font.getlength(chr(code))))
        if width > 0xFFFF or height > 0xFFFF:
            print("error: glyph too large for the format", file=sys.stderr)
            return 1
        cell = Image.new("L", (width, height), 0)
        ImageDraw.Draw(cell).text((0, ascent), chr(code), fill=255, font=font, anchor="ls")
        table += struct.pack("<IHH", len(bitmaps), width, 0)
        bitmaps += cell.tobytes()

    count = last - first + 1
    data = b"BFN2" + struct.pack("<HHBBH", height, ascent, first, count, 0) + table + bitmaps
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(data)
    print(f"wrote {out}: {count} glyphs, height {height}, baseline {ascent}, {len(data)} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
