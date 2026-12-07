#!/usr/bin/env python3
"""Regenerate every application icon from assets/icon/rabbithole.png.

Usage: python3 -B scripts/make-icons.py   (pure standard library)
"""
import os
import struct
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ICON = os.path.join(ROOT, "assets", "icon")
SRC = os.path.join(ICON, "rabbithole.png")
FG = os.path.join(ROOT, "app-android", "android", "res", "drawable-nodpi", "ic_launcher_foreground.png")
CENTER = 627.0
DISC_RADIUS = 470.0
CONTENT_RADIUS = 435.0


def read_png(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    pos, idat = 8, b""
    while pos < len(data):
        n, typ = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        pos += 12 + n
        if typ == b"IHDR":
            w, h, depth, ctype, _, _, inter = struct.unpack(">IIBBBBB", body)
            assert depth == 8 and ctype == 6 and inter == 0, "need 8-bit RGBA non-interlaced"
        elif typ == b"IDAT":
            idat += body
    raw = zlib.decompress(idat)
    stride = w * 4
    out = bytearray(h * stride)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        f = raw[p]
        line = bytearray(raw[p + 1:p + 1 + stride])
        p += 1 + stride
        if f == 1:
            for i in range(4, stride):
                line[i] = (line[i] + line[i - 4]) & 255
        elif f == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 255
        elif f == 3:
            for i in range(stride):
                a = line[i - 4] if i >= 4 else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 255
        elif f == 4:
            for i in range(stride):
                a = line[i - 4] if i >= 4 else 0
                b = prev[i]
                c = prev[i - 4] if i >= 4 else 0
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pr = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                line[i] = (line[i] + pr) & 255
        out[y * stride:(y + 1) * stride] = line
        prev = line
    return w, h, out


def write_png(w, h, px):
    stride = w * 4
    raw = b"".join(b"\0" + bytes(px[y * stride:(y + 1) * stride]) for y in range(h))

    def chunk(t, b):
        c = t + b
        return struct.pack(">I", len(b)) + c + struct.pack(">I", zlib.crc32(c))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def premultiply(w, h, px):
    # Float planes R*a, G*a, B*a, a in 0..1 scale of 255.
    n = w * h
    planes = [[0.0] * n for _ in range(4)]
    for i in range(n):
        a = px[i * 4 + 3]
        if a:
            f = a / 255.0
            planes[0][i] = px[i * 4] * f
            planes[1][i] = px[i * 4 + 1] * f
            planes[2][i] = px[i * 4 + 2] * f
            planes[3][i] = float(a)
    return planes


def weights(src_lo, src_hi, n_src):
    """Area-coverage weights of source pixels for the interval [src_lo, src_hi)."""
    out = []
    i0 = max(0, int(src_lo))
    i1 = min(n_src, int(src_hi) + 1)
    for i in range(i0, i1):
        c = min(src_hi, i + 1) - max(src_lo, i)
        if c > 0:
            out.append((i, c))
    return out


def resample(planes, w, h, x0, y0, span, size):
    """Area-average the square [x0,x0+span)^2 of the source into size x size.
    Out-of-range source counts as transparent."""
    scale = span / size
    xw = [weights(x0 + i * scale, x0 + (i + 1) * scale, w) for i in range(size)]
    yw = [weights(y0 + j * scale, y0 + (j + 1) * scale, h) for j in range(size)]
    # horizontal pass over the rows needed
    rows = {}
    for j in range(size):
        for (sy, _) in yw[j]:
            if sy not in rows:
                row = []
                for p in planes:
                    base = sy * w
                    row.append([sum(p[base + sx] * c for sx, c in xw[i]) for i in range(size)])
                rows[sy] = row
    area = scale * scale
    out = [[[0.0] * size for _ in range(size)] for _ in range(4)]
    for j in range(size):
        for k in range(4):
            acc = [0.0] * size
            for sy, c in yw[j]:
                r = rows[sy][k]
                for i in range(size):
                    acc[i] += r[i] * c
            out[k][j] = [v / area for v in acc]
    return out


def to_rgba(res, size, disc=None):
    px = bytearray(size * size * 4)
    for j in range(size):
        for i in range(size):
            a = res[3][j][i]
            if disc is not None:
                a *= disc(i, j)
            o = (j * size + i) * 4
            if a > 0.5:
                f = 255.0 / res[3][j][i] if res[3][j][i] else 0
                for k in range(3):
                    px[o + k] = min(255, int(res[k][j][i] * f + 0.5))
                px[o + 3] = min(255, int(a + 0.5))
    return px


def icon(planes, w, h, size):
    return write_png(size, size, to_rgba(resample(planes, w, h, 0, 0, w, size), size))


def make_res(images, group_entries):
    def entry(typ, name, flags, data):
        # DataSize, HeaderSize, TYPE, NAME, DataVersion, MemFlags, Language, Version, Characteristics
        hdr = (struct.pack("<II", len(data), 32) + struct.pack("<HH", 0xFFFF, typ)
               + struct.pack("<HH", 0xFFFF, name) + struct.pack("<I", 0)
               + struct.pack("<HH", flags, 0x0409) + struct.pack("<II", 0, 0))
        assert len(hdr) == 32
        pad = (-len(data)) % 4
        return hdr + data + b"\0" * pad

    out = struct.pack("<II", 0, 32) + struct.pack("<HHHH", 0xFFFF, 0, 0xFFFF, 0) + struct.pack("<IHHII", 0, 0, 0, 0, 0)
    assert len(out) == 32
    for i, (_, png) in enumerate(images):
        out += entry(3, i + 1, 0x1010, png)
    grp = struct.pack("<HHH", 0, 1, len(images))
    for i, (size, png) in enumerate(images):
        b = 0 if size >= 256 else size
        grp += struct.pack("<BBBBHHIH", b, b, 0, 0, 1, 32, len(png), i + 1)
    out += entry(14, 1, 0x1030, grp)
    return out


def make_ico(images):
    out = struct.pack("<HHH", 0, 1, len(images))
    off = 6 + 16 * len(images)
    body = b""
    for size, png in images:
        b = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", b, b, 0, 0, 1, 32, len(png), off + len(body))
        body += png
    return out + body


def make_icns(entries):
    body = b"".join(t + struct.pack(">I", len(d) + 8) + d for t, d in entries)
    return b"icns" + struct.pack(">I", len(body) + 8) + body


def main():
    w, h, px = read_png(SRC)
    planes = premultiply(w, h, px)
    # Losslessly re-encode the source if that is smaller.
    reenc = write_png(w, h, px)
    if len(reenc) < os.path.getsize(SRC):
        open(SRC, "wb").write(reenc)

    cache = {}

    def sized(s):
        if s not in cache:
            cache[s] = icon(planes, w, h, s)
        return cache[s]

    outputs = {}
    outputs[os.path.join(ICON, "rabbithole-128.png")] = sized(128)
    ico_images = [(s, sized(s)) for s in (16, 24, 32, 48, 64, 128, 256)]
    outputs[os.path.join(ICON, "rabbithole.ico")] = make_ico(ico_images)
    outputs[os.path.join(ICON, "rabbithole.res")] = make_res(ico_images, None)
    outputs[os.path.join(ICON, "rabbithole.icns")] = make_icns([
        (b"ic07", sized(128)), (b"ic08", sized(256)), (b"ic09", sized(512)), (b"ic10", sized(1024)),
        (b"ic11", sized(32)), (b"ic12", sized(64)), (b"ic13", sized(256)), (b"ic14", sized(512)),
    ])
    outputs[os.path.join(ICON, "rabbithole-256.png")] = sized(256)

    # Android adaptive foreground: 108dp layer at 4x, 435 source px = 33dp.
    fg = 432
    span = CONTENT_RADIUS * 108.0 / 33.0
    x0 = CENTER - span / 2
    res = resample(planes, w, h, x0, x0, span, fg)
    scale = span / fg
    r_out = DISC_RADIUS / scale
    c = fg / 2.0

    def disc(i, j):
        d = ((i + 0.5 - c) ** 2 + (j + 0.5 - c) ** 2) ** 0.5
        return max(0.0, min(1.0, r_out - d + 0.5))

    outputs[FG] = write_png(fg, fg, to_rgba(res, fg, disc))

    for path, data in outputs.items():
        open(path, "wb").write(data)
        print("%8d  %s" % (len(data), os.path.relpath(path, ROOT)))


if __name__ == "__main__":
    main()
