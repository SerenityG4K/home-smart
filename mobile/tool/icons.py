"""Icônes de l'app (web, Android, iPhone) : la maison claire sur fond lagon du client de bureau
(`window_icon`, src/gui/theme.rs), aux tailles demandées par chaque système.

    python tool/icons.py        (Pillow nécessaire)
"""
import json
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
TOP, BOTTOM, LIGHT = (0x2B, 0xC4, 0xBB), (0x0B, 0x7F, 0x7A), (0xF7, 0xF5, 0xF0)
FINE = 4  # dessin plus grand puis réduit : bords lisses


def house(size, scale, color):
    """La maison seule, sur fond transparent. Repère de 64 unités, comme sur le bureau."""
    n = size * FINE
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    k = n / 64 * scale
    # Centre de la maison (32, 32) au centre de l'image.
    at = lambda x, y: (n / 2 + (x - 32) * k, n / 2 + (y - 32) * k)
    d.polygon([at(32, 14), at(11.3, 32), at(52.7, 32)], fill=color)
    d.rectangle([at(19, 30), at(45, 50)], fill=color)
    d.rectangle([at(28, 38), at(36, 50.5)], fill=(0, 0, 0, 0))
    return img.resize((size, size), Image.LANCZOS)


def icon(size, scale=1.0, corner=0.0):
    back = Image.new("RGB", (1, size))
    for y in range(size):
        t = (y + 0.5) / size
        back.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(TOP, BOTTOM)))
    img = back.resize((size, size)).convert("RGBA")
    img.alpha_composite(house(size, scale, LIGHT + (255,)))
    if corner:
        mask = Image.new("L", (size * FINE, size * FINE), 0)
        ImageDraw.Draw(mask).rounded_rectangle([0, 0, size * FINE - 1, size * FINE - 1], corner * size * FINE, fill=255)
        img.putalpha(mask.resize((size, size), Image.LANCZOS))
        return img
    return img.convert("RGB")  # iPhone refuse la transparence


def save(img, path):
    path.parent.mkdir(parents=True, exist_ok=True)
    img.save(path, optimize=True)


web = ROOT / "web/icons"
save(icon(192, corner=0.22), web / "192.png")
save(icon(512, corner=0.22), web / "512.png")
# Le système découpe la forme : la maison reste dans le cercle central.
save(icon(512, scale=0.8), web / "maskable.png")
save(icon(180), web / "apple-touch.png")
# Barre d'état d'Android : une silhouette blanche.
save(house(96, 1.35, (255, 255, 255, 255)), web / "badge.png")

for density, size in {"mdpi": 48, "hdpi": 72, "xhdpi": 96, "xxhdpi": 144, "xxxhdpi": 192}.items():
    save(icon(size, corner=0.22), ROOT / f"android/app/src/main/res/mipmap-{density}/ic_launcher.png")

ios = ROOT / "ios/Runner/Assets.xcassets/AppIcon.appiconset"
for i in json.loads((ios / "Contents.json").read_text())["images"]:
    side = round(float(i["size"].split("x")[0]) * int(i["scale"][0]))
    save(icon(side), ios / i["filename"])
