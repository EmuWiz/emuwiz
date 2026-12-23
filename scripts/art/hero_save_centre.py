#!/usr/bin/env python3
"""Save Centre banner: original procedural scene (no characters, no logos).
A moonlit garden; a floating, softly glowing memory card hovers above a stone
plinth; sakura branches and drifting petals frame the right. The left 45% is kept
dark and calm so the page title stays readable at 720p and 1080p.

    python3 -I scripts/art/hero_save_centre.py OUT.jpg          # Save Centre, 1760x560
    python3 -I scripts/art/hero_save_centre.py OUT.png cards    # Memory Cards, 1280x240
"""
import math
import random
import sys

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter

W, H, S = 1760, 560, 2
random.seed(7)
scr = ImageChops.screen


def noise(w, h, octs, sx, sy, seed):
    r = np.random.default_rng(seed)
    out = np.zeros((h, w))
    amp = tot = 1.0
    out[:] = 0
    tot = 0
    amp = 1
    for o in range(octs):
        g = r.random((max(2, sy * 2 ** o), max(2, sx * 2 ** o)))
        out += amp * np.asarray(Image.fromarray((g * 255).astype("uint8")).resize((w, h), Image.BICUBIC)) / 255
        tot += amp
        amp *= 0.5
    return out / tot


def arr(i):
    return np.asarray(i).astype(float).copy()


def im(a):
    return Image.fromarray(np.clip(a, 0, 255).astype("uint8"))


Y = np.arange(H)[:, None]
X = np.arange(W)[None, :]
MODE = sys.argv[2] if len(sys.argv) > 2 else "save"
CX, CY = (1300, 232) if MODE == "handheld" else (1240, 250)  # the subject
# sky: deep indigo to violet haze at the horizon
sky = np.zeros((H, W, 3))
stops = [0, 0.45, 0.8, 1.0]
cols = [(8, 8, 34), (22, 16, 62), (62, 36, 98), (30, 22, 60)]
for c in range(3):
    sky[..., c] = np.interp(np.arange(H) / H, stops, [k[c] for k in cols])[:, None]
d = np.sqrt(((X - CX) / 1.3) ** 2 + (Y - CY) ** 2)
sky += np.exp(-(d / 330) ** 2)[..., None] * np.array([96, 60, 150])
sky += np.exp(-(d / 120) ** 2)[..., None] * np.array([120, 100, 200])
n = noise(W, H, 6, 5, 4, 3)
sky += (np.clip((n - 0.5) * 4, 0, 1) * np.clip(1 - Y / H, 0, 1))[..., None] * np.array([52, 36, 100])
img = im(sky)
st = Image.new("RGB", (W, H))
g = ImageDraw.Draw(st)
for _ in range(300):
    x, y = random.random() * W, random.random() ** 1.6 * H * 0.6
    b = random.randint(90, 240)
    r = random.choice([0.6, 0.8, 1, 1.5])
    g.ellipse((x - r, y - r, x + r, y + r), fill=(b, b, 255))
img = scr(img, scr(st, st.filter(ImageFilter.GaussianBlur(3))))
# the moon, high on the left-centre, behind the title's quiet area
mx, my = 930, 140
moon = Image.new("RGB", (W, H))
g = ImageDraw.Draw(moon)
g.ellipse((mx - 34, my - 34, mx + 34, my + 34), fill=(214, 212, 246))
img = scr(img, moon.filter(ImageFilter.GaussianBlur(40)).point(lambda v: int(v * 0.8)))
img = scr(img, moon.filter(ImageFilter.GaussianBlur(10)).point(lambda v: int(v * 0.6)))
img.paste(moon, (0, 0), moon.convert("L").point(lambda v: 255 if v > 120 else 0).filter(ImageFilter.GaussianBlur(4)).point(lambda v: int(v * 0.8)))


def hills(base, amp, col, seed, rough):
    global img
    h = noise(W, 4, 6, rough, 1, seed)[0]
    top = base + (h - 0.5) * amp
    m = np.clip(Y - top[None, :], 0, 1)[..., None]
    a = arr(img)
    img = im(a * (1 - m) + m * np.array(col, float))


hills(400, 130, (46, 34, 88), 11, 5)
hills(445, 90, (30, 24, 66), 12, 7)
random.seed(31)
tl = Image.new("RGBA", (W * S, H * S))
g = ImageDraw.Draw(tl)
for tx in range(-40, 1000, 46):
    hh = random.uniform(40, 96) * (1.0 if tx < 600 else 0.8)
    for _ in range(10):
        rr = hh * random.uniform(0.16, 0.3)
        px, py = tx + random.gauss(0, hh * 0.24), 440 - hh * random.uniform(0.3, 1.0)
        g.ellipse([(px - rr) * S, (py - rr * 0.8) * S, (px + rr) * S, (py + rr * 0.8) * S], fill=(24, 18, 58, 255))
    g.line([tx * S, 462 * S, tx * S, (440 - hh * 0.4) * S], fill=(24, 18, 58, 255), width=3 * S)
tl = tl.resize((W, H), Image.LANCZOS)
img.paste(tl, (0, 0), tl)
random.seed(7)
# a still pond: dark water with the sky and the card's light reflected in it
WY = 452
ripple = noise(W, H, 6, 90, 40, 12)[..., None]
depth = np.clip((Y - WY) / (H - WY), 0, 1)[..., None]
wm = np.clip(Y - WY, 0, 1)[..., None]
refl = np.exp(-(((X - CX) / (70 + 220 * depth[..., 0])) ** 2))[..., None] * (1 - 0.5 * depth)
water = np.array([20, 22, 62.0]) * (0.6 + ripple * 0.9) + refl * np.array([150, 96, 230]) * (0.5 + ripple)
water += np.exp(-(((X - 560) / 90.0) ** 2))[..., None] * depth * np.array([60, 60, 90])
a = arr(img)
img = im(a * (1 - wm) + wm * water)
# stone plinth, lit from the card
pm = Image.new("L", (W * S, H * S))
g = ImageDraw.Draw(pm)
for w, y0, y1 in (() if MODE == "handheld" else ((340, 478, 530), (250, 446, 478), (160, 418, 446))):
    g.rounded_rectangle([v * S for v in (CX - w / 2, y0, CX + w / 2, y1)], 8, fill=255)
pm = pm.resize((W, H), Image.LANCZOS)
m = arr(pm) / 255
tex = noise(W, H, 7, 30, 11, 8)
dd = np.sqrt((X - CX) ** 2 + (Y - CY) ** 2)
lit = np.exp(-(dd / 330) ** 2)
c = np.array([40, 38, 84.0]) * (0.55 + tex[..., None]) + (lit * 0.55)[..., None] * np.array([190, 150, 240])
rows = (np.sin(Y / 4.0) > 0.92)[..., None]
c = c * np.where(rows, 0.62, 1.0)
a = arr(img)
img = im(a * (1 - m[..., None]) + c * m[..., None])
# light rays from the card
ry = Image.new("RGB", (W, H))
g = ImageDraw.Draw(ry)
for i in range(10):
    t = i / 10 * 2 * math.pi + random.uniform(-0.2, 0.2)
    w = random.uniform(0.04, 0.09)
    L = random.uniform(160, 300)
    g.polygon([(CX, CY), (CX + math.cos(t - w) * L, CY + math.sin(t - w) * L), (CX + math.cos(t + w) * L, CY + math.sin(t + w) * L)], fill=(200, 150, 255))
fade = np.exp(-((np.sqrt((X - CX) ** 2 + (Y - CY) ** 2)) / 150) ** 2)[..., None]
img = scr(img, im(arr(ry.filter(ImageFilter.GaussianBlur(14))) * fade * 0.9))
# the floating card(s): tilted, original shape (cut corner, label, gold contacts)
LOOKS = {  # body, top band, glow
    "violet": ((112, 86, 214), (150, 124, 240), (190, 140, 255)),
    "grey": ((120, 128, 150), (170, 178, 200), (170, 190, 255)),
    "teal": ((40, 150, 190), (90, 200, 230), (90, 220, 255)),
    "lilac": ((140, 112, 220), (186, 160, 250), (210, 160, 255)),
}


def float_card(cx, cy, cw, ch, tilt, look):
    body_c, top_c, glow_c = LOOKS[look]
    layer = Image.new("RGBA", (W * S, H * S))
    g = ImageDraw.Draw(layer)
    l, t, r, b = cx - cw / 2, cy - ch / 2, cx + cw / 2, cy + ch / 2
    cut = cw * 0.31
    body = [(l + cut, t), (r, t), (r, b), (l, b), (l, t + cut)]
    k = cw / 150.0
    g.polygon([((x + 12 * k) * S, (y + 16 * k) * S) for x, y in body], fill=tuple(int(v * 0.45) for v in body_c) + (255,))
    g.polygon([(x * S, y * S) for x, y in body], fill=body_c + (255,))
    g.polygon([(x * S, y * S) for x, y in [(l + cut, t), (r, t), (r, t + 70 * k), (l, t + 70 * k), (l, t + cut)]], fill=top_c + (255,))
    g.rounded_rectangle([v * S for v in (l + 20 * k, t + 56 * k, r - 20 * k, t + 120 * k)], 10 * k * S, fill=(244, 240, 255, 255))
    for i in range(2):
        g.rounded_rectangle([v * S for v in (l + 32 * k, t + (70 + i * 22) * k, r - (40 + i * 24) * k, t + (78 + i * 22) * k)], 4 * k * S, fill=tuple(int(v * 0.8) for v in body_c) + (255,))
    for i in range(3):
        x0 = l + (28 + i * 34) * k
        g.rounded_rectangle([v * S for v in (x0, b - 44 * k, x0 + 22 * k, b - 14 * k)], 3 * k * S, fill=(230, 186, 74, 255))
    lite = tuple(min(255, int(v * 1.35) + 20) for v in body_c)
    dark = tuple(int(v * 0.62) for v in body_c)
    m = 9 * k
    # bevels: light on the top and left edges, shadow on the right and bottom
    g.polygon([(x * S, y * S) for x, y in [(l + cut, t), (r, t), (r - m, t + m), (l + cut + m * 0.6, t + m), (l + m, t + cut + m * 0.6), (l, t + cut)]], fill=lite + (255,))
    g.polygon([(x * S, y * S) for x, y in [(l, t + cut), (l + m, t + cut + m * 0.6), (l + m, b - m), (l, b)]], fill=tuple(min(255, int(v * 1.2)) for v in body_c) + (255,))
    g.polygon([(x * S, y * S) for x, y in [(r, t), (r, b), (l, b), (l + m, b - m), (r - m, b - m), (r - m, t + m)]], fill=dark + (255,))
    # a diagonal facet across the face and a bright glint on the cut corner (blended)
    ov = Image.new("RGBA", layer.size, (0, 0, 0, 0))
    o = ImageDraw.Draw(ov)
    o.polygon([(x * S, y * S) for x, y in [(l + cut + m, t + m), (r - m, t + m), (r - m, t + ch * 0.46), (l + m, t + ch * 0.74), (l + m, t + cut + m)]], fill=(255, 255, 255, 30))
    o.polygon([(x * S, y * S) for x, y in [(l + cut * 0.95, t + 2), (l + cut * 1.5, t + 2), (l + 3, t + cut * 0.95)]], fill=(255, 255, 255, 120))
    layer.alpha_composite(ov)
    g = ImageDraw.Draw(layer)
    g.line([(x * S, y * S) for x, y in body + [body[0]]], fill=(238, 224, 255, 255), width=int(2 * k * S))
    layer = layer.rotate(tilt, resample=Image.BICUBIC, center=(cx * S, cy * S)).resize((W, H), Image.LANCZOS)
    return layer, glow_c


def float_handheld(cx, cy, hw, hh, tilt):
    """An original purple landscape handheld: rounded body, a lit screen with a little
    night landscape in the middle, a d-pad on the left and two buttons on the right.
    No brand, no real model."""
    k = hh / 230.0
    layer = Image.new("RGBA", (W * S, H * S))
    g = ImageDraw.Draw(layer)
    l, t, r, b = cx - hw / 2, cy - hh / 2, cx + hw / 2, cy + hh / 2
    rr = 46 * k
    g.rounded_rectangle([(l + 14 * k) * S, (t + 16 * k) * S, (r + 14 * k) * S, (b + 16 * k) * S], rr * S, fill=(36, 24, 84, 255))
    g.rounded_rectangle([l * S, t * S, r * S, b * S], rr * S, fill=(104, 78, 206, 255))
    g.rounded_rectangle([(l + 6 * k) * S, (t + 6 * k) * S, (r - 6 * k) * S, (b - 6 * k) * S], (rr - 6 * k) * S, fill=(128, 100, 228, 255))
    g.rounded_rectangle([l * S, t * S, r * S, b * S], rr * S, outline=(226, 210, 255, 255), width=int(3 * k * S))
    sw_, sh_ = hw * 0.56, hh * 0.78
    sl, st = cx - sw_ / 2, cy - sh_ / 2
    sr, sb = sl + sw_, st + sh_
    g.rounded_rectangle([sl * S, st * S, sr * S, sb * S], 14 * k * S, fill=(28, 20, 70, 255))
    il, it, ir, ib = sl + 10 * k, st + 10 * k, sr - 10 * k, sb - 10 * k
    sw, sh = int((ir - il) * S), int((ib - it) * S)
    scr_img = Image.new("RGB", (sw, sh))
    sd = ImageDraw.Draw(scr_img)
    for y in range(sh):
        f = y / sh
        sd.line([0, y, sw, y], fill=(int(40 + 200 * f ** 2), int(30 + 80 * f), int(120 + 110 * (1 - f))))
    sd.ellipse([sw * 0.66, sh * 0.14, sw * 0.66 + sh * 0.2, sh * 0.14 + sh * 0.2], fill=(255, 240, 255))
    for base, col, amp in ((0.60, (70, 46, 140), 0.14), (0.78, (30, 22, 90), 0.11)):
        pts = [(0, sh)] + [(x, sh * base - amp * sh * math.sin(x / sw * 6 + base * 9)) for x in range(0, sw + 8, 8)] + [(sw, sh)]
        sd.polygon(pts, fill=col)
    mask = Image.new("L", (sw, sh), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, sw, sh], 8 * k * S, fill=255)
    layer.paste(scr_img, (int(il * S), int(it * S)), mask)
    gl = Image.new("RGBA", layer.size, (0, 0, 0, 0))
    ImageDraw.Draw(gl).polygon([(il * S, it * S), (ir * S, it * S), (il * S, (it + (ib - it) * 0.6) * S)], fill=(255, 255, 255, 34))
    layer.alpha_composite(gl)
    g = ImageDraw.Draw(layer)
    dx, dy = l + (sl - l) / 2, cy
    for (a0, a1, a2, a3) in ((-8, -26, 8, 26), (-26, -8, 26, 8)):
        g.rounded_rectangle([(dx + a0 * k) * S, (dy + a1 * k) * S, (dx + a2 * k) * S, (dy + a3 * k) * S], 4 * k * S, fill=(36, 26, 92, 255))
    bx0 = sr + (r - sr) / 2
    for bx, by, col in ((bx0 + 20 * k, dy - 22 * k, (255, 110, 190, 255)), (bx0 - 20 * k, dy + 22 * k, (90, 220, 255, 255))):
        g.ellipse([(bx - 16 * k) * S, (by - 16 * k) * S, (bx + 16 * k) * S, (by + 16 * k) * S], fill=col, outline=(40, 24, 96, 255), width=int(2 * k * S))
    for i in range(3):
        g.line([(cx - 30 + i * 14) * S, (b - 22 * k) * S, (cx - 18 + i * 14) * S, (b - 12 * k) * S], fill=(60, 44, 130, 255), width=int(3 * k * S))
    layer = layer.rotate(tilt, resample=Image.BICUBIC, center=(cx * S, cy * S)).resize((W, H), Image.LANCZOS)
    return layer, (150, 130, 255)


if MODE == "handheld":
    placed = [float_handheld(CX, CY, 430, 238, -6)]
elif MODE == "cards":
    placed = [float_card(1010, 300, 104, 136, 8, "grey"), float_card(1240, 235, 128, 168, -6, "violet"), float_card(1470, 305, 104, 136, 10, "teal")]
else:
    placed = [float_card(CX, CY, 150, 196, -9, "violet")]
for layer, gc in placed:
    glow = Image.new("RGB", (W, H))
    glow.paste(gc, (0, 0), layer.split()[3])
    for blur, k in ((64, 1.1), (26, 0.8), (8, 0.5)):
        img = scr(img, glow.filter(ImageFilter.GaussianBlur(blur)).point(lambda q, k=k: min(255, int(q * k))))
cy = Image.new("RGB", (W, H))
ImageDraw.Draw(cy).ellipse((CX - 360, CY + 20, CX - 120, CY + 220), fill=(60, 200, 255))
img = scr(img, cy.filter(ImageFilter.GaussianBlur(90)).point(lambda v: int(v * 0.95)))
pk = Image.new("RGB", (W, H))
ImageDraw.Draw(pk).ellipse((CX + 160, CY - 120, CX + 420, CY + 60), fill=(255, 90, 170))
img = scr(img, pk.filter(ImageFilter.GaussianBlur(100)).point(lambda v: int(v * 0.7)))
for layer, gc in placed:
    img.paste(layer, (0, 0), layer)
    gl = Image.new("RGB", (W, H))
    gl.paste(gc, (0, 0), layer.split()[3])
    img = scr(img, gl.filter(ImageFilter.GaussianBlur(12)).point(lambda q: int(q * 0.2)))
# sakura: a visible branch, blurred flowers behind, five-petal flowers in groups,
# a few large ones in front
def flower(g, x, y, r, col, centre=(255, 226, 120), alpha=255):
    a0 = random.random() * 6.3
    for i in range(5):
        a = a0 + i * 2 * math.pi / 5
        px, py = x + math.cos(a) * r * 0.62, y + math.sin(a) * r * 0.62
        pr = r * 0.62
        g.ellipse([(px - pr) * S, (py - pr * 0.8) * S, (px + pr) * S, (py + pr * 0.8) * S], fill=col + (alpha,))
    g.ellipse([(x - r * 0.28) * S, (y - r * 0.28) * S, (x + r * 0.28) * S, (y + r * 0.28) * S], fill=centre + (alpha,))
    for i in range(5):
        a = a0 + 0.3 + i * 2 * math.pi / 5
        g.line([x * S, y * S, (x + math.cos(a) * r * 0.5) * S, (y + math.sin(a) * r * 0.5) * S], fill=(210, 90, 140, alpha), width=max(1, int(r * 0.08 * S)))


PINKS = [(255, 200, 226), (248, 166, 208), (255, 224, 240), (232, 140, 194)]
random.seed(5)
# the branch (bark with a lit upper edge)
limbs = [([(W + 30, 30), (1620, 66), (1500, 52), (1390, 90)], 14), ([(1620, 66), (1570, 128), (1500, 168)], 9), ([(1500, 52), (1450, 8), (1400, -10)], 8), ([(W + 30, 200), (1700, 182), (1640, 222), (1590, 250)], 10)]
bark = Image.new("RGBA", (W * S, H * S))
g = ImageDraw.Draw(bark)
for pts, wd in limbs:
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
        g.line([x0 * S, y0 * S, x1 * S, y1 * S], fill=(46, 28, 60, 255), width=int(wd * S))
        g.line([x0 * S, (y0 - wd * 0.28) * S, x1 * S, (y1 - wd * 0.28) * S], fill=(120, 80, 150, 255), width=max(1, int(wd * 0.22 * S)))
bark = bark.resize((W, H), Image.LANCZOS)
back = Image.new("RGBA", (W * S, H * S))
g = ImageDraw.Draw(back)
for _ in range(34):
    flower(g, random.uniform(1400, W), random.uniform(0, 300), random.uniform(20, 34), random.choice(PINKS), alpha=170)
back = back.resize((W, H), Image.LANCZOS).filter(ImageFilter.GaussianBlur(6))
img.paste(back, (0, 0), back)
img.paste(bark, (0, 0), bark)
mid = Image.new("RGBA", (W * S, H * S))
g = ImageDraw.Draw(mid)
clusters = [(1390, 90), (1500, 168), (1405, -4), (1590, 250), (1620, 66), (1500, 52), (1700, 130), (1560, 128), (1660, 200)]
for sx, sy in clusters:
    for _ in range(11):
        flower(g, sx + random.gauss(0, 30), sy + random.gauss(0, 24), random.uniform(10, 17), random.choice(PINKS))
mid = mid.resize((W, H), Image.LANCZOS)
img.paste(mid, (0, 0), mid)
front = Image.new("RGBA", (W * S, H * S))
g = ImageDraw.Draw(front)
for sx, sy, rr in ((1440, 120, 30), (1560, 190, 34), (1650, 84, 28), (1520, 20, 26), (1700, 240, 30)):
    flower(g, sx, sy, rr, random.choice(PINKS))
front = front.resize((W, H), Image.LANCZOS)
img.paste(front, (0, 0), front)
# drifting petals and fireflies
pl = Image.new("RGBA", (W * S, H * S))
g = ImageDraw.Draw(pl)
for _ in range(90):
    x, y = random.uniform(700, W), random.uniform(40, 520)
    rr = random.uniform(3, 7)
    a0 = random.random() * 3.14
    pts = [(x + math.cos(a0) * rr * 1.6, y + math.sin(a0) * rr * 0.8), (x, y + rr * 0.6), (x - math.cos(a0) * rr * 1.6, y - math.sin(a0) * rr * 0.8), (x, y - rr * 0.6)]
    g.polygon([(p * S, q * S) for p, q in pts], fill=random.choice([(255, 206, 230, 230), (246, 170, 212, 220)]))
pl = pl.resize((W, H), Image.LANCZOS)
img.paste(pl, (0, 0), pl)
ff = Image.new("RGB", (W, H))
g = ImageDraw.Draw(ff)
for _ in range(110):
    x, y = random.uniform(760, W), H * random.uniform(0.2, 1)
    r = random.choice([1, 1.4, 2.4])
    g.ellipse((x - r, y - r, x + r, y + r), fill=random.choice([(255, 226, 150), (200, 170, 255), (160, 230, 255)]))
img = scr(scr(img, ff), ff.filter(ImageFilter.GaussianBlur(7)).point(lambda v: min(255, v * 3)))
# keep the left side calm and dark for the page title
shade = np.clip((0.46 - X / W) / 0.46, 0, 1) ** 1.3 * 0.55
img = im(arr(img) * (1 - shade[..., None]) + shade[..., None] * np.array([6, 6, 24.0]))
if MODE == "cards":
    img = img.crop((0, 100, W, 430)).resize((1280, 240), Image.LANCZOS)
    img.save(sys.argv[1], optimize=True)
else:
    img.save(sys.argv[1], quality=88, optimize=True)
print(img.size)
