use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use imhof::pmtiles::{self, Archive, PmtilesWriter};
use imhof::{render_levels, Config, DemSource, Synthetic, TerrariumDir, TileFormat, TileId};
use rayon::prelude::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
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
    /// Print the default style as JSON, to copy into a config file.
    Config,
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

/// One encoded tile: its id, raw and gzipped size, and vertex count.
type Made = (TileId, usize, usize, usize);

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Config => {
            println!("{}", serde_json::to_string_pretty(&Config::default())?);
            Ok(())
        }
        Cmd::Build(b) => build(b),
    }
}

fn source(spec: &str) -> Result<Box<dyn DemSource>> {
    if let Some(rest) = spec.strip_prefix("synthetic") {
        let seed = rest
            .strip_prefix(':')
            .map(str::parse)
            .transpose()
            .context("synthetic seed")?
            .unwrap_or(7);
        return Ok(Box::new(Synthetic::new(seed)));
    }
    if let Some(rest) = spec.strip_prefix("terrarium:") {
        let (dir, zoom) = rest
            .rsplit_once('@')
            .context("terrarium source needs DIR@ZOOM")?;
        return Ok(Box::new(TerrariumDir::new(
            dir,
            zoom.parse().context("terrarium zoom")?,
        )));
    }
    bail!("unknown --dem {spec:?}: use synthetic[:SEED] or terrarium:DIR@ZOOM")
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

fn percentile(sorted: &[usize], p: f64) -> usize {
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
    let dem = source(&b.dem)?;

    let mut formats: Vec<TileFormat> = Vec::new();
    for f in &b.format {
        if !formats.contains(&(*f).into()) {
            formats.push((*f).into());
        }
    }
    let writer = if b.out.extension().is_some_and(|e| e == "pmtiles") {
        if formats.len() != 1 {
            bail!("a .pmtiles archive holds one tile format: pass --format mvt or --format mlt");
        }
        if let Some(dir) = b.out.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        Some(Mutex::new(PmtilesWriter::new(formats[0])))
    } else {
        prepare_out(&b.out, b.minzoom, b.maxzoom)?;
        None
    };

    println!("zoom  format  tiles  empty   mean KB  mean gz KB  p95 gz KB  max gz KB  vertices/tile  time");
    let mut zoom_stats = Vec::new();
    for z in b.minzoom..=b.maxzoom {
        let ids: Vec<TileId> = areas
            .iter()
            .flat_map(|a| {
                let (x0, y0, x1, y1) = tile_range(a, z);
                (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| TileId { z, x, y }))
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let t0 = Instant::now();
        // Each tile is built once and encoded in every format.
        let results: Vec<Option<Vec<Made>>> = ids
            .par_iter()
            .map(|&id| -> Result<Option<Vec<Made>>> {
                let Some(levels) = render_levels(dem.as_ref(), id, &config) else {
                    return Ok(None);
                };
                let mut made = Vec::new();
                for &format in &formats {
                    let t = levels.encode(format);
                    let gz = pmtiles::gzip(&t.bytes);
                    made.push((id, t.bytes.len(), gz.len(), t.vertices));
                    match &writer {
                        Some(w) => w.lock().expect("writer lock").add_gzipped(id, gz),
                        None => {
                            let dir = b.out.join(format!("{}/{}", id.z, id.x));
                            std::fs::create_dir_all(&dir)?;
                            std::fs::write(
                                dir.join(format!("{}.{}", id.y, format.extension())),
                                &t.bytes,
                            )?;
                        }
                    }
                }
                Ok(Some(made))
            })
            .collect::<Result<_>>()?;
        let secs = t0.elapsed().as_secs_f64();
        let results: Vec<Vec<Made>> = results.into_iter().flatten().collect();
        for (fi, &format) in formats.iter().enumerate() {
            let made: Vec<Made> = results.iter().map(|r| r[fi]).collect();
            let mut gz: Vec<usize> = made.iter().map(|m| m.2).collect();
            gz.sort_unstable();
            let n = made.len().max(1) as f64;
            let mean_raw = made.iter().map(|m| m.1).sum::<usize>() as f64 / n / 1024.0;
            let mean_gz = gz.iter().sum::<usize>() as f64 / n / 1024.0;
            let verts = made.iter().map(|m| m.3).sum::<usize>() as f64 / n;
            let largest = made.iter().max_by_key(|m| m.2);
            println!(
                "{z:>4}  {:>6}  {:>5}  {:>5}  {mean_raw:>8.1}  {mean_gz:>10.1}  {:>9.1}  {:>9.1}  {verts:>13.0}  {}",
                format.extension(),
                made.len(),
                ids.len() - made.len(),
                percentile(&gz, 0.95) as f64 / 1024.0,
                percentile(&gz, 1.0) as f64 / 1024.0,
                if fi == 0 { format!("{secs:.1}s") } else { String::new() }
            );
            let over: Vec<_> = made
                .iter()
                .filter(|m| m.2 as f64 / 1024.0 > b.budget_kb)
                .collect();
            if !over.is_empty() {
                println!(
                    "      {} {} tiles over {} KB gzipped, e.g. {}/{}/{}",
                    over.len(),
                    format.extension(),
                    b.budget_kb,
                    over[0].0.z,
                    over[0].0.x,
                    over[0].0.y
                );
            }
            zoom_stats.push(json!({
                "zoom": z, "format": format.extension(), "tiles": made.len(), "empty": ids.len() - made.len(),
                "mean_bytes": (mean_raw * 1024.0).round(), "mean_gzip_bytes": (mean_gz * 1024.0).round(),
                "p95_gzip_bytes": percentile(&gz, 0.95), "max_gzip_bytes": percentile(&gz, 1.0),
                "largest": largest.map(|m| format!("{}/{}/{}", m.0.z, m.0.x, m.0.y)),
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

    if let Some(writer) = writer {
        let writer = writer.into_inner().expect("writer lock");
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
