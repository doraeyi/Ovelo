# 產生 app/assets/ovelo.ico：黑色膠囊、左邊綠點、右邊一條淺色「文字」。
# 只用 Python 標準函式庫，不依賴影像套件。改了設計再執行一次：python scripts/make_icon.py
import struct
import zlib
from pathlib import Path

SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SS = 4  # 超取樣倍數（抗鋸齒）

PILL = (17, 17, 17)
EDGE = (70, 70, 72)
DOT = (52, 211, 153)
BAR = (229, 231, 235)


def in_capsule(x, y, cx0, cy0, cx1, cy1):
    """點是否在 (cx0,cy0)-(cx1,cy1) 的膠囊（兩端半圓）裡。"""
    r = (cy1 - cy0) / 2
    cy = (cy0 + cy1) / 2
    if y < cy0 or y > cy1:
        return False
    if cx0 + r <= x <= cx1 - r:
        return True
    ex = cx0 + r if x < cx0 + r else cx1 - r
    return (x - ex) ** 2 + (y - cy) ** 2 <= r * r


def render(n):
    h = n * 0.58
    y0, y1 = (n - h) / 2, (n + h) / 2
    edge = max(n / 32, 0.6)
    dr = h * 0.15
    dcx, dcy = h * 0.5, n / 2
    bx0, bx1 = h * 0.5 + dr * 2.2, n - h * 0.42
    bh = h * 0.16
    px = []
    for py in range(n - 1, -1, -1):  # BMP 由下往上
        for pxi in range(n):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(SS):
                for sx in range(SS):
                    x = pxi + (sx + 0.5) / SS
                    y = py + (sy + 0.5) / SS
                    if not in_capsule(x, y, 0, y0, n, y1):
                        continue
                    if (x - dcx) ** 2 + (y - dcy) ** 2 <= dr * dr:
                        c = DOT
                    elif in_capsule(x, y, bx0, n / 2 - bh / 2, bx1, n / 2 + bh / 2):
                        c = BAR
                    elif not in_capsule(x, y, edge, y0 + edge, n - edge, y1 - edge):
                        c = EDGE
                    else:
                        c = PILL
                    acc[0] += c[0]
                    acc[1] += c[1]
                    acc[2] += c[2]
                    acc[3] += 1
            a = acc[3] / (SS * SS)
            if acc[3]:
                r, g, b = (acc[i] / acc[3] for i in range(3))
            else:
                r = g = b = 0
            px.append((round(r), round(g), round(b), round(a * 255)))
    return px


def bmp_entry(n, px):
    header = struct.pack('<IiiHHIIiiII', 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    data = b''.join(struct.pack('BBBB', b, g, r, a) for r, g, b, a in px)
    mask_row = ((n + 31) // 32) * 4
    return header + data + b'\0' * (mask_row * n)


def png_entry(n, px):
    rows = []
    for row in range(n - 1, -1, -1):  # PNG 由上往下
        line = px[row * n:(row + 1) * n]
        rows.append(b'\0' + b''.join(bytes(p) for p in line))
    raw = zlib.compress(b''.join(rows), 9)

    def chunk(t, d):
        return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d))

    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', n, n, 8, 6, 0, 0, 0)) + chunk(b'IDAT', raw) + chunk(b'IEND', b'')


entries = []
for n in SIZES:
    px = render(n)
    entries.append((n, png_entry(n, px) if n >= 256 else bmp_entry(n, px)))

out = struct.pack('<HHH', 0, 1, len(entries))
offset = 6 + 16 * len(entries)
for n, data in entries:
    out += struct.pack('<BBBBHHII', n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
out += b''.join(d for _, d in entries)

dst = Path(__file__).resolve().parent.parent / 'app' / 'assets' / 'ovelo.ico'
dst.parent.mkdir(exist_ok=True)
dst.write_bytes(out)
print(dst, len(out), 'bytes')
