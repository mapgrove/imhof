//! One hillshade tile: DEM window → blur → shade → level polygons → MVT.

use crate::config::{Config, Encoding, Style};
use crate::contour::contour;
use crate::dem::DemSource;
use crate::geom::{clip, contains, signed_area, signed_area_i, simplify, smooth, Ring};
use crate::grid::gaussian_blur;
use crate::mvt::{encode_tile, LayerBuilder, Polygon, Value};
use crate::shade::{hillshade, pixel_size_m};

/// DEM pixels per tile side. Output geometry is scaled from this grid to the MVT extent.
pub const TILE_PX: u32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileId {
    pub fn center_lat(&self) -> f64 {
        let n = f64::from(1u32 << self.z);
        let yc = (f64::from(self.y) + 0.5) / n;
        (std::f64::consts::PI * (1.0 - 2.0 * yc))
            .sinh()
            .atan()
            .to_degrees()
    }
}

#[derive(Clone, Debug, Default)]
pub struct TileOutput {
    pub bytes: Vec<u8>,
    pub features: usize,
    pub rings: usize,
    pub vertices: usize,
}

/// Builds the tile, or returns `None` when the source has no data or the tile would be empty.
pub fn render_tile(dem: &dyn DemSource, id: TileId, config: &Config) -> Option<TileOutput> {
    let s = config.style_for(id.z);
    let pad = s.buffer + (s.blur * 3.0).ceil() as u32 + 2;
    let elevation = dem.window(id, pad)?;
    let blurred = gaussian_blur(&elevation, s.blur);
    let shade = hillshade(
        &blurred,
        pixel_size_m(id.z, id.center_lat()),
        s.z_factor,
        s.azimuth,
        s.altitude,
    );
    let dark = shade.map(|v| -v);

    let shadow: Vec<_> = s
        .shadow
        .iter()
        .map(|&t| prepare(contour(&dark, -t), &s, pad))
        .collect();
    let highlight: Vec<_> = s
        .highlight
        .iter()
        .map(|&t| prepare(contour(&shade, t), &s, pad))
        .collect();

    let mut layer = LayerBuilder::new(&s.layer, s.extent);
    let mut out = TileOutput::default();
    for (class, levels, id_base) in [("shadow", &shadow, 1u64), ("highlight", &highlight, 101u64)] {
        for (k, rings) in levels.iter().enumerate() {
            let rings = match s.encoding {
                Encoding::Stacked => rings.clone(),
                Encoding::Bands => {
                    // Band k = level k minus level k+1: add the next level's rings reversed.
                    let mut r = rings.clone();
                    if let Some(next) = levels.get(k + 1) {
                        r.extend(
                            next.iter()
                                .map(|ring| ring.iter().rev().copied().collect::<Vec<_>>()),
                        );
                    }
                    r
                }
            };
            let polygons = group(rings);
            if polygons.is_empty() {
                continue;
            }
            out.features += 1;
            for p in &polygons {
                out.rings += 1 + p.holes.len();
                out.vertices += p.exterior.len() + p.holes.iter().map(Vec::len).sum::<usize>();
            }
            let props = [
                ("class", Value::String(class.into())),
                ("level", Value::Uint(k as u64)),
            ];
            layer.add(id_base + k as u64, &props, &polygons);
        }
    }
    if layer.is_empty() {
        return None;
    }
    out.bytes = encode_tile(&[layer]);
    Some(out)
}

/// Cleans rings in window pixels and turns them into tile coordinates.
fn prepare(rings: Vec<Ring>, s: &Style, pad: u32) -> Vec<Vec<[i32; 2]>> {
    let pad = pad as f32;
    let (lo, hi) = (-(s.buffer as f32), (TILE_PX + s.buffer) as f32);
    let scale = s.extent as f32 / TILE_PX as f32;
    let mut out = Vec::new();
    for r in rings {
        if signed_area(&r).abs() < s.min_area {
            continue;
        }
        let mut r = simplify(&r, s.simplify);
        if r.len() < 3 {
            continue;
        }
        if s.smooth > 0 {
            r = smooth(&r, s.smooth);
        }
        let r: Ring = r.iter().map(|p| [p[0] - pad, p[1] - pad]).collect();
        let r = clip(&r, lo, hi);
        let mut q: Vec<[i32; 2]> = Vec::with_capacity(r.len());
        for p in r {
            let pt = [(p[0] * scale).round() as i32, (p[1] * scale).round() as i32];
            if q.last() != Some(&pt) {
                q.push(pt);
            }
        }
        while q.len() > 1 && q.first() == q.last() {
            q.pop();
        }
        if q.len() >= 3 && signed_area_i(&q) != 0 {
            out.push(q);
        }
    }
    out
}

/// Pairs each hole with the smallest exterior that contains it.
fn group(rings: Vec<Vec<[i32; 2]>>) -> Vec<Polygon> {
    let (mut ext, holes): (Vec<_>, Vec<_>) = rings.into_iter().partition(|r| signed_area_i(r) > 0);
    ext.sort_by_key(|r| signed_area_i(r));
    let bbox = |r: &[[i32; 2]]| {
        r.iter()
            .fold([i32::MAX, i32::MAX, i32::MIN, i32::MIN], |b, p| {
                [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ]
            })
    };
    let boxes: Vec<_> = ext.iter().map(|r| bbox(r)).collect();
    let mut polys: Vec<Polygon> = ext
        .into_iter()
        .map(|e| Polygon {
            exterior: e,
            holes: vec![],
        })
        .collect();
    for h in holes {
        let p = h[0];
        let owner = (0..polys.len()).find(|&i| {
            let b = boxes[i];
            p[0] >= b[0]
                && p[0] <= b[2]
                && p[1] >= b[1]
                && p[1] <= b[3]
                && contains(&polys[i].exterior, p)
        });
        if let Some(i) = owner {
            polys[i].holes.push(h);
        }
    }
    polys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dem::Synthetic;

    #[test]
    fn synthetic_tile_has_both_classes() {
        let t = render_tile(
            &Synthetic::new(7),
            TileId {
                z: 12,
                x: 3502,
                y: 1577,
            },
            &Config::default(),
        )
        .unwrap();
        assert!(t.features >= 4, "features: {}", t.features);
        assert!(t.bytes.len() > 100);
    }

    #[test]
    fn stacked_levels_nest() {
        let cfg = Config::default();
        let s = cfg.style_for(12);
        let dem = Synthetic::new(7);
        let pad = s.buffer + 5;
        let g = dem
            .window(
                TileId {
                    z: 12,
                    x: 3502,
                    y: 1577,
                },
                pad,
            )
            .unwrap();
        let shade = hillshade(&gaussian_blur(&g, s.blur), 30.0, 1.0, 315.0, 45.0);
        let area = |t: f32| -> i64 {
            prepare(contour(&shade.map(|v| -v), -t), &s, pad)
                .iter()
                .map(|r| signed_area_i(r))
                .sum()
        };
        // Darker thresholds cover less ground.
        assert!(area(0.64) > area(0.52) && area(0.52) > area(0.38));
    }

    #[test]
    fn group_puts_hole_in_its_exterior() {
        let ext = vec![[0, 0], [100, 0], [100, 100], [0, 100]];
        let hole = vec![[10, 10], [10, 20], [20, 20], [20, 10]];
        let other = vec![[200, 0], [300, 0], [300, 100], [200, 100]];
        let p = group(vec![other, hole, ext]);
        assert_eq!(p.len(), 2);
        assert_eq!(p.iter().map(|p| p.holes.len()).sum::<usize>(), 1);
        assert_eq!(
            p.iter().find(|p| !p.holes.is_empty()).unwrap().exterior[0],
            [0, 0]
        );
    }
}
