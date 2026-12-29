//! Creating archives: ZIP, 7z and tar.gz from files and folders on disk.
//!
//! The archive is written to a part file next to its final name and put in place only when it is complete
//! ([`crate::ops::place`], with the usual question when the name exists) - a cancelled or failed run leaves
//! nothing behind. Folders are walked without following symlinks (a symlink is stored as a link); empty
//! folders, permissions and times are kept as far as the format allows. A file that cannot be opened is
//! reported and left out; a read error in the middle of a file fails the whole archive (it would be damaged).
use crate::ops::{self, Origin, Progress};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PackFormat {
    Zip,
    SevenZ,
    TarGz,
}

impl PackFormat {
    pub const ALL: [PackFormat; 3] = [PackFormat::Zip, PackFormat::SevenZ, PackFormat::TarGz];

    pub fn extension(self) -> &'static str {
        match self {
            PackFormat::Zip => ".zip",
            PackFormat::SevenZ => ".7z",
            PackFormat::TarGz => ".tar.gz",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PackFormat::Zip => "ZIP",
            PackFormat::SevenZ => "7z",
            PackFormat::TarGz => "tar.gz",
        }
    }

    /// Can the content be protected with a password?
    pub fn encrypts(self) -> bool {
        self != PackFormat::TarGz
    }

    /// `name` with this format's extension (replacing another format's).
    pub fn with_extension(self, name: &str) -> String {
        let lower = name.to_ascii_lowercase();
        let base = [".tar.gz", ".tgz", ".zip", ".7z", ".tar"]
            .into_iter()
            .find(|e| lower.ends_with(e) && lower.len() > e.len())
            .map_or(name, |e| &name[..name.len() - e.len()]);
        format!("{base}{}", self.extension())
    }
}

#[derive(Clone, Debug)]
pub struct PackOptions {
    pub format: PackFormat,
    /// 1 (fastest) to 9 (smallest)
    pub level: u32,
    /// ZIP / 7z: AES-256
    pub password: Option<String>,
    /// 7z with a password: the file list is encrypted too (names are not visible without the password)
    pub encrypt_names: bool,
}

enum What {
    Dir,
    File,
    Link(PathBuf),
}

struct Item {
    disk: PathBuf,
    /// path inside the archive, `/`-separated
    name: Vec<u8>,
    what: What,
    size: u64,
    mode: u32,
    mtime: Option<SystemTime>,
}

/// [`run`] on an operation thread.
pub fn spawn(
    sources: Vec<PathBuf>,
    dest: PathBuf,
    opts: PackOptions,
    p: Arc<Progress>,
) -> Arc<Progress> {
    ops::start_worker(p, move |p| run(&sources, &dest, &opts, p))
}

/// Packs `sources` (each under its own name at the top of the archive) into the archive file `dest`.
pub fn run(sources: &[PathBuf], dest: &Path, opts: &PackOptions, p: &Progress) {
    let Some(dir) = dest.parent().filter(|d| d.is_dir()) else {
        return p.err(format!("{}: the folder does not exist", dest.display()));
    };
    ops::clean_stale_parts(dir);
    let part = ops::part_path(dest);
    // what goes in: walked first, so that progress knows the total
    let mut items = vec![];
    for s in sources {
        let Some(top) = s.file_name() else {
            continue;
        };
        walk(s, top.as_bytes().to_vec(), &[dest, &part], &mut items, p);
        if p.cancelled() {
            return;
        }
    }
    p.items_total.store(items.len() as u64, Relaxed);
    p.bytes_total
        .store(items.iter().map(|i| i.size).sum(), Relaxed);
    let res = match opts.format {
        PackFormat::Zip => zip(&items, &part, opts, p),
        PackFormat::SevenZ => sevenz(&items, &part, opts, p),
        PackFormat::TarGz => targz(&items, &part, opts, p),
    };
    if let Err(e) = res {
        let _ = fs::remove_file(&part);
        if !p.cancelled() {
            p.err(format!("{}: {e}", dest.display()));
        }
        return;
    }
    if p.cancelled() {
        let _ = fs::remove_file(&part);
        return;
    }
    let size = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let o = Origin {
        path: dest,
        size,
        mtime: Some(SystemTime::now()),
        on_disk: false,
        regular: true,
    };
    let (mut dst, mut replace) = (dest.to_path_buf(), false);
    match ops::place(&part, &mut dst, &mut replace, &o, p) {
        Ok(true) => {}
        Ok(false) => {
            let _ = fs::remove_file(&part); // skipped
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            if !p.cancelled() {
                p.err(format!("{}: {e}", dest.display()));
            }
        }
    }
}

/// Collects `path` (and, for a folder, everything below it) as `name`. Nothing is followed through symlinks;
/// `skip` (the archive being written) is never packed into itself.
fn walk(path: &Path, name: Vec<u8>, skip: &[&Path], out: &mut Vec<Item>, p: &Progress) {
    if p.cancelled() || skip.contains(&path) {
        return;
    }
    let Some(md) = p.attempt(path, || fs::symlink_metadata(path)) else {
        return;
    };
    let ft = md.file_type();
    let what = if ft.is_dir() {
        What::Dir
    } else if ft.is_symlink() {
        match p.attempt(path, || fs::read_link(path)) {
            Some(t) => What::Link(t),
            None => return,
        }
    } else if ft.is_file() {
        What::File
    } else {
        return p.err(format!(
            "{}: a special file (device, pipe or socket) - not packed",
            path.display()
        ));
    };
    let is_dir = matches!(what, What::Dir);
    out.push(Item {
        disk: path.to_path_buf(),
        name: name.clone(),
        size: if matches!(what, What::File) {
            md.len()
        } else {
            0
        },
        what,
        mode: md.permissions().mode() & 0o7777,
        mtime: md.modified().ok(),
    });
    if is_dir {
        let mut children = ops::list_dir(path, p, " (some items not packed)");
        children.sort(); // the same archive for the same files
        for c in children {
            let mut n = name.clone();
            n.push(b'/');
            n.extend_from_slice(c.as_bytes());
            walk(&path.join(&c), n, skip, out, p);
        }
    }
}

/// A file's data as it is read into the archive: counts progress, honours pause and cancel, and - with
/// `exact` - fails when the file is shorter than when it was measured (tar declares sizes up front).
struct Feed<'a> {
    f: fs::File,
    p: &'a Progress,
    left: u64,
    exact: bool,
}

impl Read for Feed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.p.pause_point();
        if self.p.cancelled() {
            // not `Interrupted`: `io::copy` answers that by trying again, forever
            return Err(io::Error::other("cancelled"));
        }
        let want = if self.exact {
            buf.len().min(self.left as usize)
        } else {
            buf.len()
        };
        if want == 0 {
            return Ok(0);
        }
        let n = self.f.read(&mut buf[..want])?;
        if n == 0 && self.exact && self.left > 0 {
            return Err(io::Error::other("the file got shorter while it was packed"));
        }
        self.left = self.left.saturating_sub(n as u64);
        self.p.bytes_done.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

/// Opens a file to pack; `None` (reported, left out) when it cannot be opened. Only here can it be tried again: later a
/// part of it is in the archive already.
fn open_file(i: &Item, p: &Progress) -> Option<fs::File> {
    loop {
        match fs::File::open(&i.disk) {
            Ok(f) => return Some(f),
            Err(e) if p.retry_or(&i.disk, &e, " - not packed") => {}
            Err(_) => {
                p.unwritten(i.size);
                return None;
            }
        }
    }
}

fn open<'a>(i: &Item, p: &'a Progress, exact: bool) -> Option<Feed<'a>> {
    p.set_current(&i.disk);
    Some(Feed {
        f: open_file(i, p)?,
        p,
        left: i.size,
        exact,
    })
}

/// ZIP and 7z store names as UTF-8: other names are reported and left out.
fn utf8_name<'a>(i: &'a Item, p: &Progress) -> Option<&'a str> {
    let n = std::str::from_utf8(&i.name).ok();
    if n.is_none() {
        p.err(format!(
            "{}: the name is not valid UTF-8, which this format cannot store - not packed",
            i.disk.display()
        ));
        p.unwritten(i.size);
    }
    n
}

fn done(p: &Progress) {
    p.items_done.fetch_add(1, Relaxed);
}

fn zip(items: &[Item], part: &Path, opts: &PackOptions, p: &Progress) -> io::Result<()> {
    use ::zip::write::SimpleFileOptions;
    let to_io = |e: ::zip::result::ZipError| match e {
        ::zip::result::ZipError::Io(e) => e,
        e => io::Error::other(e.to_string()),
    };
    let out = fs::File::options()
        .write(true)
        .create_new(true)
        .open(part)?;
    let mut w = ::zip::ZipWriter::new(io::BufWriter::new(out));
    for i in items {
        if p.cancelled() {
            return Ok(());
        }
        let Some(name) = utf8_name(i, p) else {
            continue;
        };
        let mut o = SimpleFileOptions::default()
            .compression_method(::zip::CompressionMethod::Deflated)
            .compression_level(Some(opts.level.clamp(1, 9) as i64))
            .unix_permissions(i.mode)
            .large_file(i.size >= u32::MAX as u64);
        if let Some(t) = i.mtime.and_then(zip_time) {
            o = o.last_modified_time(t);
        }
        if let Some(pw) = &opts.password {
            o = o.with_aes_encryption(::zip::AesMode::Aes256, pw);
        }
        match &i.what {
            What::Dir => w.add_directory(format!("{name}/"), o).map_err(to_io)?,
            What::Link(t) => {
                let Some(t) = t.to_str() else {
                    p.err(format!(
                        "{}: the link's target is not valid UTF-8, which this format cannot store - not packed",
                        i.disk.display()
                    ));
                    continue;
                };
                w.add_symlink(name, t, o).map_err(to_io)?
            }
            What::File => {
                let Some(mut f) = open(i, p, false) else {
                    continue;
                };
                w.start_file(name, o).map_err(to_io)?;
                io::copy(&mut f, &mut w)?;
            }
        }
        done(p);
    }
    w.finish().map_err(to_io)?.flush()
}

/// Local time, as ZIP stores it; `None` before 1980 or after 2107 (ZIP's range).
fn zip_time(t: SystemTime) -> Option<::zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let l = chrono::DateTime::<chrono::Local>::from(crate::entry::sane_time(Some(t))?);
    ::zip::DateTime::from_date_and_time(
        u16::try_from(l.year()).ok()?,
        l.month() as u8,
        l.day() as u8,
        l.hour() as u8,
        l.minute() as u8,
        l.second() as u8,
    )
    .ok()
}

/// Files of one 7z solid block: at most this much data (a bigger block packs better, but reading one file
/// later means decompressing everything before it in its block).
const SOLID_BLOCK: u64 = 64 << 20;
const SOLID_FILES: usize = 4096;

/// Opens the file only when the 7z writer first reads it, so a solid block never holds many files open.
struct LazyFeed<'a> {
    item: &'a Item,
    p: &'a Progress,
    feed: Option<Feed<'a>>,
    finished: bool,
}

impl Read for LazyFeed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished {
            return Ok(0);
        }
        if self.feed.is_none() {
            self.p.set_current(&self.item.disk);
            let f = fs::File::open(&self.item.disk).map_err(|e| {
                io::Error::new(e.kind(), format!("{}: {e}", self.item.disk.display()))
            })?;
            self.feed = Some(Feed {
                f,
                p: self.p,
                left: self.item.size,
                exact: false,
            });
        }
        let n = self.feed.as_mut().unwrap().read(buf)?;
        if n == 0 {
            self.finished = true;
            self.feed = None; // closed
            done(self.p);
        }
        Ok(n)
    }
}

fn sevenz(items: &[Item], part: &Path, opts: &PackOptions, p: &Progress) -> io::Result<()> {
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, NtTime, SourceReader};
    let to_io = |e: sevenz_rust2::Error| io::Error::other(e.to_string());
    let out = fs::File::options()
        .write(true)
        .read(true)
        .create_new(true)
        .open(part)?;
    let mut w = ArchiveWriter::new(out).map_err(to_io)?;
    let mut methods: Vec<EncoderConfiguration> = vec![];
    if let Some(pw) = &opts.password {
        methods.push(AesEncoderOptions::new(pw.as_str().into()).into());
    }
    methods.push(Lzma2Options::from_level(opts.level.clamp(1, 9)).into());
    w.set_content_methods(methods);
    w.set_encrypt_header(opts.password.is_some() && opts.encrypt_names);
    let entry = |i: &Item, name: &str| {
        let mut e = match i.what {
            What::Dir => ArchiveEntry::new_directory(name),
            _ => ArchiveEntry::new_file(name),
        };
        // Unix permissions and type in the high 16 bits, as 7-Zip on Unix stores them (flag 0x8000)
        let kind = match i.what {
            What::Dir => 0o040000,
            What::File => 0o100000,
            What::Link(_) => 0o120000,
        };
        e.has_windows_attributes = true;
        e.windows_attributes =
            0x8000 | ((kind | i.mode) << 16) | if matches!(i.what, What::Dir) { 0x10 } else { 0 };
        if let Some(t) = i.mtime.and_then(|t| NtTime::try_from(t).ok()) {
            e.has_last_modified_date = true;
            e.last_modified_date = t;
        }
        e
    };
    // folders and links one by one, files in solid blocks
    let mut batch: Vec<&Item> = vec![];
    let mut batch_size = 0u64;
    let flush = |w: &mut ArchiveWriter<fs::File>, batch: &mut Vec<&Item>| -> io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let entries = batch
            .iter()
            .map(|i| entry(i, std::str::from_utf8(&i.name).unwrap_or_default()))
            .collect();
        let readers: Vec<SourceReader<LazyFeed>> = batch
            .iter()
            .map(|i| {
                SourceReader::from(LazyFeed {
                    item: i,
                    p,
                    feed: None,
                    finished: false,
                })
            })
            .collect();
        batch.clear();
        w.push_archive_entries(entries, readers).map_err(to_io)?;
        Ok(())
    };
    for i in items {
        if p.cancelled() {
            return Ok(());
        }
        let Some(name) = utf8_name(i, p) else {
            continue;
        };
        match &i.what {
            What::Dir => {
                w.push_archive_entry::<&[u8]>(entry(i, name), None)
                    .map_err(to_io)?;
                done(p);
            }
            What::Link(t) => {
                let target = t.as_os_str().as_bytes();
                w.push_archive_entry(entry(i, name), Some(target))
                    .map_err(to_io)?;
                done(p);
            }
            What::File => {
                // a file that cannot be opened is left out here, before its block is written
                if open_file(i, p).is_none() {
                    continue;
                }
                if !batch.is_empty()
                    && (batch_size + i.size > SOLID_BLOCK || batch.len() >= SOLID_FILES)
                {
                    flush(&mut w, &mut batch)?;
                    batch_size = 0;
                }
                batch.push(i);
                batch_size += i.size;
            }
        }
    }
    flush(&mut w, &mut batch)?;
    if p.cancelled() {
        return Ok(());
    }
    w.finish()?;
    Ok(())
}

fn targz(items: &[Item], part: &Path, opts: &PackOptions, p: &Progress) -> io::Result<()> {
    let out = fs::File::options()
        .write(true)
        .create_new(true)
        .open(part)?;
    let gz = flate2::write::GzEncoder::new(
        io::BufWriter::new(out),
        flate2::Compression::new(opts.level.clamp(1, 9)),
    );
    let mut b = ::tar::Builder::new(gz);
    for i in items {
        if p.cancelled() {
            return Ok(());
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(&i.name));
        let mut h = ::tar::Header::new_gnu();
        h.set_mode(i.mode);
        h.set_mtime(
            i.mtime
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
        );
        if let Ok(md) = fs::symlink_metadata(&i.disk) {
            h.set_uid(md.uid() as u64);
            h.set_gid(md.gid() as u64);
        }
        match &i.what {
            What::Dir => {
                h.set_entry_type(::tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, path, io::empty())?;
            }
            What::Link(t) => {
                h.set_entry_type(::tar::EntryType::Symlink);
                h.set_size(0);
                b.append_link(&mut h, path, t)?;
            }
            What::File => {
                let Some(f) = open(i, p, true) else {
                    continue;
                };
                h.set_entry_type(::tar::EntryType::Regular);
                h.set_size(i.size);
                b.append_data(&mut h, path, f)?;
            }
        }
        done(p);
    }
    b.into_inner()?.finish()?.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::testdata::tmp;
    use crate::archive::{extract, set_password, Archive};
    use crate::ops::Policy;
    use std::time::Duration;

    fn tree(d: &Path) -> PathBuf {
        let src = d.join("proj");
        fs::create_dir_all(src.join("sub/empty")).unwrap();
        fs::write(src.join("a.txt"), "alpha").unwrap();
        fs::write(src.join("sub/b.bin"), vec![7u8; 300_000]).unwrap();
        fs::set_permissions(src.join("a.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("a.txt", src.join("link")).unwrap();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::open(src.join("a.txt"))
            .unwrap()
            .set_modified(t)
            .unwrap();
        src
    }

    /// ZIP cannot store such a link: it is reported, not changed into a link to somewhere else.
    #[test]
    fn a_link_to_an_odd_name_is_not_changed() {
        let d = tmp("p_oddlink");
        let link = d.join("link");
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(b"to\xff"), &link).unwrap();
        for format in PackFormat::ALL {
            let file = d.join(format!("a{}", format.extension()));
            let p = Progress::new(Policy::Ask);
            run(std::slice::from_ref(&link), &file, &opts(format, None), &p);
            let errors = p.errors.lock().unwrap().clone();
            if format == PackFormat::Zip {
                assert!(errors[0].contains("not valid UTF-8"), "{errors:?}");
                assert!(Archive::open(&file).unwrap().index.is_empty());
                continue;
            }
            assert!(errors.is_empty(), "{format:?} {errors:?}");
            let out = d.join(format!("out{}", format.extension()));
            fs::create_dir(&out).unwrap();
            let a = Archive::open(&file).unwrap();
            extract::run(&a, a.index.children(crate::archive::ROOT), &out, &p);
            let to = fs::read_link(out.join("link")).unwrap();
            assert_eq!(to.as_os_str().as_bytes(), b"to\xff", "{format:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    fn opts(format: PackFormat, pw: Option<&str>) -> PackOptions {
        PackOptions {
            format,
            level: 6,
            password: pw.map(String::from),
            encrypt_names: pw.is_some(),
        }
    }

    #[test]
    fn every_format_round_trips() {
        for (k, (f, pw)) in [
            (PackFormat::Zip, None),
            (PackFormat::SevenZ, None),
            (PackFormat::TarGz, None),
            (PackFormat::Zip, Some("zpw")),
            (PackFormat::SevenZ, Some("spw")),
        ]
        .into_iter()
        .enumerate()
        {
            let d = tmp(&format!("pack{k}"));
            let src = tree(&d);
            fs::write(d.join("single.txt"), "one").unwrap();
            let dest = d.join(format!("out{}", f.extension()));
            let p = Progress::new(Policy::Ask);
            run(
                &[src.clone(), d.join("single.txt")],
                &dest,
                &opts(f, pw),
                &p,
            );
            assert!(
                p.errors.lock().unwrap().is_empty(),
                "{f:?}: {:?}",
                p.errors.lock().unwrap()
            );
            assert_eq!(p.items_done.load(Relaxed), p.items_total.load(Relaxed));
            assert!(!ops::part_path(&dest).exists());
            if let Some(pw) = pw {
                set_password(&dest, pw.into());
            }
            let a = Archive::open(&dest).unwrap();
            let ix = &a.index;
            let a_txt = ix.node(ix.lookup("proj/a.txt").unwrap());
            assert!(a_txt.encrypted == pw.is_some(), "{f:?}");
            assert!(
                ix.lookup("proj/sub/empty")
                    .is_some_and(|n| ix.node(n).is_dir()),
                "{f:?}"
            );
            let out = d.join("x");
            fs::create_dir(&out).unwrap();
            let all: Vec<usize> = ix.children(crate::archive::index::ROOT).to_vec();
            let p = Progress::new(Policy::Ask);
            extract::run(&a, &all, &out, &p);
            assert!(
                p.errors.lock().unwrap().is_empty(),
                "{f:?}: {:?}",
                p.errors.lock().unwrap()
            );
            assert_eq!(fs::read_to_string(out.join("proj/a.txt")).unwrap(), "alpha");
            assert_eq!(
                fs::read(out.join("proj/sub/b.bin")).unwrap(),
                vec![7u8; 300_000]
            );
            assert_eq!(fs::read_to_string(out.join("single.txt")).unwrap(), "one");
            assert!(
                out.join("proj/sub/empty").is_dir(),
                "{f:?}: empty folders are kept"
            );
            assert_eq!(
                fs::read_link(out.join("proj/link")).unwrap(),
                Path::new("a.txt"),
                "{f:?}"
            );
            let md = fs::metadata(out.join("proj/a.txt")).unwrap();
            assert_eq!(md.permissions().mode() & 0o777, 0o640, "{f:?}");
            let t = md
                .modified()
                .unwrap()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap();
            assert!(
                t.as_secs().abs_diff(1_700_000_000) <= 2,
                "{f:?}: time kept ({t:?})"
            );
            let _ = fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn never_packs_itself_and_asks_about_an_existing_name() {
        let d = tmp("pack_self");
        let src = tree(&d);
        // the archive is written inside the folder being packed
        let dest = src.join("proj.zip");
        let p = Progress::new(Policy::Ask);
        run(
            std::slice::from_ref(&src),
            &dest,
            &opts(PackFormat::Zip, None),
            &p,
        );
        assert!(
            p.errors.lock().unwrap().is_empty(),
            "{:?}",
            p.errors.lock().unwrap()
        );
        let a = Archive::open(&dest).unwrap();
        assert!(a.index.lookup("proj/proj.zip").is_none());
        // packed again: the existing archive is skipped / replaced as answered, never half-written
        let before = fs::read(&dest).unwrap();
        let p = Progress::new(Policy::Skip);
        run(
            &[d.join("proj/a.txt")],
            &dest,
            &opts(PackFormat::Zip, None),
            &p,
        );
        assert_eq!(fs::read(&dest).unwrap(), before, "skipped");
        let p = Progress::new(Policy::Overwrite);
        run(
            &[d.join("proj/a.txt")],
            &dest,
            &opts(PackFormat::TarGz, None),
            &p,
        );
        assert!(p.errors.lock().unwrap().is_empty());
        assert_ne!(fs::read(&dest).unwrap(), before, "replaced");
        let leftovers: Vec<_> = fs::read_dir(&src)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("wincom_part"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn unreadable_files_are_reported_and_cancel_leaves_nothing() {
        let d = tmp("pack_err");
        let src = tree(&d);
        fs::set_permissions(src.join("a.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let root = fs::File::open(src.join("a.txt")).is_ok(); // root reads anything
        for f in PackFormat::ALL {
            let dest = d.join(format!("e{}", f.extension()));
            let p = Progress::new(Policy::Ask);
            run(std::slice::from_ref(&src), &dest, &opts(f, None), &p);
            if !root {
                let errs = p.errors.lock().unwrap().clone();
                assert_eq!(errs.len(), 1, "{f:?}: {errs:?}");
                assert!(errs[0].contains("a.txt"));
                let a = Archive::open(&dest).unwrap();
                assert!(a.index.lookup("proj/a.txt").is_none(), "{f:?}");
                assert!(a.index.lookup("proj/sub/b.bin").is_some(), "{f:?}");
            }
            // cancelled before it starts: no archive, no part file
            let dest2 = d.join(format!("c{}", f.extension()));
            let p = Progress::new(Policy::Ask);
            p.cancel.store(true, Relaxed);
            run(std::slice::from_ref(&src), &dest2, &opts(f, None), &p);
            assert!(!dest2.exists() && !ops::part_path(&dest2).exists(), "{f:?}");
        }
        fs::set_permissions(src.join("a.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_cannot_be_opened_can_be_tried_again() {
        use crate::ops::{tests::failure, OnFailure};
        let d = tmp("p_retry");
        let src = tree(&d);
        let locked = src.join("a.txt");
        for format in PackFormat::ALL {
            for answer in [OnFailure::Retry, OnFailure::Skip] {
                fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
                let dest = d.join(format!("{answer:?}{}", format.extension()));
                let p = Arc::new(Progress::interactive());
                spawn(
                    vec![src.clone()],
                    dest.clone(),
                    opts(format, None),
                    p.clone(),
                );
                assert_eq!(failure(&p).path, locked);
                fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
                p.answer_failure(answer);
                while !p.finished.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let again = answer == OnFailure::Retry;
                let errors = p.errors.lock().unwrap().clone();
                assert_eq!(errors.len(), !again as usize, "{format:?} {errors:?}");
                let a = Archive::open(&dest).unwrap();
                assert_eq!(a.index.lookup("proj/a.txt").is_some(), again);
                assert!(a.index.lookup("proj/sub/b.bin").is_some());
                assert_eq!(p.bytes_done.load(Relaxed), p.bytes_total.load(Relaxed));
            }
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// The rest of a folder must not be missing from the archive without a word.
    #[test]
    fn a_folder_that_stops_being_readable_is_noticed() {
        use crate::ops::{tests::with_broken_listing, OnFailure};
        let d = tmp("p_listing");
        let src = tree(&d);
        for answer in [OnFailure::Retry, OnFailure::Skip] {
            let dest = d.join(format!("{answer:?}.zip"));
            let errors = with_broken_listing(1, answer, |p| {
                run(
                    std::slice::from_ref(&src),
                    &dest,
                    &opts(PackFormat::Zip, None),
                    p,
                )
            });
            let a = Archive::open(&dest).unwrap();
            let packed = a.index.children(a.index.lookup("proj").unwrap()).len();
            if answer == OnFailure::Retry {
                assert_eq!((packed, errors.len()), (3, 0), "{errors:?}");
            } else {
                assert_eq!((packed, errors.len()), (1, 1), "{errors:?}");
                assert!(errors[0].contains("some items not packed"));
            }
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_in_the_middle_of_a_file_stops() {
        let d = tmp("pack_cancel");
        let big = d.join("big");
        fs::File::create(&big).unwrap().set_len(8 << 30).unwrap(); // sparse: takes no space
        for f in PackFormat::ALL {
            let dest = d.join(format!("c{}", f.extension()));
            let p = Arc::new(Progress::new(Policy::Ask));
            spawn(vec![big.clone()], dest.clone(), opts(f, None), p.clone());
            let wait = |what: &str, done: &dyn Fn() -> bool| {
                let t = std::time::Instant::now();
                while !done() {
                    assert!(t.elapsed().as_secs() < 20, "{f:?}: {what}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            wait("never started", &|| p.bytes_done.load(Relaxed) > 0);
            p.cancel.store(true, Relaxed);
            wait("cancel is ignored", &|| p.finished.load(Relaxed));
            assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "{f:?}: only `big`");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn extensions_follow_the_format() {
        assert_eq!(PackFormat::Zip.with_extension("docs"), "docs.zip");
        assert_eq!(PackFormat::SevenZ.with_extension("docs.zip"), "docs.7z");
        assert_eq!(PackFormat::TarGz.with_extension("docs.7z"), "docs.tar.gz");
        assert_eq!(PackFormat::Zip.with_extension("docs.TAR.GZ"), "docs.zip");
        assert_eq!(PackFormat::Zip.with_extension("v1.2"), "v1.2.zip");
    }
}
