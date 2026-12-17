#!/usr/bin/env python3
"""Draws the Lifeboat icon: the lifebuoy from the app's menu on a dark rounded tile.

Run it again after changing the logo in crates/app/src/gui/theme.rs (fn logo); it writes
lifeboat.png (512 px, for Linux and the window) and lifeboat.ico (16-256 px, for Windows).
Needs python3-pil.
"""
import math
from pathlib import Path
from PIL import Image, ImageDraw

HERE = Path(__file__).parent
TILE, RING, ACCENT = (0x1C, 0x1C, 0x1E), (0xF2, 0xF2, 0xF7), (0x45, 0xD4, 0xB4)


def draw(size: int) -> Image.Image:
    # draw four times larger and scale down: Pillow does not smooth edges by itself
    s = size * 4
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((0, 0, s - 1, s - 1), radius=int(s * 0.225), fill=TILE)
    c, mid, w = s / 2, s * 0.34 * 0.78, s * 0.22 * 0.78   # same proportions as fn logo
    box = (c - mid - w / 2, c - mid - w / 2, c + mid + w / 2, c + mid + w / 2)
    d.ellipse(box, outline=RING, width=int(w))
    for q in range(4):
        # the coloured bands sit between the corners, like on a real lifebuoy
        a0 = math.degrees((q + 0.5) * math.pi / 2 - 0.4)
        d.arc(box, a0, a0 + math.degrees(0.8), fill=ACCENT, width=int(w + s * 0.012))
    return img.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    draw(512).save(HERE / "lifeboat.png")
    draw(256).save(HERE / "lifeboat.ico", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
    print("wrote lifeboat.png and lifeboat.ico")
