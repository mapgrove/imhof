# Changelog

All notable changes to imhof are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org). Before 1.0, a minor version may change the tile schema.

## [Unreleased]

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

[Unreleased]: https://github.com/mapgrove/imhof/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/mapgrove/imhof/releases/tag/v0.1.0
