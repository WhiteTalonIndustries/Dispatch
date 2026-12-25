#!/usr/bin/env python3
"""Build data/basemap.bin from Natural Earth 1:50m data (public domain, naturalearthdata.com).

    python3 crates/dispatch-gui/gen/basemap.py FOLDER crates/dispatch-gui/data/basemap.bin

FOLDER holds ne_50m_{coastline,lakes,admin_0_boundary_lines_land,admin_1_states_provinces_lines,
populated_places_simple}.json: the .geojson files of github.com/nvkelso/natural-earth-vector.

Little-endian: "DMAP" u8 version; u32 lines, each u8 layer, u16 points, (i16 lon, i16 lat)...;
u16 places, each i16 lon, i16 lat, u8 rank, u8 length, UTF-8 name. lon = v/32767*180,
lat = v/32767*90.
"""
import json
import pathlib
import struct
import sys

LAYERS = ["coastline", "lakes", "admin_0_boundary_lines_land", "admin_1_states_provinces_lines"]


def features(folder, name):
    p = pathlib.Path(folder) / f"ne_50m_{name}.json"
    return json.loads(p.read_text(encoding="utf-8"))["features"]


def lines(g):
    """Every line or ring of a geometry."""
    if g is None:
        return
    c, t = g["coordinates"], g["type"]
    if t == "LineString":
        yield c
    elif t in ("MultiLineString", "Polygon"):
        yield from c
    elif t == "MultiPolygon":
        for p in c:
            yield from p


def fix(lon, lat):
    q = lambda v, m: max(-32767, min(32767, round(v / m * 32767)))
    return q(lon, 180), q(lat, 90)


def main():
    src, out = sys.argv[1:]
    body, n = b"", 0
    for layer, name in enumerate(LAYERS):
        n0 = n
        for f in features(src, name):
            for line in lines(f["geometry"]):
                pts = []
                for c in line:
                    p = fix(c[0], c[1])
                    if not pts or p != pts[-1]:
                        pts.append(p)
                if len(pts) < 2:
                    continue
                assert len(pts) < 65536
                body += struct.pack("<BH", layer, len(pts))
                body += b"".join(struct.pack("<hh", *p) for p in pts)
                n += 1
        print(name, n - n0, "lines")
    places = [(f["properties"], f["geometry"]["coordinates"]) for f in features(src, "populated_places_simple")]
    places.sort(key=lambda p: (-p[0]["pop_max"], p[0]["name"]))
    tail = struct.pack("<H", len(places))
    for p, c in places:
        name = p["name"].encode("utf-8")
        assert len(name) < 256
        tail += struct.pack("<hhBB", *fix(c[0], c[1]), p["scalerank"], len(name)) + name
    data = b"DMAP\x01" + struct.pack("<I", n) + body + tail
    pathlib.Path(out).write_bytes(data)
    print(len(places), "places;", len(data), "bytes")


main()
