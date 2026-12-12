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

pub(super) fn index(path: &Path, codec: Codec) -> io::Result<Index> {
    let mut b = Builder::new();
    let mut ar = archive(path, codec)?;
    for (i, e) in ar.entries()?.enumerate() {
        let e = e?;
        let h = e.header();
        let name = e.path_bytes().into_owned();
        let kind = match h.entry_type() {
            tar::EntryType::Regular | tar::EntryType::Continuous => Kind::File,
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
            mtime: h
                .mtime()
                .ok()
                .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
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
