//! ZIP. Listing reads only the central directory; entries can be read in any order.
use super::index::{Builder, Index, Kind, Meta};
use super::{PasswordProblem, Sink};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::time::SystemTime;

fn open(path: &Path) -> io::Result<zip::ZipArchive<BufReader<File>>> {
    zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(to_io)
}

fn to_io(e: zip::result::ZipError) -> io::Error {
    match e {
        zip::result::ZipError::Io(e) => e,
        e => io::Error::new(io::ErrorKind::InvalidData, e.to_string()),
    }
}

/// ZIP times are local times without a zone.
fn time(t: zip::DateTime) -> Option<SystemTime> {
    use chrono::TimeZone;
    let d = chrono::NaiveDate::from_ymd_opt(t.year() as i32, t.month() as u32, t.day() as u32)?
        .and_hms_opt(t.hour() as u32, t.minute() as u32, t.second() as u32)?;
    chrono::Local
        .from_local_datetime(&d)
        .earliest()
        .map(SystemTime::from)
}

pub(super) fn index(path: &Path) -> io::Result<Index> {
    let mut z = open(path)?;
    let mut b = Builder::new();
    for i in 0..z.len() {
        // raw: metadata only, nothing is decompressed
        let f = z.by_index_raw(i).map_err(to_io)?;
        // `name` decodes CP437 names (no UTF-8 flag); some archivers write `\` as the separator
        let name = match f.name() {
            Ok(n) => n.replace('\\', "/").into_bytes(),
            Err(_) => f.name_raw().to_vec(),
        };
        let kind = if f.is_dir() {
            Kind::Dir
        } else if f.is_symlink() {
            Kind::Symlink(None)
        } else {
            Kind::File
        };
        let meta = Meta {
            size: if kind == Kind::Dir { 0 } else { f.size() },
            kind,
            packed: f.compressed_size(),
            mtime: f.last_modified().and_then(time),
            mode: f.unix_mode().unwrap_or(0) & 0o7777,
            encrypted: f.encrypted(),
        };
        b.add(&name, meta, i);
    }
    Ok(b.finish())
}

pub(super) fn stream(path: &Path, pw: Option<&str>, sink: &mut dyn Sink) -> io::Result<()> {
    let mut z = open(path)?;
    for i in 0..z.len() {
        if sink.remaining() == 0 {
            break;
        }
        if !sink.wants(i) {
            continue;
        }
        // the reader checks the CRC at the end: a damaged entry fails its read, not silently
        let encrypted = z.by_index_raw(i).is_ok_and(|f| f.encrypted());
        let f = match (encrypted, pw) {
            (false, _) => z.by_index(i),
            (true, Some(pw)) => z.by_index_decrypt(i, pw.as_bytes()),
            (true, None) => {
                sink.take(i, &mut Failing(Some(PasswordProblem::Required.io())))?;
                continue;
            }
        };
        match f {
            // a wrong ZipCrypto password passes its one-byte check 1 time in 256; the CRC then fails
            Ok(mut f) => sink.take(i, &mut f)?,
            Err(zip::result::ZipError::InvalidPassword) => {
                sink.take(i, &mut Failing(Some(PasswordProblem::Wrong.io())))?
            }
            Err(e) => sink.take(i, &mut Failing(Some(to_io(e))))?,
        }
    }
    Ok(())
}

/// A reader whose first read fails: hands an entry's open error to the sink, which reports it for that entry.
pub(super) struct Failing(pub(super) Option<io::Error>);

impl io::Read for Failing {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(self
            .0
            .take()
            .unwrap_or_else(|| io::Error::other("unreadable entry")))
    }
}
