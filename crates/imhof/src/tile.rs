//! One hillshade tile: DEM window → blur → shade → level polygons → MVT or MLT.

use crate::config::{Config, Encoding, Style};
use crate::contour::contour;
use crate::dem::DemSource;
use crate::geom::{clip, contains, signed_area, signed_area_i, simplify, smooth, Ring};
use crate::grid::{gaussian_blur, Grid};
use crate::mlt::{self, LevelFeature};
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
        self.lat_at(f64::from(TILE_PX) / 2.0)
    }

    /// Latitude `row` pixels below the tile's top edge; the row may lie outside the tile.
    pub fn lat_at(&self, row: f64) -> f64 {
        let n = f64::from(1u32 << self.z);
        let y = (f64::from(self.y) + row / f64::from(TILE_PX)) / n;
        (std::f64::consts::PI * (1.0 - 2.0 * y))
            .sinh()
            .atan()
            .to_degrees()
    }
}

/// The tile encoding to write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TileFormat {
    /// Mapbox Vector Tile 2.1 (`.mvt`, `application/vnd.mapbox-vector-tile`).
    #[default]
    Mvt,
    /// MapLibre Tile (`.mlt`), read by MapLibre GL JS 5.12+ and MapLibre Native.
    Mlt,
}

impl TileFormat {
    /// The file extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mvt => "mvt",
            Self::Mlt => "mlt",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TileOutput {
    pub bytes: Vec<u8>,
    pub features: usize,
    pub rings: usize,
    pub vertices: usize,
}

/// Builds the tile as MVT, or returns `None` when the source has no data or the tile would be empty.
pub fn render_tile(dem: &dyn DemSource, id: TileId, config: &Config) -> Option<TileOutput> {
    render_tile_as(dem, id, config, TileFormat::Mvt)
}

/// Builds the tile in `format`, or returns `None` when the source has no data or the tile would be
/// empty.
pub fn render_tile_as(
    dem: &dyn DemSource,
    id: TileId,
    config: &Config,
    format: TileFormat,
) -> Option<TileOutput> {
    render_levels(dem, id, config).map(|levels| levels.encode(format))
}

/// The level polygons of one tile, ready to encode in any [`TileFormat`]. Building them is the
/// expensive part, so a tile wanted in several formats is built once.
#[derive(Clone, Debug)]
pub struct Levels {
    id: TileId,
    layer: String,
    extent: u32,
    /// (feature id, class, level, polygons), shadow levels first.
    features: Vec<(u64, &'static str, u32, Vec<Polygon>)>,
}

impl Levels {
    /// Encodes the tile.
    ///
    /// # Panics
    /// If the MLT encoder rejects the layer, which would be a bug in imhof's geometry.
    pub fn encode(&self, format: TileFormat) -> TileOutput {
        let mut out = TileOutput {
            features: self.features.len(),
            ..TileOutput::default()
        };
        for (_, _, _, polygons) in &self.features {
            for p in polygons {
                out.rings += 1 + p.holes.len();
                out.vertices += p.exterior.len() + p.holes.iter().map(Vec::len).sum::<usize>();
            }
        }
        out.bytes = match format {
            TileFormat::Mvt => {
                let mut layer = LayerBuilder::new(&self.layer, self.extent);
                for (fid, class, level, polygons) in &self.features {
                    let props = [
                        ("class", Value::String((*class).into())),
                        ("level", Value::Uint(u64::from(*level))),
                    ];
                    layer.add(*fid, &props, polygons);
                }
                encode_tile(&[layer])
            }
            TileFormat::Mlt => {
                let features: Vec<_> = self
                    .features
                    .iter()
                    .map(|(fid, class, level, polygons)| LevelFeature {
                        id: *fid,
                        class,
                        level: *level,
                        polygons,
                    })
                    .collect();
                mlt::encode_layer(&self.layer, self.extent, &features)
                    .unwrap_or_else(|e| panic!("MLT encoding of {:?} failed: {e}", self.id))
            }
        };
        out
    }
}

/// Builds the level polygons of a tile, or returns `None` when the source has no data or the tile
/// would be empty.
pub fn render_levels(dem: &dyn DemSource, id: TileId, config: &Config) -> Option<Levels> {
    let s = config.style_for(id.z);
    let pad = s.buffer + (s.blur * 3.0).ceil() as u32 + 2;
    let shade = shade_window(dem, id, &s, config.sea_level, pad)?;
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

    let mut features = Vec::new();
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
            features.push((id_base + k as u64, class, k as u32, polygons));
        }
    }
    if features.is_empty() {
        return None;
    }
    Some(Levels {
        id,
        layer: s.layer.clone(),
        extent: s.extent,
        features,
    })
}

/// The shade of a tile and `pad` pixels around it, or `None` without data or land.
fn shade_window(
    dem: &dyn DemSource,
    id: TileId,
    s: &Style,
    sea_level: Option<f32>,
    pad: u32,
) -> Option<Grid> {
    let mut elevation = dem.window(id, pad)?;
    if let Some(sea) = sea_level {
        if elevation.data.iter().all(|&v| v <= sea) {
            return None;
        }
        elevation.data.iter_mut().for_each(|v| *v = v.max(sea));
    }
    Some(hillshade(
        &gaussian_blur(&elevation, s.blur),
        // Per row, so shading also meets at tile edges at low zooms, where a tile spans many degrees.
        |row| pixel_size_m(id.z, id.lat_at(row as f64 + 0.5 - f64::from(pad))),
        s.z_factor,
        s.azimuth,
        s.altitude,
    ))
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
    fn mlt_tile_holds_the_same_features() {
        let id = TileId {
            z: 12,
            x: 3502,
            y: 1577,
        };
        let cfg = Config::default();
        let mvt = render_tile_as(&Synthetic::new(7), id, &cfg, TileFormat::Mvt).unwrap();
        let mlt = render_tile_as(&Synthetic::new(7), id, &cfg, TileFormat::Mlt).unwrap();
        assert_eq!(
            (mvt.features, mvt.rings, mvt.vertices),
            (mlt.features, mlt.rings, mlt.vertices)
        );

        let layers = mlt_core::Parser::default()
            .parse_layers(&mlt.bytes)
            .unwrap();
        let tile = layers
            .into_iter()
            .next()
            .unwrap()
            .into_tile(&mut mlt_core::Decoder::default())
            .unwrap()
            .unwrap();
        assert_eq!(tile.name(), "hillshade");
        assert_eq!(tile.features().len(), mlt.features);
        let rings: usize = tile
            .features()
            .iter()
            .map(|f| match f.geometry() {
                mlt_core::geo_types::Geometry::Polygon(p) => 1 + p.interiors().len(),
                mlt_core::geo_types::Geometry::MultiPolygon(m) => {
                    m.0.iter().map(|p| 1 + p.interiors().len()).sum()
                }
                g => panic!("not a polygon: {g:?}"),
            })
            .sum();
        assert_eq!(rings, mlt.rings);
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
        let shade = hillshade(&gaussian_blur(&g, s.blur), |_| 30.0, 1.0, 315.0, 45.0);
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

    #[test]
    fn shading_meets_at_the_edge_between_latitudes() {
        // At zoom 2 the tiles above and below this edge span 19 and 67 degrees of latitude.
        struct Waves;
        impl DemSource for Waves {
            fn window(&self, t: TileId, pad: u32) -> Option<Grid> {
                let n = (TILE_PX + 2 * pad) as usize;
                let at = |t: u32, i: usize| f64::from(t * TILE_PX) + i as f64 - f64::from(pad);
                Some(Grid::from_fn(n, n, |i, j| {
                    let (x, y) = (at(t.x, i), at(t.y, j));
                    (2000.0 + 2000.0 * (x / 9.0).sin() * (y / 7.0).cos()) as f32
                }))
            }
        }
        let s = Style {
            z_factor: 20.0,
            ..Style::default()
        };
        let shade = |y| shade_window(&Waves, TileId { z: 2, x: 1, y }, &s, Some(0.0), 20).unwrap();
        let (north, south) = (shade(0), shade(1));
        for j in 0..8 {
            for i in 20..276 {
                let (a, b) = (north.get(i, 268 + j), south.get(i, 12 + j));
                assert!((a - b).abs() < 1e-4, "{i},{j}: {a} {b}");
            }
        }
    }

    #[test]
    fn sea_floor_is_not_shaded() {
        /// The synthetic mountains, moved down by some metres.
        struct Sunk(Synthetic, f32);
        impl DemSource for Sunk {
            fn window(&self, t: TileId, pad: u32) -> Option<Grid> {
                Some(self.0.window(t, pad)?.map(|v| v - self.1))
            }
        }
        let id = TileId {
            z: 12,
            x: 3502,
            y: 1577,
        };
        let deep = Sunk(Synthetic::new(7), 10_000.0);
        let cfg = Config::default();
        let bathymetry = Config {
            sea_level: None,
            ..Config::default()
        };
        assert!(render_tile(&deep, id, &cfg).is_none());
        let floor = render_tile(&deep, id, &bathymetry).unwrap();
        // Half under water: a coast, with less to draw than the whole relief.
        let coast = render_tile(&Sunk(Synthetic::new(7), 800.0), id, &cfg).unwrap();
        assert!(coast.vertices < floor.vertices);
    }
}
