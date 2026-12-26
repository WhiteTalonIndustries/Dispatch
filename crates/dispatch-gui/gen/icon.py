#!/usr/bin/env python3
"""Draw Dispatch's icon, a map pin sending radio waves, in every form the packages need.

    python3 crates/dispatch-gui/gen/icon.py

Writes packaging/icon (dispatch.svg, dispatch.icns) and crates/dispatch-gui/data
(icon.png and icon-mac.png for the window, icon.res for the Windows program). Standard library only.
"""
import math, pathlib, struct, zlib

ROOT = pathlib.Path(__file__).resolve().parents[3]
NAVY, AMBER, CORAL = (14, 20, 30), (255, 210, 90), (255, 110, 90)
# on a square of 1024
CX, CY, HEAD, HOLE = 512, 508, 205, 108
TIP, TIP_R = 868, 14                 # middle and radius of the rounded tip
ARCS, WIDTH, TOP = (292, 398), 52, 58  # radii, line width, degrees up from level
# size of the tile on the square, and its corner radius
FULL, MAC = (1024, 200), (824, 185)  # Apple's grid leaves a margin


def pin(x, y):
    """Distance to the hull of the head and the tip."""
    x, y, h = abs(x - CX), y - CY, TIP - CY
    b = (HEAD - TIP_R) / h
    a = math.sqrt(1 - b * b)
    k = a * y - b * x
    if k < 0:
        return math.hypot(x, y) - HEAD
    if k > a * h:
        return math.hypot(x, y - h) - TIP_R
    return x * a + y * b - HEAD


def arc(x, y, r):
    x, y = abs(x - CX), CY - y
    t = min(max(math.atan2(y, x), 0), math.radians(TOP))
    return math.hypot(x - r * math.cos(t), y - r * math.sin(t)) - WIDTH / 2


def draw(size, tile):
    """RGBA rows."""
    side, corner = tile
    zoom = side / 1024
    px = 1024 / size
    rows = []
    for j in range(size):
        row = bytearray()
        for i in range(size):
            u, v = (i + 0.5) * px - 512, (j + 0.5) * px - 512
            qx, qy = abs(u) - side / 2 + corner, abs(v) - side / 2 + corner
            edge = math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - corner
            cover = lambda d: min(max(0.5 - d / px, 0), 1)
            a = cover(edge)
            if a == 0:
                row += b"\0\0\0\0"
                continue
            x, y = u / zoom + 512, v / zoom + 512
            c = NAVY
            for d, col in (
                (min(arc(x, y, r) for r in ARCS), AMBER),
                (max(pin(x, y), HOLE - math.hypot(x - CX, y - CY)), CORAL),
            ):
                k = cover(d * zoom)
                c = [m + (n - m) * k for m, n in zip(c, col)]
            row += bytes([*(round(m) for m in c), round(a * 255)])
        rows.append(bytes(row))
    return rows


def png(rows):
    n = len(rows)
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"".join(b"\0" + r for r in rows), 9))
        + chunk(b"IEND", b"")
    )


def dib(rows):
    """The older bitmap form, which every part of Windows reads."""
    n = len(rows)
    swap = lambda r: b"".join(bytes([r[i + 2], r[i + 1], r[i], r[i + 3]]) for i in range(0, len(r), 4))
    mask = bytes((n + 31) // 32 * 4 * n)
    head = struct.pack("<IiiHHIIiiII", 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    return head + b"".join(swap(r) for r in reversed(rows)) + mask


def res(images):
    """A compiled Windows resource file with one icon."""
    def entry(kind, name, data, flags):
        head = struct.pack("<IIHHHHIHHII", len(data), 32, 0xFFFF, kind, 0xFFFF, name, 0, flags, 1033, 0, 0)
        return head + data + bytes(-len(data) % 4)

    out = struct.pack("<IIHHHHIHHII", 0, 32, 0xFFFF, 0, 0xFFFF, 0, 0, 0, 0, 0, 0)
    group = struct.pack("<HHH", 0, 1, len(images))
    for i, (n, data) in enumerate(images, 1):
        out += entry(3, i, data, 0x1010)
        group += struct.pack("<BBBBHHIH", n % 256, n % 256, 0, 0, 1, 32, len(data), i)
    return out + entry(14, 1, group, 0x1030)


def svg():
    t = math.radians(TOP)
    b = (HEAD - TIP_R) / (TIP - CY)
    a = math.sqrt(1 - b * b)
    side = lambda s, cy, r: f"{CX + s * a * r:.1f} {cy + b * r:.1f}"
    waves = " ".join(
        f"M{CX + s * r} {CY}A{r} {r} 0 0 {int(s < 0)} {CX + s * r * math.cos(t):.1f} {CY - r * math.sin(t):.1f}"
        for r in ARCS
        for s in (-1, 1)
    )
    body = (
        f"M{side(-1, CY, HEAD)}A{HEAD} {HEAD} 0 1 1 {side(1, CY, HEAD)}"
        f"L{side(1, TIP, TIP_R)}A{TIP_R} {TIP_R} 0 0 1 {side(-1, TIP, TIP_R)}Z"
        f"M{CX - HOLE} {CY}a{HOLE} {HOLE} 0 1 0 {2 * HOLE} 0a{HOLE} {HOLE} 0 1 0 {-2 * HOLE} 0Z"
    )
    h = lambda c: "#%02x%02x%02x" % c
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024">
<title>Dispatch</title>
<rect width="1024" height="1024" rx="{FULL[1]}" fill="{h(NAVY)}"/>
<path d="{waves}" fill="none" stroke="{h(AMBER)}" stroke-width="{WIDTH}" stroke-linecap="round"/>
<path d="{body}" fill="{h(CORAL)}" fill-rule="evenodd"/>
</svg>
"""


def main():
    mac = {n: png(draw(n, MAC)) for n in (32, 64, 128, 256, 512, 1024)}
    kinds = [(b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic08", 256), (b"ic13", 256)]
    kinds += [(b"ic09", 512), (b"ic14", 512), (b"ic10", 1024)]
    icns = b"".join(k + struct.pack(">I", len(mac[n]) + 8) + mac[n] for k, n in kinds)
    full = {n: draw(n, FULL) for n in (16, 24, 32, 48, 64, 256)}
    win = [(n, png(r) if n == 256 else dib(r)) for n, r in full.items()]
    out, data = ROOT / "packaging/icon", ROOT / "crates/dispatch-gui/data"
    out.mkdir(exist_ok=True)
    (out / "dispatch.svg").write_text(svg())
    (out / "dispatch.icns").write_bytes(b"icns" + struct.pack(">I", len(icns) + 8) + icns)
    (data / "icon.png").write_bytes(png(full[256]))
    (data / "icon-mac.png").write_bytes(mac[512])
    (data / "icon.res").write_bytes(res(win))


main()
