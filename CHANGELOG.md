# Changelog

All notable changes to imhof are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org). Before 1.0, a minor version may change the tile schema.

## [Unreleased]

## [0.3.0] - 2026-12-20

### Added
- PMTiles v3 output: `imhof build -o hillshade.pmtiles` writes one archive (MVT or MLT tiles,
  gzip-compressed, clustered, deduplicated, with leaf directories when needed) and
  `hillshade.stats.json` next to it. Library: `imhof::pmtiles::PmtilesWriter`.
- Demo: PMTiles archives in both formats and a Folder/PMTiles switch; `demo/serve.py`, a local
  server that answers range requests.

## [0.2.0] - 2026-12-20

### Added
- MLT (MapLibre Tile) output, written with the reference encoder `mlt-core` 0.29 in its MapLibre
  GL JS profile. Same layer, features, ids and properties as the MVT output.
- `imhof build --format mvt|mlt|mvt,mlt`. With both, each tile is built once and written in both
  encodings side by side. `metadata.json` gains `encoding` and `formats`; `stats.json` rows gain
  `format`.
- Library: `render_levels` and `Levels::encode` to build a tile once and encode it in any
  `TileFormat`, and `render_tile_as`.
- Demo: an MVT/MLT switch and per-format tile sizes; the Pages build writes both formats.

### Changed
- The demo pages use MapLibre GL JS 5.24.2 (was 4.7.1), which reads MLT.

## [0.1.0] - 2026-12-20

First release.

### Added
- Vector hillshade pipeline: DEM window with neighbour margin, Gaussian blur, hillshade, marching
  squares per threshold, Douglas–Peucker and optional Chaikin smoothing, clipping and quantization.
- MVT encoder with one layer, `hillshade`, and one polygon feature per level with the properties
  `class` (`shadow` or `highlight`) and `level` (0 for the broadest).
- Stacked (default) and bands encodings.
- JSON configuration with overrides per zoom or zoom range.
- DEM sources: Terrarium PNG tiles (`terrarium:DIR@ZOOM`) and a synthetic terrain for trying imhof
  without downloads.
- `imhof build`: any number of `--bbox` areas, parallel rendering, `metadata.json` (TileJSON 3.0.0),
  `stats.json` and a per-zoom tile size table, with `--budget-kb` to list oversized tiles.
- `imhof config` to print the default configuration.
- Demo on GitHub Pages: seven mountain areas, a colour editor with presets and per-level colours, and
  a page comparing imhof on an OpenFreeMap basemap with raster hillshade.

[Unreleased]: https://github.com/mapgrove/imhof/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/mapgrove/imhof/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/mapgrove/imhof/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mapgrove/imhof/releases/tag/v0.1.0
