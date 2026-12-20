#!/bin/sh
# Builds the demo tiles for every area in demo/areas.json.
# Needs Terrarium z12 PNG tiles in demo/dem/12 (see README).
set -e
cd "$(dirname "$0")/.."
BBOXES=$(python3 -c 'import json; print(" ".join("--bbox=" + ",".join(map(str, a["bbox"])) for a in json.load(open("demo/areas.json"))))')
cargo run --release -q -p imhof-cli -- build --dem terrarium:demo/dem@12 --config demo/style.json \
  --minzoom 8 --maxzoom 14 --format mvt,mlt -o demo/tiles $BBOXES
