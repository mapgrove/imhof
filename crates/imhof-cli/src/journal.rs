//! A record of finished batches next to the output, so an interrupted build can continue.
//!
//! The file starts with one line describing the build. Each batch follows as a frame: payload
//! length and CRC-32 (both `u32`, little-endian), then the payload. A frame cut short by the
//! interruption is dropped, and its batch is built again.

use anyhow::{bail, Context, Result};
use imhof::TileId;
use std::fs::{File, TryLockError};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

/// Size of one tile in one format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub bytes: u32,
    pub gzip_bytes: u32,
    pub vertices: u32,
}

/// What a finished batch produced.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// The last tile of the batch, empty or not.
    pub last: TileId,
    pub empty: u32,
    /// Seconds spent on this zoom so far.
    pub seconds: f64,
    /// The tiles that were written, with a size for each format.
    pub tiles: Vec<(TileId, Vec<Size>)>,
}

pub struct Journal {
    file: File,
    batches: usize,
    finished: bool,
    discarded: Option<String>,
    /// Deleted once the build is finished, or when it ends before its first batch.
    files: Vec<PathBuf>,
}

impl Journal {
    /// Opens the journal at `path`. If an interrupted build left one, `replay` gets its batches in
    /// order; with `restart` it is discarded instead. `build` is one line that says what is being
    /// built: continuing something else is an error. `data` lists files that belong to the journal.
    pub fn open(
        path: PathBuf,
        data: &[PathBuf],
        build: &str,
        restart: bool,
        mut replay: impl FnMut(Batch) -> Result<()>,
    ) -> Result<Self> {
        let name = path.display().to_string();
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("creating {name}"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("another imhof is building this output now"),
            // Some network file systems cannot lock; build without the check there.
            Err(TryLockError::Error(_)) => {}
        }
        let mut reader = BufReader::new(&file);
        let mut head = Vec::new();
        reader.read_until(b'\n', &mut head)?;
        let mut batches = 0;
        let mut end = head.len() as u64;
        let mut fresh = true;
        let mut discarded = None;
        // Without a whole first line no batch was finished either.
        if let Some(old) = head.strip_suffix(b"\n") {
            fresh = restart || old != build.as_bytes();
            if fresh {
                discarded = Some(String::from_utf8_lossy(old).into_owned());
            }
            if fresh && !restart && read_frame(&mut reader)?.is_some() {
                bail!(
                    "{name} belongs to an unfinished build with other settings, DEM tiles or imhof \
                     version. Run that command again to continue it, or add --restart to discard it"
                );
            }
        }
        if !fresh {
            while let Some((batch, length)) = read_frame(&mut reader)? {
                replay(batch)?;
                batches += 1;
                end += length;
            }
        }
        drop(reader);

        let mut journal = Self {
            file,
            batches,
            finished: false,
            discarded,
            files: data.iter().cloned().chain([path]).collect(),
        };
        if fresh {
            journal.file.set_len(0)?;
            journal.file.seek(SeekFrom::Start(0))?;
            journal.file.write_all(format!("{build}\n").as_bytes())?;
        } else {
            journal.file.set_len(end)?;
            journal.file.seek(SeekFrom::Start(end))?;
        }
        Ok(journal)
    }

    /// Batches recorded so far, those of an earlier run included.
    pub fn batches(&self) -> usize {
        self.batches
    }

    /// The build line of an unfinished build that this one replaces.
    pub fn discarded(&self) -> Option<&str> {
        self.discarded.as_deref()
    }

    /// Records a batch whose tiles are safely stored.
    pub fn add(&mut self, batch: &Batch) -> Result<()> {
        let payload = encode(batch);
        let mut frame = Vec::with_capacity(payload.len() + 8);
        frame.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        frame.extend_from_slice(&crc(&payload).to_le_bytes());
        frame.extend_from_slice(&payload);
        self.file
            .write_all(&frame)
            .and_then(|()| self.file.sync_data())
            .context("writing the build journal")?;
        self.batches += 1;
        Ok(())
    }

    /// The output is complete: deletes the journal and its data files.
    pub fn finish(mut self) {
        self.finished = true;
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if self.finished || self.batches == 0 {
            for f in &self.files {
                let _ = std::fs::remove_file(f);
            }
        } else {
            eprintln!("Finished tiles are kept. Run the same command again to continue.");
        }
    }
}

fn crc(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn encode(b: &Batch) -> Vec<u8> {
    let mut out = vec![b.last.z, b.tiles.first().map_or(0, |t| t.1.len() as u8)];
    let mut put = |v: u32| out.extend_from_slice(&v.to_le_bytes());
    put(b.last.x);
    put(b.last.y);
    put(b.empty);
    put(b.tiles.len() as u32);
    for (id, sizes) in &b.tiles {
        put(id.x);
        put(id.y);
        for s in sizes {
            put(s.bytes);
            put(s.gzip_bytes);
            put(s.vertices);
        }
    }
    out.extend_from_slice(&b.seconds.to_le_bytes());
    out
}

fn decode(payload: &[u8]) -> Option<Batch> {
    let (&[z, formats], mut rest) = payload.split_first_chunk::<2>()?;
    let mut take = || {
        let (v, tail) = rest.split_first_chunk::<4>()?;
        rest = tail;
        Some(u32::from_le_bytes(*v))
    };
    let last = TileId {
        z,
        x: take()?,
        y: take()?,
    };
    let empty = take()?;
    let mut tiles = Vec::new();
    for _ in 0..take()? {
        let id = TileId {
            z,
            x: take()?,
            y: take()?,
        };
        let mut sizes = Vec::with_capacity(usize::from(formats));
        for _ in 0..formats {
            sizes.push(Size {
                bytes: take()?,
                gzip_bytes: take()?,
                vertices: take()?,
            });
        }
        tiles.push((id, sizes));
    }
    Some(Batch {
        last,
        empty,
        seconds: f64::from_le_bytes(rest.try_into().ok()?),
        tiles,
    })
}

/// The next batch and the length of its frame, or `None` at the end or at a damaged frame.
fn read_frame(reader: &mut impl Read) -> Result<Option<(Batch, u64)>> {
    let mut head = Vec::new();
    reader.by_ref().take(8).read_to_end(&mut head)?;
    let Some((length, sum)) = head.split_first_chunk::<4>() else {
        return Ok(None);
    };
    let Ok(sum) = sum.try_into().map(u32::from_le_bytes) else {
        return Ok(None);
    };
    let length = u64::from(u32::from_le_bytes(*length));
    let mut payload = Vec::new();
    reader.by_ref().take(length).read_to_end(&mut payload)?;
    if payload.len() as u64 != length || crc(&payload) != sum {
        return Ok(None);
    }
    Ok(decode(&payload).map(|b| (b, length + 8)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn batch(n: u32) -> Batch {
        let size = |k| Size {
            bytes: n * 10 + k,
            gzip_bytes: n + k,
            vertices: k,
        };
        Batch {
            last: TileId { z: 9, x: n, y: 7 },
            empty: n,
            seconds: f64::from(n) * 0.5,
            tiles: (0..n)
                .map(|x| (TileId { z: 9, x, y: 3 }, vec![size(x), size(x + 1)]))
                .collect(),
        }
    }

    fn temp(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("imhof-journal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn open(path: &Path, build: &str, restart: bool) -> Result<(Journal, Vec<Batch>)> {
        let mut seen = Vec::new();
        let journal = Journal::open(path.to_owned(), &[], build, restart, |b| {
            seen.push(b);
            Ok(())
        })?;
        Ok((journal, seen))
    }

    #[test]
    fn continues_after_the_last_whole_batch() {
        let path = temp("torn");
        let (mut j, _) = open(&path, "build", false).unwrap();
        for n in 0..4 {
            j.add(&batch(n)).unwrap();
        }
        drop(j);
        let whole = std::fs::read(&path).unwrap();
        let without_last = whole.len() - encode(&batch(3)).len() - 8;
        // Interrupted anywhere inside the last frame: its batch is dropped, the rest is kept.
        for cut in [
            without_last,
            without_last + 3,
            without_last + 9,
            whole.len() - 1,
        ] {
            std::fs::write(&path, &whole[..cut]).unwrap();
            let (mut j, seen) = open(&path, "build", false).unwrap();
            assert_eq!(seen, [batch(0), batch(1), batch(2)], "cut at {cut}");
            j.add(&batch(5)).unwrap();
            drop(j);
            let (_, seen) = open(&path, "build", false).unwrap();
            assert_eq!(seen.last(), Some(&batch(5)));
            assert_eq!(seen.len(), 4);
        }
        // A damaged byte ends the journal there too.
        let mut damaged = whole.clone();
        damaged[without_last + 12] ^= 1;
        std::fs::write(&path, damaged).unwrap();
        let (j, seen) = open(&path, "build", false).unwrap();
        assert_eq!(seen.len(), 3);
        j.finish();
        assert!(!path.exists());
    }

    #[test]
    fn other_settings_need_a_restart() {
        let path = temp("other");
        let (mut j, _) = open(&path, "one", false).unwrap();
        j.add(&batch(1)).unwrap();
        assert!(open(&path, "one", false).is_err(), "still locked");
        drop(j);
        assert!(open(&path, "two", false).is_err());
        let (j, seen) = open(&path, "two", true).unwrap();
        assert!(seen.is_empty());
        assert_eq!(j.discarded(), Some("one"));
        drop(j);
        assert!(!path.exists(), "nothing worth keeping");
        // An unfinished build without a finished batch is not in the way.
        std::fs::write(&path, "one\nxx").unwrap();
        let (j, _) = open(&path, "two", false).unwrap();
        assert_eq!(j.batches(), 0);
    }
}
