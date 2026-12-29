//! tar, plain or compressed. Entry numbers are the positions in the stream; listing and extracting read the
//! same stream, so they agree. A compressed tar has to be decompressed from the start every time.
use super::index::{Builder, Index, Kind, Meta};
use super::{decoder, Codec, Sink};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// A valid tar header block: the "ustar" magic, or (old v7 tar) a matching checksum.
pub(super) fn header_ok(b: &[u8; 512]) -> bool {
    if &b[257..262] == b"ustar" {
        return true;
    }
    let field = String::from_utf8_lossy(&b[148..156]);
    let Ok(stored) = u32::from_str_radix(field.trim_matches(|c: char| c == '\0' || c == ' '), 8)
    else {
        return false;
    };
    let sum: u32 = b
        .iter()
        .enumerate()
        .map(|(i, &x)| {
            if (148..156).contains(&i) {
                b' ' as u32
            } else {
                x as u32
            }
        })
        .sum();
    b[0] != 0 && sum == stored
}

/// A plain tar: data nobody wants is jumped over instead of read.
struct Plain {
    r: BufReader<File>,
    pos: u64,
    len: u64,
}

impl Plain {
    fn open(path: &Path) -> io::Result<tar::Archive<Plain>> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        let r = BufReader::with_capacity(256 << 10, f);
        Ok(tar::Archive::new(Plain { r, pos: 0, len }))
    }
}

impl Read for Plain {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.r.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Plain {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
        };
        // a file can be moved in beyond its end: that would hide that the archive is cut off
        let pos = pos.filter(|p| *p <= self.len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "the archive ends too early")
        })?;
        // unlike `seek`, this keeps the buffer: small files are not read again and again
        self.r.seek_relative(pos.wrapping_sub(self.pos) as i64)?;
        self.pos = pos;
        Ok(pos)
    }
}

/// A header's modification time. Times before 1970 are stored as negative numbers (two's complement).
fn time(secs: u64) -> Option<SystemTime> {
    let secs = secs as i64;
    let off = Duration::from_secs(secs.unsigned_abs());
    if secs < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(off)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(off)
    }
}

/// The real name of a sparse file stored in GNU tar's pax format. Its data is mixed with a map of the holes,
/// which the tar reader does not decode: extracted as it is, the file would be garbage.
fn pax_sparse_name<R: Read>(e: &mut tar::Entry<R>) -> io::Result<Option<Vec<u8>>> {
    let mut name = e.path_bytes().into_owned();
    let mut sparse = false;
    if let Some(ext) = e.pax_extensions()? {
        // the tar reader takes a value with a newline in it (a binary attribute) for broken records: skip those
        for x in ext.flatten() {
            sparse |= x.key_bytes().starts_with(b"GNU.sparse.");
            if x.key_bytes() == b"GNU.sparse.name" {
                name = x.value_bytes().to_vec();
            }
        }
    }
    Ok(sparse.then_some(name))
}

pub(super) fn index(path: &Path, codec: Codec) -> io::Result<Index> {
    if codec == Codec::Plain {
        return index_entries(Plain::open(path)?.entries_with_seek()?);
    }
    index_entries(tar::Archive::new(decoder(codec, File::open(path)?)?).entries()?)
}

fn index_entries<R: Read>(entries: tar::Entries<R>) -> io::Result<Index> {
    let mut b = Builder::new();
    for (i, e) in entries.enumerate() {
        let mut e = e?;
        // settings for the whole archive (every `git archive` has one), not a file
        if e.header().entry_type().is_pax_global_extensions() {
            continue;
        }
        if let Some(name) = pax_sparse_name(&mut e)? {
            b.reject(&name, "sparse file in the pax format - not supported");
            continue;
        }
        let h = e.header();
        let name = e.path_bytes().into_owned();
        let kind = match h.entry_type() {
            // a sparse file reads as a whole one: the reader fills its holes with zeros
            tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::GNUSparse => {
                Kind::File
            }
            tar::EntryType::Directory => Kind::Dir,
            tar::EntryType::Symlink => Kind::Symlink(e.link_name_bytes().map(|l| l.into_owned())),
            tar::EntryType::Link => {
                Kind::HardLink(e.link_name_bytes().and_then(|l| b.find_file(&l)))
            }
            other => {
                b.reject(&name, &format!("{other:?} entry - not supported"));
                continue;
            }
        };
        let size = match kind {
            Kind::File => e.size(),
            Kind::HardLink(Some(t)) => b.size_of(t), // shown with its target's size
            _ => 0,
        };
        let meta = Meta {
            kind,
            size,
            packed: e.size(),
            mtime: h.mtime().ok().and_then(time),
            mode: h.mode().unwrap_or(0) & 0o7777,
            encrypted: false,
        };
        b.add(&name, meta, i);
    }
    Ok(b.finish())
}

pub(super) fn stream(path: &Path, codec: Codec, sink: &mut dyn Sink) -> io::Result<()> {
    if codec == Codec::Plain {
        return stream_entries(Plain::open(path)?.entries_with_seek()?, sink);
    }
    stream_entries(
        tar::Archive::new(decoder(codec, File::open(path)?)?).entries()?,
        sink,
    )
}

fn stream_entries<R: Read>(entries: tar::Entries<R>, sink: &mut dyn Sink) -> io::Result<()> {
    for (i, e) in entries.enumerate() {
        if sink.remaining() == 0 {
            break;
        }
        let mut e = e?;
        if sink.wants(i) {
            sink.take(i, &mut e)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testdata::*;
    use super::*;
    use std::io::Write;

    /// Listing a plain tar does not read the files in it; a cut-off one is still noticed.
    #[test]
    fn jumps_over_the_data_of_a_plain_tar() {
        let d = tmp("tar_seek");
        let file = d.join("a.tar");
        let size = 1 << 38;
        let big = TarEntry {
            declared: Some(size),
            ..TarEntry::file("big", b"")
        };
        // a hole in place of the data of "big"
        let head = tar_bytes(&[big])[..512].to_vec();
        let mut f = File::create(&file).unwrap();
        f.write_all(&head).unwrap();
        f.seek(SeekFrom::Start(512 + size)).unwrap();
        f.write_all(&tar_bytes(&[TarEntry::file("after", b"x")]))
            .unwrap();
        let t = std::time::Instant::now();
        let ix = index(&file, Codec::Plain).unwrap();
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert_eq!(ix.node(ix.lookup("big").unwrap()).size, size);
        assert_eq!(ix.node(ix.lookup("after").unwrap()).size, 1);
        f.set_len(size).unwrap();
        assert!(index(&file, Codec::Plain).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
