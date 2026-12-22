//! Reads tiles out of a PMTiles v3 archive on disk.

use crate::pmtiles::{tile_id, Entry, GZIP, HEADER_LEN};
use crate::tile::TileId;
use flate2::read::GzDecoder;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Leaf directories kept decoded. A world archive has thousands, at about 100 KB each.
const LEAVES: usize = 256;
/// The spec advises against directories deeper than this.
const MAX_DEPTH: usize = 4;

/// What the tiles of an archive are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileType {
    Mvt,
    Png,
    Jpeg,
    Webp,
    Avif,
    Mlt,
    Unknown(u8),
}

/// A PMTiles v3 archive open for reading. Threads can share it.
pub struct PmtilesReader {
    file: File,
    root: Vec<Entry>,
    metadata: String,
    leaves_offset: u64,
    leaves_length: u64,
    data_offset: u64,
    data_length: u64,
    tiles_gzipped: bool,
    tile_type: TileType,
    zooms: (u8, u8),
    bounds: [f64; 4],
    fingerprint: u64,
    leaves: Mutex<Leaves>,
}

#[derive(Default)]
struct Leaves {
    clock: u64,
    /// When each leaf was last used, by its offset.
    map: HashMap<u64, (u64, Arc<Vec<Entry>>)>,
}

impl PmtilesReader {
    /// Opens an archive and reads its header, root directory and metadata.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut h = [0; HEADER_LEN];
        if size < h.len() as u64 {
            return Err(invalid("not a PMTiles v3 archive"));
        }
        read_exact_at(&file, &mut h, 0)?;
        if &h[..7] != b"PMTiles" || h[7] != 3 {
            return Err(invalid("not a PMTiles v3 archive"));
        }
        let number = |i: usize| {
            let at = 8 + 8 * i;
            u64::from_le_bytes(h[at..at + 8].try_into().expect("eight bytes"))
        };
        for (offset, length) in [(0, 1), (2, 3), (4, 5), (6, 7)] {
            if number(offset)
                .checked_add(number(length))
                .is_none_or(|end| end > size)
            {
                return Err(invalid(
                    "the archive is cut short: download or copy it again",
                ));
            }
        }
        if h[97] != GZIP {
            return Err(invalid("directories are not gzip-compressed"));
        }
        let tiles_gzipped = match h[98] {
            // 0 is "unknown"; writers use it for images, which are stored as they are.
            0 | 1 => false,
            GZIP => true,
            c => {
                return Err(invalid(format!(
                    "tiles use compression {c}; only gzip or none can be read"
                )))
            }
        };
        let read = |offset, length| {
            let mut buf = vec![0; length as usize];
            read_exact_at(&file, &mut buf, offset).map(|()| buf)
        };
        let root = read(number(0), number(1))?;
        let metadata = gunzip(&read(number(2), number(3))?)?;

        // FNV-1a over everything that describes the tiles, short of reading them.
        let fingerprint = h
            .iter()
            .chain(&root)
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        Ok(Self {
            root: read_directory(&root)?,
            metadata: String::from_utf8(metadata)
                .map_err(|_| invalid("the metadata is not text"))?,
            leaves_offset: number(4),
            leaves_length: number(5),
            data_offset: number(6),
            data_length: number(7),
            tiles_gzipped,
            tile_type: match h[99] {
                1 => TileType::Mvt,
                2 => TileType::Png,
                3 => TileType::Jpeg,
                4 => TileType::Webp,
                5 => TileType::Avif,
                6 => TileType::Mlt,
                n => TileType::Unknown(n),
            },
            zooms: (h[100], h[101]),
            bounds: [102, 106, 110, 114].map(|at| {
                let e7 = i32::from_le_bytes(h[at..at + 4].try_into().expect("four bytes"));
                f64::from(e7) / 1e7
            }),
            fingerprint,
            leaves: Mutex::default(),
            file,
        })
    }

    pub fn tile_type(&self) -> TileType {
        self.tile_type
    }

    /// The lowest and highest zoom.
    pub fn zooms(&self) -> (u8, u8) {
        self.zooms
    }

    /// West, south, east, north in degrees, as the archive states them.
    pub fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    /// The JSON metadata object, as text.
    pub fn metadata(&self) -> &str {
        &self.metadata
    }

    /// A number that differs between archives, from the header and root directory.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// One tile, decompressed, or `None` when the archive does not have it.
    pub fn tile(&self, id: TileId) -> io::Result<Option<Vec<u8>>> {
        let id = tile_id(id);
        self.find(|entries| {
            let e = entries[..entries.partition_point(|e| e.tile_id <= id)].last()?;
            // A leaf covers everything up to the next entry.
            (e.run_length == 0 || id < e.tile_id + u64::from(e.run_length)).then_some(*e)
        })
    }

    /// The first tile of the archive.
    pub(crate) fn first_tile(&self) -> io::Result<Option<Vec<u8>>> {
        self.find(|entries| entries.first().copied())
    }

    fn find(&self, pick: impl Fn(&[Entry]) -> Option<Entry>) -> io::Result<Option<Vec<u8>>> {
        let mut found = pick(&self.root);
        for _ in 0..MAX_DEPTH {
            let Some(e) = found else {
                return Ok(None);
            };
            if e.run_length > 0 {
                let bytes = self.section(self.data_offset, self.data_length, &e)?;
                return if self.tiles_gzipped {
                    gunzip(&bytes).map(Some)
                } else {
                    Ok(Some(bytes))
                };
            }
            found = pick(&self.leaf(&e)?);
        }
        Err(invalid("directories are nested too deeply"))
    }

    fn leaf(&self, e: &Entry) -> io::Result<Arc<Vec<Entry>>> {
        {
            let mut leaves = self.leaves.lock().expect("leaf lock");
            leaves.clock += 1;
            let now = leaves.clock;
            if let Some((used, leaf)) = leaves.map.get_mut(&e.offset) {
                *used = now;
                return Ok(leaf.clone());
            }
        }
        let bytes = self.section(self.leaves_offset, self.leaves_length, e)?;
        let leaf = Arc::new(read_directory(&bytes)?);
        let mut leaves = self.leaves.lock().expect("leaf lock");
        if leaves.map.len() >= LEAVES {
            let oldest = leaves.map.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| *k);
            oldest.map(|k| leaves.map.remove(&k));
        }
        let now = leaves.clock;
        leaves.map.insert(e.offset, (now, leaf.clone()));
        Ok(leaf)
    }

    /// The bytes an entry points at, in the section at `offset`.
    fn section(&self, offset: u64, length: u64, e: &Entry) -> io::Result<Vec<u8>> {
        if e.offset
            .checked_add(u64::from(e.length))
            .is_none_or(|end| end > length)
        {
            return Err(invalid("a directory points outside the archive"));
        }
        let mut buf = vec![0; e.length as usize];
        read_exact_at(&self.file, &mut buf, offset + e.offset)?;
        Ok(buf)
    }
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

fn gunzip(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut out)?;
    Ok(out)
}

/// Reads without moving a shared file position, so threads do not wait for each other.
#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn read_varint(b: &mut &[u8]) -> io::Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = b
            .split_first()
            .ok_or_else(|| invalid("a directory is cut short"))?;
        *b = rest;
        v |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(v);
        }
    }
    Err(invalid("a directory holds a number over 64 bits"))
}

/// Decompresses and parses a directory (spec 4.3).
pub(crate) fn read_directory(compressed: &[u8]) -> io::Result<Vec<Entry>> {
    let bytes = gunzip(compressed)?;
    let b = &mut bytes.as_slice();
    let too_large = |_| invalid("a directory holds a number over 32 bits");
    let n = read_varint(b)?;
    // Every entry takes four bytes or more.
    if n > bytes.len() as u64 / 4 {
        return Err(invalid("a directory is cut short"));
    }
    let mut entries = Vec::with_capacity(n as usize);
    let mut tile_id = 0u64;
    for _ in 0..n {
        tile_id = tile_id
            .checked_add(read_varint(b)?)
            .ok_or_else(|| invalid("a tile id is out of range"))?;
        entries.push(Entry {
            tile_id,
            offset: 0,
            length: 0,
            run_length: 0,
        });
    }
    for e in &mut entries {
        e.run_length = read_varint(b)?.try_into().map_err(too_large)?;
    }
    for e in &mut entries {
        e.length = read_varint(b)?.try_into().map_err(too_large)?;
    }
    let mut end = None;
    for e in &mut entries {
        e.offset = match (read_varint(b)?, end) {
            (0, Some(end)) => end,
            (0, None) => return Err(invalid("a directory starts without an offset")),
            (v, _) => v - 1,
        };
        end = e.offset.checked_add(u64::from(e.length));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::{gzip, Archive, PmtilesWriter};
    use crate::tile::TileFormat;

    #[test]
    fn reads_back_every_tile_through_leaves() {
        let path = std::env::temp_dir().join(format!("imhof-reader-{}", std::process::id()));
        let mut w = PmtilesWriter::new(TileFormat::Mvt);
        let z = 8;
        let content = |x: u32, y: u32| {
            // Some repeat, some are missing.
            let n = x.wrapping_mul(2_654_435_761).rotate_left(9) ^ y.wrapping_mul(40_503);
            (!n.is_multiple_of(7)).then(|| {
                if n.is_multiple_of(5) {
                    b"sea".to_vec()
                } else {
                    n.to_le_bytes().repeat(1 + n as usize % 9)
                }
            })
        };
        let all = || (0..1 << z).flat_map(|x| (0..1 << z).map(move |y| TileId { z, x, y }));
        for id in all() {
            if let Some(c) = content(id.x, id.y) {
                w.add_gzipped(id, &gzip(&c)).unwrap();
            }
        }
        let mut file = Vec::new();
        let written = w.finish(&mut file, &Archive::default()).unwrap();
        assert!(written.leaf_directories > 0, "{written:?}");
        std::fs::write(&path, &file).unwrap();

        let r = PmtilesReader::open(&path).unwrap();
        assert_eq!((r.tile_type(), r.zooms()), (TileType::Mvt, (z, z)));
        assert_eq!(r.metadata(), "{}");
        assert_eq!(r.bounds(), Archive::default().bounds);
        for id in all() {
            assert_eq!(r.tile(id).unwrap(), content(id.x, id.y), "{id:?}");
        }
        assert!(r.tile(TileId { z: 7, x: 3, y: 3 }).unwrap().is_none());
        assert!(r.tile(TileId { z: 9, x: 3, y: 3 }).unwrap().is_none());

        std::fs::write(&path, &file[..file.len() - 1]).unwrap();
        let err = PmtilesReader::open(&path).err().unwrap().to_string();
        assert!(err.contains("cut short"), "{err}");
        std::fs::write(&path, b"PK").unwrap();
        assert!(PmtilesReader::open(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }
}
