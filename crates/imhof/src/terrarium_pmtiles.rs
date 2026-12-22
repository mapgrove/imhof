//! A PMTiles archive of Terrarium tiles as an elevation source, such as
//! [Mapterhorn](https://mapterhorn.com)'s.

use crate::dem::DemSource;
use crate::grid::Grid;
use crate::mosaic::{self, Cache, Pixels, Tiles};
use crate::pmtiles::{PmtilesReader, TileType};
use crate::terrarium::{decode_png, elevations, DEFAULT_CACHE_BYTES};
use crate::tile::{TileId, TILE_PX};
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Terrarium-encoded WebP or PNG tiles in one PMTiles archive, 256 pixels wide or a multiple
/// such as 512.
///
/// Every zoom is read from the archive's own tiles, so low zooms need no overviews. Zooms above
/// the archive's are interpolated from its highest zoom, also where that zoom has no tiles: with
/// an archive that reaches different zooms in different places, set
/// [`with_max_zoom`](Self::with_max_zoom) to one it has everywhere.
pub struct TerrariumPmtiles {
    archive: PmtilesReader,
    /// Width of a tile in pixels: 256 << `shift`.
    tile_px: u32,
    shift: u8,
    max_zoom: u8,
    cache: Cache,
    failure: OnceLock<String>,
}

impl TerrariumPmtiles {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let invalid = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
        let archive = PmtilesReader::open(path)?;
        let kind = archive.tile_type();
        if !matches!(kind, TileType::Webp | TileType::Png) {
            return Err(invalid(format!(
                "the archive holds {kind:?} tiles, not elevations as WebP or PNG"
            )));
        }
        let (min_zoom, max_zoom) = archive.zooms();
        if min_zoom > max_zoom || max_zoom > 24 {
            return Err(invalid(format!(
                "zooms {min_zoom} to {max_zoom} make no sense"
            )));
        }
        let first = archive
            .first_tile()?
            .ok_or_else(|| invalid("the archive is empty".into()))?;
        let (tile_px, _) = decode(kind, &first)
            .ok_or_else(|| invalid(format!("its first tile is not a readable {kind:?}")))?;
        let times = tile_px / TILE_PX;
        if tile_px % TILE_PX != 0 || !times.is_power_of_two() || times > 16 {
            return Err(invalid(format!(
                "tiles are {tile_px} pixels wide; 256, 512 and so on can be read"
            )));
        }
        Ok(Self {
            archive,
            tile_px,
            shift: times.trailing_zeros() as u8,
            max_zoom,
            cache: Cache::new(DEFAULT_CACHE_BYTES, tile_px),
            failure: OnceLock::new(),
        })
    }

    /// Sets how much memory decoded tiles may take, shared by all threads (512 MB by default).
    pub fn with_cache_bytes(mut self, bytes: usize) -> Self {
        self.cache = Cache::new(bytes, self.tile_px);
        self
    }

    /// Leaves out the archive's zooms above `zoom`, in the archive's own numbering.
    pub fn with_max_zoom(mut self, zoom: u8) -> Self {
        self.max_zoom = zoom.clamp(self.archive.zooms().0, self.archive.zooms().1);
        self
    }

    /// The archive behind this source, for its metadata and zooms.
    pub fn archive(&self) -> &PmtilesReader {
        &self.archive
    }
}

impl Tiles for TerrariumPmtiles {
    fn tile_px(&self) -> u32 {
        self.tile_px
    }

    fn pixel_zooms(&self) -> (u8, u8) {
        (
            self.archive.zooms().0 + self.shift,
            self.max_zoom + self.shift,
        )
    }

    fn pixels(&self, z: u8, x: u32, y: u32) -> Pixels {
        let id = TileId {
            z: z - self.shift,
            x,
            y,
        };
        self.cache.get((z, x, y), || {
            let kind = self.archive.tile_type();
            let failed = |what: String| {
                let TileId { z, x, y } = id;
                let _ = self.failure.set(format!("DEM tile {z}/{x}/{y} {what}"));
                None
            };
            match self.archive.tile(id) {
                Ok(Some(bytes)) => match decode(kind, &bytes) {
                    Some((px, m)) if px == self.tile_px => Some(Arc::new(m)),
                    _ => failed(format!(
                        "is not a readable {kind:?} of {0}x{0} pixels",
                        self.tile_px
                    )),
                },
                Ok(None) => None,
                Err(e) => failed(format!("cannot be read: {e}")),
            }
        })
    }
}

impl DemSource for TerrariumPmtiles {
    fn window(&self, tile: TileId, pad: u32) -> Option<Grid> {
        mosaic::window(self, tile, pad)
    }

    fn failure(&self) -> Option<&str> {
        self.failure.get().map(String::as_str)
    }
}

/// Width and elevations of a square tile.
fn decode(kind: TileType, bytes: &[u8]) -> Option<(u32, Vec<f32>)> {
    if kind == TileType::Png {
        return decode_png(bytes);
    }
    let mut webp = image_webp::WebPDecoder::new(io::Cursor::new(bytes)).ok()?;
    let (width, height) = webp.dimensions();
    if width != height {
        return None;
    }
    let channels = if webp.has_alpha() { 4 } else { 3 };
    let mut buf = vec![0; webp.output_buffer_size()?];
    webp.read_image(&mut buf).ok()?;
    Some((width, elevations(&buf, channels)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::{gzip, Archive, PmtilesWriter};
    use crate::tile::TileFormat;
    use std::path::PathBuf;

    /// An archive that is removed when the test ends.
    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Elevation of a pixel, on the Terrarium grid; differs per zoom, so a wrong zoom shows.
    fn metres(z: u8, x: u32, y: u32) -> f32 {
        ((x * 37 + y * 91) % 1009) as f32 * 1.25 - 200.0 + f32::from(z) * 1000.0
    }

    fn webp(px: u32, f: impl Fn(u32, u32) -> f32) -> Vec<u8> {
        let rgb: Vec<u8> = (0..px * px)
            .flat_map(|i| {
                let v = ((f(i % px, i / px) + 32768.0) * 256.0) as u32;
                let [_, r, g, b] = v.to_be_bytes();
                [r, g, b]
            })
            .collect();
        let mut out = Vec::new();
        image_webp::WebPEncoder::new(&mut out)
            .encode(&rgb, px, px, image_webp::ColorType::Rgb8)
            .unwrap();
        out
    }

    fn archive(name: &str, tiles: &[(TileId, Vec<u8>)]) -> Temp {
        let mut w = PmtilesWriter::new(TileFormat::Mvt);
        for (id, bytes) in tiles {
            w.add_gzipped(*id, &gzip(bytes)).unwrap();
        }
        let mut file = Vec::new();
        w.finish(&mut file, &Archive::default()).unwrap();
        file[99] = 4; // WebP
        let path = std::env::temp_dir().join(format!("imhof-{name}-{}", std::process::id()));
        std::fs::write(&path, file).unwrap();
        Temp(path)
    }

    fn t(z: u8, x: u32, y: u32) -> TileId {
        TileId { z, x, y }
    }

    /// 512-pixel tiles for the whole world at zooms 0 to 2.
    fn world() -> Vec<(TileId, Vec<u8>)> {
        // Encoding is slow without optimization, so all tests share one set.
        static WORLD: OnceLock<Vec<(TileId, Vec<u8>)>> = OnceLock::new();
        let ids = (0..=2u8)
            .flat_map(|z| (0..1 << z).flat_map(move |x| (0..1 << z).map(move |y| t(z, x, y))));
        let tile = |id: TileId| {
            let at = |i, j| metres(id.z + 1, id.x * 512 + i, id.y * 512 + j);
            (id, webp(512, at))
        };
        WORLD.get_or_init(|| ids.map(tile).collect()).clone()
    }

    #[test]
    fn each_zoom_comes_from_its_own_tiles() {
        let file = archive("dem-zooms", &world());
        let dem = TerrariumPmtiles::open(&file.0).unwrap();
        for z in 1..=3u8 {
            let world = 256i64 << z;
            for (x, y) in (0..1 << z).flat_map(|x| (0..1 << z).map(move |y| (x, y))) {
                let g = dem.window(t(z, x, y), 5).unwrap();
                for (i, j) in [(0, 0), (5, 5), (130, 77), (260, 261), (265, 265)] {
                    let gx = i64::from(x) * 256 - 5 + i as i64;
                    let gy = i64::from(y) * 256 - 5 + j as i64;
                    let want = metres(
                        z,
                        gx.rem_euclid(world) as u32,
                        gy.clamp(0, world - 1) as u32,
                    );
                    assert_eq!(g.get(i, j), want, "{z}/{x}/{y} pixel {i},{j}");
                }
            }
        }
        // One 512-pixel tile is finer than zoom 0 needs.
        let g = dem.window(t(0, 0, 0), 0).unwrap();
        let mean = [(40, 60), (41, 60), (40, 61), (41, 61)]
            .map(|(x, y)| metres(1, x, y))
            .iter()
            .sum::<f32>()
            / 4.0;
        assert!((g.get(20, 30) - mean).abs() < 0.01);
        assert!(dem.failure().is_none());
    }

    #[test]
    fn zooms_above_are_interpolated_from_the_highest() {
        let file = archive("dem-above", &world());
        let level = |dem: &TerrariumPmtiles, z| dem.window(t(z, 0, 0), 0).unwrap().get(100, 100);
        let dem = TerrariumPmtiles::open(&file.0).unwrap();
        // Elevations carry their pixel zoom in the thousands (plus -200 to 1060).
        assert!((2800.0..4100.0).contains(&level(&dem, 5)));
        let capped = dem.with_max_zoom(1);
        assert!((1800.0..3100.0).contains(&level(&capped, 5)));
        assert_eq!(level(&capped, 2), metres(2, 100, 100));
    }

    #[test]
    fn damaged_tiles_are_reported() {
        let mut tiles = world();
        tiles.last_mut().unwrap().1 = b"RIFF but not really".to_vec();
        let file = archive("dem-damaged", &tiles);
        let dem = TerrariumPmtiles::open(&file.0).unwrap();
        dem.window(t(3, 0, 0), 0).unwrap();
        assert_eq!(dem.failure(), None);
        assert!(dem.window(t(3, 7, 7), 0).is_none());
        let failure = dem.failure().unwrap();
        assert!(failure.contains("2/3/3 is not a readable"), "{failure}");
    }

    #[test]
    fn other_archives_are_refused() {
        let file = archive("dem-other", &world());
        let mut bytes = std::fs::read(&file.0).unwrap();
        bytes[99] = 1; // MVT
        std::fs::write(&file.0, bytes).unwrap();
        let err = TerrariumPmtiles::open(&file.0).err().unwrap().to_string();
        assert!(err.contains("holds Mvt tiles"), "{err}");
    }
}
