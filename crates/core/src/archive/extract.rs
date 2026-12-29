//! Extracting entries of an archive into a folder. Archives are untrusted input; the rules:
//! 1. nothing is written outside the target folder: unsafe paths never get into the index, and every folder
//!    on the way is created here and checked with `symlink_metadata` - never written through a symlink;
//! 2. symlinks that point outside the target folder are not created (reported);
//! 3. the declared size is checked against free space up front, and an entry that produces more data than it
//!    declared is stopped (archive bombs);
//! 4. a damaged entry (CRC, decoder error) is an error for that entry; its part file is removed;
//! 5. nothing existing is replaced without the user's answer: the same placement and conflict questions as
//!    copy ([`crate::ops`]);
//! 6. setuid / setgid / sticky bits are dropped and the owner always keeps read/write access; times are kept.
use super::index::Kind;
use super::{Archive, Sink};
use crate::ops::{self, Origin, Progress, Resolved};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

/// Longest symlink target read from an entry's data.
const MAX_LINK: u64 = 4096;
/// Progress, pause and cancel are checked at least this often while writing.
const CHUNK: usize = 1 << 20;

struct Extractor<'a> {
    a: &'a Archive,
    p: &'a Progress,
    /// the folder the user extracts into: symlinks must not point above it
    root: PathBuf,
    /// archive entry -> (node, where it goes)
    /// (what is still to be done)
    want: HashMap<usize, (usize, PathBuf)>,
    /// node -> where it ended up (tar hard links point at earlier entries)
    written: HashMap<usize, PathBuf>,
    /// the user wants to read the archive again after a failure
    again: bool,
    /// the destination is a FAT or exFAT drive
    dos: bool,
    buf: Vec<u8>,
}

/// Why an entry was not written.
#[derive(Debug)]
enum Stop {
    Because(String),
    /// already reported
    Told,
    /// read the archive again, from the start
    Again,
}

#[cfg(test)]
impl Stop {
    fn why(&self) -> &str {
        match self {
            Stop::Because(why) => why,
            Stop::Told | Stop::Again => "",
        }
    }
}

impl From<String> for Stop {
    fn from(why: String) -> Stop {
        Stop::Because(why)
    }
}

/// Writes `data` at `pos`; after a failure `retry` decides whether to go on from there. False = given up.
fn write_at(
    w: &mut (impl Write + Seek),
    pos: u64,
    data: &[u8],
    mut retry: impl FnMut(&io::Error) -> bool,
) -> bool {
    let mut r = w.write_all(data);
    while let Err(e) = r {
        if !retry(&e) {
            return false;
        }
        // a part of it may be there already
        r = w.seek(SeekFrom::Start(pos)).and_then(|_| w.write_all(data));
    }
    true
}

/// [`run`] on an operation thread; follow it through the returned progress.
pub fn spawn(
    a: std::sync::Arc<Archive>,
    nodes: Vec<usize>,
    dest: PathBuf,
    p: std::sync::Arc<Progress>,
) -> std::sync::Arc<Progress> {
    ops::start_worker(p, move |p| run(&a, &nodes, &dest, p))
}

/// Extracts the whole archive `file` into `dest` (created when missing), on an operation thread. The archive
/// is read there too (a big compressed tar takes a while). Encrypted entries without a known password stop it
/// before anything is written, with [`super::PASSWORD_REQUIRED`] in the error.
pub fn spawn_file(
    file: PathBuf,
    dest: PathBuf,
    p: std::sync::Arc<Progress>,
) -> std::sync::Arc<Progress> {
    ops::start_worker(p, move |p| {
        p.set_current(&file);
        let a = match super::cached(&file) {
            Ok(a) => a,
            Err(e) => return p.err(format!("{}: {e}", file.display())),
        };
        let nodes = a.index.children(super::index::ROOT).to_vec();
        if !super::has_password(&file) && nodes.iter().any(|&n| a.index.any_encrypted(n)) {
            return p.err(format!("{}: {}", file.display(), super::PASSWORD_REQUIRED));
        }
        extract(&a, &nodes, &dest, p, true);
    })
}

/// Extracts `nodes` (entries of one folder of `a`, with everything below them) into the folder `dest`.
/// Blocks: run it on the operation's worker thread. Problems are reported through `p`.
pub fn run(a: &Archive, nodes: &[usize], dest: &Path, p: &Progress) {
    // everything at the top was chosen (a single file was chosen for itself: nothing else is expected)
    let all = nodes.len() == a.index.children(super::index::ROOT).len()
        && nodes
            .iter()
            .all(|&n| a.index.node(n).parent == super::index::ROOT)
        && !matches!(nodes, [one] if !a.index.node(*one).is_dir());
    extract(a, nodes, dest, p, all)
}

/// [`run`]; `whole` = the user wants everything in the archive, so whatever is left out is reported.
fn extract(a: &Archive, nodes: &[usize], dest: &Path, p: &Progress, whole: bool) {
    let ix = &a.index;
    p.items_total.store(nodes.len() as u64, Relaxed);
    // the index must still describe the file: entries are found again by their position in it
    if super::Stamp::of(&a.path).ok() != Some(a.stamp) {
        return p.err(format!(
            "{}: the archive changed since it was opened; open it again",
            a.path.display()
        ));
    }
    // entries the index left out would otherwise be missing without a word
    let dirs: Vec<Vec<u8>> = nodes
        .iter()
        .filter(|&&n| ix.node(n).is_dir())
        .map(|&n| ix.raw_path(n))
        .collect();
    for r in &ix.rejected {
        if whole || dirs.iter().any(|d| r.is_inside(d)) {
            p.err(format!("{r} - not extracted"));
        }
    }
    if dest.is_dir() {
        ops::clean_stale_parts(dest);
    }
    let needed: u64 = nodes.iter().map(|&n| ix.tree_size(n)).sum();
    p.bytes_total.store(needed, Relaxed);
    let free = ops::existing_anchor(dest).and_then(|d| crate::entry::disk_space(&d));
    if let Some((free, _)) = free {
        if needed > free && !p.accept_no_space(ops::NoSpace { needed, free }) {
            return;
        }
    }
    let dos = ops::existing_anchor(dest).is_some_and(|d| crate::fsx::has_dos_names(&d));
    if dos {
        let mut bad = vec![];
        let mut left = nodes.to_vec();
        while let Some(n) = left.pop() {
            if crate::fsx::bad_dos_name(OsStr::from_bytes(ix.node(n).raw())) {
                bad.push(a.display_path(n)); // with everything in it
            } else {
                left.extend(ix.children(n));
            }
        }
        bad.sort();
        if !p.accept_bad_names(bad) {
            return;
        }
    }
    // a folder that does not exist yet is created ("extract to backup/")
    if !dest.exists() && p.attempt(dest, || fs::create_dir_all(dest)).is_none() {
        return;
    }
    if !dest.is_dir() {
        return p.err(format!("{}: not a folder", dest.display()));
    }
    let mut x = Extractor {
        a,
        p,
        root: dest.to_path_buf(),
        want: HashMap::new(),
        written: HashMap::new(),
        again: false,
        dos,
        buf: vec![0; CHUNK],
    };
    // folders first (asking about existing ones), so that the stream only has to write entries
    let mut dirs = vec![];
    for &top in nodes {
        if p.cancelled() {
            return;
        }
        x.plan(top, dest, true, &mut dirs);
    }
    x.link_data_of_missing_targets();
    let mut failed = false;
    while !x.want.is_empty() && !p.cancelled() {
        let r = super::stream(a, &mut x);
        if std::mem::take(&mut x.again) {
            continue;
        }
        match r {
            Err(e) if p.retry(&a.path, &e) => {}
            Err(_) => {
                failed = true; // that error says it: no "not extracted" line for every entry after it
                break;
            }
            Ok(()) => break,
        }
    }
    if !p.cancelled() && !failed {
        for (node, _) in x.want.values() {
            // only reached when the stream ended early (damaged or changed archive)
            p.err(format!(
                "{}: not extracted",
                a.display_path(*node).display()
            ));
        }
    }
    // folder details last: writing into a folder changes its time
    for (node, path) in dirs.into_iter().rev() {
        let n = ix.node(node);
        if n.mode != 0 {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(n.mode & 0o777 | 0o700));
        }
        if let Some(t) = n.mtime {
            let _ = fs::File::open(&path).and_then(|f| f.set_modified(t));
        }
    }
    p.items_done.store(nodes.len() as u64, Relaxed);
}

/// A plain file name from an archive name, or why it cannot be one.
fn file_name(raw: &[u8]) -> Result<&OsStr, &'static str> {
    if raw.is_empty() || raw == b"." || raw == b".." || raw.contains(&b'/') || raw.contains(&0) {
        return Err("not a valid file name");
    }
    if raw.len() > 255 {
        return Err("name longer than 255 bytes");
    }
    Ok(OsStr::from_bytes(raw))
}

/// Does a symlink at `link` (inside `root`) with this target stay inside `root`? Decided on the names alone:
/// nothing is followed on disk. A `..` after a name is refused: that name may itself be a link (`l -> .`), and
/// then `l/..` is not where it seems to be but above `root`.
fn link_stays_inside(root: &Path, link: &Path, target: &[u8]) -> bool {
    let target = Path::new(OsStr::from_bytes(target));
    if target.is_absolute() {
        return false;
    }
    let Ok(rel) = link.parent().unwrap_or(root).strip_prefix(root) else {
        return false;
    };
    let mut named = false;
    let mut depth = rel.components().count() as isize;
    for c in target.components() {
        match c {
            Component::ParentDir if named => return false,
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => named = true,
            Component::CurDir => {}
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

impl Extractor<'_> {
    /// Decides where `node` (and what is below it) goes inside `parent`, and creates its folders. Only a
    /// folder the user selected (`top`) is asked about when it exists; below it, existing folders are merged.
    fn plan(&mut self, node: usize, parent: &Path, top: bool, dirs: &mut Vec<(usize, PathBuf)>) {
        let ix = &self.a.index;
        let n = ix.node(node);
        let shown = self.a.display_path(node);
        let mut path = match file_name(n.raw()) {
            Ok(name) => parent.join(name),
            Err(why) => return self.fail_tree(node, format!("{}: {why}", shown.display())),
        };
        if self.dos && path.file_name().is_some_and(crate::fsx::bad_dos_name) {
            let why = crate::fsx::DOS_NAME_PROBLEM;
            return self.fail_tree(node, format!("{}: {why}", shown.display()));
        }
        if !n.is_dir() {
            if let Some(e) = n.entry {
                self.want.insert(e, (node, path));
            }
            return;
        }
        let created = match fs::symlink_metadata(&path) {
            Err(_) => match self.p.attempt(&path, || fs::create_dir(&path)) {
                Some(()) => true,
                None => return self.skip_tree(node),
            },
            Ok(m) if m.is_dir() => {
                if top {
                    let o = Origin {
                        path: &shown,
                        size: n.size,
                        mtime: n.mtime,
                        on_disk: false,
                        regular: false,
                    };
                    match self.p.ask_dir(&o, &path) {
                        Resolved::Overwrite => false,
                        Resolved::Skip => {
                            self.p.skipped.fetch_add(1, Relaxed);
                            return self.skip_tree(node);
                        }
                        Resolved::To(t) => {
                            path = t;
                            if self.p.attempt(&path, || fs::create_dir(&path)).is_none() {
                                return self.skip_tree(node);
                            }
                            true
                        }
                    }
                } else {
                    false
                }
            }
            Ok(m) if m.file_type().is_symlink() => {
                return self.fail_tree(
                    node,
                    format!(
                        "{}: is a symbolic link - nothing is written through it",
                        path.display()
                    ),
                )
            }
            Ok(_) => {
                return self.fail_tree(
                    node,
                    format!("{}: exists and is not a folder", path.display()),
                )
            }
        };
        // a merged (existing) folder keeps its own permissions and time, like copy
        if created && n.entry.is_some() {
            dirs.push((node, path.clone()));
        }
        for &c in ix.children(node) {
            self.plan(c, &path, false, dirs);
        }
    }

    /// A tar hard link is only a name for an earlier entry. When that entry is not extracted (the user picked
    /// the link alone), the first such link (in archive order) gets the entry's data instead; further links
    /// to the same entry then become hard links to it.
    fn link_data_of_missing_targets(&mut self) {
        let ix = &self.a.index;
        let planned: std::collections::HashSet<usize> =
            self.want.values().map(|(n, _)| *n).collect();
        let mut links: Vec<(usize, usize)> = self
            .want
            .iter()
            .filter_map(|(&e, (n, _))| match ix.node(*n).kind {
                Kind::HardLink(Some(t)) if !planned.contains(&t) => Some((e, t)),
                _ => None,
            })
            .collect();
        links.sort_unstable();
        for (e, t) in links {
            let target = ix.node(t);
            let Some(te) = target.entry.filter(|_| matches!(target.kind, Kind::File)) else {
                continue;
            };
            if self.want.contains_key(&te) {
                continue; // an earlier link already took the data
            }
            if let Some((_, path)) = self.want.remove(&e) {
                self.want.insert(te, (t, path));
            }
        }
    }

    fn skip_tree(&self, node: usize) {
        self.p.unwritten(self.a.index.tree_size(node));
    }

    fn fail_tree(&self, node: usize, msg: String) {
        self.p.err(msg);
        self.skip_tree(node);
    }

    /// Writes one entry. `Err` only when cancelled, or when the archive must be read again.
    fn write(&mut self, node: usize, dst: PathBuf, data: &mut dyn Read) -> io::Result<()> {
        let n = self.a.index.node(node);
        let shown = self.a.display_path(node);
        self.p.set_current(&shown);
        let part = ops::part_path(&dst);
        // links have no data of their own
        let data_size = if matches!(n.kind, Kind::File) {
            n.size
        } else {
            0
        };
        let p = self.p;
        let staged: Result<(), Stop> = match &n.kind {
            Kind::File => self
                .write_file(data, &part, &shown, n.size, n.encrypted)
                .inspect_err(|_| {
                    let _ = fs::remove_file(&part);
                }),
            Kind::Symlink(target) => {
                let target = match target {
                    Some(t) => Ok(t.clone()),
                    None => {
                        let mut t = vec![];
                        data.take(MAX_LINK)
                            .read_to_end(&mut t)
                            .map(|_| t)
                            .map_err(|e| e.to_string())
                    }
                };
                match target {
                    Err(e) => Err(Stop::Because(e)),
                    Ok(t) if t.is_empty() || t.contains(&0) => {
                        Err(Stop::Because("invalid link target".into()))
                    }
                    Ok(t) if !link_stays_inside(&self.root, &dst, &t) => Err(Stop::Because(format!(
                        "symbolic link to \"{}\" could lead outside the target folder - not extracted",
                        String::from_utf8_lossy(&t)
                    ))),
                    Ok(t) => {
                        let t = OsStr::from_bytes(&t);
                        p.attempt(&shown, || std::os::unix::fs::symlink(t, &part))
                            .ok_or(Stop::Told)
                    }
                }
            }
            Kind::HardLink(target) => match target.and_then(|t| self.written.get(&t)) {
                Some(t) => p
                    .attempt(&shown, || fs::hard_link(t, &part))
                    .ok_or(Stop::Told),
                None => Err(Stop::Because(
                    "hard link to an entry that was not extracted".into(),
                )),
            },
            Kind::Dir => return Ok(()), // created by `plan`
        };
        if self.p.cancelled() {
            let _ = fs::remove_file(&part);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        match staged {
            Ok(()) => {}
            Err(Stop::Again) => {
                self.again = true;
                let entry = n.entry.unwrap_or_default();
                self.want.insert(entry, (node, dst));
                return Err(io::Error::other("reading the archive again"));
            }
            Err(why) => {
                if let Stop::Because(e) = why {
                    p.err(format!("{}: {e}", shown.display()));
                }
                p.unwritten(data_size);
                return Ok(());
            }
        }
        if matches!(n.kind, Kind::File) {
            // set on the part file before it is placed, so the file never appears without them
            self.finish_mode(node, &part);
            if let Some(t) = n.mtime {
                let _ = fs::File::options()
                    .write(true)
                    .open(&part)
                    .and_then(|f| f.set_modified(t));
            }
        }
        if let (Kind::Symlink(_), Some(t)) = (&n.kind, n.mtime) {
            let _ = crate::fsx::set_link_time(&part, t);
        }
        let o = Origin {
            path: &shown,
            size: n.size,
            mtime: n.mtime,
            on_disk: false,
            regular: matches!(n.kind, Kind::File),
        };
        let (mut dst, mut replace) = (dst, false);
        match p.attempt(&dst.clone(), || {
            ops::place(&part, &mut dst, &mut replace, &o, p)
        }) {
            Some(true) => {
                self.written.insert(node, dst);
            }
            skipped => {
                let _ = fs::remove_file(&part);
                p.take_back(data_size);
                if skipped.is_none() {
                    p.unwritten(data_size); // (the conflict handling counts what the user skips)
                }
            }
        }
        Ok(())
    }

    /// Writes the data of a file to `part` (new, private until complete). Never more than `declared` bytes.
    /// `shown` is its name for the user. When that fails, the bytes counted for it are taken back.
    fn write_file(
        &mut self,
        data: &mut dyn Read,
        part: &Path,
        shown: &Path,
        declared: u64,
        encrypted: bool,
    ) -> Result<(), Stop> {
        let mut written = 0;
        self.write_data(data, part, shown, declared, encrypted, &mut written)
            .inspect_err(|_| self.p.take_back(written))
    }

    fn write_data(
        &mut self,
        data: &mut dyn Read,
        part: &Path,
        shown: &Path,
        declared: u64,
        encrypted: bool,
        written: &mut u64,
    ) -> Result<(), Stop> {
        let p = self.p;
        let mut new = fs::File::options();
        new.write(true).create_new(true).mode(0o600);
        let mut w = p.attempt(shown, || new.open(part)).ok_or(Stop::Told)?;
        loop {
            self.p.pause_point();
            if self.p.cancelled() {
                return Err(Stop::Told);
            }
            // read to the end (a reader checks the CRC there), but never keep more than declared
            let k = match data.read(&mut self.buf) {
                Ok(0) => break,
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if super::PasswordProblem::of(&e).is_some() => {
                    return Err(e.to_string().into())
                }
                // decrypted with a wrong key, the data is garbage to the decompressor
                Err(_) if encrypted => return Err(Stop::Because(super::WRONG_PASSWORD.into())),
                // the disk or the network, not the archive's data
                Err(e) if e.raw_os_error().is_some() => {
                    let again = p.retry(shown, &e);
                    return Err(if again { Stop::Again } else { Stop::Told });
                }
                Err(e) => return Err(format!("damaged entry: {e}").into()),
            };
            if *written + k as u64 > declared {
                return Err(format!(
                    "more data than the archive declares ({declared} bytes) - not extracted"
                )
                .into());
            }
            if !write_at(&mut w, *written, &self.buf[..k], |e| p.retry(shown, e)) {
                return Err(Stop::Told);
            }
            *written += k as u64;
            p.bytes_done.fetch_add(k as u64, Relaxed);
        }
        if *written < declared {
            return Err(format!(
                "entry ends early ({written} of {declared} bytes) - not extracted"
            )
            .into());
        }
        Ok(())
    }

    /// Permissions of a finished file: no setuid / setgid / sticky, the owner can read and write.
    fn finish_mode(&self, node: usize, part: &Path) {
        let m = self.a.index.node(node).mode;
        let mode = if m == 0 { 0o644 } else { m & 0o777 | 0o600 };
        let _ = fs::set_permissions(part, fs::Permissions::from_mode(mode));
    }
}

impl Sink for Extractor<'_> {
    fn wants(&self, entry: usize) -> bool {
        self.want.contains_key(&entry)
    }
    fn take(&mut self, entry: usize, data: &mut dyn Read) -> io::Result<()> {
        let Some((node, dst)) = self.want.remove(&entry) else {
            return Ok(());
        };
        self.p.pause_point();
        if self.p.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        self.write(node, dst, data)
    }
    fn cancelled(&self) -> bool {
        self.p.cancelled()
    }
    fn remaining(&self) -> usize {
        self.want.len()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testdata::*;
    use super::super::{Archive, Codec, PasswordProblem, ROOT};
    use super::*;
    use crate::ops::Policy;
    use std::time::{Duration, SystemTime};

    fn all(a: &Archive) -> Vec<usize> {
        a.index.children(ROOT).to_vec()
    }
    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
    fn errors(p: &Progress) -> Vec<String> {
        p.errors.lock().unwrap().clone()
    }

    const FILES: &[(&str, &[u8])] = &[
        ("top.txt", b"top"),
        ("docs/a.txt", b"aaaa"),
        ("docs/deep/b.bin", &[7u8; 3000]),
    ];

    #[test]
    fn extracts_every_format() {
        let d = tmp("x_all");
        let mut archives = vec![d.join("a.zip"), d.join("a.7z")];
        write_zip(&archives[0], FILES);
        write_7z(&archives[1], FILES);
        for codec in [
            Codec::Plain,
            Codec::Gzip,
            Codec::Bzip2,
            Codec::Xz,
            Codec::Zstd,
        ] {
            let t = d.join(format!("a{codec:?}.tar"));
            write_tar(&t, codec, FILES);
            archives.push(t);
        }
        for (k, path) in archives.iter().enumerate() {
            let a = Archive::open(path).unwrap();
            let out = d.join(format!("out{k}"));
            fs::create_dir(&out).unwrap();
            let p = Progress::new(Policy::Ask);
            run(&a, &all(&a), &out, &p);
            assert!(errors(&p).is_empty(), "{path:?}: {:?}", errors(&p));
            for (name, data) in FILES {
                assert_eq!(fs::read(out.join(name)).unwrap(), *data, "{path:?} {name}");
            }
            assert_eq!(p.bytes_done.load(Relaxed), p.bytes_total.load(Relaxed));
            assert_eq!(names(&out), ["docs", "top.txt"], "no part files left");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Solid 7z: one entry from the middle or the end of a block, the rest of the block is skipped.
    #[test]
    fn extracts_single_entries_from_a_solid_block() {
        let d = tmp("x_solid");
        let s = d.join("a.7z");
        write_7z(&s, FILES);
        let a = Archive::open(&s).unwrap();
        for (k, name) in ["docs/a.txt", "docs/deep/b.bin", "top.txt"]
            .iter()
            .enumerate()
        {
            let out = d.join(format!("out{k}"));
            fs::create_dir(&out).unwrap();
            let p = Progress::new(Policy::Ask);
            run(&a, &[a.index.lookup(name).unwrap()], &out, &p);
            assert!(errors(&p).is_empty(), "{name}: {:?}", errors(&p));
            let file = Path::new(name).file_name().unwrap();
            assert_eq!(names(&out), [file.to_string_lossy()]);
            let want = FILES.iter().find(|(n, _)| n == name).unwrap().1;
            assert_eq!(fs::read(out.join(file)).unwrap(), want);
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn extracts_a_selection_and_keeps_times_without_setuid() {
        let d = tmp("x_sel");
        let z = d.join("a.zip");
        write_zip_with_link(&z, &[("dir/run.sh", b"#!/bin/sh")], ("dir/link", "run.sh"));
        let a = Archive::open(&z).unwrap();
        let dir = a.index.lookup("dir").unwrap();
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &[dir], &out, &p);
        assert!(errors(&p).is_empty(), "{:?}", errors(&p));
        let f = out.join("dir/run.sh");
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
            0o755
        );
        assert_eq!(
            fs::read_link(out.join("dir/link")).unwrap(),
            Path::new("run.sh")
        );
        let want = a
            .index
            .node(a.index.lookup("dir/run.sh").unwrap())
            .mtime
            .unwrap();
        let got = fs::metadata(&f).unwrap().modified().unwrap();
        let diff = got.duration_since(want).unwrap_or_else(|e| e.duration());
        assert!(diff < Duration::from_secs(2), "mtime kept");
        let _ = fs::remove_dir_all(&d);
    }

    fn wait_for<T>(p: &Progress, slot: &std::sync::Mutex<Option<T>>) {
        while slot.lock().unwrap().is_none() {
            assert!(!p.finished.load(Relaxed), "{:?}", errors(p));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn finish(p: &Progress) {
        while !p.finished.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The folder cannot be written to at first.
    #[test]
    fn a_failed_entry_can_be_tried_again() {
        use crate::ops::OnFailure;
        let d = tmp("x_retry");
        let t = d.join("a.tar");
        write_tar(&t, Codec::Plain, &[("a", b"aaa"), ("b", b"bb")]);
        let a = std::sync::Arc::new(Archive::open(&t).unwrap());
        for answer in [OnFailure::Retry, OnFailure::SkipAll] {
            let out = d.join(format!("{answer:?}"));
            fs::create_dir(&out).unwrap();
            fs::set_permissions(&out, fs::Permissions::from_mode(0o555)).unwrap();
            let p = std::sync::Arc::new(Progress::interactive());
            spawn(a.clone(), all(&a), out.clone(), p.clone());
            wait_for(&p, &p.failure);
            if answer == OnFailure::Retry {
                fs::set_permissions(&out, fs::Permissions::from_mode(0o755)).unwrap();
            }
            p.answer_failure(answer);
            finish(&p);
            let ok = answer == OnFailure::Retry;
            assert_eq!(names(&out).len(), if ok { 2 } else { 0 });
            assert_eq!(errors(&p).len(), if ok { 0 } else { 2 }, "{:?}", errors(&p));
            assert_eq!(p.bytes_done.load(Relaxed), 5);
            assert_eq!(p.bytes_written(), if ok { 5 } else { 0 });
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// The disk with the archive fails in the middle of an entry, once.
    #[test]
    fn reading_the_archive_can_be_tried_again() {
        use crate::ops::OnFailure;
        struct Breaks(bool);
        impl Read for Breaks {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                buf[0] = b'a';
                Ok(1)
            }
        }
        let d = tmp("x_reread");
        let t = d.join("a.tar");
        write_tar(&t, Codec::Plain, &[("a", b"aaa")]);
        let a = Archive::open(&t).unwrap();
        for answer in [OnFailure::Retry, OnFailure::Skip] {
            let p = Progress::interactive();
            let mut x = Extractor {
                a: &a,
                p: &p,
                root: d.clone(),
                want: HashMap::from([(0, (all(&a)[0], d.join("a")))]),
                written: HashMap::new(),
                again: false,
                dos: false,
                buf: vec![0; CHUNK],
            };
            let r = std::thread::scope(|s| {
                s.spawn(|| {
                    wait_for(&p, &p.failure);
                    p.answer_failure(answer);
                });
                x.take(0, &mut Breaks(false))
            });
            let again = answer == OnFailure::Retry;
            assert_eq!(
                (r.is_err(), x.again, x.remaining()),
                (again, again, again as usize)
            );
            assert_eq!(errors(&p).len(), !again as usize);
            assert_eq!(p.bytes_written(), 0);
            assert_eq!(names(&d), ["a.tar"], "no part file");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_write_goes_on_where_it_stopped() {
        /// Full after 5 bytes, until there is room again.
        struct Full(io::Cursor<Vec<u8>>, bool);
        impl Write for Full {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                let room = 5usize.saturating_sub(self.0.position() as usize);
                if self.1 && room == 0 {
                    return Err(io::Error::from_raw_os_error(libc::ENOSPC));
                }
                self.0
                    .write(if self.1 { &b[..b.len().min(room)] } else { b })
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Seek for Full {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                self.1 = false;
                self.0.seek(to)
            }
        }
        let mut w = Full(io::Cursor::new(vec![]), true);
        assert!(write_at(&mut w, 0, b"abc", |_| false));
        assert!(!write_at(&mut w, 3, b"defg", |_| false));
        assert!(write_at(&mut w, 3, b"defg", |_| true));
        assert_eq!(w.0.into_inner(), b"abcdefg");
    }

    #[test]
    fn names_fat_cannot_store_are_asked_about_first() {
        let d = tmp("x_dos");
        let t = d.join("a.tar");
        write_tar(
            &t,
            Codec::Plain,
            &[("ok", b"1"), ("a:b", b"2"), ("w?/x", b"3")],
        );
        let a = std::sync::Arc::new(Archive::open(&t).unwrap());
        let out = d.join(crate::fsx::PRETEND_FAT);
        fs::create_dir(&out).unwrap();
        let p = std::sync::Arc::new(Progress::interactive());
        spawn(a.clone(), all(&a), out.clone(), p.clone());
        wait_for(&p, &p.bad_names);
        let bad = p.bad_names.lock().unwrap().clone().unwrap();
        assert_eq!(*bad, [t.join("a:b"), t.join("w?")]);
        assert!(names(&out).is_empty());
        p.continue_anyway();
        finish(&p);
        assert_eq!(names(&out), ["ok"]);
        assert_eq!(errors(&p).len(), 2, "{:?}", errors(&p));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn symlinks_keep_their_time() {
        use crate::archive::pack::{self, PackFormat, PackOptions};
        let d = tmp("x_linktime");
        let link = d.join("link");
        std::os::unix::fs::symlink("target", &link).unwrap();
        let want = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        crate::fsx::set_link_time(&link, want).unwrap();
        for format in PackFormat::ALL {
            let file = d.join(format!("a{}", format.extension()));
            let opts = PackOptions {
                format,
                level: 1,
                password: None,
                encrypt_names: false,
            };
            let p = Progress::new(Policy::Ask);
            pack::run(std::slice::from_ref(&link), &file, &opts, &p);
            let a = Archive::open(&file).unwrap();
            let out = d.join(format!("out{}", format.extension()));
            run(&a, a.index.children(crate::archive::ROOT), &out, &p);
            assert!(errors(&p).is_empty(), "{:?}", errors(&p));
            let md = fs::symlink_metadata(out.join("link")).unwrap();
            assert!(md.is_symlink());
            let got = md.modified().unwrap();
            let diff = got.duration_since(want).unwrap_or_else(|e| e.duration());
            assert!(diff < Duration::from_secs(2), "{format:?} {got:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Too little space is a question, like when copying; "no" leaves nothing behind.
    #[test]
    fn asks_when_space_looks_short() {
        let d = tmp("x_space");
        let (free, _) = crate::entry::disk_space(&d).unwrap();
        let t = d.join("a.tar");
        // sparse: takes no space itself
        let size = 1 << 30;
        let big = TarEntry {
            declared: Some(size),
            ..TarEntry::file("big", b"x")
        };
        write_raw_tar(&t, Codec::Plain, &[big]);
        let f = fs::File::options().write(true).open(&t).unwrap();
        f.set_len(512 + size + 1024).unwrap();
        let a = std::sync::Arc::new(Archive::open(&t).unwrap());
        // the same entry again and again: more than fits, without a file of that size
        let times = free / size + 100;
        let nodes = a
            .index
            .children(crate::archive::ROOT)
            .repeat(times as usize);
        let out = d.join("new/out");
        for go_on in [false, true] {
            let p = std::sync::Arc::new(Progress::new(Policy::Ask));
            spawn(a.clone(), nodes.clone(), out.clone(), p.clone());
            while !p.waiting_for_user() {
                assert!(!p.finished.load(Relaxed), "{:?}", errors(&p));
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!d.join("new").exists());
            if go_on {
                p.continue_anyway();
                while p.bytes_done.load(Relaxed) == 0 {
                    assert!(!p.finished.load(Relaxed), "{:?}", errors(&p));
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            p.cancel.store(true, Relaxed); // long before the disk is full
            while !p.finished.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(out.exists(), go_on);
            assert!(errors(&p).is_empty(), "{:?}", errors(&p));
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn unsafe_paths_and_links_stay_inside() {
        let d = tmp("x_unsafe");
        let t = d.join("evil.tar");
        let link = |name: &'static str, to: &'static str| TarEntry {
            kind: b'2',
            link: to.as_bytes(),
            ..TarEntry::file(name, b"")
        };
        write_raw_tar(
            &t,
            Codec::Plain,
            &[
                TarEntry::file("../escaped.txt", b"x"),
                TarEntry::file("/abs.txt", b"x"),
                TarEntry::file("ok/file.txt", b"fine"),
                link("ok/out", "../../outside"),
                link("ok/abs", "/etc/passwd"),
                link("ok/in", "../ok/file.txt"),
                TarEntry {
                    kind: b'1',
                    link: b"ok/file.txt",
                    ..TarEntry::file("ok/hard", b"")
                },
            ],
        );
        let a = Archive::open(&t).unwrap();
        assert_eq!(a.index.rejected.len(), 1, "{:?}", a.index.rejected);
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &all(&a), &out, &p);
        let errs = errors(&p);
        assert_eq!(
            errs.len(),
            3,
            "an unsafe path, two links that point outside: {errs:?}"
        );
        assert!(!d.join("escaped.txt").exists() && !out.join("../escaped.txt").exists());
        assert_eq!(names(&out.join("ok")), ["file.txt", "hard", "in"]);
        assert!(out.join("abs.txt").is_file(), "an absolute path goes below");
        assert_eq!(fs::read(out.join("ok/in")).unwrap(), b"fine");
        assert_eq!(fs::read(out.join("ok/hard")).unwrap(), b"fine");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn links_cannot_leave_the_target_through_other_links() {
        let root = Path::new("/t");
        let ok = |link: &str, to: &str| link_stays_inside(root, &root.join(link), to.as_bytes());
        assert!(ok("a/b/l", "../../x/y") && ok("l", ".") && ok("a/l", ".."));
        assert!(!ok("a/l", "../..") && !ok("l", "/etc"));
        // with `l1 -> .` this is the folder two levels above the target
        assert!(!ok("l2", "l1/l1/../.."));
    }

    /// Regression: only the first frame was read, and the rest left out without a word.
    #[test]
    fn zstd_in_many_frames() {
        let d = tmp("x_frames");
        let plain = d.join("t.tar");
        write_raw_tar(
            &plain,
            Codec::Plain,
            &[TarEntry::file("a", b"one"), TarEntry::file("b", b"two")],
        );
        let tar = fs::read(&plain).unwrap();
        let frame = |b: &[u8]| {
            let level = ruzstd::encoding::CompressionLevel::Fastest;
            ruzstd::encoding::compress_to_vec(b, level)
        };
        let note = b"\x50\x2a\x4d\x18\x03\0\0\0abc";
        let t = d.join("t.tar.zst");
        for cut in [512, 700, 1024] {
            let (x, y) = tar.split_at(cut);
            let all = [note, &frame(x)[..], note, &frame(b""), &frame(y), note].concat();
            fs::write(&t, &all).unwrap();
            let a = Archive::open(&t).unwrap();
            assert_eq!(a.index.len(), 3, "cut at {cut}");
            let out = d.join(format!("out{cut}"));
            let p = Progress::new(Policy::Ask);
            run(&a, &super::tests::all(&a), &out, &p);
            assert!(errors(&p).is_empty(), "{:?}", errors(&p));
            assert_eq!(fs::read(out.join("b")).unwrap(), b"two");
        }
        // cut off in the middle: an error, not a shorter archive
        let (x, y) = tar.split_at(1024);
        let y = frame(y);
        fs::write(&t, [&frame(x)[..], &y[..y.len() - 5]].concat()).unwrap();
        assert!(Archive::open(&t).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_tar_without_files_opens() {
        let d = tmp("x_empty");
        fs::write(d.join("e.tar"), [0; 10240]).unwrap();
        fs::write(d.join("e.bin"), [0; 10240]).unwrap();
        assert!(Archive::open(&d.join("e.tar")).unwrap().index.is_empty());
        assert!(super::super::detect(&d.join("e.bin")).is_none());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_attribute_with_a_newline_does_not_spoil_the_archive() {
        let d = tmp("x_xattr");
        let t = d.join("t.tar");
        let mut b = ::tar::Builder::new(fs::File::create(&t).unwrap());
        b.append_pax_extensions([("SCHILY.xattr.user.note", &b"one\ntwo"[..])])
            .unwrap();
        let mut h = ::tar::Header::new_ustar();
        h.set_size(2);
        h.set_mode(0o644);
        b.append_data(&mut h, "f", &b"hi"[..]).unwrap();
        b.into_inner().unwrap();
        let a = Archive::open(&t).unwrap();
        assert!(a.index.rejected.is_empty(), "{:?}", a.index.rejected);
        let p = Progress::new(Policy::Ask);
        run(&a, &all(&a), &d.join("out"), &p);
        assert!(errors(&p).is_empty(), "{:?}", errors(&p));
        assert_eq!(fs::read(d.join("out/f")).unwrap(), b"hi");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_time_before_1970_and_an_absurd_one() {
        let d = tmp("x_time");
        let t = d.join("t.tar");
        let mut b = ::tar::Builder::new(fs::File::create(&t).unwrap());
        for (name, secs) in [("old", -86_400i64), ("absurd", i64::MAX)] {
            let mut h = ::tar::Header::new_gnu();
            h.set_size(2);
            h.set_mode(0o644);
            h.set_mtime(secs as u64);
            if secs < 0 {
                h.as_old_mut().mtime[..4].fill(0xff); // GNU tar sign-extends to the whole field
            }
            b.append_data(&mut h, name, &b"hi"[..]).unwrap();
        }
        b.into_inner().unwrap();
        let a = Archive::open(&t).unwrap();
        let time = |n: &str| a.index.node(a.index.lookup(n).unwrap()).mtime;
        let old = std::time::SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(86_400);
        assert_eq!(time("old"), Some(old));
        assert_eq!(time("absurd"), None);
        let p = Progress::new(Policy::Ask);
        run(&a, &all(&a), &d.join("out"), &p);
        assert!(errors(&p).is_empty(), "{:?}", errors(&p));
        assert_eq!(fs::read(d.join("out/old")).unwrap(), b"hi");
        let _ = fs::remove_dir_all(&d);
    }

    /// Made by GNU tar itself (skipped where `tar` is another one).
    #[test]
    fn sparse_files_are_extracted_or_reported() {
        let d = tmp("x_sparse");
        let img = d.join("disk.img");
        let mut data = vec![0u8; 3 << 20];
        data[1 << 20..(1 << 20) + 4].copy_from_slice(b"data");
        {
            use std::os::unix::fs::FileExt;
            let f = fs::File::create(&img).unwrap();
            f.set_len(data.len() as u64).unwrap();
            f.write_all_at(b"data", 1 << 20).unwrap();
        }
        for (format, works) in [("gnu", true), ("posix", false)] {
            let t = d.join(format!("{format}.tar"));
            let made = std::process::Command::new("tar")
                .arg(format!("--format={format}"))
                .arg("-S")
                .arg("-cf")
                .arg(&t)
                .arg("-C")
                .arg(&d)
                .arg("disk.img")
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !made || fs::metadata(&t).unwrap().len() > 1 << 20 {
                continue; // no GNU tar, or a filesystem without holes
            }
            let out = d.join(format);
            let p = std::sync::Arc::new(Progress::new(Policy::Ask));
            spawn_file(t, out.clone(), p.clone());
            while !p.finished.load(Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let errs = errors(&p);
            if works {
                assert!(errs.is_empty(), "{errs:?}");
                assert!(fs::read(out.join("disk.img")).unwrap() == data);
            } else {
                assert!(
                    errs.len() == 1 && errs[0].starts_with("disk.img"),
                    "{errs:?}"
                );
            }
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hard_link_extracted_without_its_file_gets_the_data() {
        let d = tmp("x_hardlink");
        let t = d.join("h.tar");
        let hard = |name: &'static str| TarEntry {
            kind: b'1',
            link: b"data/file.txt",
            ..TarEntry::file(name, b"")
        };
        write_raw_tar(
            &t,
            Codec::Plain,
            &[
                TarEntry::file("data/file.txt", b"payload"),
                hard("links/one"),
                hard("links/two"),
            ],
        );
        let a = Archive::open(&t).unwrap();
        // one link alone
        let one = a.index.lookup("links/one").unwrap();
        let out = d.join("out1");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &[one], &out, &p);
        assert!(errors(&p).is_empty(), "{:?}", errors(&p));
        assert_eq!(fs::read(out.join("one")).unwrap(), b"payload");
        // the folder of links: the first gets the data, the second is a hard link to it
        let links = a.index.lookup("links").unwrap();
        let out = d.join("out2");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &[links], &out, &p);
        assert!(errors(&p).is_empty(), "{:?}", errors(&p));
        assert_eq!(names(&out.join("links")), ["one", "two"]);
        assert_eq!(fs::read(out.join("links/two")).unwrap(), b"payload");
        use std::os::unix::fs::MetadataExt;
        let ino = |p: &str| fs::metadata(out.join(p)).unwrap().ino();
        assert_eq!(ino("links/one"), ino("links/two"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn encrypted_entries_need_the_right_password() {
        use crate::archive::{forget_password, set_password, WRONG_PASSWORD};
        let d = tmp("x_crypt");
        let files: &[(&str, &[u8])] = &[("docs/secret.txt", b"top secret"), ("plain.txt", b"p")];
        let z = d.join("a.zip");
        write_zip_aes(&z, "pw1", files);
        let s = d.join("a.7z");
        write_7z_with(&s, Some("pw2"), false, files);
        let h = d.join("h.7z");
        write_7z_with(&h, Some("pw3"), true, files);
        // an encrypted file list cannot even be listed without the password
        let e = Archive::open(&h).unwrap_err();
        assert_eq!(
            PasswordProblem::of(&e),
            Some(PasswordProblem::Required),
            "{e}"
        );
        set_password(&h, "nope".into());
        let e = Archive::open(&h).unwrap_err();
        assert_eq!(PasswordProblem::of(&e), Some(PasswordProblem::Wrong), "{e}");
        for (k, (path, pw)) in [(&z, "pw1"), (&s, "pw2"), (&h, "pw3")]
            .into_iter()
            .enumerate()
        {
            set_password(path, pw.into());
            let a = Archive::open(path).unwrap();
            let secret = a.index.lookup("docs/secret.txt").unwrap();
            assert!(a.index.node(secret).encrypted, "{}", path.display());
            let run_into = |name: &str| {
                let out = d.join(name);
                fs::create_dir(&out).unwrap();
                let p = Progress::new(Policy::Ask);
                run(&a, &[secret], &out, &p);
                (out.join("secret.txt"), errors(&p))
            };
            // no password: an error, nothing written
            forget_password(path);
            let (f, errs) = run_into(&format!("o{k}none"));
            assert!(!f.exists() && errs.len() == 1, "{errs:?}");
            assert!(
                errs[0].contains(crate::archive::PASSWORD_REQUIRED),
                "{errs:?}"
            );
            // a wrong one: an error, never a garbage file
            set_password(path, "wrong".into());
            let (f, errs) = run_into(&format!("o{k}wrong"));
            assert!(
                !f.exists() && !errs.is_empty(),
                "{}: {errs:?}",
                path.display()
            );
            if path != &h {
                assert!(
                    errs[0].contains(WRONG_PASSWORD)
                        || errs[0].contains("checksum")
                        || errs[0].contains("CRC"),
                    "{errs:?}"
                );
            }
            // the right one
            set_password(path, pw.into());
            let (f, errs) = run_into(&format!("o{k}right"));
            assert!(errs.is_empty(), "{}: {errs:?}", path.display());
            assert_eq!(fs::read(f).unwrap(), b"top secret");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn never_writes_through_a_symlink() {
        let d = tmp("x_through");
        let z = d.join("a.zip");
        write_zip(&z, &[("docs/a.txt", b"new"), ("top.txt", b"t")]);
        let a = Archive::open(&z).unwrap();
        let out = d.join("out");
        let elsewhere = d.join("elsewhere");
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, out.join("docs")).unwrap();
        let p = Progress::new(Policy::Overwrite);
        run(&a, &all(&a), &out, &p);
        assert_eq!(errors(&p).len(), 1, "{:?}", errors(&p));
        assert!(
            names(&elsewhere).is_empty(),
            "nothing written through the link"
        );
        assert_eq!(
            fs::read(out.join("top.txt")).unwrap(),
            b"t",
            "the rest is extracted"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn conflicts_follow_the_policy_and_duplicates_are_not_merged() {
        let d = tmp("x_conflict");
        let t = d.join("dup.tar");
        write_raw_tar(
            &t,
            Codec::Plain,
            &[
                TarEntry::file("a.txt", b"first"),
                TarEntry::file("a.txt", b"second"),
            ],
        );
        let a = Archive::open(&t).unwrap();
        assert_eq!(
            a.index.children(ROOT).len(),
            2,
            "both duplicates are listed"
        );
        for (policy, want) in [
            (Policy::Skip, vec![("a.txt", "old")]),
            (Policy::Overwrite, vec![("a.txt", "second")]),
            (
                Policy::Rename,
                vec![
                    ("a (1).txt", "first"),
                    ("a (2).txt", "second"),
                    ("a.txt", "old"),
                ],
            ),
        ] {
            let out = d.join(format!("out{policy:?}"));
            fs::create_dir_all(&out).unwrap();
            fs::write(out.join("a.txt"), "old").unwrap();
            let p = Progress::new(policy);
            run(&a, &all(&a), &out, &p);
            assert!(errors(&p).is_empty(), "{policy:?}: {:?}", errors(&p));
            let got: Vec<(String, String)> = names(&out)
                .into_iter()
                .map(|n| {
                    let c = fs::read_to_string(out.join(&n)).unwrap();
                    (n, c)
                })
                .collect();
            let want: Vec<(String, String)> = want
                .iter()
                .map(|(n, c)| (n.to_string(), c.to_string()))
                .collect();
            assert_eq!(got, want, "{policy:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_entry_is_an_error_and_leaves_nothing() {
        let d = tmp("x_crc");
        let z = d.join("a.zip");
        {
            use zip::write::SimpleFileOptions;
            let mut w = zip::ZipWriter::new(fs::File::create(&z).unwrap());
            let o = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            w.start_file("bad.txt", o).unwrap();
            w.write_all(b"MARKER-original-data").unwrap();
            w.start_file("good.txt", o).unwrap();
            w.write_all(b"good").unwrap();
            w.finish().unwrap();
        }
        let mut bytes = fs::read(&z).unwrap();
        let at = bytes.windows(6).position(|w| w == b"MARKER").unwrap();
        bytes[at] = b'X';
        fs::write(&z, bytes).unwrap();
        let a = Archive::open(&z).unwrap();
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &all(&a), &out, &p);
        assert_eq!(errors(&p).len(), 1, "{:?}", errors(&p));
        assert_eq!(names(&out), ["good.txt"], "no damaged file, no part file");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn more_data_than_declared_is_refused() {
        let d = tmp("x_bomb");
        let z = d.join("a.zip");
        write_zip(&z, &[("a", b"1")]);
        let a = Archive::open(&z).unwrap();
        let p = Progress::new(Policy::Ask);
        let mut x = Extractor {
            a: &a,
            p: &p,
            root: d.clone(),
            want: HashMap::new(),
            written: HashMap::new(),
            again: false,
            dos: false,
            buf: vec![0; CHUNK],
        };
        let part = d.join("part");
        let big = vec![0u8; 5000];
        let r = x.write_file(&mut big.as_slice(), &part, &part, 100, false);
        assert!(r.unwrap_err().why().contains("more data"));
        let _ = fs::remove_file(&part);
        let r = x.write_file(&mut big.as_slice(), &part, &part, 9000, false);
        assert!(r.unwrap_err().why().contains("ends early"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn cp437_names_and_odd_archives() {
        let d = tmp("x_names");
        // a name without the UTF-8 flag is CP437: 0x82 is "é"
        let z = d.join("cp.zip");
        write_zip(&z, &[("cafX.txt", b"x")]);
        let mut bytes = fs::read(&z).unwrap();
        while let Some(at) = bytes.windows(8).position(|w| w == b"cafX.txt") {
            bytes[at + 3] = 0x82;
        }
        fs::write(&z, bytes).unwrap();
        let a = Archive::open(&z).unwrap();
        assert!(a.index.lookup("caf\u{e9}.txt").is_some());
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &all(&a), &out, &p);
        assert_eq!(names(&out), ["caf\u{e9}.txt"]);
        // empty ZIP: opens, lists nothing
        let e = d.join("empty.zip");
        zip::ZipWriter::new(fs::File::create(&e).unwrap())
            .finish()
            .unwrap();
        assert!(Archive::open(&e).unwrap().index.is_empty());
        // truncated archives fail to open instead of listing half
        write_zip(&z, FILES);
        let full = fs::read(&z).unwrap();
        fs::write(&z, &full[..full.len() / 2]).unwrap();
        assert!(Archive::open(&z).is_err());
        let t = d.join("t.tar.gz");
        write_tar(&t, Codec::Gzip, FILES);
        let full = fs::read(&t).unwrap();
        fs::write(&t, &full[..full.len() / 2]).unwrap();
        assert!(Archive::open(&t).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn cancelled_extraction_writes_nothing() {
        let d = tmp("x_cancel");
        let z = d.join("a.zip");
        write_zip(&z, FILES);
        let a = Archive::open(&z).unwrap();
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        p.cancel.store(true, Relaxed);
        run(&a, &all(&a), &out, &p);
        assert!(names(&out).is_empty());
        let _ = SystemTime::now();
        let _ = fs::remove_dir_all(&d);
    }
}
