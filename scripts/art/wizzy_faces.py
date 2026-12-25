"""Original round portraits of Mr Wizzy (old wizard, round glasses, rainbow
band on a dark teal hat), one face per state: welcome, thinking, sorry.

Drawn procedurally, so the pictures are original and small. Run:
    python3 -I scripts/art/wizzy_faces.py OUT_DIR
Writes wizzy_welcome.png, wizzy_thinking.png and wizzy_sorry.png (192x192,
RGBA). They are meant to be read at 30 to 96 pixels, so shapes are bold and the
faces differ in the eyebrows, eyes and mouth, never in fine detail.
"""
import math
import sys
from PIL import Image, ImageDraw, ImageFilter

S = 8                      # supersampling: draw 8x, then scale down smoothly
N = 192 * S
NAVY = (18, 22, 46, 255)
GOLD = (214, 168, 70, 255)
HAT = (26, 70, 82, 255)
HAT_DARK = (16, 46, 58, 255)
BAND = [(226, 68, 82), (242, 160, 58), (246, 220, 84), (84, 190, 110), (70, 140, 230), (140, 90, 220)]
HAIR = (238, 240, 246, 255)
HAIR_SH = (190, 198, 214, 255)
SKIN = (236, 178, 142, 255)
SKIN_SH = (212, 150, 118, 255)
BROW = (120, 128, 150, 255)
INK = (28, 24, 36, 255)
CYAN = (96, 226, 255, 255)
VIOLET = (170, 120, 255, 255)


def p(x, y):
    return (x * S, y * S)


def ellipse(d, cx, cy, rx, ry, fill, outline=None, width=0):
    d.ellipse([ (cx - rx) * S, (cy - ry) * S, (cx + rx) * S, (cy + ry) * S ],
              fill=fill, outline=outline, width=width * S)


def star(d, cx, cy, r, fill):
    pts = []
    for i in range(8):
        a = math.pi / 4 * i - math.pi / 2
        rr = r if i % 2 == 0 else r * 0.32
        pts.append((cx * S + math.cos(a) * rr * S, cy * S + math.sin(a) * rr * S))
    d.polygon(pts, fill=fill)


def base(d):
    ellipse(d, 96, 96, 92, 92, NAVY)
    # soft violet glow behind the head
    ellipse(d, 96, 104, 70, 70, (40, 34, 92, 255))
    # hair behind the face
    ellipse(d, 54, 112, 26, 34, HAIR_SH)
    ellipse(d, 138, 112, 26, 34, HAIR_SH)
    ellipse(d, 50, 106, 24, 30, HAIR)
    ellipse(d, 142, 106, 24, 30, HAIR)
    # beard (long, white, drawn before the face so the face sits above it)
    d.polygon([p(58, 112), p(134, 112), p(124, 168), p(96, 186), p(68, 168)], fill=HAIR_SH)
    d.polygon([p(62, 112), p(130, 112), p(121, 164), p(96, 180), p(71, 164)], fill=HAIR)
    # face
    ellipse(d, 96, 100, 40, 44, SKIN)
    ellipse(d, 96, 108, 38, 36, SKIN)
    # cheeks
    ellipse(d, 68, 112, 7, 5, (240, 150, 140, 255))
    ellipse(d, 124, 112, 7, 5, (240, 150, 140, 255))
    # moustache
    d.polygon([p(70, 122), p(96, 116), p(122, 122), p(112, 132), p(96, 126), p(80, 132)], fill=HAIR)
    # nose
    ellipse(d, 96, 110, 8, 7, SKIN_SH)
    ellipse(d, 94, 108, 5, 4, SKIN)
    # hat: a cone with a bent tip, a rainbow band and a wide brim
    d.polygon([p(58, 58), p(70, 30), p(90, 10), p(112, 4), p(128, 12), p(118, 18), p(108, 22), p(118, 34), p(134, 58)], fill=HAT)
    d.polygon([p(96, 14), p(112, 4), p(128, 12), p(118, 18), p(108, 22)], fill=HAT_DARK)
    for i, c in enumerate(BAND):
        y0 = 30 + i * 3.4
        y1 = y0 + 3.4
        left = lambda y: 58 + (58 - y) * (12 / 28)
        right = lambda y: 134 - (58 - y) * (16 / 24)
        d.polygon([p(left(y0), y0), p(right(y0), y0), p(right(y1), y1), p(left(y1), y1)], fill=c + (255,))
    ellipse(d, 96, 59, 68, 11, HAT_DARK)
    ellipse(d, 96, 57, 68, 11, HAT)
    star(d, 124, 13, 7, GOLD)


def glasses(d, dy=0):
    for cx in (78, 114):
        ellipse(d, cx, 92 + dy, 16, 15, (250, 252, 255, 235), INK, 3)
    d.line([p(94, 92 + dy), p(98, 92 + dy)], fill=INK, width=3 * S)
    d.line([p(62, 90 + dy), p(54, 86 + dy)], fill=INK, width=3 * S)
    d.line([p(130, 90 + dy), p(138, 86 + dy)], fill=INK, width=3 * S)


def eyes(d, look=(0, 0), squint=False, soft=False):
    for cx in (78, 114):
        ex, ey = cx + look[0], 92 + look[1]
        if squint:
            d.arc([ (ex - 9) * S, (ey - 6) * S, (ex + 9) * S, (ey + 8) * S ], 200, 340, fill=INK, width=3 * S)
        elif soft:
            ellipse(d, ex, ey + 1, 6, 5, INK)
            ellipse(d, ex - 2, ey - 1, 2, 2, (255, 255, 255, 255))
            pass
        else:
            ellipse(d, ex, ey, 6, 7, INK)
            ellipse(d, ex - 2, ey - 2, 2.2, 2.2, (255, 255, 255, 255))


def brows(d, kind):
    if kind == "up":          # raised, friendly
        d.arc([62 * S, 66 * S, 94 * S, 86 * S], 200, 340, fill=BROW, width=5 * S)
        d.arc([98 * S, 66 * S, 130 * S, 86 * S], 200, 340, fill=BROW, width=5 * S)
    elif kind == "one":       # one raised: thinking
        d.arc([62 * S, 68 * S, 94 * S, 88 * S], 200, 340, fill=BROW, width=5 * S)
        d.line([p(100, 76), p(128, 72)], fill=BROW, width=5 * S)
    elif kind == "kind":      # inner ends up: sympathetic
        d.line([p(60, 83), p(93, 68)], fill=BROW, width=5 * S)
        d.line([p(99, 68), p(132, 83)], fill=BROW, width=5 * S)


def mouth(d, kind):
    if kind == "smile":
        d.chord([82 * S, 124 * S, 110 * S, 146 * S], 0, 180, fill=(120, 40, 56, 255))
        d.chord([86 * S, 124 * S, 106 * S, 133 * S], 0, 180, fill=(250, 250, 252, 255))
    elif kind == "flat":
        d.line([p(88, 136), p(104, 135)], fill=(120, 40, 56, 255), width=3 * S)
    elif kind == "crooked":   # small, flat, a little off: "that did not work"
        d.line([p(88, 136), p(98, 135), p(106, 132)], fill=(120, 40, 56, 255), width=3 * S, joint="curve")
    elif kind == "gentle":
        d.arc([82 * S, 124 * S, 110 * S, 142 * S], 20, 160, fill=(120, 40, 56, 255), width=3 * S)


def finish(img, tilt=0):
    """Ring and round mask are drawn at full size, then everything is scaled
    down once, so no edge is stepped."""
    if tilt:
        img = img.rotate(tilt, resample=Image.BICUBIC, center=(N / 2, N / 2))
    mask = Image.new("L", (N, N), 0)
    ImageDraw.Draw(mask).ellipse([2 * S, 2 * S, 190 * S, 190 * S], fill=255)
    out = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    out.paste(img, (0, 0), mask)
    ImageDraw.Draw(out).ellipse([2 * S, 2 * S, 190 * S, 190 * S], outline=GOLD, width=3 * S)
    return out.resize((192, 192), Image.LANCZOS)


def face(kind):
    img = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    d = ImageDraw.Draw(img, "RGBA")
    base(d)
    if kind == "welcome":
        glasses(d)
        eyes(d, look=(0, 0))
        brows(d, "up")
        mouth(d, "smile")
        star(d, 38, 44, 8, CYAN)
        star(d, 160, 150, 6, VIOLET)
        star(d, 150, 60, 5, CYAN)
    elif kind == "thinking":
        glasses(d)
        eyes(d, look=(4, -4))
        brows(d, "one")
        mouth(d, "flat")
        for i, (x, y, r) in enumerate([(150, 122, 4), (160, 106, 6), (172, 84, 9)]):
            ellipse(d, x, y, r, r, CYAN if i == 2 else VIOLET)
    else:
        glasses(d)
        eyes(d, soft=True)
        brows(d, "kind")
        mouth(d, "crooked")
        star(d, 160, 46, 6, CYAN)
        star(d, 34, 150, 5, VIOLET)
        return finish(img, tilt=7)
    return finish(img)


if __name__ == "__main__":
    out = sys.argv[1]
    for kind in ("welcome", "thinking", "sorry"):
        face("sorry" if kind == "sorry" else kind).save(f"{out}/wizzy_{kind}.png", optimize=True)
