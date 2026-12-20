#!/usr/bin/env python3
"""Download the Terrarium DEM tiles the demo needs into demo/dem/{z}/{x}/{y}.png.

Reads the areas from demo/areas.json and adds one tile of margin around each, so blur and
slope at the area's edge see real terrain. Tiles already on disk are skipped.
Source: Terrain Tiles on AWS Open Data (https://registry.opendata.aws/terrain-tiles/).
"""

import json
import math
import sys
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ZOOM = 12
URL = "https://s3.amazonaws.com/elevation-tiles-prod/terrarium/{z}/{x}/{y}.png"
DEMO = Path(__file__).resolve().parent


def tile_x(lon: float, n: int) -> int:
    return int((lon + 180) / 360 * n)


def tile_y(lat: float, n: int) -> int:
    r = math.radians(lat)
    return int((1 - math.log(math.tan(r) + 1 / math.cos(r)) / math.pi) / 2 * n)


def wanted() -> list[tuple[int, int]]:
    n = 2**ZOOM
    tiles = set()
    for area in json.loads((DEMO / "areas.json").read_text()):
        w, s, e, north = area["bbox"]
        for x in range(tile_x(w, n) - 1, tile_x(e, n) + 2):
            for y in range(tile_y(north, n) - 1, tile_y(s, n) + 2):
                tiles.add((x % n, min(max(y, 0), n - 1)))
    return sorted(tiles)


def fetch(xy: tuple[int, int]) -> int:
    x, y = xy
    out = DEMO / "dem" / str(ZOOM) / str(x) / f"{y}.png"
    if out.exists():
        return 0
    req = urllib.request.Request(URL.format(z=ZOOM, x=x, y=y), headers={"User-Agent": "imhof-demo"})
    with urllib.request.urlopen(req, timeout=60) as r:
        data = r.read()
    if not data.startswith(b"\x89PNG"):
        raise RuntimeError(f"{x}/{y} is not a PNG")
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = out.with_suffix(".part")
    tmp.write_bytes(data)
    tmp.replace(out)
    return len(data)


def main() -> int:
    tiles = wanted()
    with ThreadPoolExecutor(max_workers=8) as pool:
        sizes = list(pool.map(fetch, tiles))
    got = [s for s in sizes if s]
    print(f"{len(tiles)} tiles needed, {len(got)} downloaded ({sum(got) / 1e6:.1f} MB), {len(tiles) - len(got)} already present")
    return 0


if __name__ == "__main__":
    sys.exit(main())
