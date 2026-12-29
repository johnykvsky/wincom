//! Archives as folders: ZIP, tar (plain, gzip, bzip2, xz, zstd) and 7z, all in pure Rust.
//!
//! Performance rules, so that browsing normal folders never pays for archives:
//! 1. Nothing here runs while a normal folder is listed. Panels may use [`looks_like_archive`] (the name only);
//!    [`detect`] reads the file and is meant for the one file the user acts on (Enter, F3, F5).
//! 2. Archive state lives in [`Archive`] (held by a tab while it shows the archive), never in every
//!    [`crate::entry::Entry`].
//! 3. Opened archives are cached, bounded by the total number of index nodes ([`CACHE_NODES`]); an archive
//!    nobody holds any more is dropped first. Call [`trim`] now and then (e.g. once a second).
pub mod extract;
pub mod index;
pub mod pack;
pub mod rar;
mod sevenz;
mod tar;
pub mod temp;
mod zip;

pub use index::{Index, Kind, Node, ROOT};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Plain,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    Tar(Codec),
    SevenZ,
    /// read through an external 7-Zip ([`rar`])
    Rar,
}

/// File name endings of archives that Enter opens as a folder. Formats that are ZIP inside but are documents
/// (`.docx`, `.odt`, `.epub`, `.jar`, ...) are not here: Enter opens those with their application, and the
/// "open archive" command (Ctrl+PgDn) still opens them as archives.
const EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".tar", ".tgz", ".tar.gz", ".tbz", ".tbz2", ".tar.bz2", ".txz", ".tar.xz",
    ".tzst", ".tar.zst", ".rar",
];

/// Does the name look like an archive? Name only, no file access (performance rule 1).
pub fn looks_like_archive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    EXTENSIONS
        .iter()
        .any(|e| n.ends_with(e) && n.len() > e.len())
}

/// The archive format of `path`, from its first bytes (the name does not matter). Reads the file: call it for
/// the file the user acts on, never for a whole listing.
pub fn detect(path: &Path) -> Option<Format> {
    let mut head = [0u8; 512];
    let n = read_up_to(&mut crate::fsx::open_regular(path).ok()?, &mut head).ok()?;
    let head = &head[..n];
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        return Some(Format::Zip);
    }
    if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(Format::SevenZ);
    }
    // RAR 1.5-4 (`Rar!\x1a\x07\x00`) and RAR 5 (`Rar!\x1a\x07\x01\x00`)
    if head.starts_with(b"Rar!\x1a\x07\x00") || head.starts_with(b"Rar!\x1a\x07\x01\x00") {
        return Some(Format::Rar);
    }
    let codec = if head.starts_with(&[0x1f, 0x8b]) {
        Codec::Gzip
    } else if head.starts_with(b"BZh") {
        Codec::Bzip2
    } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        Codec::Xz
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
        // a frame without data: `pzstd` starts with one
        || matches!(head, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
    {
        Codec::Zstd
    } else {
        Codec::Plain
    };
    // a compressed single file (`notes.txt.gz`) is not an archive: look at what it decompresses to
    let mut block = [0u8; 512];
    let n = read_up_to(
        &mut *decoder(codec, crate::fsx::open_regular(path).ok()?).ok()?,
        &mut block,
    )
    .ok()?;
    // a tar without any files is only zeros; so are other files, hence the look at the name
    let empty =
        || block.iter().all(|&b| b == 0) && looks_like_archive(&path.as_os_str().to_string_lossy());
    (n == 512 && (tar::header_ok(&block) || empty())).then_some(Format::Tar(codec))
}

/// Reads until `buf` is full or the data ends.
fn read_up_to(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// A decompressing reader over `f`.
fn decoder(codec: Codec, f: File) -> io::Result<Box<dyn Read>> {
    let r = BufReader::with_capacity(256 << 10, f);
    Ok(match codec {
        Codec::Plain => Box::new(r),
        Codec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Codec::Zstd => Box::new(Zstd {
            r,
            frame: ruzstd::decoding::FrameDecoder::new(),
            started: false,
        }),
    })
}

/// Zstandard data: any number of frames one after another (`pzstd` makes many, and files can simply be joined).
struct Zstd {
    r: BufReader<File>,
    frame: ruzstd::decoding::FrameDecoder,
    started: bool,
}

impl Zstd {
    /// Goes to the next frame with data; false at the end of the file.
    fn next_frame(&mut self) -> io::Result<bool> {
        use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
        loop {
            if self.r.fill_buf()?.is_empty() {
                return Ok(false);
            }
            match self.frame.init(&mut self.r) {
                Ok(()) => return Ok(true),
                // a frame with something else than data
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let length = u64::from(length);
                    if io::copy(&mut (&mut self.r).take(length), &mut io::sink())? < length {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
            }
        }
    }
}

impl Read for Zstd {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.started && self.frame.can_collect() > 0 {
                return self.frame.read(buf);
            }
            if !self.started || self.frame.is_finished() {
                self.started = self.next_frame()?;
                if !self.started {
                    return Ok(0);
                }
            }
            let one = ruzstd::decoding::BlockDecodingStrategy::UptoBlocks(1);
            self.frame
                .decode_blocks(&mut self.r, one)
                .map_err(io::Error::other)?;
        }
    }
}

/// What identifies one state of an archive file: a change means the index must be read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub mtime: Option<SystemTime>,
    pub size: u64,
}

impl Stamp {
    pub fn of(path: &Path) -> io::Result<Stamp> {
        let md = std::fs::metadata(path)?;
        Ok(Stamp {
            mtime: md.modified().ok(),
            size: md.len(),
        })
    }
}

/// An opened archive: where it is, its format and its index.
#[derive(Debug)]
pub struct Archive {
    pub path: PathBuf,
    pub format: Format,
    pub index: Index,
    pub stamp: Stamp,
}

impl Archive {
    /// Reads the archive's list of entries. Blocking (a compressed tar is decompressed once): call it on a
    /// worker thread.
    pub fn open(path: &Path) -> io::Result<Archive> {
        let stamp = Stamp::of(path)?;
        let format = detect(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "not an archive wincom can open (ZIP, 7z, tar)",
            )
        })?;
        let index = match format {
            Format::Zip => zip::index(path)?,
            Format::Tar(c) => tar::index(path, c)?,
            Format::SevenZ => sevenz::index(path, password(path).as_deref())?,
            Format::Rar => rar::index(path, password(path).as_deref())?,
        };
        Ok(Archive {
            path: path.to_path_buf(),
            format,
            index,
            stamp,
        })
    }

    /// `backup.zip/docs/a.txt` - for messages and conflict questions.
    pub fn display_path(&self, n: usize) -> PathBuf {
        self.path.join(self.index.path_of(n))
    }
}

/// Upper bound for the index nodes kept by the cache. One node is roughly 100-150 bytes, so this is about
/// 50-80 MB. An archive somebody still holds stays cached even when it alone is bigger.
pub const CACHE_NODES: usize = 500_000;

struct Cached {
    archive: Arc<Archive>,
    used: u64,
}

static CACHE: Mutex<(Vec<Cached>, u64)> = Mutex::new((Vec::new(), 0));

/// The archive at `path`, from the cache when it has not changed since it was read, otherwise read now
/// (blocking: call it on a worker thread).
pub fn cached(path: &Path) -> io::Result<Arc<Archive>> {
    let stamp = Stamp::of(path)?;
    {
        let mut c = CACHE.lock().unwrap();
        c.1 += 1;
        let tick = c.1;
        if let Some(e) =
            c.0.iter_mut()
                .find(|e| e.archive.path == path && e.archive.stamp == stamp)
        {
            e.used = tick;
            return Ok(e.archive.clone());
        }
    }
    // read without holding the lock: another panel may need another archive meanwhile
    let a = Arc::new(Archive::open(path)?);
    let mut c = CACHE.lock().unwrap();
    c.1 += 1;
    let tick = c.1;
    c.0.retain(|e| e.archive.path != path); // an older state of this archive
    c.0.push(Cached {
        archive: a.clone(),
        used: tick,
    });
    trim_locked(&mut c.0, CACHE_NODES);
    Ok(a)
}

/// Drops cached archives nobody holds, least recently used first, while the cache is over [`CACHE_NODES`].
pub fn trim() {
    trim_locked(&mut CACHE.lock().unwrap().0, CACHE_NODES);
}

fn trim_locked(c: &mut Vec<Cached>, budget: usize) {
    let mut total: usize = c.iter().map(|e| e.archive.index.len()).sum();
    while total > budget {
        let Some(i) = c
            .iter()
            .enumerate()
            .filter(|(_, e)| Arc::strong_count(&e.archive) == 1)
            .min_by_key(|(_, e)| e.used)
            .map(|(i, _)| i)
        else {
            return; // everything left is in use
        };
        total -= c.remove(i).archive.index.len();
    }
}

/// Number of archives in the cache (for tests).
#[cfg(test)]
fn cache_len() -> usize {
    CACHE.lock().unwrap().0.len()
}

/// Entry data while extracting: the format readers hand every entry the caller wants to a `Sink`, in archive
/// order (one pass, which matters for solid 7z and compressed tar).
pub(crate) trait Sink {
    fn wants(&self, entry: usize) -> bool;
    /// Consumes one entry. `Err` stops the whole extraction (cancelled); problems with the entry itself are
    /// reported by the sink, which returns `Ok`.
    fn take(&mut self, entry: usize, data: &mut dyn Read) -> io::Result<()>;
    /// Wanted entries not taken yet; reading stops at 0.
    fn remaining(&self) -> usize;
    /// The user cancelled (an external unpacker is stopped).
    fn cancelled(&self) -> bool {
        false
    }
}

/// Streams the entries `sink` wants.
pub(crate) fn stream(a: &Archive, sink: &mut dyn Sink) -> io::Result<()> {
    let pw = password(&a.path);
    match a.format {
        Format::Zip => zip::stream(&a.path, pw.as_deref(), sink),
        Format::Tar(c) => tar::stream(&a.path, c, sink),
        Format::SevenZ => sevenz::stream(&a.path, pw.as_deref(), sink),
        Format::Rar => rar::stream(a, pw.as_deref(), sink),
    }
}

/// Passwords the user typed, per archive file: in memory only, for as long as wincom runs - never saved.
static PASSWORDS: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);

/// Remembers the password of the archive `path` (used when it is listed and extracted).
pub fn set_password(path: &Path, pw: String) {
    PASSWORDS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(path.to_path_buf(), pw);
    // (an archive whose file list needed it was never cached: opening it failed)
}

/// Forgets the password of `path` (after it turned out to be wrong).
pub fn forget_password(path: &Path) {
    if let Some(m) = PASSWORDS.lock().unwrap().as_mut() {
        m.remove(path);
    }
}

pub fn has_password(path: &Path) -> bool {
    PASSWORDS
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|m| m.contains_key(path))
}

fn password(path: &Path) -> Option<String> {
    PASSWORDS.lock().unwrap().as_ref()?.get(path).cloned()
}

/// Why something encrypted could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordProblem {
    Required,
    Wrong,
}

impl std::fmt::Display for PasswordProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PasswordProblem::Required => PASSWORD_REQUIRED,
            PasswordProblem::Wrong => WRONG_PASSWORD,
        })
    }
}

impl std::error::Error for PasswordProblem {}

/// Error texts (also inside operation error messages, where only text is left).
pub const PASSWORD_REQUIRED: &str = "password required";
pub const WRONG_PASSWORD: &str = "wrong password (or damaged data)";

impl PasswordProblem {
    pub(crate) fn io(self) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, self)
    }
    /// The password problem behind `e`, if that is what it is.
    pub fn of(e: &io::Error) -> Option<PasswordProblem> {
        e.get_ref()?.downcast_ref::<PasswordProblem>().copied()
    }
}

#[cfg(test)]
pub(crate) mod testdata;

#[cfg(test)]
mod tests {
    use super::*;
    use testdata::*;

    #[test]
    fn detects_by_content_not_name() {
        let d = tmp("detect");
        let z = d.join("a.bin");
        write_zip(&z, &[("x.txt", b"hi".as_slice())]);
        assert_eq!(detect(&z), Some(Format::Zip));
        for codec in [
            Codec::Plain,
            Codec::Gzip,
            Codec::Bzip2,
            Codec::Xz,
            Codec::Zstd,
        ] {
            let t = d.join(format!("t{codec:?}"));
            write_tar(&t, codec, &[("x.txt", b"hi".as_slice())]);
            assert_eq!(detect(&t), Some(Format::Tar(codec)), "{codec:?}");
        }
        let s = d.join("s");
        write_7z(&s, &[("x.txt", b"hi".as_slice())]);
        assert_eq!(detect(&s), Some(Format::SevenZ));
        // a gzipped text file is not an archive
        let g = d.join("notes.txt.gz");
        let mut w = flate2::write::GzEncoder::new(
            File::create(&g).unwrap(),
            flate2::Compression::default(),
        );
        std::io::Write::write_all(&mut w, &[b'x'; 2000]).unwrap();
        w.finish().unwrap();
        assert_eq!(detect(&g), None);
        std::fs::write(d.join("empty"), "").unwrap();
        assert_eq!(detect(&d.join("empty")), None);
        assert!(looks_like_archive("Backup.TAR.GZ") && !looks_like_archive(".zip"));
        assert!(!looks_like_archive("notes.txt"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn every_format_lists_the_same_tree() {
        let d = tmp("list");
        let files: &[(&str, &[u8])] = &[
            ("top.txt", b"top"),
            ("docs/a.txt", b"aaaa"),
            ("docs/deep/b.bin", &[7u8; 3000]),
        ];
        let mut paths = vec![];
        let z = d.join("a.zip");
        write_zip(&z, files);
        paths.push(z);
        for codec in [
            Codec::Plain,
            Codec::Gzip,
            Codec::Bzip2,
            Codec::Xz,
            Codec::Zstd,
        ] {
            let t = d.join(format!("a{codec:?}.tar"));
            write_tar(&t, codec, files);
            paths.push(t);
        }
        let s = d.join("a.7z");
        write_7z(&s, files);
        paths.push(s);
        for p in paths {
            let a = Archive::open(&p).unwrap();
            let ix = &a.index;
            assert!(ix.rejected.is_empty(), "{p:?}: {:?}", ix.rejected);
            let docs = ix.lookup("docs").unwrap();
            assert!(ix.node(docs).is_dir(), "{p:?}");
            assert_eq!(ix.node(ix.lookup("docs/deep/b.bin").unwrap()).size, 3000);
            assert_eq!(ix.tree_size(ROOT), 3 + 4 + 3000, "{p:?}");
            assert_eq!(
                a.display_path(ix.lookup("docs/a.txt").unwrap()),
                p.join("docs/a.txt")
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cache_reuses_rereads_changes_and_drops_unused() {
        let d = tmp("cache");
        let z = d.join("c.zip");
        write_zip(&z, &[("a", b"1".as_slice())]);
        let a1 = cached(&z).unwrap();
        let a2 = cached(&z).unwrap();
        assert!(Arc::ptr_eq(&a1, &a2), "unchanged: from the cache");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_zip(&z, &[("a", b"1".as_slice()), ("b", b"22".as_slice())]);
        let a3 = cached(&z).unwrap();
        assert!(!Arc::ptr_eq(&a1, &a3), "changed: read again");
        assert!(a3.index.lookup("b").is_some());
        // trimming keeps what is in use; small archives are under the budget anyway
        let before = cache_len();
        trim();
        assert_eq!(cache_len(), before);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn over_budget_drops_unused_archives_least_recently_used_first() {
        let d = tmp("trim");
        let open = |n: &str, files: usize| {
            let p = d.join(n);
            let names: Vec<String> = (0..files).map(|i| format!("f{i}")).collect();
            let v: Vec<(&str, &[u8])> = names
                .iter()
                .map(|n| (n.as_str(), b"x".as_slice()))
                .collect();
            write_zip(&p, &v);
            Arc::new(Archive::open(&p).unwrap())
        };
        let (old, held, new) = (
            open("old.zip", 10),
            open("held.zip", 10),
            open("new.zip", 10),
        );
        let mut c: Vec<Cached> = [(&old, 1), (&held, 2), (&new, 3)]
            .into_iter()
            .map(|(a, used)| Cached {
                archive: a.clone(),
                used,
            })
            .collect();
        drop((old, new)); // `held` is still shown by somebody
        trim_locked(&mut c, 11 * 2);
        let left: Vec<_> = c
            .iter()
            .map(|e| e.archive.path.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(
            left,
            ["held.zip", "new.zip"],
            "the least recently used unused one goes first"
        );
        trim_locked(&mut c, 0);
        assert_eq!(c.len(), 1, "one in use stays even over budget");
        assert!(Arc::ptr_eq(&c[0].archive, &held));
        let _ = std::fs::remove_dir_all(&d);
    }
}
