# Changelog

All notable changes to imhof are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org). Before 1.0, a minor version may change the tile schema.

## [Unreleased]

## [0.5.0] - 2026-12-22

### Added
- `--dem pmtiles:FILE[@MAXZOOM]` reads Terrarium WebP or PNG tiles of 256, 512 or more pixels from a PMTiles
  archive, such as [Mapterhorn](https://mapterhorn.com)'s world. Low zooms come from the archive's own tiles.
- `imhof serve` shows the hillshade on a map in the browser and redraws it while you change light, levels and
  shapes, for all zooms or a range of them. The result downloads as a config file for `imhof build`.
- `--attribution`: credit for the elevation data in the output's metadata.
- Library: `TerrariumPmtiles`, `pmtiles::PmtilesReader` and `DemSource::failure`.

### Changed
- Config values that make no sense, such as `"extent": 0` or `"smooth": 200`, are refused.
- A DEM tile that cannot be read stops the build. It used to count as sea level.

### Fixed
- PMTiles output always credited the AWS Terrain Tiles, whatever the elevation source, and folder output
  credited nobody. Both now carry the credit of a `pmtiles:` source or of `--attribution`; for a
  `terrarium:` folder, pass it yourself.

## [0.4.0] - 2026-12-22

### Added
- `imhof overviews --dem terrarium:DIR@ZOOM` stores the DEM averaged for every lower zoom in
  `DIR/ZOOM-overviews`. `imhof build` reads them from there, and stops if DEM tiles were added or
  removed since. Tiles are the same with or without them.
- `--cache-mb`: memory for decoded DEM tiles (512 MB by default).
- An interrupted `imhof build` continues when the same command is run again; `--restart` starts over.
  Two builds of the same output at once are refused.
- `imhof build` shows progress and the time left.
- Library: `PmtilesWriter::add_spooled` and `spooled`, to continue a spool; `TerrariumDir::fingerprint`.
- `sea_level` setting: everything below it is flat. The world at zooms 0-7 has 7,523 tiles instead of
  17,418 with the sea floor.

### Changed
- **The sea floor is no longer shaded**: `sea_level` is 0 by default, which also flattens land below sea
  level. Set it to `null` to shade both as before.
- PMTiles builds keep tile data on disk, in `<output>.part`, instead of in memory; 32 bytes per tile
  stay in memory. The file is deleted at the end.
- `imhof build` works through each zoom in batches, so memory no longer grows with the tile count
  beyond a few bytes per tile.
- Library: `PmtilesWriter::with_spool` takes a file for the tile data; `new` still keeps it in memory.
  `add_gzipped` borrows the bytes and returns an `io::Result`.
- Low zooms build much faster: each zoom is averaged from the one above it instead of from every DEM
  pixel. The demo areas at z5-8 take 0.1 s instead of 33 s.
- Decoded DEM tiles are shared between threads, and tiles are built in Hilbert order so that
  neighbours reuse them. z14 of the demo areas takes about half the time.
- Averaged elevations are rounded to 1/256 m, the precision of Terrarium. This moves a few
  vertices at zooms below the DEM's.
- `--dem terrarium:` stops with an error when the folder has no tiles.
- Library: `TerrariumDir` is in `imhof::terrarium`, still re-exported at the crate root. Its fields
  are private: use `new`, `with_cache_bytes`, `with_stored_overviews` and `zoom()`.
- Library: `shade::hillshade` takes the ground size of a cell per row.

### Fixed
- Shading no longer breaks off at tile edges between latitudes at low zooms. The ground size of a pixel
  was taken from the middle of each tile; now each row has its own. Vertices move slightly at all zooms.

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

[Unreleased]: https://github.com/mapgrove/imhof/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/mapgrove/imhof/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/mapgrove/imhof/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/mapgrove/imhof/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/mapgrove/imhof/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mapgrove/imhof/releases/tag/v0.1.0
