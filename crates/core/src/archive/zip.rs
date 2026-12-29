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

/// When an entry was changed. The basic time is local, without a zone: wrong if the archive was made in another one.
/// Most archivers also store the exact time.
fn modified<R: io::Read>(f: &zip::read::ZipFile<R>) -> Option<SystemTime> {
    use std::time::Duration;
    use zip::extra_fields::ExtraField;
    let basic = f.last_modified();
    let exact = f.extra_data_fields().find_map(|x| match x {
        ExtraField::ExtendedTimestamp(t) => {
            let secs = t.mod_time()?;
            // 32 bits with a sign, but some use the sign for the years after 2038
            let late = basic.is_some_and(|b| b.year() >= 2038);
            let secs = if late {
                secs as i64
            } else {
                secs as i32 as i64
            };
            let off = Duration::from_secs(secs.unsigned_abs());
            if secs < 0 {
                SystemTime::UNIX_EPOCH.checked_sub(off)
            } else {
                SystemTime::UNIX_EPOCH.checked_add(off)
            }
        }
        ExtraField::Ntfs(t) => {
            // 100 ns units since 1601
            let t = t.mtime().checked_sub(116_444_736_000_000_000)?;
            let off = Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100);
            SystemTime::UNIX_EPOCH.checked_add(off)
        }
        _ => None,
    });
    exact.or_else(|| basic.and_then(time))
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
    let cp852 = crate::locale::is_central_european();
    for i in 0..z.len() {
        // raw: metadata only, nothing is decompressed
        let f = z.by_index_raw(i).map_err(to_io)?;
        // some archivers write `\` as the separator
        let name = match f.name() {
            Ok(n) => decode_name(f.name_raw(), &n, cp852)
                .replace('\\', "/")
                .into_bytes(),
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
            mtime: modified(&f),
            mode: f.unix_mode().unwrap_or(0) & 0o7777,
            encrypted: f.encrypted(),
        };
        b.add(&name, meta, i);
    }
    Ok(b.finish())
}

/// The upper half of code page 852, which DOS and Windows use for file names in Central Europe.
const CP852: &str = "ÇüéâäůćçłëŐőîŹÄĆÉĹĺôöĽľŚśÖÜŤťŁ×čáíóúĄąŽžĘę¬źČş«»░▒▓│┤ÁÂĚŞ╣║╗╝Żż┐└┴┬├─┼Ăă╚╔╩╦╠═╬¤đĐĎËďŇÍÎě┘┌█▄ŢŮ▀ÓßÔŃńňŠšŔÚŕŰýÝţ´\u{ad}˝˛ˇ˘§÷¸°¨˙űŘř■\u{a0}";

/// An entry's name: UTF-8 if it is valid UTF-8, else in the old code page. ZIP does not say which one that is;
/// `decoded` is the zip reader's guess (CP437, the one of the United States).
fn decode_name(raw: &[u8], decoded: &str, cp852: bool) -> String {
    if !cp852 || std::str::from_utf8(raw).is_ok() {
        return decoded.to_string();
    }
    let high: Vec<char> = CP852.chars().collect();
    raw.iter()
        .map(|&b| match b.checked_sub(128) {
            Some(i) => high.get(i as usize).copied().unwrap_or('\u{FFFD}'),
            None => b as char,
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_names_use_the_code_page_of_the_country() {
        assert_eq!(CP852.chars().count(), 128);
        // "żółw.txt" as Polish Windows writes it, and what CP437 makes of it
        let (raw, us) = (b"\xbe\xa2\x88w.txt", "╛óêw.txt");
        assert_eq!(decode_name(raw, us, true), "żółw.txt");
        assert_eq!(decode_name(raw, us, false), us);
        assert_eq!(decode_name("żółw".as_bytes(), "żółw", true), "żółw");
    }
    #[test]
    fn the_exact_time_wins_over_the_local_one() {
        let d = crate::archive::testdata::tmp("zip_time");
        let p = d.join("a.zip");
        // stored, empty "a": local time 2026-07-01 08:00:00, exact time 1782907200 (12:00 UTC)
        let mut extra = b"UT\x05\0\x01".to_vec();
        extra.extend(1_782_907_200u32.to_le_bytes());
        let common = |v: &mut Vec<u8>| {
            v.extend([10, 0, 0, 0, 0, 0, 0x00, 0x40, 0xe1, 0x5c]);
            v.extend([0; 12]);
            v.extend([1, 0, extra.len() as u8, 0]);
        };
        let mut z = b"PK\x03\x04".to_vec();
        common(&mut z);
        z.push(b'a');
        z.extend(&extra);
        let start = z.len() as u32;
        z.extend(b"PK\x01\x02\x14\x03");
        common(&mut z);
        z.extend([0; 14]);
        z.push(b'a');
        z.extend(&extra);
        let len = z.len() as u32 - start;
        z.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        z.extend(len.to_le_bytes());
        z.extend(start.to_le_bytes());
        z.extend([0, 0]);
        std::fs::write(&p, z).unwrap();
        let ix = index(&p).unwrap();
        let t = ix.node(ix.lookup("a").unwrap()).mtime.unwrap();
        let t = t.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(t.as_secs(), 1_782_907_200);
        std::fs::remove_dir_all(d).unwrap();
    }
}
