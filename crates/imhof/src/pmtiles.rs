//! A PMTiles v3 archive writer: one file holding every tile, read over HTTP range requests.
//!
//! Spec: <https://github.com/protomaps/PMTiles/blob/main/spec/v3/spec.md>. Tiles are stored
//! gzip-compressed, clustered in tile-id order, with identical tiles stored once. Directories and
//! metadata are gzip-compressed; leaf directories are added only when the root directory would
//! not fit in the first 16 KiB.
//!
//! ```no_run
//! use imhof::pmtiles::{gzip, Archive, PmtilesWriter};
//! use imhof::{TileFormat, TileId};
//! let mut w = PmtilesWriter::new(TileFormat::Mvt);
//! w.add_gzipped(TileId { z: 0, x: 0, y: 0 }, gzip(b"...tile bytes..."));
//! let file = std::fs::File::create("out.pmtiles")?;
//! w.finish(std::io::BufWriter::new(file), &Archive::default())?;
//! # Ok::<(), std::io::Error>(())
//! ```

use crate::tile::{TileFormat, TileId};
use flate2::{write::GzEncoder, Compression};
use std::collections::HashMap;
use std::io::{self, Write};

const HEADER_LEN: usize = 127;
/// Header plus root directory must fit in the first 16 KiB.
const MAX_ROOT_LEN: usize = 16_384 - HEADER_LEN;
const GZIP: u8 = 2;

/// Gzip-compresses a tile or directory, the way the archive stores them.
pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut e = GzEncoder::new(Vec::new(), Compression::default());
    e.write_all(bytes).expect("writing to memory");
    e.finish().expect("writing to memory")
}

/// The Hilbert tile id of PMTiles v3: tiles of all lower zooms first, then the position of
/// (x, y) along the Hilbert curve of zoom `z`.
pub fn tile_id(t: TileId) -> u64 {
    let z = u32::from(t.z);
    let (mut x, mut y) = (u64::from(t.x), u64::from(t.y));
    let mut acc = ((1u64 << (2 * z)) - 1) / 3;
    for a in (0..z).rev() {
        let s = 1u64 << a;
        let rx = u64::from(s & x != 0);
        let ry = u64::from(s & y != 0);
        // Each quadrant at this level holds s * s tiles.
        acc += ((3 * rx) ^ ry) << (2 * a);
        // Rotate the quadrant so the curve stays continuous.
        if ry == 0 {
            if rx == 1 {
                x = s - 1 - (x & (s - 1));
                y = s - 1 - (y & (s - 1));
            }
            std::mem::swap(&mut x, &mut y);
        }
    }
    acc
}

/// What the header and metadata say about the archive, besides the tiles themselves.
#[derive(Clone, Debug)]
pub struct Archive {
    /// West, south, east, north in degrees.
    pub bounds: [f64; 4],
    /// Longitude, latitude and zoom a viewer may open at.
    pub center: [f64; 2],
    pub center_zoom: u8,
    /// The JSON metadata object, as text: TileJSON fields such as `vector_layers` and
    /// `attribution`. It is stored as given, so it must be valid JSON.
    pub metadata: String,
}

impl Default for Archive {
    fn default() -> Self {
        Self {
            bounds: [-180.0, -85.051_129, 180.0, 85.051_129],
            center: [0.0, 0.0],
            center_zoom: 0,
            metadata: "{}".to_owned(),
        }
    }
}

/// Sizes of a written archive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub bytes: u64,
    pub addressed_tiles: u64,
    pub tile_entries: u64,
    pub tile_contents: u64,
    pub leaf_directories: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    tile_id: u64,
    offset: u64,
    length: u32,
    run_length: u32,
}

/// Collects gzip-compressed tiles in any order and writes them as one PMTiles v3 archive.
///
/// Tiles are held in memory until [`PmtilesWriter::finish`]: a few tens of megabytes for a region.
pub struct PmtilesWriter {
    format: TileFormat,
    tiles: Vec<(u64, TileId, Vec<u8>)>,
}

impl PmtilesWriter {
    pub fn new(format: TileFormat) -> Self {
        Self {
            format,
            tiles: Vec::new(),
        }
    }

    /// Adds a tile whose bytes are already gzip-compressed (see [`gzip`]). Adding the same tile
    /// twice keeps the last one.
    pub fn add_gzipped(&mut self, id: TileId, gzipped: Vec<u8>) {
        self.tiles.push((tile_id(id), id, gzipped));
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// Writes the archive: header, root directory, metadata, leaf directories, tile data.
    pub fn finish(mut self, mut out: impl Write, archive: &Archive) -> io::Result<Written> {
        if self.tiles.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a PMTiles archive needs at least one tile",
            ));
        }
        // Clustered: tile data in tile-id order. A stable sort keeps the last of duplicate ids last.
        self.tiles.sort_by_key(|t| t.0);
        self.tiles.dedup_by(|later, earlier| {
            if later.0 == earlier.0 {
                std::mem::swap(later, earlier);
                true
            } else {
                false
            }
        });

        let mut entries: Vec<Entry> = Vec::new();
        let mut data_len = 0u64;
        let mut contents = 0u64;
        let mut seen: HashMap<&[u8], u64> = HashMap::new();
        let mut order: Vec<&[u8]> = Vec::new();
        for (id, _, bytes) in &self.tiles {
            let length = u32::try_from(bytes.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "tile over 4 GiB"))?;
            if length == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty tile"));
            }
            let offset = match seen.get(bytes.as_slice()) {
                Some(&o) => o,
                None => {
                    let o = data_len;
                    seen.insert(bytes, o);
                    order.push(bytes);
                    data_len += u64::from(length);
                    contents += 1;
                    o
                }
            };
            // Consecutive ids with the same content share one entry.
            if let Some(last) = entries.last_mut() {
                if last.offset == offset
                    && last.tile_id + u64::from(last.run_length) == *id
                    && last.run_length < u32::MAX
                {
                    last.run_length += 1;
                    continue;
                }
            }
            entries.push(Entry {
                tile_id: *id,
                offset,
                length,
                run_length: 1,
            });
        }

        let (root, leaves, leaf_count) = directories(&entries);
        let metadata = gzip(archive.metadata.as_bytes());

        let root_offset = HEADER_LEN as u64;
        let metadata_offset = root_offset + root.len() as u64;
        let leaves_offset = metadata_offset + metadata.len() as u64;
        let data_offset = leaves_offset + leaves.len() as u64;

        let mut h = Vec::with_capacity(HEADER_LEN);
        h.extend_from_slice(b"PMTiles");
        h.push(3);
        for v in [
            root_offset,
            root.len() as u64,
            metadata_offset,
            metadata.len() as u64,
            leaves_offset,
            leaves.len() as u64,
            data_offset,
            data_len,
            self.tiles.len() as u64,
            entries.len() as u64,
            contents,
        ] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        let zooms = self.tiles.iter().map(|t| t.1.z);
        let (min_z, max_z) = (zooms.clone().min().unwrap_or(0), zooms.max().unwrap_or(0));
        h.push(1); // clustered
        h.push(GZIP); // internal compression
        h.push(GZIP); // tile compression
        h.push(match self.format {
            TileFormat::Mvt => 1,
            TileFormat::Mlt => 6,
        });
        h.push(min_z);
        h.push(max_z);
        let pos = |lon: f64, lat: f64, h: &mut Vec<u8>| {
            h.extend_from_slice(&((lon * 1e7).round() as i32).to_le_bytes());
            h.extend_from_slice(&((lat * 1e7).round() as i32).to_le_bytes());
        };
        let [w, s, e, n] = archive.bounds;
        pos(w, s, &mut h);
        pos(e, n, &mut h);
        h.push(archive.center_zoom.clamp(min_z, max_z));
        pos(archive.center[0], archive.center[1], &mut h);
        debug_assert_eq!(h.len(), HEADER_LEN);

        out.write_all(&h)?;
        out.write_all(&root)?;
        out.write_all(&metadata)?;
        out.write_all(&leaves)?;
        for bytes in order {
            out.write_all(bytes)?;
        }
        out.flush()?;
        Ok(Written {
            bytes: data_offset + data_len,
            addressed_tiles: self.tiles.len() as u64,
            tile_entries: entries.len() as u64,
            tile_contents: contents,
            leaf_directories: leaf_count,
        })
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Serializes and compresses a directory (spec 4.2).
fn directory(entries: &[Entry]) -> Vec<u8> {
    let mut b = Vec::new();
    varint(&mut b, entries.len() as u64);
    let mut last = 0;
    for e in entries {
        varint(&mut b, e.tile_id - last);
        last = e.tile_id;
    }
    for e in entries {
        varint(&mut b, u64::from(e.run_length));
    }
    for e in entries {
        varint(&mut b, u64::from(e.length));
    }
    for (i, e) in entries.iter().enumerate() {
        let contiguous =
            i > 0 && e.offset == entries[i - 1].offset + u64::from(entries[i - 1].length);
        varint(&mut b, if contiguous { 0 } else { e.offset + 1 });
    }
    gzip(&b)
}

/// The root directory, the leaf directories section and the number of leaves. Leaves start at
/// 4096 entries and double until the root fits, as the reference writers do.
fn directories(entries: &[Entry]) -> (Vec<u8>, Vec<u8>, u64) {
    let root = directory(entries);
    if root.len() <= MAX_ROOT_LEN {
        return (root, Vec::new(), 0);
    }
    let mut leaf_size = 4096;
    loop {
        let mut leaves = Vec::new();
        let mut root_entries = Vec::new();
        for chunk in entries.chunks(leaf_size) {
            let leaf = directory(chunk);
            root_entries.push(Entry {
                tile_id: chunk[0].tile_id,
                offset: leaves.len() as u64,
                length: leaf.len() as u32,
                run_length: 0,
            });
            leaves.extend_from_slice(&leaf);
        }
        let root = directory(&root_entries);
        if root.len() <= MAX_ROOT_LEN {
            return (root, leaves, root_entries.len() as u64);
        }
        leaf_size *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

    fn t(z: u8, x: u32, y: u32) -> TileId {
        TileId { z, x, y }
    }

    #[test]
    fn tile_ids_match_the_spec_table() {
        assert_eq!(tile_id(t(0, 0, 0)), 0);
        assert_eq!(tile_id(t(1, 0, 0)), 1);
        assert_eq!(tile_id(t(1, 0, 1)), 2);
        assert_eq!(tile_id(t(1, 1, 1)), 3);
        assert_eq!(tile_id(t(1, 1, 0)), 4);
        assert_eq!(tile_id(t(2, 0, 0)), 5);
        assert_eq!(tile_id(t(12, 3423, 1763)), 19_078_479);
    }

    fn read_varint(b: &[u8], i: &mut usize) -> u64 {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let byte = b[*i];
            *i += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return v;
            }
            shift += 7;
        }
    }

    fn gunzip(b: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        GzDecoder::new(b).read_to_end(&mut out).unwrap();
        out
    }

    /// Decodes a directory as spec 4.3 describes.
    fn read_directory(b: &[u8]) -> Vec<Entry> {
        let b = gunzip(b);
        let mut i = 0;
        let n = read_varint(&b, &mut i) as usize;
        let mut es = vec![
            Entry {
                tile_id: 0,
                offset: 0,
                length: 0,
                run_length: 0
            };
            n
        ];
        let mut last = 0;
        for e in &mut es {
            last += read_varint(&b, &mut i);
            e.tile_id = last;
        }
        for e in &mut es {
            e.run_length = read_varint(&b, &mut i) as u32;
        }
        for e in &mut es {
            e.length = read_varint(&b, &mut i) as u32;
        }
        for k in 0..n {
            let v = read_varint(&b, &mut i);
            es[k].offset = if v == 0 {
                es[k - 1].offset + u64::from(es[k - 1].length)
            } else {
                v - 1
            };
        }
        es
    }

    #[test]
    fn archive_round_trips() {
        let mut w = PmtilesWriter::new(TileFormat::Mlt);
        // Out of order, with two identical neighbours (run) and one identical far tile (dedup).
        w.add_gzipped(t(1, 1, 0), gzip(b"d"));
        w.add_gzipped(t(0, 0, 0), gzip(b"a"));
        w.add_gzipped(t(1, 0, 0), gzip(b"same"));
        w.add_gzipped(t(1, 0, 1), gzip(b"same"));
        w.add_gzipped(t(2, 0, 0), gzip(b"a"));
        let mut file = Vec::new();
        let written = w
            .finish(
                &mut file,
                &Archive {
                    bounds: [128.0, 37.5, 129.0, 38.5],
                    center: [128.5, 38.0],
                    center_zoom: 1,
                    metadata: r#"{"vector_layers":[]}"#.to_owned(),
                },
            )
            .unwrap();
        assert_eq!(written.bytes, file.len() as u64);
        assert_eq!(&file[..7], b"PMTiles");
        assert_eq!(file[7], 3);
        let u = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().unwrap());
        assert_eq!(u(8), 127);
        assert_eq!(
            (u(72), u(80), u(88)),
            (5, 4, 3),
            "addressed, entries, contents"
        );
        assert_eq!(&file[96..102], &[1, 2, 2, 6, 0, 2]);
        let i32le = |at: usize| i32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        assert_eq!((i32le(102), i32le(106)), (1_280_000_000, 375_000_000));

        let root = read_directory(&file[u(8) as usize..(u(8) + u(16)) as usize]);
        let ids: Vec<_> = root.iter().map(|e| (e.tile_id, e.run_length)).collect();
        assert_eq!(ids, [(0, 1), (1, 2), (4, 1), (5, 1)]);
        assert_eq!(
            root[0].offset, root[3].offset,
            "duplicate content stored once"
        );

        let data = u(56) as usize;
        let tile = |e: &Entry| gunzip(&file[data + e.offset as usize..][..e.length as usize]);
        assert_eq!(tile(&root[1]), b"same");
        assert_eq!(tile(&root[2]), b"d");
        let meta = gunzip(&file[u(24) as usize..(u(24) + u(32)) as usize]);
        assert_eq!(meta, br#"{"vector_layers":[]}"#);
    }

    #[test]
    fn large_archives_use_leaf_directories() {
        // An irregular, sparse set with varied lengths, so the root cannot fit in 16 KiB.
        let mut w = PmtilesWriter::new(TileFormat::Mvt);
        let mut seed = 1u32;
        let mut count = 0;
        for x in 0..256u32 {
            for y in 0..256u32 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if seed >> 30 == 0 {
                    continue;
                }
                let body = "x".repeat((seed >> 20) as usize % 300 + 1) + &format!("{x}/{y}");
                w.add_gzipped(t(8, x, y), gzip(body.as_bytes()));
                count += 1;
            }
        }
        let mut file = Vec::new();
        let written = w.finish(&mut file, &Archive::default()).unwrap();
        assert!(written.leaf_directories > 0);
        let u = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().unwrap());
        assert!(127 + u(16) <= 16_384);
        let root = read_directory(&file[127..(127 + u(16)) as usize]);
        let leaves_at = u(40) as usize;
        let mut total = 0;
        for leaf in &root {
            assert_eq!(leaf.run_length, 0);
            let es =
                read_directory(&file[leaves_at + leaf.offset as usize..][..leaf.length as usize]);
            total += es.iter().map(|e| e.run_length as usize).sum::<usize>();
        }
        assert_eq!(total, count);
    }
}
