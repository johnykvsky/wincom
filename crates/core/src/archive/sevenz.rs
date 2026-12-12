//! 7z. Entry numbers are positions in the archive's file list. Data comes in blocks; in a solid archive one
//! block holds many files and can only be decompressed from its start, so extraction walks it in order.
use super::index::{Builder, Index, Kind, Meta};
use super::{PasswordProblem, Sink};
use sevenz_rust2::{ArchiveEntry, ArchiveReader, EntryDecision, Password};
use std::io;
use std::path::Path;

fn to_io(e: sevenz_rust2::Error) -> io::Error {
    match e {
        sevenz_rust2::Error::PasswordRequired => PasswordProblem::Required.io(),
        sevenz_rust2::Error::MaybeBadPassword(_) => PasswordProblem::Wrong.io(),
        sevenz_rust2::Error::Io(e, _) | sevenz_rust2::Error::FileOpen(e, _) => e,
        e => io::Error::new(io::ErrorKind::InvalidData, e.to_string()),
    }
}

/// Opens the archive. With a password, a file list that cannot be read is blamed on the password (an
/// encrypted file list decrypted with a wrong key is just garbage to the reader).
fn open(path: &Path, pw: Option<&str>) -> io::Result<ArchiveReader<std::fs::File>> {
    let password = pw.map(Password::new).unwrap_or_else(Password::empty);
    ArchiveReader::open(path, password).map_err(|e| match e {
        sevenz_rust2::Error::Io(e, _) | sevenz_rust2::Error::FileOpen(e, _)
            if e.kind() != io::ErrorKind::InvalidData
                && e.kind() != io::ErrorKind::UnexpectedEof =>
        {
            e
        }
        e if pw.is_some() && !matches!(e, sevenz_rust2::Error::PasswordRequired) => {
            PasswordProblem::Wrong.io()
        }
        e => to_io(e),
    })
}

/// Unix permission bits, which 7-Zip on Unix keeps in the high 16 bits of the attributes (flag 0x8000).
fn unix_mode(e: &ArchiveEntry) -> Option<u32> {
    (e.has_windows_attributes && e.windows_attributes & 0x8000 != 0)
        .then_some(e.windows_attributes >> 16)
}

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

pub(super) fn index(path: &Path, pw: Option<&str>) -> io::Result<Index> {
    let r = open(path, pw)?;
    let mut b = Builder::new();
    for (i, e) in r.archive().files.iter().enumerate() {
        if e.is_anti_item {
            continue; // "delete this file" markers of update archives
        }
        let mode = unix_mode(e);
        let kind = if e.is_directory {
            Kind::Dir
        } else if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            Kind::Symlink(None)
        } else {
            Kind::File
        };
        let meta = Meta {
            size: if kind == Kind::Dir { 0 } else { e.size },
            kind,
            packed: e.compressed_size,
            mtime: e
                .has_last_modified_date
                .then(|| e.last_modified_date.into()),
            mode: mode.unwrap_or(0) & 0o7777,
            encrypted: r.archive().is_file_encrypted(i),
        };
        b.add(e.name().replace('\\', "/").as_bytes(), meta, i);
    }
    Ok(b.finish())
}

pub(super) fn stream(path: &Path, pw: Option<&str>, sink: &mut dyn Sink) -> io::Result<()> {
    let mut r = open(path, pw)?;
    let files: *const ArchiveEntry = r.archive().files.as_ptr();
    let n = r.archive().files.len();
    // per entry: is a later entry of its block wanted? Otherwise the rest of the block is skipped undecoded.
    let mut wanted_later = vec![false; n];
    let blocks = r.archive().stream_map.file_block_index.clone();
    let mut later_in_block = std::collections::HashMap::new();
    for i in (0..n).rev() {
        if let Some(b) = blocks[i] {
            wanted_later[i] = later_in_block.get(&b).copied().unwrap_or(false);
            if sink.wants(i) {
                later_in_block.insert(b, true);
            }
        }
    }
    let mut stop: Option<io::Error> = None;
    let res = r.for_each_entries_with_decision(|e, data| {
        // the reader hands out references into its own file list: the position is the entry number
        // (anything else gives a number >= n and is ignored)
        let i = (e as *const ArchiveEntry as usize).wrapping_sub(files as usize)
            / std::mem::size_of::<ArchiveEntry>();
        if sink.remaining() == 0 {
            return Ok(EntryDecision::Stop);
        }
        if i < n && sink.wants(i) {
            if let Err(err) = sink.take(i, data) {
                stop = Some(err);
                return Ok(EntryDecision::Stop);
            }
        }
        Ok(if i < n && !wanted_later[i] {
            EntryDecision::SkipBlock
        } else {
            EntryDecision::Continue
        })
    });
    if let Some(e) = stop {
        return Err(e);
    }
    res.map_err(to_io)
}
