"""Synthetic app screens: hard negatives for S16.

Real false positives come from apps (chat apps, the Claude app: cream/tan
backgrounds, warm accents, text). We can't train on the owner's screen
captures, so we draw look-alikes: flat or gradient panels in skin-adjacent and
ordinary UI colours, text lines, bubbles, buttons, avatars, icons, and
sometimes a pasted normal photo (as a chat attachment / feed card).
"""
import random
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

FONTS = [
    f
    for f in (
        "segoeui.ttf", "segoeuib.ttf", "arial.ttf", "arialbd.ttf", "calibri.ttf",
        "consola.ttf", "tahoma.ttf", "verdana.ttf", "georgia.ttf", "times.ttf",
    )
    if (Path("C:/Windows/Fonts") / f).is_file()
]
WORDS = (
    "the of and to in is you that it for on with as was at be this have from or "
    "one had by word but not what all were we when your can said there use an each "
    "which she do how their if will up other about out many then them these so some "
    "her would make like him into time has look two more write go see number no way "
    "could people my than first water been call who oil its now find long down day "
    "did get come made may part model code build file test error run main function "
    "return const let import export class struct impl async await true false null "
    "message reply send settings profile search home inbox chat project new share"
).split()

# Warm, skin-adjacent backgrounds (where the model's FPs live) + usual UI colours.
WARM = [
    (245, 244, 238), (240, 238, 230), (250, 249, 245), (238, 226, 212), (232, 214, 196),
    (222, 196, 172), (214, 180, 150), (204, 160, 130), (240, 220, 200), (250, 230, 215),
    (230, 200, 180), (217, 119, 87), (204, 120, 92), (193, 95, 60), (245, 210, 190),
    (255, 228, 215), (234, 186, 160), (198, 140, 110), (160, 110, 85), (120, 80, 60),
]
COOL = [
    (255, 255, 255), (248, 249, 250), (32, 33, 36), (24, 24, 27), (40, 44, 52),
    (30, 30, 30), (17, 24, 39), (243, 244, 246), (229, 231, 235), (59, 130, 246),
    (16, 185, 129), (99, 102, 241), (0, 0, 0), (54, 57, 63), (47, 49, 54),
]


def jitter(c, r, amt=12):
    return tuple(max(0, min(255, v + r.randint(-amt, amt))) for v in c)


def colour(r, warm_bias=0.6):
    return jitter(r.choice(WARM if r.random() < warm_bias else COOL), r)


def lum(c):
    return 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]


def ink_for(bg, r):
    if lum(bg) > 128:
        return jitter(r.choice([(20, 20, 20), (60, 60, 60), (40, 35, 30), (90, 80, 70)]), r, 8)
    return jitter(r.choice([(235, 235, 235), (200, 200, 200), (250, 245, 240)]), r, 8)


def text(d, r, x, y, w, size, fill):
    font = ImageFont.truetype(r.choice(FONTS), size) if FONTS else ImageFont.load_default()
    line = ""
    words = [r.choice(WORDS) for _ in range(r.randint(2, 18))]
    for wd in words:
        if d.textlength(line + wd + " ", font=font) > w:
            break
        line += wd + " "
    d.text((x, y), line, fill=fill, font=font)


def screen(r, w, h, photos=None):
    bg = colour(r)
    im = Image.new("RGB", (w, h), bg)
    d = ImageDraw.Draw(im)
    if r.random() < 0.3:  # vertical gradient
        c2 = colour(r)
        for yy in range(h):
            t = yy / max(1, h - 1)
            d.line([(0, yy), (w, yy)], fill=tuple(int(a * (1 - t) + b * t) for a, b in zip(bg, c2)))
    # sidebar / header
    if r.random() < 0.6:
        sw = r.randint(w // 8, w // 3)
        sc = colour(r)
        d.rectangle([0, 0, sw, h], fill=sc)
        for i in range(r.randint(3, 14)):
            yy = 20 + i * r.randint(18, 34)
            if yy > h - 10:
                break
            text(d, r, 10, yy, sw - 16, r.randint(10, 15), ink_for(sc, r))
    if r.random() < 0.5:
        d.rectangle([0, 0, w, r.randint(24, 56)], fill=colour(r))
    # content: bubbles, cards, text, buttons, avatars
    y = r.randint(40, 80)
    while y < h - 20:
        kind = r.random()
        x0 = r.randint(w // 6, w // 3)
        x1 = r.randint(2 * w // 3, w - 10)
        if kind < 0.35:  # chat bubble with text
            bh = r.randint(30, 140)
            bc = colour(r)
            d.rounded_rectangle([x0, y, x1, y + bh], radius=r.randint(4, 22), fill=bc)
            ty = y + 8
            size = r.randint(11, 17)
            while ty < y + bh - size:
                text(d, r, x0 + 10, ty, x1 - x0 - 20, size, ink_for(bc, r))
                ty += int(size * 1.5)
            y += bh + r.randint(8, 24)
        elif kind < 0.6:  # plain text block
            size = r.randint(11, 18)
            for _ in range(r.randint(1, 8)):
                text(d, r, x0, y, x1 - x0, size, ink_for(bg, r))
                y += int(size * 1.5)
            y += 10
        elif kind < 0.72:  # buttons / pills
            bx = x0
            for _ in range(r.randint(1, 4)):
                bw = r.randint(50, 130)
                bc = colour(r, 0.5)
                d.rounded_rectangle([bx, y, bx + bw, y + 30], radius=15, fill=bc)
                text(d, r, bx + 10, y + 7, bw - 14, 13, ink_for(bc, r))
                bx += bw + 10
            y += 44
        elif kind < 0.8:  # avatar + name row
            rad = r.randint(10, 24)
            d.ellipse([x0, y, x0 + 2 * rad, y + 2 * rad], fill=colour(r, 0.8))
            text(d, r, x0 + 2 * rad + 10, y + rad - 8, x1 - x0, 14, ink_for(bg, r))
            y += 2 * rad + 12
        elif kind < 0.9 and photos:  # attached normal photo / card
            try:
                p = Image.open(r.choice(photos)).convert("RGB")
                pw = r.randint(80, max(90, (x1 - x0)))
                ph = int(pw * p.height / p.width)
                p = p.resize((pw, max(20, ph)))
                im.paste(p, (x0, y))
                y += p.height + 12
            except Exception:  # noqa: BLE001
                y += 10
        else:  # icon row / code block
            if r.random() < 0.5:
                cb = colour(r, 0.3)
                bh = r.randint(40, 160)
                d.rectangle([x0, y, x1, y + bh], fill=cb)
                ty = y + 6
                while ty < y + bh - 12:
                    text(d, r, x0 + 8, ty, x1 - x0 - 16, 12, ink_for(cb, r))
                    ty += 16
                y += bh + 12
            else:
                for i in range(r.randint(2, 8)):
                    cx = x0 + i * 30
                    d.ellipse([cx, y, cx + 18, y + 18], outline=ink_for(bg, r), width=2)
                y += 30
    if r.random() < 0.15:
        im = im.filter(ImageFilter.GaussianBlur(r.uniform(0.3, 1.2)))
    return im


if __name__ == "__main__":
    import sys

    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    r = random.Random(int(sys.argv[3]) if len(sys.argv) > 3 else 7)
    photos = sorted(Path(sys.argv[4]).glob("*.jpg"))[:2000] if len(sys.argv) > 4 else None
    for i in range(int(sys.argv[2])):
        w, h = r.choice([(1280, 720), (960, 600), (800, 800), (600, 900), (1920, 1080), (420, 700)])
        screen(r, w, h, photos).save(out / f"ui{i:05d}.png")
