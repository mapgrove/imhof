# imhof

**[Live demo](https://mapgrove.github.io/imhof/)** · [On a basemap](https://mapgrove.github.io/imhof/overlay.html)

**Vector hillshade tiles from any DEM.** imhof turns elevation data into a few flat shadow and highlight
levels, stored as polygons in Mapbox Vector Tiles (MVT) or MapLibre Tiles (MLT). A map style fills them with low opacity, giving the
stepped terrain shading of many map apps. Colours and strength can be changed in the style at any zoom,
with no raster hillshade and no rebuild.

Named after Eduard Imhof (1895–1986), whose *Cartographic Relief Presentation* set the standard for
shaded relief.

![imhof demo: Seoraksan in flat green steps, with the colour editor](docs/images/demo.jpg)

## Why vector

| | imhof (vector) | raster hillshade |
|---|---|---|
| Colour, opacity, dark mode | a style change, per level | a new tileset, or fixed grey |
| High-DPI screens | sharp edges at any pixel ratio | blurry unless you ship @2x tiles |
| Download (7 demo areas, z12) | 6.6 KB per tile, gzipped | 75.6 KB per Terrarium DEM tile, for MapLibre's client-side hillshade |
| Look | a few flat steps, like map apps | continuous tone |

The sizes are measured on the demo build: all z12 imhof tiles against the z12 Terrarium PNGs they were
made from. imhof does not replace continuous-tone relief: it gives the calm, stepped look and keeps it
cheap to restyle.

![imhof under a basemap (left) next to MapLibre's raster hillshade (right)](docs/images/compare.jpg)

## Install

imhof is not on crates.io yet. Install the CLI from Git, or build from a clone:

```bash
cargo install --git https://github.com/mapgrove/imhof --tag v0.4.0 imhof-cli
```

## Quick start

```bash
cargo build --release
./target/release/imhof build --bbox 128.2,37.6,128.75,38.25 --minzoom 8 --maxzoom 13 -o demo/tiles
python3 demo/serve.py 8769   # then open http://localhost:8769
```

`demo/style.json` shows per-zoom settings, such as raising the vertical exaggeration at low zooms.

## Demo

The [live demo](https://mapgrove.github.io/imhof/) has two pages:
- [`index.html`](https://mapgrove.github.io/imhof/): imhof tiles alone, with tile sizes per zoom,
  tile boundaries and level outlines. Switches between MVT and MLT, and between the tile folder and
  the PMTiles archives.
- [`overlay.html`](https://mapgrove.github.io/imhof/overlay.html): imhof under a basemap, next to raster
  hillshade.

Both have a colour editor: presets (flat green, paper, Imhof Swiss, sepia, night, neutral for
basemaps), a colour and opacity for the broadest and the narrowest level of each class, and
**Copy style JSON**, which copies the MapLibre layers for your own style. Nothing is rebuilt; only
paint properties change.

The demo can also show seven real mountain areas: Seoraksan–Odaesan, Everest, the Matterhorn,
Mount Fuji, Denali, Kilimanjaro and Torres del Paine (`demo/areas.json`). Run `python3 demo/fetch_dem.py` to download their
Terrarium z12 tiles into `demo/dem/` (about 50 MB, not in git), then `demo/build.sh`. It
passes one `--bbox` per area; `imhof build` takes any number of them.

`demo/overlay.html` slots imhof's layers under the roads, water and labels of an
[OpenFreeMap](https://openfreemap.org) basemap. A swipe divider compares them with MapLibre's raster
hillshade, which loads the same Terrarium DEM straight from AWS.

The [Demo workflow](.github/workflows/pages.yml) runs on every push to `main`: it downloads the DEM
(cached between runs), builds the tiles and deploys `demo/` to GitHub Pages. Neither DEM nor tiles
are in the repository.

Elevation data: [Terrain Tiles](https://registry.opendata.aws/terrain-tiles/) on AWS Open Data,
which combines SRTM, GMTED, ETOPO1 and national datasets. See their
[attribution list](https://github.com/tilezen/joerd/blob/master/docs/attribution.md).

`--dem synthetic` (the default) draws procedural mountains, so the demo needs no downloads. Real terrain
comes from a PMTiles archive or a folder of tiles, both in the Terrarium encoding.

**An archive**, such as [Mapterhorn](https://mapterhorn.com/data-access/)'s: the world at zooms 0 to 12 in
one file, with 512-pixel WebP tiles. Cut out an area with the
[pmtiles](https://github.com/protomaps/go-pmtiles) tool, then build from it:

```bash
pmtiles extract https://download.mapterhorn.com/planet.pmtiles dem.pmtiles --bbox=7.3,45.7,8.0,46.2
imhof build --dem pmtiles:dem.pmtiles --bbox=7.4,45.8,7.9,46.1 --minzoom 5 --maxzoom 13 -o tiles
```

- Every zoom is read from the archive's own tiles. A 512-pixel tile holds the detail of the next zoom, so
  zooms up to 13 use what the z12 tiles have; higher ones are interpolated.
- Tiles for zooms up to 12 need the archive up to z11 only (`pmtiles extract --maxzoom=11`): 92 GB instead
  of 356 GB for the world.
- Extract a slightly larger area than you build, so that shading at the edge sees the terrain beyond.
- Where an archive reaches further in some places than in others, name a zoom it has everywhere:
  `--dem pmtiles:dem.pmtiles@12`.
- WebP and PNG tiles of 256, 512 or more pixels work.

**A folder** of 256-pixel PNG tiles (`{z}/{x}/{y}.png`), as in the AWS `elevation-tiles-prod/terrarium` set:

```bash
imhof build --dem terrarium:./dem@12 --bbox ... --minzoom 8 --maxzoom 14 -o tiles
```

Zooms below the DEM's zoom are averaged from it, zooms above are interpolated.

**Credit**: most elevation data asks for attribution. An archive's own is copied into the output's metadata;
for a folder, pass it with `--attribution "..."`. A DEM tile that cannot be read stops the build.

### Large areas

An archive is ready for any area. With a folder, for a country or more, store the averaged DEM once before
building:

```bash
imhof overviews --dem terrarium:./dem@12   # writes ./dem/12-overviews/{z}/{x}/{y}.png
imhof build --dem terrarium:./dem@12 --bbox ... --minzoom 0 --maxzoom 12 -o tiles
```

`build` finds the overviews by itself and gives the same tiles as without them. Without overviews it
averages in memory, reading the DEM again for each low zoom once the area outgrows the cache. The
overviews take about a third as many files as the DEM. Run the command again when DEM tiles are added
or removed (`build` checks this) or replaced (it cannot tell).

The whole world is `--bbox=-180,-85.06,180,85.06`. Slopes average out as you zoom out, so exaggerate
them more at each lower zoom, for example:

```json
{ "zooms": { "0-1": { "z_factor": 30 }, "2-3": { "z_factor": 16 }, "4-5": { "z_factor": 8 },
             "6": { "z_factor": 5 }, "7": { "z_factor": 3.5 } } }
```

With these settings and the z7 Terrarium tiles (16,384 files, 0.7 GB), zooms 0 to 7 of the world take
16 seconds on an 8-core laptop, after 10 seconds for the overviews, and give a 22 MB archive.

`build` shows how many tiles are done and about how long the rest will take: in a terminal as one
updating line, in a log once a minute. If it is interrupted, run the same command again and it
continues after the last finished batch of 4,096 tiles. The record of finished tiles is
`<output>.part.log`, or `.imhof-build` in an output folder, until the build is complete. With other
settings, DEM tiles or another imhof version `build` stops instead of mixing the two; `--restart` starts
over. DEM tiles replaced under the same name are not noticed.

Decoded DEM tiles share a 512 MB cache; `--cache-mb` changes its size.

## Output formats

`--format` picks the tile encoding: `mvt` (the default), `mlt`, or `mvt,mlt` for both side by side in
the same folder (`{z}/{x}/{y}.mvt` and `{z}/{x}/{y}.mlt`). Each tile is built once and then encoded in
every format, so both hold exactly the same polygons, ids and properties.

```bash
imhof build --dem terrarium:./dem@12 --bbox ... --format mvt,mlt -o tiles
```

MLT ([MapLibre Tile](https://github.com/maplibre/maplibre-tile-spec)) is written with the reference
Rust encoder, [`mlt-core`](https://crates.io/crates/mlt-core), in its MapLibre GL JS profile. MapLibre
GL JS 5.12+ and MapLibre Native read it; tell the source with `encoding: 'mlt'`:

```js
map.addSource('imhof', { type: 'vector', encoding: 'mlt', tiles: ['https://…/{z}/{x}/{y}.mlt'] });
```

`metadata.json` points at the first format and lists all of them under `formats`.

### PMTiles

An output path ending in `.pmtiles` writes one [PMTiles v3](https://github.com/protomaps/PMTiles)
archive instead of a folder: every tile in one file, which a map reads with HTTP range requests.
An archive holds one format, so pass `--format mvt` or `--format mlt`.

```bash
imhof build --dem terrarium:./dem@12 --bbox ... --format mlt -o hillshade.pmtiles
```

Tiles are gzip-compressed and clustered in tile-id order; identical tiles are stored once, and leaf
directories are added when the root directory would not fit in the first 16 KiB. The tile type is
MVT (`0x01`) or MapLibre Vector Tile (`0x06`). The archive's metadata carries `vector_layers`,
`attribution` and the imhof version; the size table goes to `hillshade.stats.json` next to it.

In MapLibre, use the [pmtiles](https://www.npmjs.com/package/pmtiles) protocol, and say `encoding`
for MLT:

```js
maplibregl.addProtocol('pmtiles', new pmtiles.Protocol().tile);
map.addSource('imhof', { type: 'vector', url: 'pmtiles://https://…/hillshade.pmtiles', encoding: 'mlt' });
```

The demo's archives are read back with the official `pmtiles` library and match the folder build
tile for tile, and a 32,018-tile archive with eight leaf directories reads back the same way. The
server must answer range requests: GitHub Pages and most object stores do, and `demo/serve.py`
does for local use (Python's `http.server` does not).

The demo's MLT tiles are checked against their MVT twins with the official decoders
(`@maplibre/mlt` and `@mapbox/vector-tile`): all 7,693 tiles and 41,591 features match in ids,
properties and every coordinate.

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

## Styling

One fill layer per class is enough. With the stacked encoding, the same low opacity on every level
already darkens the steps:

```js
{ id: 'imhof-shadow', type: 'fill', source: 'imhof', 'source-layer': 'hillshade',
  filter: ['==', ['get', 'class'], 'shadow'],
  paint: { 'fill-color': '#2b6b31', 'fill-opacity': 0.12 } }
```

To give each level its own colour and opacity, interpolate on `level`. Here the shadow runs from
green on the broadest level to a deep green on the narrowest (with four shadow levels, `level` is 0–3):

```js
paint: {
  'fill-color':   ['interpolate', ['linear'], ['get', 'level'], 0, '#2b6b31', 3, '#1f4f25'],
  'fill-opacity': ['interpolate', ['linear'], ['get', 'level'], 0, 0.12, 3, 0.14],
}
```

On a basemap, add the imhof layers below the first road, water or label layer, so they shade the land
cover but nothing drawn on top of it:

```js
const before = map.getStyle().layers.find(l => l.type === 'symbol' || /water|road|building/.test(l.id))?.id;
map.addLayer(shadowLayer, before);
map.addLayer(highlightLayer, before);
```

Over a coloured basemap, a neutral dark shadow and a white highlight at lower opacity (about 0.1 and
0.15 per level) read better than tinted colours. The demo's **neutral** preset starts there.

## Pipeline

For each tile:
1. Read the tile's DEM window plus a margin from its neighbours, so blur and slope have no seams,
   and flatten what is below `sea_level`.
2. Blur the DEM (Gaussian, `blur` pixels).
3. Compute the hillshade. Flat ground gets `sin(altitude)`.
4. Extract each threshold with marching squares, interpolating between pixels instead of polygonizing
   pixel edges.
5. Drop small rings, simplify (Douglas–Peucker) and optionally smooth (Chaikin).
6. Clip to the tile plus `buffer`, quantize to the tile extent and encode as MVT, MLT or both.

## Configuration

### Preview

`imhof serve` opens a map whose tiles are made as you look at them, with a control for each setting:

```bash
imhof serve --dem pmtiles:dem.pmtiles     # then open http://127.0.0.1:7788/
```

Move the light, change levels or smooth the shapes, and the map redraws at once, with the size of the tiles
on screen next to it. Settings apply to all zooms or to a range you set apart. "Download style.json" gives
the config file for `imhof build --config style.json`; `serve --config style.json` picks it up again. The
tiles are the ones `build` would write.

The page is reachable from your own computer only, and loads MapLibre from unpkg.com. With a `terrarium:`
folder, tiles start four zooms below the DEM's unless `imhof overviews` has run.

### Config file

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
| `sea_level` | 0 | everything below this elevation, in metres, is flat, so the sea floor gets no shading; `null` shades it. Same for all zooms |
| `shadow`, `highlight` | 4 and 2 levels | shade thresholds in 0–1, one level each |
| `blur` | 1.0 | DEM blur in pixels; more gives broader, calmer shapes |
| `simplify` | 0.6 | Douglas–Peucker tolerance in pixels; more gives angular facets and smaller tiles |
| `min_area` | 6 | rings below this many square pixels are dropped |
| `smooth` | 0 | Chaikin passes; 0 keeps the faceted look |
| `extent` | 1024 | tile extent; 256 DEM pixels per tile need no more |
| `buffer` | 4 | pixels of geometry kept beyond the tile edge |
| `encoding` | `stacked` | or `bands` |

## Tile size

`imhof build` prints the tile sizes for every zoom and writes them to `stats.json`. Use `--budget-kb`
to list tiles above a gzipped size. For the seven demo areas (z12 Terrarium DEM, `demo/style.json`),
in both formats:

| zoom | tiles | MVT mean gzip | MLT mean gzip | MVT max gzip | MLT max gzip | vertices per tile |
|---:|---:|---:|---:|---:|---:|---:|
| 8 | 12 | 3.5 KB | 3.2 KB | 8.8 KB | 8.3 KB | 1,760 |
| 9 | 23 | 6.2 KB | 5.8 KB | 17.3 KB | 16.2 KB | 3,177 |
| 10 | 53 | 9.1 KB | 8.5 KB | 20.3 KB | 18.9 KB | 4,878 |
| 11 | 128 | 10.6 KB | 9.9 KB | 20.8 KB | 19.4 KB | 5,709 |
| 12 | 430 | 6.7 KB | 6.2 KB | 14.8 KB | 13.8 KB | 3,536 |
| 13 | 1,480 | 4.0 KB | 3.8 KB | 8.9 KB | 8.3 KB | 2,084 |
| 14 | 5,567 | 2.2 KB | 2.1 KB | 5.3 KB | 5.0 KB | 1,086 |

MLT comes out about 5–8% smaller after gzip. The layer holds few, large polygons, so MLT's column
encodings have little to work with; the gain grows with layers of many small features.

Tiles at and above the DEM's zoom get smaller, because the DEM has no finer detail to add. Tiles
over sea or flat ground are left out.

These settings control tile size most:
- `simplify` and `min_area`: how many vertices and rings each tile keeps.
- The number of levels: each level is one more set of overlapping rings.
- `extent`: shorter coordinate deltas at 1024 than at 4096.

## Known limitations

- Land below sea level, such as the shores of the Dead Sea, is flat like the sea: elevation alone does not
  tell them apart. Set `sea_level` lower, or to `null`, for such areas.
- The largest build so far is the world at zooms 0 to 7. Higher zooms are not tested at that scale.
- Very steep terrain, such as Everest at z12, fills large areas with the darkest level. Lower
  `z_factor` or move the shadow thresholds for such areas with a zoom override.
- Input is Terrarium tiles, in a folder or a PMTiles archive on disk, or the synthetic source. GeoTIFF and
  Mapbox Terrain-RGB are not read yet, nor archives over HTTP.
- A PMTiles build needs free disk space for twice the archive: tiles wait in `<output>.part` until the
  directories in front of them can be written.
- Rings are not repaired after quantization; at very high `simplify` a ring can self-intersect.

## Status and roadmap

This is an early version.
- [x] Core pipeline, MVT encoder, CLI, Terrarium and synthetic sources, MapLibre demo
- [x] MLT (MapLibre Tile) output alongside MVT
- [x] PMTiles archives, as output and as elevation input
- [x] Whole-world builds: DEM overviews, no sea floor, progress, and continuing after an interruption
- [x] Demo on GitHub Pages, with a colour editor and a basemap comparison
- [x] Live preview of the settings in the browser
- [ ] Repair rings that self-intersect after quantization
- [ ] WASM build for building tiles in the browser
- [ ] Landcover masks (shade only forest, or tint by class)
- [x] Demo on real terrain: seven mountain areas worldwide

## Versioning

imhof follows [Semantic Versioning](https://semver.org). Before 1.0, a minor release (0.x) may change
the tile schema, the configuration or the CLI; [CHANGELOG.md](CHANGELOG.md) says what changed and how
to update a style. Each release is a Git tag, `vX.Y.Z`, with a GitHub release. The `generator` field
in `metadata.json` records the version that built a tileset.

## License

BSD-3-Clause
