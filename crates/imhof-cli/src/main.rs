mod journal;
mod progress;
mod serve;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use imhof::pmtiles::{self, Archive, PmtilesWriter};
use imhof::terrarium::OverviewState;
use imhof::{
    render_levels, Config, DemSource, Synthetic, TerrariumDir, TerrariumPmtiles, TileFormat, TileId,
};
use journal::{Batch, Journal, Size};
use progress::Progress;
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
    /// Show the hillshade on a map in the browser, with controls that redraw it at once.
    Serve(serve::Serve),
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
    /// Elevation source: `synthetic[:SEED]`, `terrarium:DIR@ZOOM` for Terrarium PNG tiles, or
    /// `pmtiles:FILE[@MAXZOOM]` for an archive of Terrarium WebP or PNG tiles, such as Mapterhorn's.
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
    /// Credit for the elevation data, as text or HTML, stored in the output's metadata. By default
    /// taken from a `pmtiles:` source.
    #[arg(long)]
    attribution: Option<String>,
    /// Report tiles larger than this, in gzipped kilobytes.
    #[arg(long, default_value_t = 100.0)]
    budget_kb: f64,
    /// Memory for decoded DEM tiles, in megabytes.
    #[arg(long, default_value_t = 512)]
    cache_mb: usize,
    /// Start over instead of continuing an interrupted build of the same output.
    #[arg(long)]
    restart: bool,
    /// Tiles rendered before their results are stored and counted. Large enough to keep every core
    /// busy, small enough to hold in memory.
    #[arg(long, default_value_t = 4096, hide = true, value_parser = clap::value_parser!(u32).range(1..))]
    batch: u32,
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

/// One tile in one format. `gzipped` is empty when the tile already went to a folder.
struct Made {
    size: Size,
    gzipped: Vec<u8>,
}

/// What is known about a zoom so far, from this run and an interrupted one before it.
struct Zoom {
    sizes: Vec<Sizes>,
    empty: usize,
    seconds: f64,
    /// Tiles up to this one, along the Hilbert curve, are finished.
    last: Option<TileId>,
}

impl Zoom {
    fn add(&mut self, batch: &Batch, budget_kb: f64) {
        for (id, made) in &batch.tiles {
            for (size, sizes) in made.iter().zip(&mut self.sizes) {
                sizes.add(*id, size, budget_kb);
            }
        }
        self.empty += batch.empty as usize;
        self.seconds = batch.seconds;
        self.last = Some(batch.last);
    }

    fn tiles(&self) -> usize {
        self.empty + self.sizes[0].gzip.len()
    }
}

/// Tile sizes of one zoom in one format.
#[derive(Default)]
struct Sizes {
    gzip: Vec<u32>,
    bytes: u64,
    vertices: u64,
    largest: Option<(u32, TileId)>,
    over_budget: usize,
    first_over: Option<TileId>,
}

impl Sizes {
    fn add(&mut self, id: TileId, made: &Size, budget_kb: f64) {
        self.gzip.push(made.gzip_bytes);
        self.bytes += u64::from(made.bytes);
        self.vertices += u64::from(made.vertices);
        if self.largest.is_none_or(|(n, _)| made.gzip_bytes >= n) {
            self.largest = Some((made.gzip_bytes, id));
        }
        if f64::from(made.gzip_bytes) / 1024.0 > budget_kb {
            self.over_budget += 1;
            self.first_over.get_or_insert(id);
        }
    }
}

/// `path` with more text at the end of its name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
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

/// How many tiles [`tiles_in`] gives.
fn count_tiles(ranges: &[(u32, u32, u32, u32)]) -> u64 {
    let top = ranges.iter().map(|r| r.1).min().unwrap_or(1);
    let bottom = ranges.iter().map(|r| r.3).max().unwrap_or(0);
    (top..=bottom)
        .map(|y| {
            let mut spans: Vec<(u32, u32)> = ranges
                .iter()
                .filter(|r| (r.1..=r.3).contains(&y))
                .map(|r| (r.0, r.2 + 1))
                .collect();
            spans.sort_unstable();
            let mut end = 0;
            let mut count = 0;
            for (x0, x1) in spans {
                count += u64::from(x1.saturating_sub(x0.max(end)));
                end = end.max(x1);
            }
            count
        })
        .sum()
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Config => {
            println!("{}", serde_json::to_string_pretty(&Config::default())?);
            Ok(())
        }
        Cmd::Build(b) => build(b),
        Cmd::Serve(s) => serve::serve(s),
        Cmd::Overviews(o) => overviews(o),
    }
}

struct Source {
    dem: Box<dyn DemSource>,
    /// Tells its tiles apart from other tiles under the same name.
    fingerprint: u64,
    attribution: Option<String>,
    /// The lowest zoom that takes no reading of large parts of the DEM for one tile.
    lowest: u8,
    /// Where the data is: west, south, east, north. `None` when it is everywhere.
    bounds: Option<[f64; 4]>,
}

/// The elevation source, for a build from `minzoom` up if that is known.
fn source(spec: &str, cache_mb: usize, minzoom: Option<u8>) -> Result<Source> {
    if let Some(rest) = spec.strip_prefix("synthetic") {
        let seed = rest
            .strip_prefix(':')
            .map(str::parse)
            .transpose()
            .context("synthetic seed")?
            .unwrap_or(7);
        return Ok(Source {
            dem: Box::new(Synthetic::new(seed)),
            fingerprint: 0,
            attribution: None,
            lowest: 0,
            bounds: None,
        });
    }
    if let Some(rest) = spec.strip_prefix("pmtiles:") {
        return pmtiles_source(rest, cache_mb, minzoom);
    }
    if spec.starts_with("terrarium:") {
        let mut dem = terrarium(spec, cache_mb)?;
        let mut lowest = dem.zoom().saturating_sub(4);
        if minzoom.is_none_or(|z| z < dem.zoom()) {
            let dir = dem.overview_dir();
            match dem.overview_state() {
                OverviewState::Ready => {
                    println!("reading overviews from {}", dir.display());
                    dem = dem.with_stored_overviews();
                    lowest = 0;
                }
                OverviewState::Outdated => bail!(
                    "the overviews in {} are unfinished or do not match the DEM tiles: run \
                     `imhof overviews --dem {spec}` again, or delete that folder",
                    dir.display()
                ),
                OverviewState::Missing => {}
            }
        }
        let fingerprint = dem.fingerprint();
        return Ok(Source {
            fingerprint,
            attribution: None,
            lowest,
            bounds: Some(folder_bounds(&dem)),
            dem: Box::new(dem),
        });
    }
    bail!(
        "unknown --dem {spec:?}: use synthetic[:SEED], terrarium:DIR@ZOOM or pmtiles:FILE[@MAXZOOM]"
    )
}

/// Around all tiles, or around one in the middle when they lie far apart.
fn folder_bounds(dem: &TerrariumDir) -> [f64; 4] {
    let z = dem.zoom();
    let tiles: Vec<TileId> = dem.tiles(z).collect();
    let mut area = [u32::MAX, u32::MAX, 0, 0];
    for t in &tiles {
        area = [
            area[0].min(t.x),
            area[1].min(t.y),
            area[2].max(t.x),
            area[3].max(t.y),
        ];
    }
    let [x0, y0, x1, y1] = area.map(u64::from);
    if (x1 - x0 + 1) * (y1 - y0 + 1) > 4 * tiles.len() as u64 {
        let t = tiles[tiles.len() / 2];
        area = [t.x, t.y, t.x, t.y];
    }
    let lon = |x: u32| f64::from(x) / f64::from(1u32 << z) * 360.0 - 180.0;
    let lat = |y: u32| TileId { z, x: 0, y }.lat_at(0.0);
    [
        lon(area[0]),
        lat(area[3] + 1),
        lon(area[2] + 1),
        lat(area[1]),
    ]
}

fn pmtiles_source(spec: &str, cache_mb: usize, minzoom: Option<u8>) -> Result<Source> {
    // An @ may also be part of the file name.
    let (file, cap) = match spec.rsplit_once('@').map(|(f, z)| (f, z.parse::<u8>())) {
        Some((file, Ok(zoom))) => (file, Some(zoom)),
        _ => (spec, None),
    };
    let mut dem = TerrariumPmtiles::open(file)
        .with_context(|| format!("reading {file}"))?
        .with_cache_bytes(cache_mb << 20);
    let (lowest, highest) = dem.archive().zooms();
    if minzoom.is_some_and(|z| z < lowest) {
        bail!("{file} starts at zoom {lowest}: pass --minzoom {lowest} or higher");
    }
    if let Some(zoom) = cap {
        if !(lowest..=highest).contains(&zoom) {
            bail!("{file} has zooms {lowest} to {highest}, not {zoom}");
        }
        dem = dem.with_max_zoom(zoom);
    }
    let metadata: serde_json::Value =
        serde_json::from_str(dem.archive().metadata()).unwrap_or_default();
    let text = |key: &str| metadata[key].as_str().filter(|s| !s.is_empty());
    if let Some(other) = text("encoding").filter(|e| *e != "terrarium") {
        bail!("{file} holds {other} elevations; only the terrarium encoding can be read");
    }
    Ok(Source {
        fingerprint: dem.archive().fingerprint(),
        attribution: text("attribution").map(str::to_owned),
        lowest,
        bounds: Some(dem.archive().bounds()),
        dem: Box::new(dem),
    })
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
    if o.dem.starts_with("pmtiles:") {
        bail!("a pmtiles: source needs no overviews: `build` reads the archive's own low zooms");
    }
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

fn read_config(path: Option<&Path>) -> Result<Config> {
    let Some(p) = path else {
        return Ok(Config::default());
    };
    let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
    let config: Config =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
    config.validate().map_err(anyhow::Error::msg)?;
    Ok(config)
}

fn build(b: Build) -> Result<()> {
    let areas: Vec<&[f64]> = b.bbox.chunks(4).collect();
    if !b.bbox.len().is_multiple_of(4) || areas.iter().any(|a| a[0] >= a[2] || a[1] >= a[3]) {
        bail!("each --bbox needs minlon,minlat,maxlon,maxlat");
    }
    if b.minzoom > b.maxzoom || b.maxzoom > 18 {
        bail!("zooms must satisfy minzoom <= maxzoom <= 18");
    }
    let config = read_config(b.config.as_deref())?;
    let Source {
        dem,
        fingerprint: dem_fingerprint,
        attribution,
        ..
    } = source(&b.dem, b.cache_mb, Some(b.minzoom))?;
    let attribution = b.attribution.clone().or(attribution);
    if attribution.is_none() && !b.dem.starts_with("synthetic") {
        eprintln!(
            "note: the tiles will not credit the elevation data; pass --attribution to do so"
        );
    }

    let mut formats: Vec<TileFormat> = Vec::new();
    for f in &b.format {
        if !formats.contains(&(*f).into()) {
            formats.push((*f).into());
        }
    }
    let to_archive = b.out.extension().is_some_and(|e| e == "pmtiles");
    if to_archive && formats.len() != 1 {
        bail!("a .pmtiles archive holds one tile format: pass --format mvt or --format mlt");
    }
    let dir = if to_archive {
        b.out.parent().filter(|d| !d.as_os_str().is_empty())
    } else {
        Some(b.out.as_path())
    };
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }

    // Everything that decides which tiles come out, and what is in them.
    let build = json!({
        "imhof": env!("CARGO_PKG_VERSION"),
        "dem": b.dem,
        "dem_tiles": format!("{dem_fingerprint:016x}"),
        "config": config,
        "areas": areas,
        "zooms": [b.minzoom, b.maxzoom],
        "formats": formats.iter().map(|f| f.extension()).collect::<Vec<_>>(),
    });
    let mut zooms: Vec<Zoom> = (b.minzoom..=b.maxzoom)
        .map(|_| Zoom {
            sizes: formats.iter().map(|_| Sizes::default()).collect(),
            empty: 0,
            seconds: 0.0,
            last: None,
        })
        .collect();
    // Tile data for an archive waits in a file until the directories in front of it are known.
    let mut spool = None;
    let (journal_path, data) = if to_archive {
        let part = with_suffix(&b.out, ".part");
        (with_suffix(&b.out, ".part.log"), vec![part])
    } else {
        (b.out.join(".imhof-build"), vec![])
    };
    let mut finished = Vec::new();
    let mut journal = Journal::open(
        journal_path,
        &data,
        &build.to_string(),
        b.restart,
        |batch| {
            let zoom = &mut zooms[usize::from(batch.last.z - b.minzoom)];
            zoom.add(&batch, b.budget_kb);
            if to_archive {
                finished.extend(batch.tiles.iter().map(|(id, s)| (*id, s[0].gzip_bytes)));
            }
            Ok(())
        },
    )?;
    let continued = journal.batches() > 0;
    if let Some(path) = data.first() {
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(!continued)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let mut writer = PmtilesWriter::with_spool(formats[0], file.try_clone()?);
        for (id, length) in std::mem::take(&mut finished) {
            writer.add_spooled(id, length).with_context(|| {
                format!("{} is damaged; add --restart to start over", path.display())
            })?;
        }
        // Tiles of a batch that was not finished.
        file.set_len(writer.spooled())?;
        spool = Some((writer, file));
    } else if !continued {
        clear_zooms(&b.out, b.minzoom, b.maxzoom, &journal)?;
    }

    let ranges = |z| -> Vec<_> { areas.iter().map(|a| tile_range(a, z)).collect() };
    let before: usize = zooms.iter().map(Zoom::tiles).sum();
    let total = (b.minzoom..=b.maxzoom)
        .map(|z| count_tiles(&ranges(z)))
        .sum();
    let mut progress = Progress::new(total, before as u64);
    if continued {
        println!("continuing an interrupted build: {before} of {total} tiles are finished (--restart starts over)");
    }

    println!("zoom  format  tiles  empty   mean KB  mean gz KB  p95 gz KB  max gz KB  vertices/tile  time");
    let mut zoom_stats = Vec::new();
    for (z, mut zoom) in (b.minzoom..=b.maxzoom).zip(zooms) {
        let done = zoom.last.map(pmtiles::tile_id);
        let mut ids = tiles_in(ranges(z), z).skip_while(|&t| Some(pmtiles::tile_id(t)) <= done);
        let seconds_before = zoom.seconds;
        let t0 = Instant::now();
        loop {
            let batch: Vec<TileId> = ids.by_ref().take(b.batch as usize).collect();
            let Some(&last) = batch.last() else {
                break;
            };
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
                        let size = Size {
                            bytes: u32::try_from(t.bytes.len())?,
                            gzip_bytes: u32::try_from(gzipped.len())?,
                            vertices: u32::try_from(t.vertices)?,
                        };
                        if !to_archive {
                            gzipped = Vec::new();
                            let dir = b.out.join(format!("{}/{}", id.z, id.x));
                            std::fs::create_dir_all(&dir)?;
                            std::fs::write(
                                dir.join(format!("{}.{}", id.y, format.extension())),
                                &t.bytes,
                            )?;
                        }
                        made.push(Made { size, gzipped });
                    }
                    Ok(Some(made))
                })
                .collect::<Result<_>>()?;
            if let Some(failure) = dem.failure() {
                bail!("{failure}");
            }
            if let Some((writer, file)) = &mut spool {
                for (&id, made) in batch.iter().zip(&results) {
                    for made in made.iter().flatten() {
                        writer
                            .add_gzipped(id, &made.gzipped)
                            .context("writing tile data")?;
                    }
                }
                // The journal must never be ahead of the data.
                file.sync_data().context("writing tile data")?;
            }
            let record = Batch {
                last,
                empty: results.iter().filter(|r| r.is_none()).count() as u32,
                seconds: seconds_before + t0.elapsed().as_secs_f64(),
                tiles: batch
                    .iter()
                    .zip(&results)
                    .filter_map(|(&id, made)| {
                        Some((id, made.as_ref()?.iter().map(|m| m.size).collect()))
                    })
                    .collect(),
            };
            journal.add(&record)?;
            zoom.add(&record, b.budget_kb);
            progress.add(batch.len() as u64, z);
        }
        progress.clear();
        let Zoom {
            mut sizes,
            empty,
            seconds,
            ..
        } = zoom;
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
                if fi == 0 { format!("{seconds:.1}s") } else { String::new() }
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

    if let Some((writer, _)) = spool {
        if writer.is_empty() {
            journal.finish();
            bail!("no tiles to write: the areas have no relief in this DEM");
        }
        let mut metadata = json!({
            "name": "imhof hillshade",
            "description": "Vector hillshade: shadow and highlight levels as polygons",
            "type": "overlay",
            "generator": format!("imhof {}", env!("CARGO_PKG_VERSION")),
            "vector_layers": [{ "id": layer, "minzoom": b.minzoom, "maxzoom": b.maxzoom,
                                "fields": { "class": "String", "level": "Number" } }],
        });
        if let Some(text) = attribution {
            metadata["attribution"] = text.into();
        }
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
        journal.finish();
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

    let mut metadata = json!({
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
    if let Some(text) = attribution {
        metadata["attribution"] = text.into();
    }
    std::fs::write(
        b.out.join("metadata.json"),
        serde_json::to_string_pretty(&metadata)?,
    )?;
    std::fs::write(
        b.out.join("stats.json"),
        serde_json::to_string_pretty(&stats)?,
    )?;
    journal.finish();
    println!("wrote {}", b.out.display());
    Ok(())
}

/// Clears zoom folders of an earlier imhof build in `out`, so no stale tiles stay behind.
/// Folders that imhof did not write (no metadata.json or journal from imhof) are left alone.
fn clear_zooms(out: &Path, minzoom: u8, maxzoom: u8, journal: &Journal) -> Result<()> {
    let clear = |zooms: std::ops::RangeInclusive<u8>| -> Result<()> {
        for z in zooms {
            let dir = out.join(z.to_string());
            if dir.is_dir() {
                std::fs::remove_dir_all(&dir)?;
            }
        }
        Ok(())
    };
    // An unfinished build has no metadata.json yet; its journal says which zooms it wrote.
    let zooms = journal
        .discarded()
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|build| serde_json::from_value::<(u8, u8)>(build["zooms"].clone()).ok());
    if let Some((from, to)) = zooms {
        clear(from..=to)?;
    }
    let metadata = std::fs::read_to_string(out.join("metadata.json"));
    if metadata.is_ok_and(|text| text.contains("\"generator\": \"imhof")) {
        clear(minzoom..=maxzoom)?;
    }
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
        assert_eq!(count_tiles(&ranges), expected.len() as u64);
        assert!(tiles_in(ranges, 6).eq(expected));
        assert_eq!(tiles_in(vec![(0, 0, 0, 0)], 0).count(), 1);
    }
}
