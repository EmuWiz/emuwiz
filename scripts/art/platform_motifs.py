"""Plain, original placeholder motifs for systems that have no picture of
their own: a cartridge, a disc, a cassette, a floppy, a card, a cabinet.
No logos, no real device's distinctive shape. Drawn 8x then scaled to 256.

    python3 -I scripts/art/platform_motifs.py OUT_DIR [id ...]
Writes OUT_DIR/<id>.png (256x256 RGBA, transparent background).
"""
import sys
from PIL import Image, ImageDraw

S = 8
N = 256 * S
BODY = (206, 214, 232, 255)
BODY_DARK = (150, 162, 192, 255)
EDGE = (84, 96, 136, 255)
INK = (40, 46, 78, 255)
WHITE = (246, 248, 252, 255)


def P(x, y):
    return (x * S, y * S)


def rr(d, box, r, fill, outline=None, w=0):
    x0, y0, x1, y1 = box
    d.rounded_rectangle([x0 * S, y0 * S, x1 * S, y1 * S], radius=r * S, fill=fill,
                        outline=outline, width=int(w * S))


def circle(d, cx, cy, r, fill, outline=None, w=0):
    d.ellipse([(cx - r) * S, (cy - r) * S, (cx + r) * S, (cy + r) * S], fill=fill,
              outline=outline, width=int(w * S))


def cartridge(d, accent, scale=1.0):
    """A game cartridge: symmetric shell, grip grooves across the top, a label,
    and a connector plate along the bottom. `scale` < 1 gives the small one."""
    cx, cy = 128, 128

    def X(v):
        return cx + (v - 128) * scale

    def Y(v):
        return cy + (v - 128) * scale

    def B(x0, y0, x1, y1):
        return (X(x0), Y(y0), X(x1), Y(y1))

    rr(d, B(52, 40, 204, 204), 14 * scale, BODY_DARK)
    rr(d, B(57, 45, 199, 199), 11 * scale, BODY)
    for k in range(3):
        y = 56 + k * 9
        rr(d, B(84, y, 172, y + 4), 2 * scale, BODY_DARK)
    rr(d, B(70, 92, 186, 160), 7 * scale, WHITE, EDGE, 2 * scale)
    rr(d, B(80, 102, 176, 118), 3 * scale, accent)
    rr(d, B(80, 128, 176, 134), 3 * scale, BODY_DARK)
    rr(d, B(80, 142, 146, 148), 3 * scale, BODY_DARK)
    # connector plate: a little narrower than the shell, below its lower edge
    rr(d, B(66, 196, 190, 226), 4 * scale, INK)
    n = 12
    for k in range(n):
        xx = 72 + k * (112 / (n - 0.5))
        rr(d, B(xx, 200, xx + 5, 224), 1, (222, 190, 96, 255))


def disc(d, accent, laser=False):
    """A disc: rim, rainbow-free sheen, hub, one accent ring."""
    c = 128
    r = 98
    circle(d, c, c, r + 4, EDGE)
    circle(d, c, c, r, BODY)
    # sheen: two pale wedges
    d.pieslice([(c - r) * S, (c - r) * S, (c + r) * S, (c + r) * S], 200, 238, fill=(236, 242, 252, 255))
    d.pieslice([(c - r) * S, (c - r) * S, (c + r) * S, (c + r) * S], 20, 58, fill=(236, 242, 252, 255))
    circle(d, c, c, 78, None, accent, 5)
    if laser:
        circle(d, c, c, 62, None, BODY_DARK, 3)
        circle(d, c, c, 50, None, BODY_DARK, 3)
    circle(d, c, c, 32, WHITE, EDGE, 3)
    circle(d, c, c, 12, (26, 32, 60, 255))


def cassette(d, accent):
    """A compact cassette: shell, label strip, two reels, tape window."""
    rr(d, (28, 70, 228, 190), 12, BODY_DARK)
    rr(d, (34, 76, 222, 184), 9, BODY)
    rr(d, (50, 84, 206, 128), 6, WHITE, EDGE, 2)
    rr(d, (58, 92, 198, 102), 3, accent)
    rr(d, (58, 110, 150, 116), 2, BODY_DARK)
    # tape window with two reels
    rr(d, (72, 134, 184, 172), 18, (36, 42, 72, 255))
    for cx in (98, 158):
        circle(d, cx, 153, 13, BODY)
        circle(d, cx, 153, 5, (36, 42, 72, 255))
        for a in range(0, 360, 60):
            import math
            x = cx + math.cos(math.radians(a)) * 9
            y = 153 + math.sin(math.radians(a)) * 9
            circle(d, x, y, 1.6, EDGE)
    # screws
    for x, y in ((42, 82), (214, 82), (42, 176), (214, 176)):
        circle(d, x, y, 3, EDGE)
    # bottom trapezoid
    d.polygon([P(70, 184), P(186, 184), P(176, 172), P(80, 172)], fill=BODY_DARK)


def floppy(d, accent):
    """A floppy disk: square shell, metal shutter, label."""
    rr(d, (44, 40, 212, 216), 10, BODY_DARK)
    rr(d, (49, 45, 207, 211), 8, BODY)
    rr(d, (86, 45, 170, 100), 3, (178, 188, 214, 255), EDGE, 2)
    rr(d, (140, 54, 158, 90), 2, INK)
    rr(d, (64, 124, 192, 205), 5, WHITE, EDGE, 2)
    rr(d, (74, 134, 182, 150), 3, accent)
    rr(d, (74, 160, 170, 166), 3, BODY_DARK)
    rr(d, (74, 174, 140, 180), 3, BODY_DARK)
    circle(d, 60, 62, 4, EDGE)


def card(d, accent):
    """A small memory-style card: cut corner and contact strip."""
    d.polygon([P(66, 36), P(152, 36), P(190, 74), P(190, 220), P(66, 220)], fill=BODY_DARK)
    d.polygon([P(71, 41), P(150, 41), P(185, 76), P(185, 215), P(71, 215)], fill=BODY)
    rr(d, (84, 96, 172, 168), 6, WHITE, EDGE, 2)
    rr(d, (94, 106, 162, 122), 3, accent)
    rr(d, (94, 134, 150, 140), 3, BODY_DARK)
    for k in range(6):
        rr(d, (84 + k * 15, 180, 94 + k * 15, 206), 2, (222, 190, 96, 255))


def pda(d, accent):
    """A pocket organiser: a large screen, a writing area, four buttons."""
    rr(d, (62, 24, 194, 232), 20, BODY_DARK)
    rr(d, (67, 29, 189, 227), 16, BODY)
    rr(d, (78, 42, 178, 150), 7, (36, 42, 72, 255))
    rr(d, (84, 48, 172, 112), 4, (86, 130, 190, 255))
    rr(d, (90, 56, 140, 66), 2, accent)
    rr(d, (90, 74, 156, 80), 2, WHITE)
    rr(d, (90, 88, 132, 94), 2, WHITE)
    # writing area, set off below the display
    rr(d, (84, 118, 172, 144), 4, (150, 190, 226, 255), EDGE, 1.5)
    d.line([P(94, 134), P(106, 124), P(116, 136), P(128, 126)], fill=EDGE, width=2 * S, joint="curve")
    # four buttons
    for k in range(4):
        circle(d, 88 + k * 27, 190, 9, BODY_DARK, EDGE, 1.5)
    circle(d, 128, 214, 4, EDGE)


def handheld(d, accent):
    """A small pocket device: screen, a few buttons. No real model."""
    rr(d, (70, 28, 186, 228), 22, BODY_DARK)
    rr(d, (75, 33, 181, 223), 18, BODY)
    rr(d, (86, 48, 170, 124), 7, (36, 42, 72, 255))
    rr(d, (92, 54, 164, 118), 4, (86, 130, 190, 255))
    rr(d, (98, 62, 150, 72), 2, accent)
    rr(d, (98, 80, 140, 86), 2, WHITE)
    rr(d, (98, 94, 128, 100), 2, WHITE)
    for r in range(3):
        for c in range(3):
            circle(d, 100 + c * 28, 150 + r * 22, 6, BODY_DARK, EDGE, 1.5)
    circle(d, 128, 206, 5, EDGE)


RED = (232, 96, 96, 255)
ORANGE = (232, 150, 70, 255)
YELLOW = (236, 200, 80, 255)
GREEN = (96, 196, 130, 255)
TEAL = (84, 200, 196, 255)
BLUE = (110, 170, 240, 255)
VIOLET = (160, 128, 236, 255)
PINK = (236, 128, 184, 255)

# id (the program's artwork stem) -> (motif, accent). The medium follows what
# the registry's own file types and notes say each system really used.
SYSTEMS = {
    "acornatom": ("cassette", GREEN),
    "acornriscpc": ("floppy", TEAL),
    "amstradgx4000": ("cartridge", RED),
    "appleiigs": ("floppy", VIOLET),
    "casioloopy": ("cartridge", PINK),
    "commodore16": ("cassette", BLUE),
    "commodoreplus4": ("cassette", TEAL),
    "daphne": ("disc", BLUE),
    "dragontandycoco": ("cassette", ORANGE),
    "enterprise": ("cassette", PINK),
    "vc4000": ("cartridge", YELLOW),
    "j2me": ("handheld", ORANGE),
    "pokemonmini": ("small", RED),
    "msxturbor": ("floppy", BLUE),
    "oric": ("cassette", RED),
    "palmos": ("pda", BLUE),
    "videopac": ("cartridge", ORANGE),
    "segabeena": ("card", GREEN),
    "segapico": ("small", VIOLET),
    "thomsonmo": ("cassette", YELLOW),
    "thomsonto": ("cassette", VIOLET),
    "watarasupervision": ("cartridge", GREEN),
    "sufamiturbo": ("cartridge", PINK),
    "channelf": ("cartridge", ORANGE),
    "famicomdisksystem": ("floppy", RED),
    "megaduck": ("handheld", YELLOW),
    "myvision": ("cartridge", TEAL),
    "nintendodsi": ("card", BLUE),
    "nintendodsiware": ("card", VIOLET),
    "videopacg7400": ("cartridge", BLUE),
    "sc3000": ("cassette", RED),
    "sg1000": ("cartridge", BLUE),
    "yamahacopera": ("cartridge", GREEN),
    "gamepocketcomputer": ("small", ORANGE),
    "rcastudioii": ("cartridge", RED),
    "aleck64": ("cartridge", VIOLET),
    "sharpmz": ("cassette", TEAL),
    "sharpmz2200": ("floppy", TEAL),
    "sharpx1": ("floppy", ORANGE),
    "ti994a": ("cartridge", YELLOW),
    "gamecom": ("handheld", GREEN),
    "visicom": ("cartridge", PINK),
    "creativision": ("cartridge", VIOLET),
    "vsmile": ("cartridge", GREEN),
    "sanyombc550": ("floppy", BLUE),
    "telenovacompis": ("floppy", YELLOW),
    "nuon": ("disc", TEAL),
    "leapster": ("handheld", PINK),
    "projectegg": ("floppy", GREEN),
    "gizmondo": ("handheld", BLUE),
    "pasopia": ("floppy", RED),
    "zeebo": ("card", ORANGE),
}


def draw(name, d):
    motif, accent = SYSTEMS[name]
    if motif == "cartridge":
        cartridge(d, accent)
    elif motif == "small":
        cartridge(d, accent, 0.66)
    elif motif == "disc":
        disc(d, accent, laser=True)
    elif motif == "cassette":
        cassette(d, accent)
    elif motif == "floppy":
        floppy(d, accent)
    elif motif == "card":
        card(d, accent)
    elif motif == "pda":
        pda(d, accent)
    else:
        handheld(d, accent)


def render(name):
    img = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    draw(name, ImageDraw.Draw(img, "RGBA"))
    return img.resize((256, 256), Image.LANCZOS)


if __name__ == "__main__":
    out = sys.argv[1]
    for name in (sys.argv[2:] or list(SYSTEMS)):
        render(name).save(f"{out}/{name}.png", optimize=True)
