"""Draws the installer artwork (NSIS sidebar + header) from the app icon.

Run:  python assets/make-installer-art.py
Writes assets/installer-sidebar.bmp and assets/installer-header.bmp at 2x size
(NSIS scales them down to fit, which keeps them sharp on high-DPI screens).
"""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent.parent
ICON = ROOT / "src-tauri" / "icons" / "icon.png"
OUT = ROOT / "assets"
FONTS = Path("C:/Windows/Fonts")

BG_TOP = (26, 29, 38)
BG_BOTTOM = (12, 13, 17)
RED = (255, 77, 79)
ORANGE = (255, 122, 69)
WHITE = (240, 242, 247)
MUTED = (139, 147, 163)


def font(name, size):
    return ImageFont.truetype(str(FONTS / name), size)


def vertical_gradient(w, h, top, bottom):
    img = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(img)
    for y in range(h):
        t = y / (h - 1)
        d.line([(0, y), (w, y)], fill=tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)))
    return img


def glow(size, box, color, blur, alpha=255):
    layer = Image.new("RGBA", size, (0, 0, 0, 0))
    ImageDraw.Draw(layer).ellipse(box, fill=color + (alpha,))
    return layer.filter(ImageFilter.GaussianBlur(blur))


def logo(px):
    # icon.png has a transparent margin around the rounded square: crop it away
    img = Image.open(ICON).convert("RGBA")
    img = img.crop(img.getbbox())
    return img.resize((px, px), Image.LANCZOS)


def centered(d, w, y, text, f, fill):
    tw = d.textlength(text, font=f)
    d.text(((w - tw) / 2, y), text, font=f, fill=fill)


def gradient_text(base, xy, text, f):
    """Paints text with the red -> orange brand gradient."""
    mask = Image.new("L", base.size, 0)
    ImageDraw.Draw(mask).text(xy, text, font=f, fill=255)
    x0, y0, x1, y1 = mask.getbbox()
    grad = Image.new("RGB", base.size)
    gd = ImageDraw.Draw(grad)
    for x in range(x0, x1 + 1):
        t = (x - x0) / max(1, x1 - x0)
        gd.line([(x, y0), (x, y1)], fill=tuple(round(a + (b - a) * t) for a, b in zip(RED, ORANGE)))
    base.paste(grad, (0, 0), mask)


def sidebar():
    w, h = 328, 628  # 2x of NSIS 164x314
    img = vertical_gradient(w, h, BG_TOP, BG_BOTTOM).convert("RGBA")
    img.alpha_composite(glow((w, h), (-60, 40, w + 60, 330), RED, 70, 110))
    img.alpha_composite(glow((w, h), (120, 420, w + 160, h + 120), ORANGE, 90, 60))

    # thin grid lines for a little texture
    tex = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    td = ImageDraw.Draw(tex)
    for x in range(0, w, 28):
        td.line([(x, 0), (x, h)], fill=(255, 255, 255, 7))
    for y in range(0, h, 28):
        td.line([(0, y), (w, y)], fill=(255, 255, 255, 7))
    img.alpha_composite(tex)

    lg = logo(150)
    shadow = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle((89, 132, 239, 282), 36, fill=(0, 0, 0, 150))
    img.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(16)))
    img.alpha_composite(lg, ((w - 150) // 2, 110))

    d = ImageDraw.Draw(img)
    centered(d, w, 292, "BossKung", font("segoeuib.ttf", 44), WHITE)
    f2 = font("segoeuisl.ttf", 30)
    tw = d.textlength("Downloader", font=f2)
    gradient_text(img, ((w - tw) / 2, 344), "Downloader", f2)

    d = ImageDraw.Draw(img)
    d.rounded_rectangle((w / 2 - 22, 400, w / 2 + 22, 404), 2, fill=ORANGE)
    centered(d, w, 424, "Videos up to 4K 60fps", font("segoeui.ttf", 19), MUTED)
    centered(d, w, 452, "YouTube  ·  TikTok  ·  Facebook", font("segoeui.ttf", 17), MUTED)
    centered(d, w, h - 50, "v1.0.0", font("segoeui.ttf", 16), (95, 102, 118))

    img.convert("RGB").save(OUT / "installer-sidebar.bmp")


def header():
    w, h = 300, 114  # 2x of NSIS 150x57
    img = Image.new("RGBA", (w, h), (255, 255, 255, 255))
    img.alpha_composite(logo(70), (w - 70 - 16, (h - 70) // 2))
    img.convert("RGB").save(OUT / "installer-header.bmp")


if __name__ == "__main__":
    sidebar()
    header()
    print("wrote", OUT / "installer-sidebar.bmp", OUT / "installer-header.bmp")
