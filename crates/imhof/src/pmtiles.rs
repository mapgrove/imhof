//! PMTiles v3 archives: one file holding every tile, read over HTTP range requests.
//!
//! Spec: <https://github.com/protomaps/PMTiles/blob/main/spec/v3/spec.md>. Tiles are stored
//! gzip-compressed, clustered in tile-id order, with identical tiles stored once. Directories and
//! metadata are gzip-compressed; leaf directories are added only when the root directory would
//! not fit in the first 16 KiB.
//!
//! ```no_run
//! use imhof::pmtiles::{gzip, Archive, PmtilesWriter};
//! use imhof::{TileFormat, TileId};
//! // Tiles wait in a temporary file; use PmtilesWriter::new to keep a small archive in memory.
//! let spool = std::fs::File::options()
//!     .read(true).write(true).create(true).truncate(true).open("out.pmtiles.part")?;
//! let mut w = PmtilesWriter::with_spool(TileFormat::Mvt, spool);
//! w.add_gzipped(TileId { z: 0, x: 0, y: 0 }, &gzip(b"...tile bytes..."))?;
//! let file = std::fs::File::create("out.pmtiles")?;
//! w.finish(std::io::BufWriter::new(file), &Archive::default())?;
//! std::fs::remove_file("out.pmtiles.part")?;
//! # Ok::<(), std::io::Error>(())
//! ```

pub use crate::pmtiles_reader::{PmtilesReader, TileType};
use crate::tile::{TileFormat, TileId};
use flate2::{write::GzEncoder, Compression};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

pub(crate) const HEADER_LEN: usize = 127;
/// Header plus root directory must fit in the first 16 KiB.
const MAX_ROOT_LEN: usize = 16_384 - HEADER_LEN;
pub(crate) const GZIP: u8 = 2;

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
pub(crate) struct Entry {
    pub(crate) tile_id: u64,
    pub(crate) offset: u64,
    pub(crate) length: u32,
    pub(crate) run_length: u32,
}

/// A tile in the spool: 32 bytes of memory each, for as many tiles as the archive has.
struct Record {
    tile_id: u64,
    /// Where the tile starts in the spool.
    source: u64,
    /// Hash of the content while tiles are added; its offset in the archive once laid out.
    hash_or_offset: u64,
    length: u32,
    run_length: u32,
}

impl Record {
    fn entry(&self) -> Entry {
        Entry {
            tile_id: self.tile_id,
            offset: self.hash_or_offset,
            length: self.length,
            run_length: self.run_length,
        }
    }
}

/// Collects gzip-compressed tiles in any order and writes them as one PMTiles v3 archive.
///
/// Tile data waits in a *spool* until [`finish`](Self::finish): a file, given to
/// [`with_spool`](Self::with_spool), or memory. Only 32 bytes per tile stay in memory besides.
/// Adding tiles in [`tile_id`] order lets `finish` read the spool front to back.
pub struct PmtilesWriter<S = Cursor<Vec<u8>>> {
    format: TileFormat,
    spool: S,
    spooled: u64,
    records: Vec<Record>,
    min_zoom: u8,
    max_zoom: u8,
}

impl PmtilesWriter {
    /// A writer that keeps all tile data in memory.
    pub fn new(format: TileFormat) -> Self {
        Self::with_spool(format, Cursor::new(Vec::new()))
    }
}

impl<S: Read + Write + Seek> PmtilesWriter<S> {
    /// A writer that keeps tile data in `spool`: an empty file open for reading and writing. It
    /// grows to the size of all tiles, and is the caller's to delete afterwards.
    pub fn with_spool(format: TileFormat, spool: S) -> Self {
        Self {
            format,
            spool,
            spooled: 0,
            records: Vec::new(),
            min_zoom: u8::MAX,
            max_zoom: 0,
        }
    }

    /// Adds a tile whose bytes are already gzip-compressed (see [`gzip`]). Adding the same tile
    /// twice keeps the last one. After an error the writer cannot be used further.
    pub fn add_gzipped(&mut self, id: TileId, gzipped: &[u8]) -> io::Result<()> {
        self.spool.write_all(gzipped)?;
        self.record(id, gzipped)
    }

    fn record(&mut self, id: TileId, gzipped: &[u8]) -> io::Result<()> {
        let invalid = |what| io::Error::new(io::ErrorKind::InvalidInput, what);
        let length = u32::try_from(gzipped.len()).map_err(|_| invalid("tile over 4 GiB"))?;
        if length == 0 {
            return Err(invalid("empty tile"));
        }
        let mut hasher = DefaultHasher::new();
        hasher.write(gzipped);
        self.records.push(Record {
            tile_id: tile_id(id),
            source: self.spooled,
            hash_or_offset: hasher.finish(),
            length,
            run_length: 1,
        });
        self.spooled += u64::from(length);
        self.min_zoom = self.min_zoom.min(id.z);
        self.max_zoom = self.max_zoom.max(id.z);
        Ok(())
    }

    /// Adds the next tile of a spool that an earlier writer left behind, to carry on where it
    /// stopped. Give the spool to [`with_spool`](Self::with_spool) at its start, name its tiles in
    /// the order they were added, with their gzipped lengths, and only then add new ones.
    pub fn add_spooled(&mut self, id: TileId, length: u32) -> io::Result<()> {
        let mut bytes = vec![0; length as usize];
        self.spool.read_exact(&mut bytes)?;
        self.record(id, &bytes)
    }

    /// Bytes of tile data added so far.
    pub fn spooled(&self) -> u64 {
        self.spooled
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Points tiles with the same content at the first of them, in tile-id order. Returns the spool
    /// positions that several tiles now share.
    fn share_contents(&mut self) -> io::Result<HashMap<u64, Option<u64>>> {
        let mut shared = HashMap::new();
        self.records
            .sort_unstable_by_key(|r| (r.hash_or_offset, r.length, r.tile_id));
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for group in self
            .records
            .chunk_by_mut(|p, q| (p.hash_or_offset, p.length) == (q.hash_or_offset, q.length))
        {
            let Some((first, rest)) = group.split_first_mut().filter(|(_, r)| !r.is_empty()) else {
                continue;
            };
            read_at(&mut self.spool, first.source, first.length, &mut a)?;
            for r in rest {
                // Equal hashes are only a hint: compare the bytes.
                read_at(&mut self.spool, r.source, r.length, &mut b)?;
                if a == b {
                    r.source = first.source;
                    shared.insert(first.source, None);
                }
            }
        }
        self.records.sort_unstable_by_key(|r| r.tile_id);
        Ok(shared)
    }

    /// Writes the archive: header, root directory, metadata, leaf directories, tile data.
    pub fn finish(mut self, mut out: impl Write, archive: &Archive) -> io::Result<Written> {
        if self.records.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a PMTiles archive needs at least one tile",
            ));
        }
        // Of tiles added twice, keep the one that came last.
        self.records
            .sort_unstable_by_key(|r| (r.tile_id, std::cmp::Reverse(r.source)));
        self.records.dedup_by_key(|r| r.tile_id);
        let addressed = self.records.len() as u64;
        let mut shared = self.share_contents()?;

        // Clustered: contents get their place in the order tiles first use them.
        let mut data_len = 0u64;
        let mut contents = 0u64;
        for r in &mut self.records {
            let known = shared.get_mut(&r.source);
            r.hash_or_offset = match known {
                Some(Some(offset)) => *offset,
                known => {
                    let offset = data_len;
                    if let Some(k) = known {
                        *k = Some(offset);
                    }
                    data_len += u64::from(r.length);
                    contents += 1;
                    offset
                }
            };
        }
        // Consecutive ids with the same content share one entry.
        self.records.dedup_by(|r, last| {
            let same = r.hash_or_offset == last.hash_or_offset
                && last.tile_id + u64::from(last.run_length) == r.tile_id
                && last.run_length < u32::MAX;
            last.run_length += u32::from(same);
            same
        });
        let records = &self.records;

        let (root, leaves, leaf_count) = directories(records);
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
            addressed,
            records.len() as u64,
            contents,
        ] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        let (min_z, max_z) = (self.min_zoom, self.max_zoom);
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
        // Neighbours in the spool are copied as one piece.
        let mut written = 0;
        let mut piece = 0..0;
        for r in records {
            if r.hash_or_offset != written {
                continue; // content an earlier tile brought along
            }
            written += u64::from(r.length);
            if r.source != piece.end {
                copy(&mut self.spool, piece, &mut out)?;
                piece = r.source..r.source;
            }
            piece.end += u64::from(r.length);
        }
        copy(&mut self.spool, piece, &mut out)?;
        out.flush()?;
        Ok(Written {
            bytes: data_offset + data_len,
            addressed_tiles: addressed,
            tile_entries: records.len() as u64,
            tile_contents: contents,
            leaf_directories: leaf_count,
        })
    }
}

fn read_at(
    spool: &mut (impl Read + Seek),
    at: u64,
    length: u32,
    buf: &mut Vec<u8>,
) -> io::Result<()> {
    buf.resize(length as usize, 0);
    spool.seek(SeekFrom::Start(at))?;
    spool.read_exact(buf)
}

fn copy(
    spool: &mut (impl Read + Seek),
    range: std::ops::Range<u64>,
    out: &mut impl Write,
) -> io::Result<()> {
    const CHUNK: u64 = 1 << 20;
    let mut buf = Vec::new();
    let mut at = range.start;
    while at < range.end {
        let n = CHUNK.min(range.end - at);
        read_at(spool, at, n as u32, &mut buf)?;
        out.write_all(&buf)?;
        at += n;
    }
    Ok(())
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Serializes and compresses a directory (spec 4.2).
fn directory(entries: impl ExactSizeIterator<Item = Entry> + Clone) -> Vec<u8> {
    let mut b = Vec::new();
    varint(&mut b, entries.len() as u64);
    let mut last = 0;
    for e in entries.clone() {
        varint(&mut b, e.tile_id - last);
        last = e.tile_id;
    }
    for e in entries.clone() {
        varint(&mut b, u64::from(e.run_length));
    }
    for e in entries.clone() {
        varint(&mut b, u64::from(e.length));
    }
    let mut end = None;
    for e in entries {
        let contiguous = end == Some(e.offset);
        varint(&mut b, if contiguous { 0 } else { e.offset + 1 });
        end = Some(e.offset + u64::from(e.length));
    }
    gzip(&b)
}

/// The root directory, the leaf directories section and the number of leaves. Leaves start at
/// 4096 entries, or more for very large archives, and double until the root fits.
fn directories(records: &[Record]) -> (Vec<u8>, Vec<u8>, u64) {
    // An entry takes a byte or more, even compressed well: do not try the hopeless.
    if records.len() < 1 << 20 {
        let root = directory(records.iter().map(Record::entry));
        if root.len() <= MAX_ROOT_LEN {
            return (root, Vec::new(), 0);
        }
    }
    let mut leaf_size = (records.len() / 3500).max(4096);
    loop {
        let mut leaves = Vec::new();
        let mut root_entries = Vec::new();
        for chunk in records.chunks(leaf_size) {
            let leaf = directory(chunk.iter().map(Record::entry));
            root_entries.push(Entry {
                tile_id: chunk[0].tile_id,
                offset: leaves.len() as u64,
                length: leaf.len() as u32,
                run_length: 0,
            });
            leaves.extend_from_slice(&leaf);
        }
        let root = directory(root_entries.iter().copied());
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
        w.add_gzipped(t(1, 1, 0), &gzip(b"d")).unwrap();
        w.add_gzipped(t(0, 0, 0), &gzip(b"a")).unwrap();
        w.add_gzipped(t(1, 0, 0), &gzip(b"same")).unwrap();
        w.add_gzipped(t(1, 0, 1), &gzip(b"same")).unwrap();
        w.add_gzipped(t(2, 0, 0), &gzip(b"a")).unwrap();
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
                w.add_gzipped(t(8, x, y), &gzip(body.as_bytes())).unwrap();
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
    /// Deterministic varied tiles, some of them equal.
    fn some_tiles() -> Vec<(TileId, Vec<u8>)> {
        let mut tiles = Vec::new();
        for z in 0..6u8 {
            for x in 0..1u32 << z {
                for y in 0..1u32 << z {
                    let body = match (x * 7 + y * 3) % 5 {
                        0 => "flat".to_owned(),
                        1 => format!("half {}", x / 2),
                        _ => format!("{z}/{x}/{y}").repeat((x + y) as usize % 9 + 1),
                    };
                    tiles.push((t(z, x, y), gzip(body.as_bytes())));
                }
            }
        }
        tiles.sort_by_key(|(id, _)| tile_id(*id));
        tiles
    }

    fn write<S: Read + Write + Seek>(
        mut w: PmtilesWriter<S>,
        tiles: &[(TileId, Vec<u8>)],
    ) -> (Vec<u8>, Written) {
        for (id, bytes) in tiles {
            w.add_gzipped(*id, bytes).unwrap();
        }
        let mut file = Vec::new();
        let written = w.finish(&mut file, &Archive::default()).unwrap();
        (file, written)
    }

    #[test]
    fn spool_and_order_do_not_change_the_archive() {
        let tiles = some_tiles();
        let (expected, written) = write(PmtilesWriter::new(TileFormat::Mvt), &tiles);
        assert!(written.tile_contents < written.tile_entries);
        assert!(written.tile_entries < written.addressed_tiles);

        let mut shuffled = tiles.clone();
        let n = shuffled.len();
        for i in 0..n {
            shuffled.swap(i, (i * 7919 + 13) % n);
        }
        // An outdated version of a tile comes first and must not survive.
        shuffled.insert(0, (tiles[40].0, gzip(b"outdated")));
        let (memory, _) = write(PmtilesWriter::new(TileFormat::Mvt), &shuffled);
        assert!(memory == expected);

        let path = std::env::temp_dir().join(format!("imhof-spool-{}", std::process::id()));
        let spool = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let (file, _) = write(PmtilesWriter::with_spool(TileFormat::Mvt, spool), &shuffled);
        std::fs::remove_file(&path).unwrap();
        assert!(file == expected);

        // Every tile reads back.
        let u = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().unwrap()) as usize;
        let root = read_directory(&file[u(8)..u(8) + u(16)]);
        for (id, bytes) in &tiles {
            let id = tile_id(*id);
            let e = root[root.partition_point(|e| e.tile_id <= id) - 1];
            assert!(id < e.tile_id + u64::from(e.run_length));
            let at = u(56) + e.offset as usize;
            assert_eq!(&file[at..at + e.length as usize], bytes);
        }
    }

    #[test]
    fn a_left_behind_spool_can_be_continued() {
        let tiles = some_tiles();
        let (expected, _) = write(PmtilesWriter::new(TileFormat::Mvt), &tiles);
        let (before, after) = tiles.split_at(700);
        let mut first = PmtilesWriter::new(TileFormat::Mvt);
        for (id, bytes) in before {
            first.add_gzipped(*id, bytes).unwrap();
        }
        let spool = Cursor::new(first.spool.into_inner());

        let mut second = PmtilesWriter::with_spool(TileFormat::Mvt, spool);
        for (id, bytes) in before {
            second.add_spooled(*id, bytes.len() as u32).unwrap();
        }
        assert_eq!(second.spooled(), first.spooled);
        assert!(second.add_spooled(t(9, 0, 0), 1).is_err(), "nothing left");
        let (file, _) = write(second, after);
        assert!(file == expected);
    }

    #[test]
    fn tiles_with_colliding_hashes_stay_apart() {
        let mut w = PmtilesWriter::new(TileFormat::Mvt);
        for (x, body) in [b"aaaa", b"bbbb", b"aaaa"].iter().enumerate() {
            w.add_gzipped(t(2, x as u32, 0), *body).unwrap();
        }
        w.records.iter_mut().for_each(|r| r.hash_or_offset = 1);
        let mut file = Vec::new();
        let written = w.finish(&mut file, &Archive::default()).unwrap();
        assert_eq!(written.tile_contents, 2);
        assert!(file.ends_with(b"aaaabbbb"));
    }

    #[test]
    fn empty_input_is_an_error() {
        let mut w = PmtilesWriter::new(TileFormat::Mvt);
        assert!(w.add_gzipped(t(0, 0, 0), b"").is_err());
        assert!(w.finish(Vec::new(), &Archive::default()).is_err());
    }
}
