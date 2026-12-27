#!/usr/bin/env python3
"""Generate the LAN Voice brand assets (icon, logo lockups, banner, .ico).

Everything is drawn from one set of geometry constants so the SVG masters and
the raster exports stay consistent.  Raster output is supersampled and finally
resampled in premultiplied alpha to keep edges clean on any background.

Usage:  python scripts/make_brand.py
Output: brand/  (+ desktop/assets/app-icon.png, desktop/assets/lanvoice.ico)
"""
from __future__ import annotations

import io
import math
import os
import shutil
import struct

from PIL import Image, ImageDraw, ImageFont

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BRAND = os.path.join(ROOT, "brand")
ASSETS = os.path.join(ROOT, "desktop", "assets")

FONT_BOLD = r"C:\Windows\Fonts\segoeuib.ttf"
FONT_SEMI = r"C:\Windows\Fonts\seguisb.ttf"
FONT_CN = r"C:\Windows\Fonts\msyh.ttc"
FONT_CN_BOLD = r"C:\Windows\Fonts\msyhbd.ttc"

# ---------------------------------------------------------------- palette ----
BG_STOPS = [(0.0, (22, 68, 59)), (0.48, (12, 40, 35)), (1.0, (6, 17, 15))]
GLOW_RGB = (45, 212, 191)
GLOW_STRENGTH = 0.30
BAR_STOPS = [(0.0, (169, 253, 240)), (0.55, (69, 227, 207)), (1.0, (23, 179, 160))]
SHEEN_STRENGTH = 0.075
TILE_RADIUS = 232  # in 1024 space

WHITE = (242, 251, 248)
ACCENT = (45, 212, 191)
ACCENT_DARK = (14, 158, 140)
MUTED_DARK = (109, 154, 145)   # tagline on dark
MUTED_LIGHT = (78, 111, 104)   # tagline on light

BARS_5 = dict(width=88, gap=64, heights=[176, 352, 512, 352, 176], opacity=[0.45, 0.8, 1.0, 0.8, 0.45])
BARS_3 = dict(width=132, gap=128, heights=[286, 512, 286], opacity=[0.6, 1.0, 0.6])


# ---------------------------------------------------------------- helpers ----
def _sample(stops, t):
    t = max(0.0, min(1.0, t))
    for i in range(len(stops) - 1):
        t0, c0 = stops[i]
        t1, c1 = stops[i + 1]
        if t <= t1:
            u = 0.0 if t1 == t0 else (t - t0) / (t1 - t0)
            return tuple(int(round(c0[k] + (c1[k] - c0[k]) * u)) for k in range(3))
    return stops[-1][1]


def linear_image(w, h, stops, vertical=True, diagonal=False):
    """RGB image holding a linear gradient (computed small, then resized)."""
    n = 96
    small = Image.new("RGB", (n, n))
    px = small.load()
    for y in range(n):
        for x in range(n):
            if diagonal:
                t = (x + y) / (2 * (n - 1))
            elif vertical:
                t = y / (n - 1)
            else:
                t = x / (n - 1)
            px[x, y] = _sample(stops, t)
    return small.resize((w, h), Image.BICUBIC)


def radial_alpha(size, strength, power=2.1, offset=(0.0, 0.0)):
    """L image with a soft radial falloff (alpha 0..255)."""
    n = 160
    small = Image.new("L", (n, n), 0)
    px = small.load()
    cx = n * (0.5 + offset[0])
    cy = n * (0.5 + offset[1])
    r = n * 0.5
    for y in range(n):
        for x in range(n):
            d = math.hypot(x - cx, y - cy) / r
            px[x, y] = int(round(255 * strength * max(0.0, 1.0 - d) ** power)) if d < 1 else 0
    return small.resize((size, size), Image.BICUBIC)


def rounded_mask(size, box, radius, fill=255):
    m = Image.new("L", (size, size), 0)
    ImageDraw.Draw(m).rounded_rectangle(box, radius=radius, fill=fill)
    return m


def premul_resize(img, size):
    return img.convert("RGBa").resize((size, size), Image.LANCZOS).convert("RGBA")


# ------------------------------------------------------------ icon master ----
def render_tile(n, bars):
    """Render the icon tile at n x n pixels (vector space is 1024)."""
    k = n / 1024.0
    canvas = Image.new("RGBA", (n, n), (0, 0, 0, 0))

    # background gradient clipped to the rounded tile
    bg = linear_image(n, n, BG_STOPS, diagonal=True).convert("RGBA")
    tile_mask = rounded_mask(n, [0, 0, n - 1, n - 1], TILE_RADIUS * k)
    bg.putalpha(tile_mask)
    canvas = Image.alpha_composite(canvas, bg)

    # soft teal glow behind the bars
    glow_a = radial_alpha(n, GLOW_STRENGTH, power=2.1, offset=(0.0, 0.0))
    glow = Image.new("RGBA", (n, n), GLOW_RGB + (0,))
    glow.putalpha(Image.eval(glow_a, lambda v: v))
    # multiply the glow alpha with the tile mask so it never leaks outside
    glow.putalpha(Image.composite(glow_a, Image.new("L", (n, n), 0), tile_mask))
    canvas = Image.alpha_composite(canvas, glow)

    # bars with a vertical mint->teal gradient
    grad = linear_image(n, n, BAR_STOPS, vertical=True).convert("RGBA")
    w = bars["width"]
    gap = bars["gap"]
    heights = bars["heights"]
    opac = bars["opacity"]
    total = len(heights) * w + (len(heights) - 1) * gap
    x = (1024 - total) / 2.0
    for h, o in zip(heights, opac):
        top = (1024 - h) / 2.0
        box = [round(x * k), round(top * k), round((x + w) * k) - 1, round((top + h) * k) - 1]
        mask = rounded_mask(n, box, round((w / 2.0) * k))
        if o < 1.0:
            mask = Image.eval(mask, lambda v, o=o: int(v * o))
        layer = grad.copy()
        layer.putalpha(mask)
        canvas = Image.alpha_composite(canvas, layer)
        x += w + gap

    # top sheen (very subtle white wash)
    sheen = Image.new("RGBA", (n, n), (255, 255, 255, 0))
    strip = Image.new("L", (1, n))
    sp = strip.load()
    for y in range(n):
        t = y / (n - 1)
        a = SHEEN_STRENGTH * max(0.0, 1.0 - t / 0.45) ** 1.5
        sp[0, y] = int(round(255 * a))
    strip = strip.resize((n, n))
    sheen.putalpha(Image.composite(strip, Image.new("L", (n, n), 0), tile_mask))
    canvas = Image.alpha_composite(canvas, sheen)
    return canvas


def build_icon_pngs():
    master5 = render_tile(2048, BARS_5)
    master3 = render_tile(1536, BARS_3)
    out = {}
    for s in (1024, 512, 256, 128, 64, 48, 32, 24, 16):
        src = master3 if s <= 24 else master5
        img = premul_resize(src, s)
        out[s] = img
        img.save(os.path.join(BRAND, f"lanvoice-icon-{s}.png"))
    return out


def write_ico(images_by_size, path):
    """Write a multi-size .ico with PNG-compressed entries (Vista+)."""
    sizes = sorted(images_by_size)
    blobs = []
    for s in sizes:
        buf = io.BytesIO()
        images_by_size[s].save(buf, format="PNG", optimize=True)
        blobs.append((s, buf.getvalue()))
    header = struct.pack("<HHH", 0, 1, len(blobs))
    offset = 6 + 16 * len(blobs)
    entries = b""
    data = b""
    for s, blob in blobs:
        dim = 0 if s >= 256 else s
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
        data += blob
    with open(path, "wb") as f:
        f.write(header + entries + data)


# ------------------------------------------------------------- text utils ----
def text_width(draw, text, font, tracking=0.0):
    return sum(draw.textlength(ch, font=font) for ch in text) + tracking * max(0, len(text) - 1)


def draw_tracked(layer, x, baseline, text, font, fill, tracking=0.0):
    d = ImageDraw.Draw(layer)
    cx = x
    for ch in text:
        d.text((cx, baseline), ch, font=font, fill=fill, anchor="ls")
        cx += d.textlength(ch, font=font) + tracking
    return cx


def text_metrics(draw, text, font, tracking=0.0):
    """Return (top, bottom) of the ink relative to baseline 0."""
    top, bottom = 0.0, 0.0
    cx = 0.0
    for ch in text:
        bb = draw.textbbox((cx, 0), ch, font=font, anchor="ls")
        top, bottom = min(top, bb[1]), max(bottom, bb[3])
        cx += draw.textlength(ch, font=font) + tracking
    return top, bottom


# --------------------------------------------------------------- lockups ----
def make_horizontal(tile_px, word_px, dark=True, tagline=None, tag_px=0, scale=2):
    """Horizontal lockup: [tile] LAN Voice. Rendered at `scale`x then reduced."""
    s = scale
    tile = tile_px * s
    font = ImageFont.truetype(FONT_SEMI, word_px * s)
    part_a, part_b = "LAN", "Voice"
    gap = tile_px * 0.26 * s
    probe = Image.new("RGBA", (8, 8))
    d = ImageDraw.Draw(probe)
    w_a = text_width(d, part_a, font, 0)
    w_space = text_width(d, " ", font) * 1.0
    w_b = text_width(d, part_b, font, 0)
    word_w = w_a + w_space + w_b
    pad = int(tile_px * 0.07 * s)
    width = int(pad * 2 + tile + gap + word_w)
    # vertical layout
    top_pad = pad
    height = int(top_pad * 2 + tile)
    if tagline:
        tag_font = ImageFont.truetype(FONT_CN, tag_px * s)
        height = int(top_pad + pad + tile + tag_px * 2.1 * s)
    img = Image.new("RGBA", (width, height), (0, 0, 0, 0))

    # tile
    t = premul_resize(render_tile(tile * 2, BARS_5), tile)
    img.alpha_composite(t, (int(pad), int(top_pad)))

    layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
    baseline = top_pad + tile / 2 + word_px * s * 0.352  # optical centring of cap height
    x0 = pad + tile + gap
    c_a = WHITE if dark else (10, 32, 28)
    c_b = ACCENT if dark else ACCENT_DARK
    draw_tracked(layer, x0, baseline, part_a, font, c_a + (255,))
    x1 = x0 + w_a + w_space
    draw_tracked(layer, x1, baseline, part_b, font, c_b + (255,))
    img = Image.alpha_composite(img, layer)

    if tagline:
        layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
        tag_font = ImageFont.truetype(FONT_CN, int(tag_px * s))
        col = MUTED_DARK if dark else MUTED_LIGHT
        tr = tag_px * s * 0.16
        y = top_pad + tile + tag_px * s * 1.35
        draw_tracked(layer, x0 + 2 * s, y, tagline, tag_font, col + (255,), tracking=tr)
        img = Image.alpha_composite(img, layer)

    w, h = img.size
    small = img.convert("RGBa").resize((w // s, h // s), Image.LANCZOS).convert("RGBA")
    return small


def make_stacked(tile_px, word_px, tag_px, dark=True, tagline="局域网语音通话 · 端到端加密", scale=2):
    s = scale
    tile = tile_px * s
    font = ImageFont.truetype(FONT_SEMI, word_px * s)
    part_a, part_b = "LAN", "Voice"
    probe = ImageDraw.Draw(Image.new("RGBA", (8, 8)))
    w_a = text_width(probe, part_a, font)
    w_sp = probe.textlength(" ", font=font)
    w_b = text_width(probe, part_b, font)
    word_w = w_a + w_sp + w_b
    side = int(tile * 0.10)
    width = int(max(tile, word_w) + side * 2)
    gap_tile_word = word_px * s * 0.52
    tag_font = ImageFont.truetype(FONT_CN, int(tag_px * s))
    tr = tag_px * s * 0.18
    tag_w = text_width(probe, tagline, tag_font, tr)
    height = int(tile + gap_tile_word + word_px * s * 0.95 + (tag_px * s * 1.9 if tagline else 0) + 18 * s)
    img = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    t = premul_resize(render_tile(tile * 2, BARS_5), tile)
    img.alpha_composite(t, (int((width - tile) / 2), 0))
    layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
    baseline = tile + gap_tile_word + word_px * s * 0.74
    x0 = (width - word_w) / 2
    draw_tracked(layer, x0, baseline, part_a, font, (WHITE if dark else (10, 32, 28)) + (255,))
    draw_tracked(layer, x0 + w_a + w_sp, baseline, part_b, font, (ACCENT if dark else ACCENT_DARK) + (255,))
    if tagline:
        col = MUTED_DARK if dark else MUTED_LIGHT
        ty = baseline + tag_px * s * 1.55
        draw_tracked(layer, (width - tag_w) / 2, ty, tagline, tag_font, col + (255,), tracking=tr)
    img = Image.alpha_composite(img, layer)
    w, h = img.size
    return img.convert("RGBa").resize((w // s, h // s), Image.LANCZOS).convert("RGBA")


# ---------------------------------------------------------------- banner -----
def make_banner(w=1600, h=460, scale=2):
    W, H = w * scale, h * scale
    img = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    radius = 40 * scale
    d.rounded_rectangle([0, 0, W - 1, H - 1], radius=radius, fill=(10, 24, 21, 255))

    mask = Image.new("L", (W, H), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, W - 1, H - 1], radius=radius, fill=255)

    # glow on the left behind the tile
    g = Image.new("L", (W, H), 0)
    gw = Image.new("L", (W, H), 0)
    rad = int(H * 1.15)
    glow = radial_alpha(rad, 0.22, power=2.0)
    gw.paste(glow, (int(H * 0.05) - rad // 2, int(H * 0.50) - rad // 2))
    g = gw
    g = Image.composite(g, Image.new("L", (W, H), 0), mask)
    layer = Image.new("RGBA", (W, H), GLOW_RGB + (0,))
    layer.putalpha(g)
    img = Image.alpha_composite(img, layer)

    # faint second glow top-right
    glow2 = radial_alpha(int(H * 1.6), 0.10, power=2.4)
    gw2 = Image.new("L", (W, H), 0)
    gw2.paste(glow2, (int(W * 0.82) - int(H * 0.8), -int(H * 0.55)))
    gw2 = Image.composite(gw2, Image.new("L", (W, H), 0), mask)
    layer = Image.new("RGBA", (W, H), (56, 189, 248, 0))
    layer.putalpha(gw2)
    img = Image.alpha_composite(img, layer)

    # border
    border = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    bd = ImageDraw.Draw(border)
    bd.rounded_rectangle([0, 0, W - 1, H - 1], radius=radius, outline=(38, 79, 72, 255), width=2 * scale)
    img = Image.alpha_composite(img, border)

    # lockup
    tile = int(H * 0.52)
    word_px = int(H * 0.30)
    lock = make_horizontal(tile, word_px, dark=True,
                           tagline="局域网语音通话 · 直接连接 · 端到端加密", tag_px=int(H * 0.058))
    lw, lh = lock.size
    lx = int(W * 0.072)
    ly = (H - lh) // 2
    img.alpha_composite(lock, (lx, ly))

    # right-hand feature pills (three stacked lines)
    pill_font = ImageFont.truetype(FONT_SEMI, int(H * 0.052 * 1.0))
    cn_font = ImageFont.truetype(FONT_CN, int(H * 0.05))
    items = [("UDP", "局域网直连"), ("OPUS", "48 kHz 语音"), ("AEAD", "端到端加密")]
    px_right = W - int(W * 0.072)
    row_h = int(H * 0.165)
    total_h = row_h * len(items)
    y = (H - total_h) // 2
    lay = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    dd = ImageDraw.Draw(lay)
    for tag, desc in items:
        # pill for the tag
        tw = dd.textlength(tag, font=pill_font)
        ph = int(H * 0.098)
        pw = tw + ph * 0.95
        x0 = px_right - dd.textlength(desc, font=cn_font) - int(H * 0.045) - pw
        y0 = y + (row_h - ph) // 2
        dd.rounded_rectangle([x0, y0, x0 + pw, y0 + ph], radius=ph // 2, fill=(20, 52, 46, 255),
                             outline=(46, 96, 87, 255), width=max(1, scale))
        dd.text((x0 + pw / 2, y0 + ph / 2 - 1 * scale), tag, font=pill_font, fill=(94, 234, 214, 255), anchor="mm")
        dd.text((px_right, y + row_h / 2), desc, font=cn_font, fill=(214, 236, 230, 255), anchor="rm")
        y += row_h
    img = Image.alpha_composite(img, lay)
    return img.convert("RGBa").resize((w, h), Image.LANCZOS).convert("RGBA")


# ------------------------------------------------------------------ svg ------
def icon_svg():
    def bars_xml(spec):
        w, gap, hs, ops = spec["width"], spec["gap"], spec["heights"], spec["opacity"]
        total = len(hs) * w + (len(hs) - 1) * gap
        x = (1024 - total) / 2.0
        out = []
        for h, o in zip(hs, ops):
            y = (1024 - h) / 2.0
            out.append(
                f'    <rect x="{x:g}" y="{y:g}" width="{w}" height="{h}" rx="{w/2:g}" fill="url(#bar)" opacity="{o:g}"/>'
            )
            x += w + gap
        return "\n".join(out)

    bars = bars_xml(BARS_5)
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024" width="1024" height="1024" role="img" aria-label="LAN Voice">
  <title>LAN Voice</title>
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="#16443b"/>
      <stop offset="0.48" stop-color="#0c2823"/>
      <stop offset="1" stop-color="#06110f"/>
    </linearGradient>
    <radialGradient id="glow" cx="0.5" cy="0.5" r="0.5">
      <stop offset="0" stop-color="#2dd4bf" stop-opacity="0.30"/>
      <stop offset="0.55" stop-color="#2dd4bf" stop-opacity="0.08"/>
      <stop offset="1" stop-color="#2dd4bf" stop-opacity="0"/>
    </radialGradient>
    <linearGradient id="bar" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#a9fdf0"/>
      <stop offset="0.55" stop-color="#45e3cf"/>
      <stop offset="1" stop-color="#17b3a0"/>
    </linearGradient>
    <linearGradient id="sheen" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#ffffff" stop-opacity="0.075"/>
      <stop offset="0.45" stop-color="#ffffff" stop-opacity="0"/>
    </linearGradient>
    <clipPath id="tile"><rect x="0" y="0" width="1024" height="1024" rx="{TILE_RADIUS}"/></clipPath>
  </defs>
  <g clip-path="url(#tile)">
    <rect width="1024" height="1024" fill="url(#bg)"/>
    <circle cx="512" cy="512" r="512" fill="url(#glow)"/>
{bars}
    <rect width="1024" height="1024" fill="url(#sheen)"/>
  </g>
</svg>
'''


# ------------------------------------------------------------ brand sheet ----
def _load(name):
    return Image.open(os.path.join(BRAND, name)).convert("RGBA")


def make_sheet():
    """One-page overview of the identity: icon (dark/light), lockup, all sizes."""
    W, H = 1600, 1180
    img = Image.new("RGBA", (W, H), (10, 24, 21, 255))
    # soft glow behind the hero icon
    glow = radial_alpha(760, 0.20, power=2.0)
    layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    layer.paste(Image.new("RGBA", (760, 760), GLOW_RGB + (255,)), (0, 100), glow)
    img = Image.alpha_composite(img, layer)

    d = ImageDraw.Draw(img)
    cap = ImageFont.truetype(FONT_CN, 21)
    sub = ImageFont.truetype(FONT_CN, 16)
    muted = (109, 154, 145, 255)

    def caption(x, y, zh, en):
        d.text((x, y), zh, font=cap, fill=(214, 236, 230, 255))
        w = d.textlength(zh, font=cap)
        d.text((x + w + 12, y + 5), en, font=sub, fill=muted)

    def fit(im, width):
        h = int(round(im.height * width / im.width))
        return im.convert("RGBa").resize((width, h), Image.LANCZOS).convert("RGBA")

    # hero: icon on dark + on light card
    caption(72, 50, "图标", "ICON / 1024 母版，≤24 px 自动切换 3 柱简化版")
    img.alpha_composite(premul_resize(render_tile(1024, BARS_5), 300), (72, 104))
    d.rounded_rectangle([412, 104, 712, 404], radius=28, fill=(242, 246, 245, 255))
    img.alpha_composite(premul_resize(render_tile(1024, BARS_5), 236), (444, 136))
    d.text((412, 420), "浅色背景表现", font=sub, fill=muted)

    # horizontal lockup with tagline
    img.alpha_composite(fit(_load("lanvoice-logo-horizontal-tagline.png"), 700), (812, 140))
    caption(812, 430, "组合标", "HORIZONTAL LOCKUP")

    # size ladder on dark
    caption(72, 500, "多尺寸", "SIZE LADDER / 128 → 16")
    cy = 618
    x = 74
    for ssz in (128, 64, 48, 32, 24, 16):
        ic = _load(f"lanvoice-icon-{ssz}.png")
        img.alpha_composite(ic, (x, cy - ssz // 2))
        d.text((x, cy + 82), f"{ssz}", font=sub, fill=muted)
        x += ssz + 36

    # light panel with light-mode lockup + ladder
    panel = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    ImageDraw.Draw(panel).rounded_rectangle([40, 776, 1560, 1136], radius=32, fill=(238, 244, 242, 255))
    img = Image.alpha_composite(img, panel)
    d = ImageDraw.Draw(img)
    d.text((84, 802), "浅色版", font=cap, fill=(10, 32, 28, 255))
    d.text((84 + d.textlength("浅色版", font=cap) + 12, 807), "LIGHT THEME LOCKUP / 文档与白底场合", font=sub, fill=(110, 140, 133, 255))
    img.alpha_composite(fit(_load("lanvoice-logo-horizontal-light.png"), 520), (84, 852))
    x = 672
    for ssz in (128, 64, 48, 32, 24, 16):
        ic = _load(f"lanvoice-icon-{ssz}.png")
        img.alpha_composite(ic, (x, 962 - ssz // 2))
        x += ssz + 26
    img.alpha_composite(_load("lanvoice-icon-256.png"), (1300, 858))
    return img.convert("RGB")

def main():
    os.makedirs(BRAND, exist_ok=True)
    os.makedirs(ASSETS, exist_ok=True)

    with open(os.path.join(BRAND, "lanvoice-icon.svg"), "w", encoding="utf-8", newline="\n") as f:
        f.write(icon_svg())

    icons = build_icon_pngs()
    ico_sizes = [256, 128, 64, 48, 32, 24, 16]
    write_ico({s: icons[s] for s in ico_sizes}, os.path.join(BRAND, "lanvoice.ico"))

    # horizontal lockups
    make_horizontal(184, 104, dark=True).save(os.path.join(BRAND, "lanvoice-logo-horizontal-dark.png"))
    make_horizontal(184, 104, dark=False).save(os.path.join(BRAND, "lanvoice-logo-horizontal-light.png"))
    make_horizontal(184, 104, dark=True, tagline="局域网语音通话 · 端到端加密", tag_px=26).save(
        os.path.join(BRAND, "lanvoice-logo-horizontal-tagline.png"))

    # stacked lockups
    make_stacked(300, 128, 38, dark=True).save(os.path.join(BRAND, "lanvoice-logo-stacked-dark.png"))
    make_stacked(300, 128, 38, dark=False).save(os.path.join(BRAND, "lanvoice-logo-stacked-light.png"))

    # banner
    make_banner().save(os.path.join(BRAND, "lanvoice-banner.png"))

    # one-page brand sheet
    make_sheet().save(os.path.join(BRAND, "lanvoice-brand-sheet.png"))

    # copies used by the desktop app
    shutil.copyfile(os.path.join(BRAND, "lanvoice-icon-256.png"), os.path.join(ASSETS, "app-icon.png"))
    shutil.copyfile(os.path.join(BRAND, "lanvoice.ico"), os.path.join(ASSETS, "lanvoice.ico"))
    for name in sorted(os.listdir(BRAND)):
        p = os.path.join(BRAND, name)
        print(f"{os.path.getsize(p):>9}  {name}")


if __name__ == "__main__":
    main()
