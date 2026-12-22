//! tar, plain or compressed. Entry numbers are the positions in the stream; listing and extracting read the
//! same stream, so they agree. A compressed tar has to be decompressed from the start every time.
use super::index::{Builder, Index, Kind, Meta};
use super::{decoder, Codec, Sink};
use std::fs::File;
use std::io::{self, Read};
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

fn archive(path: &Path, codec: Codec) -> io::Result<tar::Archive<Box<dyn Read>>> {
    Ok(tar::Archive::new(decoder(codec, File::open(path)?)?))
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
fn pax_sparse_name(e: &mut tar::Entry<Box<dyn Read>>) -> io::Result<Option<Vec<u8>>> {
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
    let mut b = Builder::new();
    let mut ar = archive(path, codec)?;
    for (i, e) in ar.entries()?.enumerate() {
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
    let mut ar = archive(path, codec)?;
    for (i, e) in ar.entries()?.enumerate() {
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
