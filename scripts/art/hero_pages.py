#!/usr/bin/env python3
"""Page banners for Museum, Emulators and DAT Catalogues: original procedural
scenes (no characters, no logos, no text). Each is a night scene in the
Save Centre's colours with one glowing subject on the right; the left 45% stays
dark and calm so the page title stays readable at 720p and 1080p.

    python3 -I scripts/art/hero_pages.py OUT.jpg museum
    python3 -I scripts/art/hero_pages.py OUT.jpg emulators
    python3 -I scripts/art/hero_pages.py OUT.jpg catalogues
"""
import random
import sys

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter

W, H, S = 1760, 560, 2
KIND = sys.argv[2] if len(sys.argv) > 2 else "museum"
CX, CY = 1260, 250
GLOW = {"museum": (230, 170, 90), "emulators": (90, 200, 255), "catalogues": (120, 230, 170)}[KIND]
random.seed({"museum": 3, "emulators": 5, "catalogues": 9}[KIND])
scr = ImageChops.screen


def im(a):
    return Image.fromarray(np.clip(a, 0, 255).astype("uint8"))


Y = np.arange(H)[:, None]
X = np.arange(W)[None, :]
sky = np.zeros((H, W, 3))
for c in range(3):
    sky[..., c] = np.interp(np.arange(H) / H, [0, 0.5, 1], [k[c] for k in ((8, 8, 34), (22, 16, 62), (40, 28, 84))])[:, None]
d = np.sqrt(((X - CX) / 1.2) ** 2 + (Y - CY) ** 2)
sky += np.exp(-(d / 320) ** 2)[..., None] * (np.array(GLOW) * 0.42)
sky += np.exp(-(d / 110) ** 2)[..., None] * (np.array(GLOW) * 0.35)
img = im(sky)

stars = Image.new("RGB", (W, H))
g = ImageDraw.Draw(stars)
for _ in range(260):
    x, y = random.random() * W, random.random() ** 1.6 * H * 0.7
    b = random.randint(90, 230)
    r = random.choice([0.6, 0.8, 1, 1.4])
    g.ellipse((x - r, y - r, x + r, y + r), fill=(b, b, 255))
img = scr(img, scr(stars, stars.filter(ImageFilter.GaussianBlur(3))))

# the floor: a dark polished surface that mirrors the subject's light
FY = 440
fm = np.clip(Y - FY, 0, 1)[..., None]
depth = np.clip((Y - FY) / (H - FY), 0, 1)[..., None]
refl = np.exp(-(((X - CX) / (90 + 260 * depth[..., 0])) ** 2))[..., None] * (1 - 0.6 * depth)
floor = np.array([18, 16, 50.0]) + refl * np.array(GLOW) * 0.55
img = im(np.asarray(img).astype(float) * (1 - fm) + floor * fm)

layer = Image.new("RGBA", (W * S, H * S), (0, 0, 0, 0))
d2 = ImageDraw.Draw(layer)


def box(x0, y0, x1, y1, fill, r=10, outline=None, width=3):
    d2.rounded_rectangle([v * S for v in (x0, y0, x1, y1)], r * S, fill=fill, outline=outline, width=width * S)


def line(pts, fill, width=3):
    d2.line([(x * S, y * S) for x, y in pts], fill=fill, width=width * S)


g_dim = GLOW + (255,)
g_soft = GLOW + (110,)
body = (36, 30, 80, 255)
edge = tuple(int(v * 0.8) for v in GLOW) + (255,)

if KIND == "museum":
    # a glass display case on a plinth, a lit cartridge inside, two framed pictures behind
    for x0, x1, tint in ((880, 1010, (112, 86, 214)), (1500, 1630, (60, 150, 220))):
        box(x0, 90, x1, 250, (22, 18, 56, 255), 6, tuple(tint) + (255,), 4)
        box(x0 + 14, 104, x1 - 14, 236, tuple(int(v * 0.55) for v in tint) + (255,), 4)
    box(1090, 440, 1430, 470, body, 8)
    box(1130, 380, 1390, 440, (46, 38, 100, 255), 8)
    box(1150, 150, 1370, 380, (150, 190, 255, 38), 16, (190, 220, 255, 220), 4)
    box(1200, 200, 1320, 330, (70, 60, 150, 255), 10, edge, 4)
    box(1218, 214, 1302, 270, g_dim, 6)
    box(1228, 300, 1292, 318, (230, 200, 120, 255), 3)
elif KIND == "emulators":
    # a console dock with a cartridge sliding in, circuit traces running off it
    box(1050, 330, 1470, 440, body, 16, edge, 4)
    box(1130, 350, 1390, 372, (8, 8, 30, 255), 4)
    box(1150, 120, 1370, 350, (70, 60, 150, 255), 14, edge, 4)
    box(1175, 150, 1345, 250, g_dim, 8)
    for i in range(5):
        box(1185 + i * 30, 318, 1199 + i * 30, 350, (230, 200, 120, 255), 2)
    for k, y in enumerate((200, 250, 300, 360, 400)):
        x = 1480
        pts = [(x, y)]
        for _ in range(4):
            x += random.randint(40, 90)
            pts.append((x, y))
            y += random.choice([-30, 0, 30])
            pts.append((x, y))
        line(pts, g_soft, 3)
        px, py = pts[-1]
        d2.ellipse([(px - 6) * S, (py - 6) * S, (px + 6) * S, (py + 6) * S], fill=g_dim)
else:
    # a fanned stack of catalogue cards, each with a ruled body and a tick
    for i, (dx, dy) in enumerate(((-150, 30), (-75, 15), (0, 0), (75, -15), (150, -30))):
        x0, y0 = CX - 110 + dx, 130 + dy
        shade = 50 + i * 14
        box(x0, y0, x0 + 220, y0 + 280, (shade, shade - 6, 110 + i * 14, 255), 14, edge, 3)
        box(x0 + 18, y0 + 20, x0 + 202, y0 + 46, g_soft, 6)
        for r in range(4):
            box(x0 + 18, y0 + 76 + r * 34, x0 + 150 + (r % 2) * 40, y0 + 90 + r * 34, (130, 130, 220, 150), 4)
        if i == 4:
            line([(x0 + 150, y0 + 232), (x0 + 172, y0 + 254), (x0 + 206, y0 + 214)], g_dim, 7)
layer = layer.resize((W, H), Image.LANCZOS)
img.paste(layer, (0, 0), layer)
img = scr(img, img.filter(ImageFilter.GaussianBlur(18)).point(lambda v: int(v * 0.35)))
# the quiet, dark left: the title sits here
a = np.asarray(img).astype(float)
a *= np.clip(0.45 + (X / W - 0.2) * 2.2, 0.45, 1.0)[..., None]
im(a).save(sys.argv[1], quality=88)
