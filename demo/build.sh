#!/bin/sh
# Builds the demo tiles for every area in demo/areas.json.
# Needs Terrarium z12 PNG tiles in demo/dem/12 (see README).
set -e
cd "$(dirname "$0")/.."
BBOXES=$(python3 -c 'import json; print(" ".join("--bbox=" + ",".join(map(str, a["bbox"])) for a in json.load(open("demo/areas.json"))))')
credit='Elevation: <a href="https://registry.opendata.aws/terrain-tiles/">Terrain Tiles</a>'
cargo run --release -q -p imhof-cli -- build --dem terrarium:demo/dem@12 --config demo/style.json \
  --attribution "$credit" \
  --minzoom 8 --maxzoom 14 --format mvt,mlt -o demo/tiles $BBOXES
# The same tiles as single PMTiles archives, one per format.
for f in mvt mlt; do
  cargo run --release -q -p imhof-cli -- build --dem terrarium:demo/dem@12 --config demo/style.json \
  --attribution "$credit" \
    --minzoom 8 --maxzoom 14 --format $f -o demo/tiles/hillshade-$f.pmtiles $BBOXES | tail -1
done
