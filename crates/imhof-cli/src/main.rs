use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use imhof::pmtiles::{self, Archive, PmtilesWriter};
use imhof::terrarium::OverviewState;
use imhof::{render_levels, Config, DemSource, Synthetic, TerrariumDir, TileFormat, TileId};
use rayon::prelude::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "imhof",
    version,
    about = "Vector hillshade tiles (MVT or MLT) from any DEM"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build a folder of {z}/{x}/{y}.mvt or .mlt tiles, or one .pmtiles archive, for an area.
    Build(Build),
    /// Store the DEM averaged for every zoom below its own, so builds at low zooms start fast.
    /// `build` picks the result up by itself.
    Overviews(Overviews),
    /// Print the default style as JSON, to copy into a config file.
    Config,
}

#[derive(clap::Args)]
struct Overviews {
    /// Elevation source: `terrarium:DIR@ZOOM`. Overviews go to DIR/ZOOM-overviews.
    #[arg(long)]
    dem: String,
    /// Memory for decoded DEM tiles, in megabytes.
    #[arg(long, default_value_t = 512)]
    cache_mb: usize,
}

#[derive(clap::Args)]
struct Build {
    /// Elevation source: `synthetic[:SEED]`, or `terrarium:DIR@ZOOM` for Terrarium PNG tiles.
    #[arg(long, default_value = "synthetic")]
    dem: String,
    /// Area as minlon,minlat,maxlon,maxlat. Repeat for several areas.
    #[arg(
        long,
        value_delimiter = ',',
        allow_negative_numbers = true,
        required = true
    )]
    bbox: Vec<f64>,
    #[arg(long, default_value_t = 8)]
    minzoom: u8,
    #[arg(long, default_value_t = 12)]
    maxzoom: u8,
    /// Style config (JSON). See `imhof config`.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Output folder, or a file ending in .pmtiles for one PMTiles archive.
    #[arg(long, short)]
    out: PathBuf,
    /// Tile encodings to write, side by side in the same folder: mvt, mlt, or mvt,mlt.
    /// metadata.json points at the first.
    #[arg(long, value_delimiter = ',', default_value = "mvt")]
    format: Vec<Format>,
    /// Report tiles larger than this, in gzipped kilobytes.
    #[arg(long, default_value_t = 100.0)]
    budget_kb: f64,
    /// Memory for decoded DEM tiles, in megabytes.
    #[arg(long, default_value_t = 512)]
    cache_mb: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Format {
    Mvt,
    Mlt,
}

impl From<Format> for TileFormat {
    fn from(f: Format) -> Self {
        match f {
            Format::Mvt => TileFormat::Mvt,
            Format::Mlt => TileFormat::Mlt,
        }
    }
}

/// Tiles rendered before their results are written and counted. Large enough to keep every core
/// busy, small enough to hold in memory.
const BATCH: usize = 4096;

/// One tile in one format. `gzipped` is empty when the tile already went to a folder.
struct Made {
    bytes: usize,
    gzip_bytes: usize,
    vertices: usize,
    gzipped: Vec<u8>,
}

/// Tile sizes of one zoom in one format.
#[derive(Default)]
struct Sizes {
    gzip: Vec<u32>,
    bytes: u64,
    vertices: u64,
    largest: Option<(usize, TileId)>,
    over_budget: usize,
    first_over: Option<TileId>,
}

impl Sizes {
    fn add(&mut self, id: TileId, made: &Made, budget_kb: f64) {
        self.gzip.push(made.gzip_bytes as u32);
        self.bytes += made.bytes as u64;
        self.vertices += made.vertices as u64;
        if self.largest.is_none_or(|(n, _)| made.gzip_bytes >= n) {
            self.largest = Some((made.gzip_bytes, id));
        }
        if made.gzip_bytes as f64 / 1024.0 > budget_kb {
            self.over_budget += 1;
            self.first_over.get_or_insert(id);
        }
    }
}

/// Tile data waiting for the archive to be written: `<archive>.part`, deleted when dropped.
struct Spool(PathBuf);

impl Spool {
    fn create(archive: &Path) -> Result<(Self, std::fs::File)> {
        let mut path = archive.as_os_str().to_owned();
        path.push(".part");
        let path = PathBuf::from(path);
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        Ok((Self(path), file))
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The tiles of zoom `z` in any of the given `(x0, y0, x1, y1)` ranges, once each, along the
/// Hilbert curve: neighbours follow each other, so they share cached DEM tiles, and tiles reach a
/// PMTiles archive in its own order. Holds only a few tiles at a time.
fn tiles_in(ranges: Vec<(u32, u32, u32, u32)>, z: u8) -> impl Iterator<Item = TileId> {
    let mut stack = vec![TileId { z: 0, x: 0, y: 0 }];
    std::iter::from_fn(move || loop {
        let t = stack.pop()?;
        let up = z - t.z;
        let wanted = ranges.iter().any(|&(x0, y0, x1, y1)| {
            (x0 >> up..=x1 >> up).contains(&t.x) && (y0 >> up..=y1 >> up).contains(&t.y)
        });
        if !wanted {
            continue;
        }
        if up == 0 {
            return Some(t);
        }
        let mut children = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| TileId {
            z: t.z + 1,
            x: t.x * 2 + i,
            y: t.y * 2 + j,
        });
        children.sort_unstable_by_key(|&c| std::cmp::Reverse(pmtiles::tile_id(c)));
        stack.extend(children);
    })
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Config => {
            println!("{}", serde_json::to_string_pretty(&Config::default())?);
            Ok(())
        }
        Cmd::Build(b) => build(b),
        Cmd::Overviews(o) => overviews(o),
    }
}

/// The elevation source for a build from `minzoom` up.
fn source(spec: &str, cache_mb: usize, minzoom: u8) -> Result<Box<dyn DemSource>> {
    if let Some(rest) = spec.strip_prefix("synthetic") {
        let seed = rest
            .strip_prefix(':')
            .map(str::parse)
            .transpose()
            .context("synthetic seed")?
            .unwrap_or(7);
        return Ok(Box::new(Synthetic::new(seed)));
    }
    if spec.starts_with("terrarium:") {
        let mut dem = terrarium(spec, cache_mb)?;
        if minzoom < dem.zoom() {
            let dir = dem.overview_dir();
            match dem.overview_state() {
                OverviewState::Ready => {
                    println!("reading overviews from {}", dir.display());
                    dem = dem.with_stored_overviews();
                }
                OverviewState::Outdated => bail!(
                    "the overviews in {} are unfinished or do not match the DEM tiles: run \
                     `imhof overviews --dem {spec}` again, or delete that folder",
                    dir.display()
                ),
                OverviewState::Missing => {}
            }
        }
        return Ok(Box::new(dem));
    }
    bail!("unknown --dem {spec:?}: use synthetic[:SEED] or terrarium:DIR@ZOOM")
}

fn terrarium(spec: &str, cache_mb: usize) -> Result<TerrariumDir> {
    let (dir, zoom) = spec
        .strip_prefix("terrarium:")
        .and_then(|rest| rest.rsplit_once('@'))
        .context("a terrarium source is written terrarium:DIR@ZOOM")?;
    let zoom: u8 = zoom.parse().context("terrarium zoom")?;
    if zoom > 24 {
        bail!("terrarium zoom {zoom} is above 24");
    }
    let dem = TerrariumDir::new(dir, zoom).with_cache_bytes(cache_mb << 20);
    if dem.tiles(zoom).next().is_none() {
        bail!("no {{x}}/{{y}}.png tiles in {dir}/{zoom}");
    }
    Ok(dem)
}

fn overviews(o: Overviews) -> Result<()> {
    let dem = terrarium(&o.dem, o.cache_mb)?.with_stored_overviews();
    let dir = dem.overview_dir();
    let t0 = Instant::now();
    dem.begin_overviews()
        .with_context(|| format!("writing to {}", dir.display()))?;
    let mut total = 0;
    for z in (0..dem.zoom()).rev() {
        let mut ids: Vec<TileId> = dem.tiles(z).collect();
        ids.sort_unstable_by_key(|&id| pmtiles::tile_id(id));
        ids.par_iter()
            .try_for_each(|&id| dem.write_overview(id))
            .with_context(|| format!("overviews for zoom {z}"))?;
        total += ids.len();
        println!("zoom {z:>2}: {} tiles", ids.len());
    }
    dem.finish_overviews()?;
    println!(
        "wrote {total} overviews to {} in {:.1}s",
        dir.display(),
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

fn tile_range(bbox: &[f64], z: u8) -> (u32, u32, u32, u32) {
    let n = f64::from(1u32 << z);
    let tx = |lon: f64| (((lon + 180.0) / 360.0 * n).floor().clamp(0.0, n - 1.0)) as u32;
    let ty = |lat: f64| {
        let r = lat.clamp(-85.0511, 85.0511).to_radians();
        (((1.0 - (r.tan() + 1.0 / r.cos()).ln() / std::f64::consts::PI) / 2.0 * n)
            .floor()
            .clamp(0.0, n - 1.0)) as u32
    };
    (tx(bbox[0]), ty(bbox[3]), tx(bbox[2]), ty(bbox[1]))
}

fn percentile(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn build(b: Build) -> Result<()> {
    let areas: Vec<&[f64]> = b.bbox.chunks(4).collect();
    if !b.bbox.len().is_multiple_of(4) || areas.iter().any(|a| a[0] >= a[2] || a[1] >= a[3]) {
        bail!("each --bbox needs minlon,minlat,maxlon,maxlat");
    }
    if b.minzoom > b.maxzoom || b.maxzoom > 18 {
        bail!("zooms must satisfy minzoom <= maxzoom <= 18");
    }
    let config: Config = match &b.config {
        Some(p) => serde_json::from_str(
            &std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?,
        )
        .with_context(|| format!("parsing {}", p.display()))?,
        None => Config::default(),
    };
    config.validate().map_err(anyhow::Error::msg)?;
    let dem = source(&b.dem, b.cache_mb, b.minzoom)?;

    let mut formats: Vec<TileFormat> = Vec::new();
    for f in &b.format {
        if !formats.contains(&(*f).into()) {
            formats.push((*f).into());
        }
    }
    let mut archive = if b.out.extension().is_some_and(|e| e == "pmtiles") {
        if formats.len() != 1 {
            bail!("a .pmtiles archive holds one tile format: pass --format mvt or --format mlt");
        }
        if let Some(dir) = b.out.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let (spool, file) = Spool::create(&b.out)?;
        Some((PmtilesWriter::with_spool(formats[0], file), spool))
    } else {
        prepare_out(&b.out, b.minzoom, b.maxzoom)?;
        None
    };

    println!("zoom  format  tiles  empty   mean KB  mean gz KB  p95 gz KB  max gz KB  vertices/tile  time");
    let mut zoom_stats = Vec::new();
    for z in b.minzoom..=b.maxzoom {
        let ranges = areas.iter().map(|a| tile_range(a, z)).collect();
        let mut ids = tiles_in(ranges, z);
        let mut sizes: Vec<Sizes> = formats.iter().map(|_| Sizes::default()).collect();
        let mut empty = 0usize;
        let t0 = Instant::now();
        loop {
            let batch: Vec<TileId> = ids.by_ref().take(BATCH).collect();
            if batch.is_empty() {
                break;
            }
            // Each tile is built once and encoded in every format.
            let results: Vec<Option<Vec<Made>>> = batch
                .par_iter()
                .map(|&id| -> Result<Option<Vec<Made>>> {
                    let Some(levels) = render_levels(dem.as_ref(), id, &config) else {
                        return Ok(None);
                    };
                    let mut made = Vec::new();
                    for &format in &formats {
                        let t = levels.encode(format);
                        let mut gzipped = pmtiles::gzip(&t.bytes);
                        let gzip_bytes = gzipped.len();
                        if archive.is_none() {
                            gzipped = Vec::new();
                            let dir = b.out.join(format!("{}/{}", id.z, id.x));
                            std::fs::create_dir_all(&dir)?;
                            std::fs::write(
                                dir.join(format!("{}.{}", id.y, format.extension())),
                                &t.bytes,
                            )?;
                        }
                        made.push(Made {
                            bytes: t.bytes.len(),
                            gzip_bytes,
                            vertices: t.vertices,
                            gzipped,
                        });
                    }
                    Ok(Some(made))
                })
                .collect::<Result<_>>()?;
            for (&id, made) in batch.iter().zip(&results) {
                let Some(made) = made else {
                    empty += 1;
                    continue;
                };
                for (made, sizes) in made.iter().zip(&mut sizes) {
                    sizes.add(id, made, b.budget_kb);
                    if let Some((writer, _)) = &mut archive {
                        writer
                            .add_gzipped(id, &made.gzipped)
                            .context("writing tile data")?;
                    }
                }
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        for (fi, (&format, made)) in formats.iter().zip(&mut sizes).enumerate() {
            made.gzip.sort_unstable();
            let count = made.gzip.len();
            let n = count.max(1) as f64;
            let mean_raw = made.bytes as f64 / n / 1024.0;
            let mean_gz = made.gzip.iter().map(|&g| u64::from(g)).sum::<u64>() as f64 / n / 1024.0;
            let verts = made.vertices as f64 / n;
            println!(
                "{z:>4}  {:>6}  {count:>5}  {empty:>5}  {mean_raw:>8.1}  {mean_gz:>10.1}  {:>9.1}  {:>9.1}  {verts:>13.0}  {}",
                format.extension(),
                f64::from(percentile(&made.gzip, 0.95)) / 1024.0,
                f64::from(percentile(&made.gzip, 1.0)) / 1024.0,
                if fi == 0 { format!("{secs:.1}s") } else { String::new() }
            );
            if let Some(first) = made.first_over {
                println!(
                    "      {} {} tiles over {} KB gzipped, e.g. {}/{}/{}",
                    made.over_budget,
                    format.extension(),
                    b.budget_kb,
                    first.z,
                    first.x,
                    first.y
                );
            }
            zoom_stats.push(json!({
                "zoom": z, "format": format.extension(), "tiles": count, "empty": empty,
                "mean_bytes": (mean_raw * 1024.0).round(), "mean_gzip_bytes": (mean_gz * 1024.0).round(),
                "p95_gzip_bytes": percentile(&made.gzip, 0.95), "max_gzip_bytes": percentile(&made.gzip, 1.0),
                "largest": made.largest.map(|(_, t)| format!("{}/{}/{}", t.z, t.x, t.y)),
                "mean_vertices": verts.round(),
            }));
        }
    }

    let layer = &config.style.layer;
    let bounds = [
        areas.iter().map(|a| a[0]).fold(f64::INFINITY, f64::min),
        areas.iter().map(|a| a[1]).fold(f64::INFINITY, f64::min),
        areas.iter().map(|a| a[2]).fold(f64::NEG_INFINITY, f64::max),
        areas.iter().map(|a| a[3]).fold(f64::NEG_INFINITY, f64::max),
    ];
    let stats = json!({ "dem": b.dem, "config": config, "zooms": zoom_stats });

    if let Some((writer, _spool)) = archive {
        if writer.is_empty() {
            bail!("no tiles to write: the areas have no relief in this DEM");
        }
        let metadata = json!({
            "name": "imhof hillshade",
            "description": "Vector hillshade: shadow and highlight levels as polygons",
            "attribution": "Elevation: <a href=\"https://registry.opendata.aws/terrain-tiles/\">Terrain Tiles</a>",
            "type": "overlay",
            "generator": format!("imhof {}", env!("CARGO_PKG_VERSION")),
            "vector_layers": [{ "id": layer, "minzoom": b.minzoom, "maxzoom": b.maxzoom,
                                "fields": { "class": "String", "level": "Number" } }],
        });
        let file = std::fs::File::create(&b.out)
            .with_context(|| format!("creating {}", b.out.display()))?;
        let written = writer.finish(
            std::io::BufWriter::new(file),
            &Archive {
                bounds,
                center: [(bounds[0] + bounds[2]) / 2.0, (bounds[1] + bounds[3]) / 2.0],
                center_zoom: b.minzoom,
                metadata: metadata.to_string(),
            },
        )?;
        let stats_path = b.out.with_extension("stats.json");
        std::fs::write(&stats_path, serde_json::to_string_pretty(&stats)?)?;
        println!(
            "wrote {} ({:.1} MB, {} tiles, {} unique, {} leaf directories) and {}",
            b.out.display(),
            written.bytes as f64 / 1e6,
            written.addressed_tiles,
            written.tile_contents,
            written.leaf_directories,
            stats_path.display()
        );
        return Ok(());
    }

    let metadata = json!({
        "tilejson": "3.0.0",
        "generator": format!("imhof {}", env!("CARGO_PKG_VERSION")),
        "built_at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "tiles": [format!("{{z}}/{{x}}/{{y}}.{}", formats[0].extension())],
        // MapLibre reads MLT when the source says `encoding: "mlt"`; MVT is its default.
        "encoding": formats[0].extension(),
        "formats": formats.iter().map(|f| f.extension()).collect::<Vec<_>>(),
        "minzoom": b.minzoom,
        "maxzoom": b.maxzoom,
        "bounds": bounds,
        "vector_layers": [{ "id": layer, "fields": { "class": "String", "level": "Number" } }],
    });
    std::fs::write(
        b.out.join("metadata.json"),
        serde_json::to_string_pretty(&metadata)?,
    )?;
    std::fs::write(
        b.out.join("stats.json"),
        serde_json::to_string_pretty(&stats)?,
    )?;
    println!("wrote {}", b.out.display());
    Ok(())
}

/// Clears zoom folders of an earlier imhof build in `out`, so no stale tiles stay behind.
/// Folders that imhof did not write (no metadata.json from imhof) are left alone.
fn prepare_out(out: &Path, minzoom: u8, maxzoom: u8) -> Result<()> {
    let meta = out.join("metadata.json");
    if let Ok(text) = std::fs::read_to_string(&meta) {
        if text.contains("\"generator\": \"imhof") {
            for z in minzoom..=maxzoom {
                let dir = out.join(z.to_string());
                if dir.is_dir() {
                    std::fs::remove_dir_all(&dir)?;
                }
            }
        }
    }
    std::fs::create_dir_all(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_in_follows_the_hilbert_curve_without_repeats() {
        // Two overlapping ranges, one apart, and one touching the edge of the world.
        let ranges = vec![
            (3, 5, 9, 11),
            (8, 10, 14, 12),
            (40, 2, 41, 2),
            (60, 63, 63, 63),
        ];
        let mut expected: Vec<TileId> = (0..64)
            .flat_map(|x| (0..64).map(move |y| TileId { z: 6, x, y }))
            .filter(|t| {
                ranges
                    .iter()
                    .any(|&(x0, y0, x1, y1)| (x0..=x1).contains(&t.x) && (y0..=y1).contains(&t.y))
            })
            .collect();
        expected.sort_by_key(|&t| pmtiles::tile_id(t));
        assert!(tiles_in(ranges, 6).eq(expected));
        assert_eq!(tiles_in(vec![(0, 0, 0, 0)], 0).count(), 1);
    }
}
