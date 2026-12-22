//! Terrarium PNG tiles as an elevation source, with overviews for low zooms and a tile cache
//! shared by all threads.
//!
//! A tile below the DEM's zoom is read from an *overview*: a 256×256 tile whose pixels each
//! average 2×2 pixels one zoom up. Overviews are computed when needed, or read from disk after
//! [`TerrariumDir::write_overview`] has stored them. Both give exactly the same elevations.

use crate::dem::DemSource;
use crate::grid::Grid;
use crate::tile::{TileId, TILE_PX};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const PX: usize = TILE_PX as usize;
const TILE_BYTES: usize = PX * PX * std::mem::size_of::<f32>();
const DEFAULT_CACHE_BYTES: usize = 512 << 20;

/// One tile's elevations in metres, row by row, or `None` where there is no data.
type Pixels = Option<Arc<Vec<f32>>>;

/// A folder of Terrarium-encoded PNG tiles (`{z}/{x}/{y}.png`) at one zoom, such as the AWS
/// open "elevation-tiles-prod/terrarium" set. Lower zooms are averaged from it, higher zooms
/// interpolated.
///
/// The folder is listed once, on first use; tiles added later are not seen.
pub struct TerrariumDir {
    root: PathBuf,
    zoom: u8,
    /// Sorted keys of the tiles that hold data, for every zoom from 0 to `zoom`.
    index: OnceLock<Vec<Vec<u64>>>,
    cache: Cache,
    /// Read overviews from disk instead of computing them.
    stored: bool,
}

/// Whether the overviews on disk belong to the DEM tiles that are there now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverviewState {
    Missing,
    /// DEM tiles were added or removed since, or the overviews were not finished.
    Outdated,
    Ready,
}

impl TerrariumDir {
    /// # Panics
    /// If `zoom` is above 24.
    pub fn new(root: impl Into<PathBuf>, zoom: u8) -> Self {
        assert!(zoom <= 24, "DEM zoom {zoom} is above 24");
        Self {
            root: root.into(),
            zoom,
            index: OnceLock::new(),
            cache: Cache::new(DEFAULT_CACHE_BYTES),
            stored: false,
        }
    }

    /// Sets how much memory decoded tiles may take, shared by all threads (512 MB by default).
    pub fn with_cache_bytes(mut self, bytes: usize) -> Self {
        self.cache = Cache::new(bytes);
        self
    }

    /// Reads overviews from [`overview_dir`](Self::overview_dir) instead of computing them. Use it
    /// when [`overview_state`](Self::overview_state) is `Ready`, or while writing them.
    pub fn with_stored_overviews(mut self) -> Self {
        self.stored = true;
        self
    }

    pub fn zoom(&self) -> u8 {
        self.zoom
    }

    /// The tiles that hold data at zoom `z`: DEM tiles at the DEM's zoom, overviews below it, and
    /// nothing above it.
    pub fn tiles(&self, z: u8) -> impl Iterator<Item = TileId> + '_ {
        self.index()
            .get(usize::from(z))
            .into_iter()
            .flatten()
            .map(move |&k| TileId {
                z,
                x: (k >> 32) as u32,
                y: k as u32,
            })
    }

    /// Where overviews are stored: `{zoom}-overviews` next to the DEM's zoom folder, apart from any
    /// lower zooms that came with the DEM.
    pub fn overview_dir(&self) -> PathBuf {
        self.root.join(format!("{}-overviews", self.zoom))
    }

    /// Compares the overviews on disk with the DEM folder. Tiles replaced by others of the same
    /// name are not noticed.
    pub fn overview_state(&self) -> OverviewState {
        let dir = self.overview_dir();
        match std::fs::read_to_string(dir.join("overviews.json")) {
            Ok(text) if text == self.manifest() => OverviewState::Ready,
            Ok(_) => OverviewState::Outdated,
            Err(_) if dir.exists() => OverviewState::Outdated,
            Err(_) => OverviewState::Missing,
        }
    }

    /// Marks the overviews on disk as unfinished. Call it before the first
    /// [`write_overview`](Self::write_overview).
    pub fn begin_overviews(&self) -> io::Result<()> {
        let dir = self.overview_dir();
        std::fs::create_dir_all(&dir)?;
        match std::fs::remove_file(dir.join("overviews.json")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Computes one overview from the four tiles above it and stores it. With
    /// [`with_stored_overviews`](Self::with_stored_overviews), write a zoom only after all of the
    /// zoom above it. Fails when a DEM tile cannot be read.
    pub fn write_overview(&self, id: TileId) -> io::Result<()> {
        assert!(id.z < self.zoom, "overviews are below the DEM's zoom");
        for (x, y) in children(id.x, id.y) {
            let z = id.z + 1;
            if self.has(z, x, y) && self.pixels(z, x, y).is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} is not a readable 256x256 Terrarium PNG",
                        self.path(z, x, y).display()
                    ),
                ));
            }
        }
        let Some(px) = self.average(id.z, id.x, id.y) else {
            return Ok(());
        };
        let path = self.path(id.z, id.x, id.y);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_png(&path, &px)
    }

    /// Marks the overviews on disk as complete. Call it after the last
    /// [`write_overview`](Self::write_overview).
    pub fn finish_overviews(&self) -> io::Result<()> {
        std::fs::write(self.overview_dir().join("overviews.json"), self.manifest())
    }

    /// A number that changes when DEM tiles are added or removed, but not when they are replaced by
    /// others of the same name.
    pub fn fingerprint(&self) -> u64 {
        // FNV-1a over the tile keys.
        self.index()[usize::from(self.zoom)]
            .iter()
            .flat_map(|k| k.to_le_bytes())
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    /// Describes the DEM tiles the overviews are made from.
    fn manifest(&self) -> String {
        format!(
            "{{\"generator\": \"imhof\", \"version\": 1, \"zoom\": {}, \"tiles\": {}, \"hash\": \"{:016x}\"}}\n",
            self.zoom,
            self.index()[usize::from(self.zoom)].len(),
            self.fingerprint()
        )
    }

    fn index(&self) -> &[Vec<u64>] {
        self.index.get_or_init(|| {
            let mut level = list_tiles(&self.root.join(self.zoom.to_string()), self.zoom);
            level.sort_unstable();
            let mut levels = vec![level];
            for _ in 0..self.zoom {
                let below = &levels[levels.len() - 1];
                let mut level: Vec<u64> = below
                    .iter()
                    .map(|k| key((k >> 33) as u32, *k as u32 >> 1))
                    .collect();
                level.sort_unstable();
                level.dedup();
                levels.push(level);
            }
            levels.reverse();
            levels
        })
    }

    fn has(&self, z: u8, x: u32, y: u32) -> bool {
        self.index()[usize::from(z)]
            .binary_search(&key(x, y))
            .is_ok()
    }

    fn path(&self, z: u8, x: u32, y: u32) -> PathBuf {
        let base = if z == self.zoom {
            self.root.clone()
        } else {
            self.overview_dir()
        };
        base.join(format!("{z}/{x}/{y}.png"))
    }

    /// One tile at or below the DEM's zoom, through the cache.
    fn pixels(&self, z: u8, x: u32, y: u32) -> Pixels {
        if !self.has(z, x, y) {
            return None;
        }
        self.cache.get((z, x, y), || {
            if z == self.zoom || self.stored {
                read_png(&self.path(z, x, y))
            } else {
                self.average(z, x, y)
            }
        })
    }

    /// Averages 2×2 pixels of the four tiles one zoom up, rounded to what a Terrarium PNG can
    /// hold. Missing tiles count as sea level.
    fn average(&self, z: u8, x: u32, y: u32) -> Pixels {
        const HALF: usize = PX / 2;
        let mut sum = vec![0.0f64; PX * PX];
        let mut any = false;
        for (cx, cy) in children(x, y) {
            let Some(child) = self.pixels(z + 1, cx, cy) else {
                continue;
            };
            any = true;
            let (ox, oy) = ((cx % 2) as usize * HALF, (cy % 2) as usize * HALF);
            for (j, row) in child.as_chunks::<PX>().0.iter().enumerate() {
                let start = (oy + j / 2) * PX + ox;
                for (acc, pair) in sum[start..start + HALF]
                    .iter_mut()
                    .zip(row.as_chunks::<2>().0)
                {
                    *acc += f64::from(pair[0]) + f64::from(pair[1]);
                }
            }
        }
        any.then(|| Arc::new(sum.iter().map(|&s| decode(encode(s / 4.0))).collect()))
    }
}

impl DemSource for TerrariumDir {
    fn window(&self, tile: TileId, pad: u32) -> Option<Grid> {
        let size = (TILE_PX + 2 * pad) as usize;
        let origin = |t: u32| i64::from(t) * i64::from(TILE_PX) - i64::from(pad);
        let (ox, oy) = (origin(tile.x), origin(tile.y));
        let last = size as i64 - 1;

        if tile.z <= self.zoom {
            let src = Mosaic::load(self, tile.z, [ox, oy, ox + last, oy + last])?;
            return Some(Grid::from_fn(size, size, |i, j| {
                src.get(ox + i as i64, oy + j as i64)
            }));
        }

        let f = f64::from(1u32 << (tile.z - self.zoom));
        // Pixel centre in source pixels, then bilinear between the four nearest centres.
        let at = |o: i64, i: usize| {
            let s = (o as f64 + i as f64 + 0.5) / f - 0.5;
            (s.floor() as i64, (s - s.floor()) as f32)
        };
        let end = size - 1;
        let area = [
            at(ox, 0).0,
            at(oy, 0).0,
            at(ox, end).0 + 1,
            at(oy, end).0 + 1,
        ];
        let src = Mosaic::load(self, self.zoom, area)?;
        Some(Grid::from_fn(size, size, |i, j| {
            let ((x0, fx), (y0, fy)) = (at(ox, i), at(oy, j));
            let top = src.get(x0, y0) * (1.0 - fx) + src.get(x0 + 1, y0) * fx;
            let bot = src.get(x0, y0 + 1) * (1.0 - fx) + src.get(x0 + 1, y0 + 1) * fx;
            top * (1.0 - fy) + bot * fy
        }))
    }
}

/// The source tiles under a pixel area of one zoom. East and west wrap around the world; rows
/// beyond the poles repeat the last one.
struct Mosaic {
    tiles: Vec<Pixels>,
    x0: i64,
    y0: i64,
    columns: i64,
    last_row: i64,
}

impl Mosaic {
    /// `area` is `[x0, y0, x1, y1]` in pixels, inclusive. `None` when no tile there holds data.
    fn load(dem: &TerrariumDir, z: u8, area: [i64; 4]) -> Option<Self> {
        let px = i64::from(TILE_PX);
        let n = 1i64 << z;
        let last_row = n * px - 1;
        let [x0, x1] = [area[0].div_euclid(px), area[2].div_euclid(px)];
        let [y0, y1] = [area[1], area[3]].map(|y| y.clamp(0, last_row) / px);
        let mut tiles = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
        for y in y0..=y1 {
            for x in x0..=x1 {
                tiles.push(dem.pixels(z, x.rem_euclid(n) as u32, y as u32));
            }
        }
        tiles.iter().any(Option::is_some).then_some(Self {
            tiles,
            x0,
            y0,
            columns: x1 - x0 + 1,
            last_row,
        })
    }

    #[inline]
    fn get(&self, x: i64, y: i64) -> f32 {
        let px = i64::from(TILE_PX);
        let y = y.clamp(0, self.last_row);
        let tile = (y / px - self.y0) * self.columns + x.div_euclid(px) - self.x0;
        match &self.tiles[tile as usize] {
            Some(p) => p[(y % px * px + x.rem_euclid(px)) as usize],
            None => 0.0,
        }
    }
}

/// Decoded tiles, least recently used first out. Threads that want the same tile at once wait
/// for one of them to load it.
struct Cache {
    capacity: usize,
    entries: Mutex<Entries>,
}

type Slot = Arc<OnceLock<Pixels>>;

#[derive(Default)]
struct Entries {
    clock: u64,
    /// When each tile was last used, and its pixels once loaded.
    map: HashMap<(u8, u32, u32), (u64, Slot)>,
}

impl Cache {
    fn new(bytes: usize) -> Self {
        Self {
            // One window reads up to nine tiles, so fewer than that would only thrash.
            capacity: (bytes / TILE_BYTES).max(16),
            entries: Mutex::default(),
        }
    }

    /// `load` may call `get` again, for tiles at a higher zoom only: that rules out two threads
    /// waiting for each other.
    fn get(&self, key: (u8, u32, u32), load: impl FnOnce() -> Pixels) -> Pixels {
        let cell = {
            let mut e = self.entries.lock().expect("cache lock");
            e.clock += 1;
            let now = e.clock;
            if e.map.len() >= self.capacity && !e.map.contains_key(&key) {
                // Drop the oldest eighth at once, so most insertions need no scan.
                let mut used: Vec<u64> = e.map.values().map(|v| v.0).collect();
                let nth = used.len() / 8;
                let cutoff = *used.select_nth_unstable(nth).1;
                e.map.retain(|_, v| v.0 > cutoff);
            }
            let entry = e.map.entry(key).or_default();
            entry.0 = now;
            entry.1.clone()
        };
        cell.get_or_init(load).clone()
    }
}

fn key(x: u32, y: u32) -> u64 {
    u64::from(x) << 32 | u64::from(y)
}

fn children(x: u32, y: u32) -> [(u32, u32); 4] {
    let (x, y) = (x * 2, y * 2);
    [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)]
}

/// Keys of the `{x}/{y}.png` files in a zoom folder.
fn list_tiles(dir: &Path, z: u8) -> Vec<u64> {
    let number = |name: &str| name.parse::<u32>().ok().filter(|&n| n < 1 << z);
    let mut keys = Vec::new();
    for column in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(x) = column.file_name().to_str().and_then(number) else {
            continue;
        };
        for file in std::fs::read_dir(column.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = file.file_name();
            let y = name.to_str().and_then(|n| n.strip_suffix(".png"));
            if let Some(y) = y.and_then(number) {
                keys.push(key(x, y));
            }
        }
    }
    keys
}

/// Terrarium value (`red`, `green`, `blue` as one 24-bit number) to metres.
fn decode(v: u32) -> f32 {
    (f64::from(v) / 256.0 - 32768.0) as f32
}

/// Metres to the nearest Terrarium value.
fn encode(metres: f64) -> u32 {
    ((metres + 32768.0) * 256.0)
        .round()
        .clamp(0.0, 16_777_215.0) as u32
}

fn read_png(path: &Path) -> Pixels {
    let file = std::fs::File::open(path).ok()?;
    let mut dec = png::Decoder::new(io::BufReader::new(file));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let ch = info.color_type.samples();
    if ch < 3 || info.width != TILE_PX || info.height != TILE_PX {
        return None;
    }
    let px = buf[..info.buffer_size()]
        .chunks_exact(ch)
        .map(|p| decode(u32::from_be_bytes([0, p[0], p[1], p[2]])))
        .collect();
    Some(Arc::new(px))
}

fn write_png(path: &Path, px: &[f32]) -> io::Result<()> {
    let rgb: Vec<u8> = px
        .iter()
        .flat_map(|&v| {
            let [_, r, g, b] = encode(f64::from(v)).to_be_bytes();
            [r, g, b]
        })
        .collect();
    let file = io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, TILE_PX, TILE_PX);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_filter(png::FilterType::Paeth);
    let mut writer = enc.write_header()?;
    writer.write_image_data(&rgb)?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A DEM folder that is removed when the test ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imhof-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn put(&self, z: u8, x: u32, y: u32, f: impl Fn(usize, usize) -> f32) {
            let dir = self.0.join(format!("{z}/{x}"));
            std::fs::create_dir_all(&dir).unwrap();
            let px: Vec<f32> = (0..PX * PX).map(|i| f(i % PX, i / PX)).collect();
            write_png(&dir.join(format!("{y}.png")), &px).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn t(z: u8, x: u32, y: u32) -> TileId {
        TileId { z, x, y }
    }

    /// Bumpy terrain with values on the Terrarium grid; differs per tile.
    fn bumps(x: u32, y: u32) -> impl Fn(usize, usize) -> f32 {
        move |i, j| {
            let n = (i * 37 + j * 91 + x as usize * 13 + y as usize * 7) % 1009;
            n as f32 * 1.25 - 200.0
        }
    }

    fn write_all(dem: &TerrariumDir) {
        dem.begin_overviews().unwrap();
        for z in (0..dem.zoom()).rev() {
            for id in dem.tiles(z) {
                dem.write_overview(id).unwrap();
            }
        }
        dem.finish_overviews().unwrap();
    }

    #[test]
    fn overviews_average_the_source_pixels() {
        let dir = Folder::new("average");
        for (x, y) in [(4, 4), (5, 4), (4, 5), (7, 7)] {
            dir.put(3, x, y, bumps(x, y));
        }
        let dem = TerrariumDir::new(&dir.0, 3);
        // Zoom 1 tile (1, 1) covers source tiles 4..8, so one pixel averages 4x4 of them.
        let g = dem.window(t(1, 1, 1), 0).unwrap();
        for (i, j) in [
            (0, 0),
            (63, 10),
            (64, 3),
            (100, 5),
            (17, 90),
            (255, 255),
            (200, 20),
        ] {
            let mut sum = 0.0;
            for (a, b) in (0..16).map(|k| (i * 4 + k % 4, j * 4 + k / 4)) {
                let (x, y) = (4 + (a / PX) as u32, 4 + (b / PX) as u32);
                if [(4, 4), (5, 4), (4, 5), (7, 7)].contains(&(x, y)) {
                    sum += bumps(x, y)(a % PX, b % PX);
                }
            }
            assert!((g.get(i, j) - sum / 16.0).abs() < 0.01, "pixel {i},{j}");
        }
    }

    #[test]
    fn stored_overviews_equal_computed_ones() {
        let dir = Folder::new("stored");
        for (x, y) in [(0, 3), (1, 3), (6, 2), (15, 9)] {
            dir.put(4, x, y, bumps(x, y));
        }
        let computed = TerrariumDir::new(&dir.0, 4);
        assert_eq!(computed.overview_state(), OverviewState::Missing);
        write_all(&TerrariumDir::new(&dir.0, 4).with_stored_overviews());
        assert_eq!(computed.overview_state(), OverviewState::Ready);

        let stored = TerrariumDir::new(&dir.0, 4).with_stored_overviews();
        for z in 0..4 {
            for y in 0..1 << z {
                for x in 0..1 << z {
                    assert_eq!(computed.window(t(z, x, y), 9), stored.window(t(z, x, y), 9));
                }
            }
        }
    }

    #[test]
    fn overviews_go_out_of_date_with_the_dem() {
        let dir = Folder::new("outdated");
        dir.put(2, 1, 1, bumps(1, 1));
        let dem = TerrariumDir::new(&dir.0, 2);
        write_all(&dem);
        assert_eq!(dem.overview_state(), OverviewState::Ready);
        dem.begin_overviews().unwrap(); // as if a rebuild was interrupted
        assert_eq!(dem.overview_state(), OverviewState::Outdated);
        write_all(&dem);
        dir.put(2, 3, 0, bumps(3, 0));
        let grown = TerrariumDir::new(&dir.0, 2);
        assert_eq!(grown.overview_state(), OverviewState::Outdated);
    }

    #[test]
    fn unreadable_tiles_fail_the_overview() {
        let dir = Folder::new("unreadable");
        dir.put(1, 0, 0, bumps(0, 0));
        std::fs::write(dir.0.join("1/0/1.png"), b"not a png").unwrap();
        let dem = TerrariumDir::new(&dir.0, 1);
        let err = dem.write_overview(t(0, 0, 0)).unwrap_err().to_string();
        assert!(err.contains("not a readable"), "{err}");
    }

    #[test]
    fn windows_join_and_wrap_around_the_world() {
        let dir = Folder::new("wrap");
        for x in 0..4 {
            dir.put(2, x, 0, bumps(x, 0));
        }
        let dem = TerrariumDir::new(&dir.0, 2);
        for z in 1..=4u8 {
            let n = 1u32 << z;
            let west = dem.window(t(z, 0, 0), 8).unwrap();
            let east = dem.window(t(z, n - 1, 0), 8).unwrap();
            for j in 0..west.height {
                // The margin west of the date line is the eastern edge of the last tile.
                assert_eq!(west.get(0, j), east.get(256, j), "z{z}");
            }
            // Above the pole the first row repeats (at the DEM's zoom and below).
            if z <= 2 {
                assert_eq!(west.get(20, 0), west.get(20, 8));
            }
        }
        assert!(dem.window(t(2, 1, 3), 8).is_none());
    }

    #[test]
    fn cache_loads_once_and_forgets_the_oldest() {
        let cache = Cache::new(0); // the smallest cache, 16 tiles
        let loads = AtomicUsize::new(0);
        let get = |x| {
            cache.get((0, x, 0), || {
                loads.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_millis(5));
                None
            })
        };
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| get(0));
            }
        });
        assert_eq!(loads.load(Ordering::Relaxed), 1);
        for x in 1..40 {
            get(x);
            get(0); // keeps tile 0 recent
        }
        assert_eq!(loads.load(Ordering::Relaxed), 40);
        assert!(cache.entries.lock().unwrap().map.len() <= 16);
        get(1);
        assert_eq!(loads.load(Ordering::Relaxed), 41);
    }
}
