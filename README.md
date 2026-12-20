# imhof

**[Live demo](https://mapgrove.github.io/imhof/)** · [On a basemap](https://mapgrove.github.io/imhof/overlay.html)

**Vector hillshade tiles from any DEM.** imhof turns elevation data into a few flat shadow and highlight
levels, stored as polygons in Mapbox Vector Tiles. A map style fills them with low opacity, giving the
stepped terrain shading of many map apps. Colours and strength can be changed in the style at any zoom,
with no raster hillshade and no rebuild.

Named after Eduard Imhof (1895–1986), whose *Cartographic Relief Presentation* set the standard for
shaded relief.

## Quick start

```bash
cargo build --release
./target/release/imhof build --bbox 128.2,37.6,128.75,38.25 --minzoom 8 --maxzoom 13 -o demo/tiles
python3 -m http.server 8769 --directory demo   # then open http://localhost:8769
```

`demo/style.json` shows per-zoom settings, such as raising the vertical exaggeration at low zooms.

The demo page can also show seven real mountain areas: Seoraksan–Odaesan, Everest, the Matterhorn,
Mount Fuji, Denali, Kilimanjaro and Torres del Paine (`demo/areas.json`). Run `python3 demo/fetch_dem.py` to download their
Terrarium z12 tiles into `demo/dem/` (about 50 MB, not in git), then `demo/build.sh`. It
passes one `--bbox` per area; `imhof build` takes any number of them.

`demo/overlay.html` shows the tiles in use. imhof's layers are slotted under the roads, water and
labels of an [OpenFreeMap](https://openfreemap.org) basemap. A swipe divider compares them with
MapLibre's raster hillshade, which loads the same Terrarium DEM straight from AWS.

Elevation data: [Terrain Tiles](https://registry.opendata.aws/terrain-tiles/) on AWS Open Data,
which combines SRTM, GMTED, ETOPO1 and national datasets. See their
[attribution list](https://github.com/tilezen/joerd/blob/master/docs/attribution.md).

`--dem synthetic` (the default) draws procedural mountains, so the demo needs no downloads. For real
terrain, point imhof at a folder of Terrarium PNG tiles (`{z}/{x}/{y}.png`, as in the AWS
`elevation-tiles-prod/terrarium` set):

```bash
imhof build --dem terrarium:./dem@12 --bbox ... --minzoom 8 --maxzoom 14 -o tiles
```

Zooms below the DEM's zoom are averaged from it, zooms above are interpolated.

## What a tile holds

One layer, `hillshade`, with one feature per level:

| property | values |
|---|---|
| `class` | `shadow` or `highlight` |
| `level` | `0` for the broadest (faintest) level, then 1, 2, … |

With the default **stacked** encoding, shadow level `k` covers everywhere at least as dark as threshold
`k`. Levels overlap, so drawing every level with the same low opacity builds up the darker steps, and no
hairline gaps can appear between bands. The **bands** encoding stores only the band between thresholds,
for comparison.

```js
{ id: 'shadow', type: 'fill', source: 'imhof', 'source-layer': 'hillshade',
  filter: ['==', ['get', 'class'], 'shadow'],
  paint: { 'fill-color': '#2b6b31', 'fill-opacity': 0.13 } }
```

## Pipeline

For each tile:
1. Read the tile's DEM window plus a margin from its neighbours, so blur and slope have no seams.
2. Blur the DEM (Gaussian, `blur` pixels).
3. Compute the hillshade. Flat ground gets `sin(altitude)`.
4. Extract each threshold with marching squares, interpolating between pixels instead of polygonizing
   pixel edges.
5. Drop small rings, simplify (Douglas–Peucker) and optionally smooth (Chaikin).
6. Clip to the tile plus `buffer`, quantize to the MVT extent and encode.

## Configuration

`imhof config` prints the defaults. Any setting can be overridden for a zoom or a zoom range:

```json
{
  "shadow": [0.64, 0.52, 0.38, 0.22],
  "highlight": [0.8, 0.9],
  "blur": 1.0,
  "simplify": 0.6,
  "zooms": {
    "0-9": { "z_factor": 2.5, "simplify": 1.0, "min_area": 12 },
    "14-16": { "blur": 0.6, "smooth": 1 }
  }
}
```

| setting | default | effect |
|---|---|---|
| `azimuth`, `altitude` | 315, 45 | light direction and height, in degrees |
| `z_factor` | 1 | vertical exaggeration; raise it at low zooms |
| `shadow`, `highlight` | 4 and 2 levels | shade thresholds in 0–1, one level each |
| `blur` | 1.0 | DEM blur in pixels; more gives broader, calmer shapes |
| `simplify` | 0.6 | Douglas–Peucker tolerance in pixels; more gives angular facets and smaller tiles |
| `min_area` | 6 | rings below this many square pixels are dropped |
| `smooth` | 0 | Chaikin passes; 0 keeps the faceted look |
| `extent` | 1024 | MVT extent; 256 DEM pixels per tile need no more |
| `buffer` | 4 | pixels of geometry kept beyond the tile edge |
| `encoding` | `stacked` | or `bands` |

## Tile size

`imhof build` prints the tile sizes for every zoom and writes them to `stats.json`. Use `--budget-kb`
to list tiles above a gzipped size. For Seoraksan to Odaesan (z12 Terrarium DEM, `demo/style.json`):

| zoom | tiles | mean gzip | max gzip | vertices per tile |
|---:|---:|---:|---:|---:|
| 8 | 2 | 2.7 KB | 3.7 KB | 1,294 |
| 10 | 9 | 11.0 KB | 20.3 KB | 5,807 |
| 11 | 19 | 16.3 KB | 20.8 KB | 8,646 |
| 12 | 68 | 11.0 KB | 14.4 KB | 5,804 |
| 13 | 243 | 6.7 KB | 8.7 KB | 3,476 |
| 14 | 921 | 3.5 KB | 5.0 KB | 1,744 |

Tiles at and above the DEM's zoom get smaller, because the DEM has no finer detail to add. Tiles
over sea or flat ground are left out.

These settings control tile size most:
- `simplify` and `min_area`: how many vertices and rings each tile keeps.
- The number of levels: each level is one more set of overlapping rings.
- `extent`: shorter coordinate deltas at 1024 than at 4096.

## Status and roadmap

This is an early version.
- [x] Core pipeline, MVT encoder, CLI, Terrarium and synthetic sources, MapLibre demo
- [ ] MLT (MapLibre Tile) output alongside MVT
- [ ] PMTiles output
- [ ] Repair rings that self-intersect after quantization
- [ ] WASM build for building tiles in the browser
- [ ] Landcover masks (shade only forest, or tint by class)
- [x] Demo on real terrain: seven mountain areas worldwide

## License

BSD-3-Clause
