#!/usr/bin/env python3
"""Page banners for Museum and Emulators: original procedural scenes (nothing
real: no brand, no console, no game character, no text). The left 45% stays
dark and calm so the page title stays readable at 720p and 1080p.

    python3 -I scripts/art/hero_pages.py OUT.jpg museum      # an indoor hall
    python3 -I scripts/art/hero_pages.py OUT.jpg emulators   # a workbench

1760x560. The hero shows this picture at about 190 px high: a wide window
crops the bottom third (everything below y=380), so the subjects stand above
that line and only floor or bench surface is below it.
"""
import math
import random
import sys

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter

W, H, S = 1760, 560, 2
KIND = sys.argv[2] if len(sys.argv) > 2 else "museum"
FY = 345  # the floor / bench line
random.seed({"museum": 11, "emulators": 23}[KIND])
scr = ImageChops.screen
Y = np.arange(H)[:, None]
X = np.arange(W)[None, :]


def im(a):
    return Image.fromarray(np.clip(a, 0, 255).astype("uint8"))


def arr(i):
    return np.asarray(i).astype(float)


def vgrad(top, bottom, y0=0, y1=H):
    t = np.clip((Y - y0) / max(1, y1 - y0), 0, 1)
    return np.repeat((np.array(top) * (1 - t) + np.array(bottom) * t)[:, None, :].reshape(H, 1, 3), W, axis=1)


class Layer:
    """Supersampled RGBA drawing layer."""

    def __init__(self):
        self.img = Image.new("RGBA", (W * S, H * S), (0, 0, 0, 0))
        self.d = ImageDraw.Draw(self.img)

    def rect(self, x0, y0, x1, y1, fill, r=0, outline=None, width=2):
        self.d.rounded_rectangle([v * S for v in (x0, y0, x1, y1)], r * S, fill=fill, outline=outline, width=width * S)

    def poly(self, pts, fill):
        self.d.polygon([(x * S, y * S) for x, y in pts], fill=fill)

    def ell(self, x0, y0, x1, y1, fill, outline=None, width=2):
        self.d.ellipse([v * S for v in (x0, y0, x1, y1)], fill=fill, outline=outline, width=width * S)

    def line(self, pts, fill, width=2):
        self.d.line([(x * S, y * S) for x, y in pts], fill=fill, width=int(width * S), joint="curve")

    def arc(self, box, a0, a1, fill, width=2):
        self.d.arc([v * S for v in box], a0, a1, fill=fill, width=int(width * S))

    def flat(self):
        return self.img.resize((W, H), Image.LANCZOS)


def paste(base, layer):
    top = layer.flat() if isinstance(layer, Layer) else layer
    base = base.convert("RGBA")
    base.alpha_composite(top)
    return base.convert("RGB")


def glow(base, mask_img, color, radius, strength):
    """Add a soft coloured halo around the bright parts of mask_img."""
    m = mask_img.convert("L").filter(ImageFilter.GaussianBlur(radius))
    a = arr(m)[..., None] / 255.0 * strength
    return im(arr(base) + a * np.array(color, float))


def pixel_scene(kind, w=40, h=26, scale=8):
    """A small invented pixel picture (no game, no character)."""
    s = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(s)
    r = random.Random(kind)
    if kind == "castle":
        for y in range(h):
            t = y / h
            d.line([(0, y), (w, y)], fill=(int(40 + 120 * t), int(30 + 70 * t), int(110 + 60 * t)))
        d.ellipse((28, 3, 33, 8), fill=(250, 235, 170))
        d.polygon([(0, h), (0, 17), (8, 13), (16, 18), (24, 14), (w, 19), (w, h)], fill=(34, 24, 70))
        d.rectangle((12, 10, 26, h), fill=(58, 44, 104))
        for x in (11, 17, 23):
            d.rectangle((x, 6, x + 3, 12), fill=(70, 54, 120))
            d.polygon([(x - 1, 6), (x + 4, 6), (x + 1.5, 2)], fill=(200, 80, 120))
        d.rectangle((17, 17, 20, h), fill=(255, 205, 110))
    elif kind == "sea":
        for y in range(h):
            t = y / h
            d.line([(0, y), (w, y)], fill=(int(20 + 40 * t), int(40 + 90 * (1 - abs(t - 0.5) * 1.4)), int(90 + 80 * t)))
        d.ellipse((6, 4, 14, 12), fill=(255, 220, 150))
        d.rectangle((0, 15, w, h), fill=(20, 60, 120))
        d.polygon([(18, 18), (30, 18), (27, 22), (21, 22)], fill=(120, 70, 50))
        d.polygon([(24, 6), (24, 17), (31, 17)], fill=(240, 235, 220))
        for x in range(0, w, 5):
            d.line([(x, 23), (x + 2, 23)], fill=(120, 170, 230))
    elif kind == "cave":
        d.rectangle((0, 0, w, h), fill=(18, 16, 40))
        for _ in range(7):
            x = r.randint(2, w - 3)
            hh = r.randint(5, 12)
            d.polygon([(x - 2, h), (x, h - hh), (x + 2, h)], fill=(80, 220, 210))
            d.polygon([(x, h), (x, h - hh), (x + 2, h)], fill=(40, 140, 170))
        for _ in range(6):
            x = r.randint(1, w - 2)
            d.polygon([(x - 2, 0), (x, r.randint(4, 9)), (x + 2, 0)], fill=(52, 44, 90))
    elif kind == "racer":
        d.rectangle((0, 0, w, h // 2), fill=(250, 140, 90))
        d.ellipse((14, h // 2 - 7, 26, h // 2 + 5), fill=(255, 220, 120))
        d.rectangle((0, h // 2, w, h), fill=(40, 30, 80))
        for i in range(h // 2):
            half = 2 + i * 1.3
            d.line([(w / 2 - half, h // 2 + i), (w / 2 + half, h // 2 + i)], fill=(70 + i * 3, 60 + i * 3, 110 + i * 2))
            if (i // 3) % 2 == 0:
                d.point((w // 2, h // 2 + i), fill=(250, 250, 250))
    elif kind == "blocks":
        d.rectangle((0, 0, w, h), fill=(90, 170, 250))
        d.polygon([(0, h), (0, 16), (10, 11), (20, 17), (w, 12), (w, h)], fill=(60, 150, 90))
        d.rectangle((0, h - 4, w, h), fill=(150, 100, 60))
        for x, y in ((8, 10), (13, 10), (18, 10), (28, 15)):
            d.rectangle((x, y, x + 3, y + 3), fill=(250, 190, 60))
            d.rectangle((x + 1, y + 1, x + 2, y + 2), fill=(200, 130, 30))
        d.ellipse((30, 3, 36, 7), fill=(255, 255, 255))
    else:  # "space"
        d.rectangle((0, 0, w, h), fill=(10, 10, 36))
        for _ in range(30):
            d.point((r.randint(0, w - 1), r.randint(0, h - 1)), fill=(200, 200, 255))
        d.polygon([(19, 20), (21, 20), (20, 15)], fill=(120, 240, 220))
        for x, y in ((8, 4), (14, 6), (22, 3), (28, 7), (33, 4)):
            d.rectangle((x, y, x + 2, y + 1), fill=(240, 90, 140))
    return s.resize((w * scale, h * scale), Image.NEAREST)


def screen_on(base, scene, box, tint=(1, 1, 1), curved=False):
    """Put a pixel scene in `box` (x0,y0,x1,y1), with a slight scanline look."""
    x0, y0, x1, y1 = box
    sc = scene.resize((x1 - x0, y1 - y0), Image.NEAREST)
    a = arr(sc) * np.array(tint)
    a *= (0.88 + 0.12 * (np.arange(y1 - y0)[:, None, None] % 3 != 0))
    out = base.copy()
    out.paste(im(a), (x0, y0))
    return out


def reflect_floor(img, fy, strength=0.5, fade=140):
    """Mirror what is above fy into the floor below it, fading with depth."""
    a = arr(img)
    out = a.copy()
    for k in range(1, H - fy):
        src = fy - k
        if src < 0:
            break
        f = strength * max(0.0, 1 - k / fade)
        out[fy + k] = a[fy + k] * (1 - f) + a[src] * f
    return im(out)


def cone(base, x, y0, y1, w0, w1, color, power):
    """A soft light cone from a spot at (x, y0) widening to w1 at y1."""
    m = Image.new("L", (W, H))
    ImageDraw.Draw(m).polygon([(x - w0, y0), (x + w0, y0), (x + w1, y1), (x - w1, y1)], fill=255)
    m = m.filter(ImageFilter.GaussianBlur(22))
    t = np.clip((Y - y0) / max(1, y1 - y0), 0, 1)
    a = arr(m)[..., None] / 255.0 * (1 - 0.6 * t)[..., None] * power
    return im(arr(base) + a * np.array(color, float))


def quiet_left(img, strength=0.5):
    a = arr(img)
    a *= np.clip(strength + (X / W - 0.18) * 2.4, strength, 1.0)[..., None]
    return im(a)


# ---------------------------------------------------------------------------
def museum():
    CX = 1260
    wall = vgrad((44, 30, 56), (30, 22, 46), 0, FY)
    wall += np.exp(-(((X - CX) / 420.0) ** 2) - (((Y - 150) / 190.0) ** 2))[..., None] * np.array([70, 48, 30])
    # a faint plaster texture
    rng = np.random.default_rng(4)
    n = np.asarray(Image.fromarray((rng.random((H // 4, W // 4)) * 255).astype("uint8")).resize((W, H), Image.BICUBIC)) / 255.0
    wall *= (0.94 + 0.12 * n)[..., None]
    img = im(wall)
    img_arr = arr(img)
    img_arr[FY:] = np.array([20, 16, 36.0])
    img = im(img_arr)

    L = Layer()
    # a dado rail and skirting
    L.rect(0, 262, W, 268, (96, 70, 92, 255))
    L.rect(0, FY - 16, W, FY, (24, 18, 40, 255))
    # columns and arches along the back wall
    for cx in (110, 560, 1010, 1510):
        L.rect(cx - 26, 40, cx + 26, FY - 16, (74, 56, 84, 255), 4)
        L.rect(cx - 20, 44, cx - 6, FY - 20, (96, 76, 104, 255), 4)
        L.rect(cx - 34, 30, cx + 34, 48, (96, 76, 104, 255), 4)
        L.rect(cx - 34, FY - 34, cx + 34, FY - 16, (96, 76, 104, 255), 4)
    for a0, a1 in ((110, 560), (560, 1010), (1010, 1510)):
        mid = (a0 + a1) / 2
        r = (a1 - a0) / 2 - 36
        L.arc((mid - r, 40 - r * 0.45, mid + r, 40 + r * 1.55), 180, 360, (112, 88, 120, 255), 6)
    img = paste(img, L)

    # two large frames with invented pixel pictures
    for (x0, x1, scene) in ((905, 1085, "castle"), (1440, 1590, "sea")):
        y0, y1 = 92, 232
        fr = Layer()
        fr.rect(x0 - 12, y0 - 12, x1 + 12, y1 + 12, (150, 110, 60, 255), 6)
        fr.rect(x0 - 5, y0 - 5, x1 + 5, y1 + 5, (36, 26, 40, 255), 3)
        img = paste(img, fr)
        img = screen_on(img, pixel_scene(scene, 40, 26), (x0, y0, x1, y1))
        a = arr(img)
        a[y0:y1, x0:x1] *= (1 - 0.18 * np.clip((np.arange(x1 - x0) / (x1 - x0))[None, :, None], 0, 1) * 0.0)
        img = im(a)
        # a picture light above each frame
        ll = Layer()
        ll.rect((x0 + x1) / 2 - 34, y0 - 26, (x0 + x1) / 2 + 34, y0 - 18, (190, 160, 90, 255), 3)
        img = paste(img, ll)
        img = cone(img, (x0 + x1) / 2, y0 - 18, y1 + 30, 30, 110, (255, 220, 160), 0.30)

    # small display cases in the background (a disc, a pad)
    for bx, item in ((700, "disc"), (1686, "pad")):
        bl = Layer()
        bl.rect(bx - 60, FY - 62, bx + 60, FY - 16, (52, 40, 76, 255), 4)
        bl.rect(bx - 54, FY - 150, bx + 54, FY - 62, (190, 210, 255, 36), 6, (210, 225, 255, 190), 3)
        if item == "disc":
            bl.ell(bx - 30, FY - 124, bx + 30, FY - 76, (120, 200, 240, 255), (240, 250, 255, 255), 2)
            bl.ell(bx - 7, FY - 107, bx + 7, FY - 93, (30, 24, 50, 255))
            bl.arc((bx - 22, FY - 118, bx + 22, FY - 82), 200, 300, (255, 255, 255, 200), 3)
        else:
            bl.rect(bx - 36, FY - 114, bx + 36, FY - 86, (180, 90, 140, 255), 12)
            bl.rect(bx - 24, FY - 104, bx - 12, FY - 96, (250, 235, 240, 255), 2)
            bl.ell(bx + 12, FY - 108, bx + 20, FY - 100, (250, 220, 90, 255))
            bl.ell(bx + 22, FY - 100, bx + 30, FY - 92, (110, 220, 200, 255))
        img = paste(img, bl)
        img = cone(img, bx, 16, FY - 30, 12, 70, (255, 230, 190), 0.25)

    # the main exhibit: a mysterious cartridge in a glass case on a plinth
    img = cone(img, CX, 6, FY - 20, 26, 150, (255, 226, 170), 0.55)
    pl = Layer()
    pl.rect(CX - 120, FY - 20, CX + 120, FY, (60, 46, 90, 255), 4)
    pl.rect(CX - 100, FY - 86, CX + 100, FY - 20, (84, 64, 120, 255), 4)
    pl.rect(CX - 92, FY - 80, CX - 70, FY - 24, (110, 88, 150, 255), 3)
    pl.rect(CX - 104, FY - 94, CX + 104, FY - 84, (130, 104, 170, 255), 4)
    img = paste(img, pl)
    # the cartridge, hovering: dark body, gold contacts, a glowing rune
    cart = Layer()
    cy = FY - 164
    cart.rect(CX - 54, cy - 62, CX + 54, cy + 62, (34, 28, 66, 255), 10, (120, 96, 190, 255), 3)
    cart.rect(CX - 34, cy - 62, CX + 34, cy - 40, (22, 18, 46, 255), 4)
    cart.rect(CX - 40, cy - 30, CX + 40, cy + 36, (18, 14, 38, 255), 6, (210, 170, 80, 255), 2)
    for i in range(7):
        cart.rect(CX - 33 + i * 11, cy + 46, CX - 27 + i * 11, cy + 62, (232, 196, 100, 255), 1)
    img = paste(img, cart)
    rune = Image.new("RGB", (W, H))
    rd = ImageDraw.Draw(rune)
    pts = []
    for i in range(60):
        t = i / 59 * 4.6 * math.pi
        rr = 3 + t * 3.0
        pts.append((CX + rr * math.cos(t), cy + 3 + rr * math.sin(t) * 0.95))
    rd.line(pts, fill=(255, 200, 110), width=3)
    rd.ellipse((CX - 4, cy - 1, CX + 4, cy + 7), fill=(255, 240, 200))
    img = scr(img, rune)
    img = glow(img, rune, (255, 170, 80), 14, 1.0)
    # the glass case over it, with edge light
    gl = Layer()
    gl.rect(CX - 82, FY - 94 - 190, CX + 82, FY - 94, (190, 215, 255, 26), 8, (214, 228, 255, 200), 3)
    gl.line([(CX - 70, FY - 94 - 176), (CX - 70, FY - 94 - 84)], (255, 255, 255, 120), 3)
    img = paste(img, gl)
    # motes of light around the exhibit
    mo = Image.new("RGB", (W, H))
    md = ImageDraw.Draw(mo)
    for _ in range(36):
        a = random.random() * 2 * math.pi
        rr = random.uniform(60, 170)
        x, y = CX + math.cos(a) * rr * 1.3, cy + math.sin(a) * rr * 0.8
        r = random.choice([1, 1.5, 2])
        md.ellipse((x - r, y - r, x + r, y + r), fill=(255, 220, 160))
    img = scr(img, scr(mo, mo.filter(ImageFilter.GaussianBlur(2))))

    # floor: polished, with tile lines in perspective and the reflection
    fl = arr(img)
    fl[FY:] = vgrad((26, 20, 46), (14, 12, 30), FY, H)[FY:]
    img = im(fl)
    img = reflect_floor(img, FY, 0.55, 150)
    tiles = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    td = ImageDraw.Draw(tiles)
    for k in range(1, 7):
        y = FY + 6 * k * k / 1.6
        if y < H:
            td.line([(0, y), (W, y)], fill=(160, 130, 200, 46), width=1)
    for i in range(-14, 15):
        td.line([(CX + i * 40, FY), (CX + i * 190, H)], fill=(160, 130, 200, 40), width=1)
    img = paste(img, tiles)
    img = cone(img, CX, FY, H, 150, 380, (255, 214, 150), 0.0)
    pool = np.exp(-(((X - CX) / 240.0) ** 2) - (((Y - (FY + 30)) / 38.0) ** 2))[..., None] * np.array([210, 150, 80])
    img = im(arr(img) + pool)
    return img


# ---------------------------------------------------------------------------
def emulators():
    CX = 1260
    wall = vgrad((20, 18, 46), (32, 24, 60), 0, FY)
    wall += np.exp(-(((X - CX) / 520.0) ** 2) - (((Y - 180) / 170.0) ** 2))[..., None] * np.array([30, 70, 90])
    img = im(wall)
    L = Layer()
    # a pegboard wall with a shelf and a neon strip
    for gy in range(30, FY - 20, 26):
        for gx in range(760, W - 20, 26):
            L.ell(gx - 1.5, gy - 1.5, gx + 1.5, gy + 1.5, (60, 52, 100, 255))
    L.rect(800, 70, W - 40, 76, (110, 84, 150, 255), 2)
    for sx in (900, 1300, 1680):
        L.rect(sx - 4, 76, sx + 4, 92, (110, 84, 150, 255))
    img = paste(img, L)
    neon = Image.new("RGB", (W, H))
    nd = ImageDraw.Draw(neon)
    nd.line([(860, 40), (1700, 40)], fill=(120, 220, 255), width=4)
    nd.line([(1180, 60), (1180, 60)], fill=(255, 90, 200), width=4)
    img = scr(img, neon)
    img = glow(img, neon, (60, 170, 255), 12, 1.1)
    # small shelf objects: a tape and a cartridge
    sh = Layer()
    sh.rect(880, 54, 930, 70, (200, 90, 130, 255), 3)
    sh.rect(888, 58, 922, 64, (250, 230, 240, 255), 1)
    sh.rect(1240, 44, 1290, 70, (70, 60, 130, 255), 4)
    sh.rect(1250, 50, 1280, 58, (240, 190, 90, 255), 2)
    img = paste(img, sh)

    # --- the machines, all invented, standing on the bench line FY
    # 1. a console with a cartridge in its slot
    m = Layer()
    m.rect(840, FY - 46, 1010, FY, (214, 214, 232, 255), 10, (120, 120, 160, 255), 2)
    m.rect(840, FY - 46, 1010, FY - 34, (170, 170, 204, 255), 8)
    m.rect(868, FY - 62, 982, FY - 30, (52, 44, 98, 255), 6, (150, 130, 220, 255), 2)
    m.rect(884, FY - 54, 966, FY - 36, (240, 190, 90, 255), 3)
    m.rect(864, FY - 24, 936, FY - 18, (70, 70, 110, 255), 3)
    m.ell(976, FY - 28, 988, FY - 16, (90, 240, 160, 255))
    m.ell(992, FY - 28, 1004, FY - 16, (240, 90, 120, 255))
    img = paste(img, m)
    # 2. a handheld leaning on the console
    hh = Layer()
    hx, hy = 1040, FY - 150
    hh.rect(hx, hy, hx + 96, FY, (214, 80, 120, 255), 18, (255, 150, 180, 255), 2)
    hh.rect(hx + 10, hy + 12, hx + 86, hy + 70, (20, 16, 40, 255), 6)
    hh.rect(hx + 22, hy + 88, hx + 44, hy + 94, (250, 240, 245, 255), 2)
    hh.rect(hx + 30, hy + 80, hx + 36, hy + 102, (250, 240, 245, 255), 2)
    hh.ell(hx + 60, hy + 84, hx + 72, hy + 96, (250, 220, 90, 255))
    hh.ell(hx + 72, hy + 94, hx + 84, hy + 106, (110, 220, 200, 255))
    img = paste(img, hh)
    img = screen_on(img, pixel_scene("cave", 40, 26), (hx + 12, hy + 14, hx + 84, hy + 68))
    # 3. a home computer: monitor box on a keyboard wedge
    hc = Layer()
    kx0, kx1 = 1180, 1400
    hc.poly([(kx0 - 6, FY), (kx1 + 6, FY), (kx1 - 6, FY - 34), (kx0 + 6, FY - 34)], (218, 200, 176, 255))
    for r in range(3):
        for c in range(17):
            x = kx0 + 14 + c * 12 + r * 4
            hc.rect(x, FY - 28 + r * 9, x + 8, FY - 22 + r * 9, (110, 96, 100, 255), 1)
    hc.rect(kx0 + 70, FY - 28 + 27, kx0 + 150, FY - 22 + 27, (110, 96, 100, 255), 1)
    hc.rect(kx0 + 14, FY - 188, kx1 - 14, FY - 34, (226, 210, 186, 255), 14, (150, 130, 120, 255), 2)
    hc.rect(kx0 + 30, FY - 172, kx1 - 30, FY - 64, (20, 16, 40, 255), 12)
    hc.ell(kx1 - 52, FY - 56, kx1 - 40, FY - 44, (90, 240, 160, 255))
    img = paste(img, hc)
    img = screen_on(img, pixel_scene("racer", 40, 26), (kx0 + 40, FY - 164, kx1 - 40, FY - 72))
    # 4. a small arcade cabinet
    ax = 1470
    ac = Layer()
    ac.poly([(ax, FY), (ax + 170, FY), (ax + 170, FY - 250), (ax + 150, FY - 296), (ax + 20, FY - 296), (ax, FY - 250)], (54, 40, 110, 255))
    ac.rect(ax + 14, FY - 292, ax + 156, FY - 258, (250, 120, 70, 255), 6, (255, 200, 140, 255), 2)
    ac.rect(ax + 18, FY - 238, ax + 152, FY - 130, (16, 12, 34, 255), 8, (150, 130, 230, 255), 2)
    ac.poly([(ax + 6, FY - 120), (ax + 164, FY - 120), (ax + 170, FY - 92), (ax, FY - 92)], (90, 70, 160, 255))
    ac.rect(ax + 40, FY - 112, ax + 46, FY - 100, (60, 50, 100, 255), 1)
    ac.ell(ax + 33, FY - 124, ax + 53, FY - 110, (240, 70, 90, 255))
    for i, c in enumerate(((250, 220, 90), (110, 220, 200), (240, 130, 190))):
        ac.ell(ax + 88 + i * 24, FY - 114, ax + 104 + i * 24, FY - 100, c + (255,))
    ac.rect(ax + 30, FY - 80, ax + 140, FY - 8, (36, 28, 80, 255), 4)
    img = paste(img, ac)
    img = screen_on(img, pixel_scene("space", 40, 26), (ax + 24, FY - 232, ax + 146, FY - 136))
    mq = Image.new("RGB", (W, H))
    ImageDraw.Draw(mq).rectangle((ax + 24, FY - 286, ax + 146, FY - 264), fill=(255, 190, 120))
    img = glow(img, mq, (255, 140, 80), 10, 0.9)
    # screen glows
    gl = Image.new("RGB", (W, H))
    gd = ImageDraw.Draw(gl)
    gd.rectangle((hx + 12, hy + 14, hx + 84, hy + 68), fill=(120, 190, 255))
    gd.rectangle((kx0 + 40, FY - 164, kx1 - 40, FY - 72), fill=(255, 160, 100))
    gd.rectangle((ax + 24, FY - 232, ax + 146, FY - 136), fill=(110, 130, 255))
    img = glow(img, gl, (110, 160, 255), 22, 0.55)

    # cables between the machines: sagging loops with plugs
    cb = Layer()

    def cable(p0, p1, sag, color):
        pts = []
        for i in range(41):
            t = i / 40
            pts.append((p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t + math.sin(math.pi * t) * sag))
        cb.line(pts, (20, 16, 36, 255), 7)
        cb.line(pts, color, 4)
        for p in (p0, p1):
            cb.rect(p[0] - 5, p[1] - 5, p[0] + 5, p[1] + 5, (180, 180, 200, 255), 2)

    cable((1010, FY - 14), (1040, FY - 40), 6, (250, 200, 90, 255))
    cable((1136, FY - 20), (1190, FY - 20), 26, (110, 220, 200, 255))
    cable((1394, FY - 40), (1470, FY - 40), 30, (240, 110, 170, 255))
    cable((1000, FY - 36), (1200, FY - 100), 34, (150, 130, 240, 255))
    img = paste(img, cb)

    # the bench: a glossy top, with the reflection and a warm edge
    fl = arr(img)
    fl[FY:] = vgrad((40, 28, 70), (18, 14, 36), FY, H)[FY:]
    img = im(fl)
    img = reflect_floor(img, FY, 0.5, 120)
    edge = Layer()
    edge.rect(0, FY - 2, W, FY + 4, (150, 120, 210, 255))
    img = paste(img, edge)
    img = im(arr(img) + (np.exp(-(((X - CX) / 420.0) ** 2) - (((Y - (FY + 26)) / 34.0) ** 2)))[..., None] * np.array([60, 90, 140]))
    return img


img = museum() if KIND == "museum" else emulators()
img = scr(img, img.filter(ImageFilter.GaussianBlur(14)).point(lambda v: int(v * 0.22)))
img = quiet_left(img, 0.42)
img.save(sys.argv[1], quality=88)
