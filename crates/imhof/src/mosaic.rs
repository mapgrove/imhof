//! What elevation sources made of tiles share: a cache of decoded tiles, and windows put together
//! from several of them.

use crate::grid::Grid;
use crate::tile::{TileId, TILE_PX};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// One tile's elevations in metres, row by row, or `None` where there is no data.
pub(crate) type Pixels = Option<Arc<Vec<f32>>>;

/// Square tiles of elevations at several zooms.
///
/// Zooms here say how fine the pixels are, not how the tiles are numbered: zoom `z` is `256 << z`
/// pixels around the world. Tiles of 512 pixels numbered `z` therefore hold zoom `z + 1`.
pub(crate) trait Tiles {
    /// Width of a tile in pixels.
    fn tile_px(&self) -> u32;
    /// The coarsest and finest zoom there are tiles for.
    fn pixel_zooms(&self) -> (u8, u8);
    /// The tile in column `x` and row `y` of pixel zoom `z`.
    fn pixels(&self, z: u8, x: u32, y: u32) -> Pixels;
}

/// Elevations of a 256-pixel tile with a margin of `pad` pixels. Zooms finer than the source are
/// interpolated, coarser ones averaged.
pub(crate) fn window(src: &impl Tiles, tile: TileId, pad: u32) -> Option<Grid> {
    let size = (TILE_PX + 2 * pad) as usize;
    let origin = |t: u32| i64::from(t) * i64::from(TILE_PX) - i64::from(pad);
    let (ox, oy) = (origin(tile.x), origin(tile.y));
    let last = size as i64 - 1;
    let (coarsest, finest) = src.pixel_zooms();

    if tile.z < coarsest {
        let f = 1i64 << (coarsest - tile.z);
        let area = [
            ox * f,
            oy * f,
            (ox + last) * f + f - 1,
            (oy + last) * f + f - 1,
        ];
        let src = Mosaic::load(src, coarsest, area)?;
        return Some(Grid::from_fn(size, size, |i, j| {
            let (x, y) = ((ox + i as i64) * f, (oy + j as i64) * f);
            let sum: f64 = (0..f * f)
                .map(|k| f64::from(src.get(x + k % f, y + k / f)))
                .sum();
            (sum / (f * f) as f64) as f32
        }));
    }
    if tile.z <= finest {
        let src = Mosaic::load(src, tile.z, [ox, oy, ox + last, oy + last])?;
        return Some(Grid::from_fn(size, size, |i, j| {
            src.get(ox + i as i64, oy + j as i64)
        }));
    }

    let f = f64::from(1u32 << (tile.z - finest));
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
    let src = Mosaic::load(src, finest, area)?;
    Some(Grid::from_fn(size, size, |i, j| {
        let ((x0, fx), (y0, fy)) = (at(ox, i), at(oy, j));
        let top = src.get(x0, y0) * (1.0 - fx) + src.get(x0 + 1, y0) * fx;
        let bot = src.get(x0, y0 + 1) * (1.0 - fx) + src.get(x0 + 1, y0 + 1) * fx;
        top * (1.0 - fy) + bot * fy
    }))
}

/// The source tiles under a pixel area of one zoom. East and west wrap around the world; rows
/// beyond the poles repeat the last one.
struct Mosaic {
    tiles: Vec<Pixels>,
    px: i64,
    x0: i64,
    y0: i64,
    columns: i64,
    last_row: i64,
}

impl Mosaic {
    /// `area` is `[x0, y0, x1, y1]` in pixels, inclusive. `None` when no tile there holds data.
    fn load(src: &impl Tiles, z: u8, area: [i64; 4]) -> Option<Self> {
        let px = i64::from(src.tile_px());
        let world = i64::from(TILE_PX) << z;
        let n = world / px;
        let last_row = world - 1;
        let [x0, x1] = [area[0].div_euclid(px), area[2].div_euclid(px)];
        let [y0, y1] = [area[1], area[3]].map(|y| y.clamp(0, last_row) / px);
        let mut tiles = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
        for y in y0..=y1 {
            for x in x0..=x1 {
                tiles.push(src.pixels(z, x.rem_euclid(n) as u32, y as u32));
            }
        }
        tiles.iter().any(Option::is_some).then_some(Self {
            tiles,
            px,
            x0,
            y0,
            columns: x1 - x0 + 1,
            last_row,
        })
    }

    #[inline]
    fn get(&self, x: i64, y: i64) -> f32 {
        let px = self.px;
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
pub(crate) struct Cache {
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
    /// Room for `bytes` of tiles that are `px` pixels wide.
    pub(crate) fn new(bytes: usize, px: u32) -> Self {
        let tile_bytes = (px * px) as usize * std::mem::size_of::<f32>();
        Self {
            // One window reads up to nine tiles, so fewer than that would only thrash.
            capacity: (bytes / tile_bytes).max(16),
            entries: Mutex::default(),
        }
    }

    /// `load` may call `get` again, for tiles at a higher zoom only: that rules out two threads
    /// waiting for each other.
    pub(crate) fn get(&self, key: (u8, u32, u32), load: impl FnOnce() -> Pixels) -> Pixels {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn cache_loads_once_and_forgets_the_oldest() {
        let cache = Cache::new(0, 256); // the smallest cache, 16 tiles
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
