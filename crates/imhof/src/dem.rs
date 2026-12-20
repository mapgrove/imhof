//! Elevation sources. A source hands out one tile's elevations plus a margin, so blur and slope
//! at the tile edge see the neighbouring terrain and shading has no seams.

use crate::grid::Grid;
use crate::tile::{TileId, TILE_PX};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub trait DemSource: Send + Sync {
    /// Elevations in metres for `tile` plus `pad` pixels on every side: a grid of
    /// `(256 + 2 * pad)` pixels square, or `None` when the source has no data there.
    fn window(&self, tile: TileId, pad: u32) -> Option<Grid>;
}

/// A folder of Terrarium-encoded PNG tiles (`{z}/{x}/{y}.png`) at one zoom, such as the AWS
/// open "elevation-tiles-prod/terrarium" set. Lower zooms are averaged from it, higher zooms
/// interpolated.
pub struct TerrariumDir {
    pub root: PathBuf,
    pub zoom: u8,
}

type Pixels = Option<Arc<Vec<f32>>>;

impl TerrariumDir {
    pub fn new(root: impl Into<PathBuf>, zoom: u8) -> Self {
        Self {
            root: root.into(),
            zoom,
        }
    }

    fn load(&self, x: u32, y: u32) -> Pixels {
        let path = self.root.join(format!("{}/{x}/{y}.png", self.zoom));
        let file = std::fs::File::open(path).ok()?;
        let mut dec = png::Decoder::new(std::io::BufReader::new(file));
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
            .map(|p| f32::from(p[0]) * 256.0 + f32::from(p[1]) + f32::from(p[2]) / 256.0 - 32768.0)
            .collect();
        Some(Arc::new(px))
    }
}

impl DemSource for TerrariumDir {
    fn window(&self, tile: TileId, pad: u32) -> Option<Grid> {
        let size = (TILE_PX + 2 * pad) as usize;
        let world = (TILE_PX as u64) << self.zoom; // source pixels around the world
        let mut cache: HashMap<(u32, u32), Pixels> = HashMap::new();
        let mut any = false;
        let mut sample = |sx: i64, sy: i64| -> f32 {
            let sx = sx.rem_euclid(world as i64) as u64;
            let sy = sy.clamp(0, world as i64 - 1) as u64;
            let key = ((sx / 256) as u32, (sy / 256) as u32);
            let px = cache.entry(key).or_insert_with(|| self.load(key.0, key.1));
            match px {
                Some(p) => {
                    any = true;
                    p[(sy % 256 * 256 + sx % 256) as usize]
                }
                None => 0.0,
            }
        };

        let origin = |t: u32| i64::from(t) * i64::from(TILE_PX) - i64::from(pad);
        let mut g = Grid::new(size, size, 0.0);
        if tile.z <= self.zoom {
            let f = 1i64 << (self.zoom - tile.z);
            let (ox, oy) = (origin(tile.x) * f, origin(tile.y) * f);
            let n = (f * f) as f32;
            for j in 0..size {
                for i in 0..size {
                    let mut acc = 0.0;
                    for b in 0..f {
                        for a in 0..f {
                            acc += sample(ox + i as i64 * f + a, oy + j as i64 * f + b);
                        }
                    }
                    g.set(i, j, acc / n);
                }
            }
        } else {
            let f = f64::from(1u32 << (tile.z - self.zoom));
            for j in 0..size {
                for i in 0..size {
                    // Pixel centre in source pixels, then bilinear between the four nearest centres.
                    let sx = (origin(tile.x) as f64 + i as f64 + 0.5) / f - 0.5;
                    let sy = (origin(tile.y) as f64 + j as f64 + 0.5) / f - 0.5;
                    let (x0, y0) = (sx.floor(), sy.floor());
                    let (fx, fy) = ((sx - x0) as f32, (sy - y0) as f32);
                    let (x0, y0) = (x0 as i64, y0 as i64);
                    let top = sample(x0, y0) * (1.0 - fx) + sample(x0 + 1, y0) * fx;
                    let bot = sample(x0, y0 + 1) * (1.0 - fx) + sample(x0 + 1, y0 + 1) * fx;
                    g.set(i, j, top * (1.0 - fy) + bot * fy);
                }
            }
        }
        any.then_some(g)
    }
}

/// Procedural mountains, for demos and tests without downloading elevation data. Detail finer
/// than about two pixels is left out at each zoom, the way a real DEM would be generalised.
pub struct Synthetic {
    noise: Perlin,
    warp: Perlin,
    /// Wavelength of the largest ridges, in metres.
    pub scale_m: f64,
    /// Elevation range in metres.
    pub relief_m: f32,
}

impl Synthetic {
    pub fn new(seed: u32) -> Self {
        Self {
            noise: Perlin::new(seed),
            warp: Perlin::new(seed.wrapping_mul(7).wrapping_add(3)),
            scale_m: 14_000.0,
            relief_m: 1_600.0,
        }
    }

    /// Elevation in metres at Web Mercator metres `(mx, my)`, keeping octaves longer than `min_wave_m`.
    pub fn elevation(&self, mx: f64, my: f64, min_wave_m: f64) -> f32 {
        let (x, y) = (mx / self.scale_m, my / self.scale_m);
        let wx = x + 0.55 * self.warp.fbm(x, y, 3);
        let wy = y + 0.55 * self.warp.fbm(x + 3.1, y + 7.7, 3);
        let (mut h, mut amp, mut freq, mut weight) = (0.0, 0.5, 1.0, 1.0);
        for o in 0..10 {
            let wave = self.scale_m / freq;
            let keep = ((wave / min_wave_m - 1.0) / 1.5).clamp(0.0, 1.0);
            if keep == 0.0 {
                break;
            }
            let mut n = 1.0
                - self
                    .noise
                    .get(wx * freq + o as f64 * 1.7, wy * freq - o as f64 * 2.3)
                    .abs();
            n *= n;
            n *= weight;
            weight = (n * 1.8).min(1.0);
            h += n * amp * keep;
            amp *= 0.5;
            freq *= 2.05;
        }
        h += 0.45 * self.noise.fbm(x * 0.35 + 11.0, y * 0.35 + 3.0, 2);
        (h.max(0.0) as f32) * self.relief_m
    }
}

impl DemSource for Synthetic {
    fn window(&self, tile: TileId, pad: u32) -> Option<Grid> {
        const C: f64 = 40_075_016.686;
        let size = (TILE_PX + 2 * pad) as usize;
        let world_px = f64::from(TILE_PX) * f64::from(1u32 << tile.z);
        let px_m = C / world_px;
        let ox = f64::from(tile.x) * f64::from(TILE_PX) - f64::from(pad);
        let oy = f64::from(tile.y) * f64::from(TILE_PX) - f64::from(pad);
        Some(Grid::from_fn(size, size, |i, j| {
            let mx = (ox + i as f64 + 0.5) / world_px * C - C / 2.0;
            let my = C / 2.0 - (oy + j as f64 + 0.5) / world_px * C;
            self.elevation(mx, my, 2.5 * px_m)
        }))
    }
}

/// Seeded 2D gradient noise.
struct Perlin {
    perm: [u8; 512],
    grad: [(f64, f64); 256],
}

impl Perlin {
    fn new(seed: u32) -> Self {
        let mut s = seed;
        let mut rnd = move || {
            // mulberry32
            s = s.wrapping_add(0x6D2B_79F5);
            let mut t = (s ^ (s >> 15)).wrapping_mul(1 | s);
            t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
            f64::from(t ^ (t >> 14)) / 4_294_967_296.0
        };
        let mut p: Vec<u8> = (0..=255).collect();
        for i in (1..256).rev() {
            let j = (rnd() * (i + 1) as f64) as usize;
            p.swap(i, j);
        }
        let mut perm = [0u8; 512];
        for i in 0..512 {
            perm[i] = p[i & 255];
        }
        let mut grad = [(0.0, 0.0); 256];
        for g in grad.iter_mut() {
            let a = rnd() * std::f64::consts::TAU;
            *g = (a.cos(), a.sin());
        }
        Self { perm, grad }
    }

    fn get(&self, x: f64, y: f64) -> f64 {
        let (xf0, yf0) = (x.floor(), y.floor());
        let (xf, yf) = (x - xf0, y - yf0);
        let (xi, yi) = ((xf0 as i64 & 255) as usize, (yf0 as i64 & 255) as usize);
        let g = |i: usize, j: usize, dx: f64, dy: f64| {
            let h = self.perm[self.perm[i] as usize + j] as usize;
            self.grad[h].0 * dx + self.grad[h].1 * dy
        };
        let fade = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let (u, v) = (fade(xf), fade(yf));
        let a0 = g(xi, yi, xf, yf);
        let b0 = g(xi + 1, yi, xf - 1.0, yf);
        let a1 = g(xi, yi + 1, xf, yf - 1.0);
        let b1 = g(xi + 1, yi + 1, xf - 1.0, yf - 1.0);
        let top = a0 + (b0 - a0) * u;
        let bot = a1 + (b1 - a1) * u;
        top + (bot - top) * v
    }

    fn fbm(&self, x: f64, y: f64, octaves: u32) -> f64 {
        let (mut s, mut a, mut f) = (0.0, 0.5, 1.0);
        for _ in 0..octaves {
            s += a * self.get(x * f, y * f);
            a *= 0.5;
            f *= 2.0;
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_windows_agree_across_tile_edges() {
        let s = Synthetic::new(7);
        let a = s
            .window(
                TileId {
                    z: 12,
                    x: 3500,
                    y: 1580,
                },
                8,
            )
            .unwrap();
        let b = s
            .window(
                TileId {
                    z: 12,
                    x: 3501,
                    y: 1580,
                },
                8,
            )
            .unwrap();
        // Column 256+8 of tile a is column 8 of tile b (same ground pixel).
        for j in 0..a.height {
            assert!((a.get(264, j) - b.get(8, j)).abs() < 1e-3);
        }
    }
}
