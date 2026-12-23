#!/usr/bin/env python3
"""Draws EmuWiz's own memory card pictures (original artwork, no maker logos,
no product photos). Output: crates/archivefs-gui/assets/cards/card_<kind>.png
(128x128) and card_<kind>@2x.png (256x256), transparent. Plain shapes only:
rerun this script to regenerate every file identically.

    python3 -I scripts/art/make_card_art.py
"""
import os
import sys

from PIL import Image, ImageChops, ImageDraw, ImageFilter

BIG = 1024  # drawn large, then reduced for clean edges
OUT = os.path.join(os.path.dirname(__file__), "..", "..", "crates", "archivefs-gui", "assets", "cards")


def mix(a, b, t):
    return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))


def gradient(box, top, bottom):
    w, h = box
    g = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(g)
    for y in range(h):
        d.line([(0, y), (w, y)], fill=mix(top, bottom, y / max(1, h - 1)))
    return g


def shape_mask(points=None, rrect=None, radius=0):
    m = Image.new("L", (BIG, BIG), 0)
    d = ImageDraw.Draw(m)
    if points:
        d.polygon(points, fill=255)
    else:
        d.rounded_rectangle(rrect, radius=radius, fill=255)
    return m


def body(img, mask, top, bottom, edge, glow):
    """A lit body: soft shadow, vertical gradient, light rim, inner highlight."""
    shadow = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    sh = ImageChops.offset(mask, 0, 26).filter(ImageFilter.GaussianBlur(28))
    shadow.paste((0, 0, 0, 150), mask=sh)
    img.alpha_composite(shadow)
    halo = Image.new("RGBA", (BIG, BIG), glow + (0,))
    halo.putalpha(mask.filter(ImageFilter.GaussianBlur(34)).point(lambda v: v * 0.45))
    img.alpha_composite(halo)
    fill = gradient((BIG, BIG), top, bottom).convert("RGBA")
    fill.putalpha(mask)
    img.alpha_composite(fill)
    rim = ImageChops.subtract(mask, mask.filter(ImageFilter.MinFilter(15)))
    r = Image.new("RGBA", (BIG, BIG), edge + (255,))
    r.putalpha(rim)
    img.alpha_composite(r)
    sheen = Image.new("RGBA", (BIG, BIG), (255, 255, 255, 0))
    top_half = Image.new("L", (BIG, BIG), 0)
    fade = ImageDraw.Draw(top_half)
    for y in range(BIG * 6 // 10):
        fade.line([(0, y), (BIG, y)], fill=int(58 * (1 - y / (BIG * 0.6)) ** 1.5))
    sheen.putalpha(ImageChops.multiply(mask, top_half))
    img.alpha_composite(sheen)


def rr(img, box, radius, fill, outline=None, width=0):
    ImageDraw.Draw(img).rounded_rectangle(box, radius=radius, fill=fill, outline=outline, width=width)


def contacts(img, x0, x1, y0, y1, n, colour=(226, 182, 70)):
    step = (x1 - x0) / n
    for i in range(n):
        a = x0 + i * step + step * 0.14
        b = x0 + (i + 1) * step - step * 0.14
        rr(img, (a, y0, b, y1), 8, colour)
        rr(img, (a, y0, b, y0 + (y1 - y0) * 0.35), 8, (255, 232, 150))


def inset(img, box, radius, fill, depth=10):
    """A recessed field: shadow on its top-left rim, light on its bottom-right rim."""
    l, t, r, b = box
    rr(img, (l - depth, t - depth, r + depth, b + depth), radius + depth, (255, 255, 255, 70))
    rr(img, (l - depth, t - depth, r + depth - 6, b + depth - 6), radius + depth, (0, 0, 0, 90))
    rr(img, box, radius, fill)
    sheen = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    ImageDraw.Draw(sheen).rounded_rectangle((l, t, r, t + (b - t) * 0.35), radius, fill=(255, 255, 255, 26))
    img.alpha_composite(sheen)


def cut_card(l, t, r, b, cut):
    return [(l + cut, t), (r, t), (r, b), (l, b), (l, t + cut)]


def label(img, box, colour, lines=0, ink=(255, 255, 255, 120)):
    rr(img, box, 22, colour)
    l, t, r, b = box
    for i in range(lines):
        y = t + 34 + i * 46
        rr(img, (l + 36, y, r - 36 - (i % 2) * 90, y + 16), 8, ink)


def card_ps1(img):
    # light grey, nearly square, all corners rounded; recessed label field high up,
    # a stepped moulded grip at the connector end, no visible contacts
    m = shape_mask(rrect=(210, 150, 814, 850), radius=120)
    body(img, m, (214, 218, 226), (150, 156, 170), (250, 252, 255), (150, 170, 255))
    inset(img, (290, 230, 734, 470), 34, (112, 122, 160))
    rr(img, (330, 270, 560, 290), 10, (232, 236, 250))
    rr(img, (330, 320, 500, 340), 10, (200, 208, 232))
    ImageDraw.Draw(img).ellipse((640, 380, 700, 440), fill=(230, 170, 70))
    for i, w in enumerate((520, 440, 360)):
        y = 600 + i * 62
        rr(img, (512 - w // 2, y, 512 + w // 2, y + 40), 14, (172, 178, 192))
        rr(img, (512 - w // 2, y, 512 + w // 2, y + 14), 8, (236, 240, 248))


def card_ps2(img):
    # the PS1's family in matt black, closer to square (about 45 : 55), corners less
    # round; a recessed label over the full width at the top, and a WIDE stepped
    # connector lip across about two thirds of the bottom, set off below the body
    lip = shape_mask(rrect=(350, 660, 674, 810), radius=24)
    body(img, lip, (62, 64, 80), (22, 24, 32), (96, 106, 146), (80, 110, 255))
    lip2 = shape_mask(rrect=(398, 770, 626, 850), radius=18)
    body(img, lip2, (50, 52, 66), (16, 18, 26), (80, 90, 130), (80, 110, 255))
    m = shape_mask(rrect=(250, 130, 774, 730), radius=62)
    body(img, m, (70, 72, 84), (24, 26, 34), (124, 134, 172), (80, 110, 255))
    inset(img, (300, 180, 724, 430), 24, (30, 34, 58))
    rr(img, (350, 236, 640, 256), 10, (150, 176, 255))
    rr(img, (350, 290, 560, 308), 9, (96, 116, 180))
    rr(img, (330, 600, 694, 624), 9, (46, 48, 62))
    rr(img, (330, 600, 694, 608), 4, (96, 100, 124))


def card_vmu(img):
    m = shape_mask(rrect=(236, 90, 788, 930), radius=120)
    body(img, m, (236, 238, 244), (160, 166, 184), (255, 255, 255), (190, 200, 255))
    rr(img, (320, 170, 704, 450), 36, (40, 46, 40))
    rr(img, (340, 190, 684, 430), 24, (150, 190, 140))
    for i in range(6):
        rr(img, (362 + i * 52, 250 + (i % 3) * 36, 396 + i * 52, 330 + (i % 3) * 36), 6, (60, 90, 60))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle((330, 560, 440, 600), 16, fill=(70, 76, 100))
    d.rounded_rectangle((365, 525, 405, 635), 16, fill=(70, 76, 100))
    d.ellipse((560, 540, 626, 606), fill=(210, 70, 90))
    d.ellipse((640, 600, 706, 666), fill=(70, 110, 210))
    contacts(img, 340, 684, 790, 880, 3)


def card_gamecube(img):
    # small and squat, light grey with rounded shoulders, a big label; purple is an accent
    m = shape_mask(rrect=(160, 230, 864, 800), radius=150)
    body(img, m, (226, 228, 236), (168, 172, 186), (252, 252, 255), (170, 150, 255))
    inset(img, (240, 300, 784, 640), 46, (240, 236, 255))
    rr(img, (300, 350, 640, 372), 11, (122, 96, 206))
    rr(img, (300, 402, 560, 422), 10, (170, 150, 226))
    ImageDraw.Draw(img).ellipse((672, 340, 744, 412), fill=(122, 96, 206))
    rr(img, (240, 690, 784, 740), 22, (122, 96, 206))
    rr(img, (440, 230, 584, 262), 14, (150, 154, 170))


def card_n64(img):
    m = shape_mask(rrect=(210, 150, 814, 800), radius=70)
    body(img, m, (176, 178, 184), (110, 112, 122), (230, 232, 240), (150, 170, 210))
    for i in range(5):
        rr(img, (270, 220 + i * 28, 754, 232 + i * 28), 6, (100, 102, 112))
    label(img, (290, 390, 734, 640), (224, 60, 64), 2, (255, 255, 255, 190))
    rr(img, (330, 800, 694, 900), 18, (70, 72, 82))
    contacts(img, 346, 678, 826, 890, 6)


def card_saturn(img):
    m = shape_mask(rrect=(110, 230, 914, 780), radius=70)
    body(img, m, (92, 98, 122), (46, 50, 70), (170, 180, 220), (110, 140, 255))
    for i in range(8):
        rr(img, (170 + i * 36, 270, 190 + i * 36, 380), 8, (36, 40, 56))
    label(img, (500, 300, 860, 560), (214, 220, 240), 2, (60, 70, 120, 190))
    rr(img, (170, 600, 450, 700), 26, (226, 182, 70))
    contacts(img, 250, 780, 790, 900, 8)


def card_xbox(img):
    # a chunky rounded plug-in unit: big body, a window, a narrower rounded plug
    m = shape_mask(rrect=(190, 130, 834, 640), radius=110)
    body(img, m, (92, 100, 92), (30, 36, 32), (150, 240, 110), (90, 220, 70))
    rr(img, (270, 210, 754, 460), 60, (22, 28, 24))
    rr(img, (310, 250, 480, 420), 40, (112, 210, 80))
    for i in range(3):
        rr(img, (520, 270 + i * 44, 700, 284 + i * 44), 7, (112, 210, 80))
    plug = shape_mask(rrect=(300, 600, 724, 900), radius=60)
    body(img, plug, (70, 76, 70), (24, 28, 26), (150, 240, 110), (90, 220, 70))
    rr(img, (350, 650, 674, 700), 18, (18, 22, 20))
    contacts(img, 370, 654, 730, 860, 7, (140, 230, 110))


def card_handheld(img):
    # a game-cartridge: shouldered top, ribbed grip, label window, edge connector
    pts = [(300, 110), (724, 110), (724, 170), (800, 200), (800, 820), (224, 820), (224, 200), (300, 170)]
    body(img, shape_mask(pts), (92, 196, 226), (30, 108, 160), (196, 242, 255), (60, 200, 255))
    for i in range(5):
        rr(img, (330, 150 + i * 14, 694, 158 + i * 14), 4, (30, 100, 150))
    label(img, (290, 270, 734, 600), (232, 248, 255), 3, (30, 110, 160, 170))
    rr(img, (300, 820, 724, 900), 10, (30, 70, 110))
    contacts(img, 316, 708, 835, 905, 8)


def card_psp(img):
    # a slim stick, twice as tall as wide: white body, blue band across the top,
    # a rounded body with only a small bevel; short dark contacts, not an SD card's
    m = shape_mask(rrect=(330, 120, 694, 900), radius=70)
    body(img, m, (240, 243, 252), (150, 162, 196), (255, 255, 255), (170, 190, 255))
    rr(img, (330, 120, 694, 330), 70, (58, 96, 208))
    rr(img, (330, 250, 694, 330), 0, (58, 96, 208))
    rr(img, (380, 170, 560, 192), 10, (222, 232, 255))
    ImageDraw.Draw(img).ellipse((596, 168, 650, 222), fill=(240, 244, 255))
    rr(img, (386, 392, 638, 600), 22, (214, 222, 240))
    rr(img, (420, 440, 600, 458), 9, (120, 136, 190))
    rr(img, (420, 490, 560, 506), 8, (150, 164, 210))
    contacts(img, 410, 614, 780, 846, 6, (96, 104, 132))


def card_vita(img):
    # smaller than the PSP stick: a near-black card, rounded, one clipped corner
    pts = cut_card(340, 290, 684, 790, 80)
    body(img, shape_mask(pts), (70, 76, 96), (22, 26, 40), (150, 170, 230), (90, 140, 255))
    rr(img, (386, 340, 640, 470), 14, (30, 36, 56))
    rr(img, (410, 372, 560, 388), 7, (150, 190, 255))
    contacts(img, 392, 652, 632, 744, 8, (200, 200, 214))


def card_floppy(img):
    # 3.5-inch save disk: square, clipped corner, metal shutter, label strip
    pts = [(190, 170), (780, 170), (834, 224), (834, 854), (190, 854)]
    body(img, shape_mask(pts), (66, 72, 96), (30, 34, 54), (150, 164, 220), (100, 120, 220))
    rr(img, (330, 170, 690, 380), 10, (190, 196, 210))
    rr(img, (560, 200, 650, 350), 8, (60, 66, 86))
    rr(img, (270, 520, 754, 810), 14, (238, 232, 214))
    rr(img, (310, 570, 640, 590), 8, (190, 70, 80))
    rr(img, (310, 630, 700, 646), 8, (150, 150, 160))
    rr(img, (310, 690, 600, 706), 8, (150, 150, 160))


def card_neutral(img):
    pts = cut_card(250, 120, 774, 904, 150)
    body(img, shape_mask(pts), (140, 110, 220), (70, 48, 140), (210, 190, 255), (150, 110, 255))
    label(img, (322, 250, 702, 520), (232, 224, 255), 2, (70, 48, 140, 170))
    ImageDraw.Draw(img).regular_polygon((512, 400, 60), 4, rotation=45, fill=(255, 210, 96))
    contacts(img, 340, 684, 724, 860, 3)


def card_empty(img):
    pts = cut_card(250, 120, 774, 904, 150)
    body(img, shape_mask(pts), (92, 96, 112), (60, 64, 82), (130, 136, 156), (90, 100, 130))
    rr(img, (322, 250, 702, 520), 22, (70, 74, 94))
    rr(img, (362, 330, 662, 350), 10, (96, 100, 122))
    rr(img, (362, 380, 582, 400), 10, (96, 100, 122))
    contacts(img, 340, 684, 724, 860, 3, (140, 130, 100))


KINDS = {
    "ps1": card_ps1, "ps2": card_ps2, "vmu": card_vmu, "gamecube": card_gamecube,
    "n64pak": card_n64, "saturn": card_saturn, "xbox": card_xbox,
    "handheld": card_handheld, "neutral": card_neutral, "empty": card_empty,
    "psp": card_psp, "vita": card_vita, "floppy": card_floppy,
}


def main():
    out = os.path.abspath(OUT)
    os.makedirs(out, exist_ok=True)
    for kind, draw in KINDS.items():
        img = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
        draw(img)
        for name, size in ((f"card_{kind}@2x.png", 256), (f"card_{kind}.png", 128)):
            img.resize((size, size), Image.LANCZOS).save(
                os.path.join(out, name), optimize=True)
    print("wrote", len(KINDS) * 2, "files to", out)


if __name__ == "__main__":
    sys.exit(main())
