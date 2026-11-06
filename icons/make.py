#!/usr/bin/env python3
# summary: Draws the app's home-screen icons (a blue folder on charcoal) into this folder; run by hand with the repo's venv when the icon design changes.
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
BG, BACK, FRONT = "#2b2d31", "#4f83bd", "#7fb0e2"


def draw(size, pad, rounded):
    s = size * 4                       # drawn large, then shrunk, for smooth edges
    im = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle([0, 0, s - 1, s - 1], radius=int(s * 0.22) if rounded else 0, fill=BG)
    u = s * (1 - 2 * pad) / 48         # the folder is designed on a 48-unit grid
    o = s * pad
    p = lambda x, y: (o + x * u, o + y * u)   # noqa: E731
    d.polygon([p(4, 9), p(18, 9), p(22, 14), p(44, 14), p(44, 40), p(4, 40)], fill=BACK)
    d.rounded_rectangle([*p(4, 18), *p(44, 41)], radius=int(2 * u), fill=FRONT)
    return im.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    draw(180, 0.16, False).convert("RGB").save(HERE / "icon-180.png")     # iOS masks the corners itself
    draw(192, 0.14, True).save(HERE / "icon-192.png")
    draw(512, 0.14, True).save(HERE / "icon-512.png")
    draw(512, 0.24, False).convert("RGB").save(HERE / "icon-maskable-512.png")   # content inside the safe zone
