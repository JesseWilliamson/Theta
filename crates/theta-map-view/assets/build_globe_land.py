"""Build the vendored Natural Earth 1:110m globe mesh (Python 3; shapely==2.1.2).
Run with source GeoJSON and destination file as arguments; no network access used.
"""
import hashlib
import json
import struct
import sys
from pathlib import Path

from shapely import box, constrained_delaunay_triangles, make_valid
from shapely.geometry import shape

source = Path(sys.argv[1]).read_bytes()
assert hashlib.sha256(source).hexdigest() == "9e0729ee253ca7d7a5c4ae9395fb1902264c5377c52e224d13dd85010e2835d9"
land = [make_valid(shape(f["geometry"])) for f in json.loads(source)["features"]]
points = {}
tris = []

def pieces(g):
    if g.geom_type == "Polygon":
        yield g
    elif hasattr(g, "geoms"):
        for p in g.geoms:
            yield from pieces(p)

# Clipping into cells keeps even the continent interiors finely enough tessellated
# that a triangle always approximates the curved sphere, instead of bridging a sea.
for lon in range(-180, 180, 4):
    for lat in range(-90, 90, 4):
        cell = box(lon, lat, lon + 4, lat + 4)
        for coast in land:
            if not cell.intersects(coast):
                continue
            for patch in pieces(cell.intersection(coast)):
                for tri in constrained_delaunay_triangles(patch).geoms:
                    ids = []
                    for x, y in list(tri.exterior.coords)[:3]:
                        xy = (round(x * 100), round(y * 100))
                        ids.append(points.setdefault(xy, len(points)))
                    if len(set(ids)) == 3:
                        tris.append(tuple(ids))
assert len(points) < 65536
data = struct.pack("<I", len(points))
data += b"".join(struct.pack("<hh", *point) for point in points)
data += b"".join(struct.pack("<HHH", *tri) for tri in sorted(set(tuple(sorted(t)) for t in tris)))
Path(sys.argv[2]).write_bytes(data)
print(f"{len(points)} vertices, {len(tris)} triangles, {len(data)} bytes")
