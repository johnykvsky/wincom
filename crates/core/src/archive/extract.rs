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
use std::io::{self, Read, Write};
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
    want: HashMap<usize, (usize, PathBuf)>,
    /// node -> where it ended up (tar hard links point at earlier entries)
    written: HashMap<usize, PathBuf>,
    left: usize,
    buf: Vec<u8>,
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
    // a folder that does not exist yet is created ("extract to backup/")
    if !dest.exists() {
        if let Err(e) = fs::create_dir_all(dest) {
            return p.err(format!("{}: {e}", dest.display()));
        }
    }
    if !dest.is_dir() {
        return p.err(format!("{}: not a folder", dest.display()));
    }
    ops::clean_stale_parts(dest);
    let total: u64 = nodes.iter().map(|&n| ix.tree_size(n)).sum();
    p.bytes_total.store(total, Relaxed);
    if let Some((free, _)) = crate::entry::disk_space(dest) {
        if total > free {
            return p.err(format!(
                "Not enough free space on the destination: {} needed, {} free",
                crate::entry::format_size(total),
                crate::entry::format_size(free)
            ));
        }
    }
    let mut x = Extractor {
        a,
        p,
        root: dest.to_path_buf(),
        want: HashMap::new(),
        written: HashMap::new(),
        left: 0,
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
    x.left = x.want.len();
    let mut failed = false;
    if x.left > 0 {
        if let Err(e) = super::stream(a, &mut x) {
            if !p.cancelled() {
                p.err(format!("{}: {e}", a.path.display()));
                failed = true; // that error says it: no "not extracted" line for every entry after it
            }
        }
    }
    if !p.cancelled() && !failed && x.left > 0 {
        for (node, _) in x.want.values() {
            if !x.written.contains_key(node) && !x.p.cancelled() {
                // only reached when the stream ended early (damaged or changed archive)
                p.err(format!(
                    "{}: not extracted",
                    a.display_path(*node).display()
                ));
            }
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
        if !n.is_dir() {
            if let Some(e) = n.entry {
                self.want.insert(e, (node, path));
            }
            return;
        }
        let created = match fs::symlink_metadata(&path) {
            Err(_) => match fs::create_dir(&path) {
                Ok(()) => true,
                Err(e) => return self.fail_tree(node, format!("{}: {e}", path.display())),
            },
            Ok(m) if m.is_dir() => {
                if top {
                    let o = Origin {
                        path: &shown,
                        size: n.size,
                        mtime: n.mtime,
                        on_disk: false,
                    };
                    match self.p.ask_dir(&o, &path) {
                        Resolved::Overwrite => false,
                        Resolved::Skip => {
                            self.p.skipped.fetch_add(1, Relaxed);
                            return self.skip_tree(node);
                        }
                        Resolved::To(t) => {
                            path = t;
                            if let Err(e) = fs::create_dir(&path) {
                                return self.fail_tree(node, format!("{}: {e}", path.display()));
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
        self.p
            .bytes_done
            .fetch_add(self.a.index.tree_size(node), Relaxed);
    }

    fn fail_tree(&self, node: usize, msg: String) {
        self.p.err(msg);
        self.skip_tree(node);
    }

    /// Writes one entry. `Err` only when cancelled.
    fn write(&mut self, node: usize, dst: PathBuf, data: &mut dyn Read) -> io::Result<()> {
        let n = self.a.index.node(node);
        let shown = self.a.display_path(node);
        self.p.set_current(&shown);
        let part = ops::part_path(&dst);
        let staged: Result<(), String> = match &n.kind {
            Kind::File => self
                .write_file(data, &part, n.size, n.encrypted)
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
                    Err(e) => Err(e),
                    Ok(t) if t.is_empty() || t.contains(&0) => Err("invalid link target".into()),
                    Ok(t) if !link_stays_inside(&self.root, &dst, &t) => Err(format!(
                        "symbolic link to \"{}\" could lead outside the target folder - not extracted",
                        String::from_utf8_lossy(&t)
                    )),
                    Ok(t) => std::os::unix::fs::symlink(OsStr::from_bytes(&t), &part)
                        .map_err(|e| e.to_string()),
                }
            }
            Kind::HardLink(target) => match target.and_then(|t| self.written.get(&t)) {
                Some(t) => fs::hard_link(t, &part).map_err(|e| e.to_string()),
                None => Err("hard link to an entry that was not extracted".into()),
            },
            Kind::Dir => return Ok(()), // created by `plan`
        };
        if self.p.cancelled() {
            let _ = fs::remove_file(&part);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if let Err(e) = staged {
            self.p.err(format!("{}: {e}", shown.display()));
            return Ok(());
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
        let o = Origin {
            path: &shown,
            size: n.size,
            mtime: n.mtime,
            on_disk: false,
        };
        let (mut dst, mut replace) = (dst, false);
        match ops::place(&part, &mut dst, &mut replace, &o, self.p) {
            Ok(true) => {
                self.written.insert(node, dst);
            }
            Ok(false) => {
                let _ = fs::remove_file(&part); // skipped (counted by the conflict handling)
            }
            Err(e) => {
                let _ = fs::remove_file(&part);
                self.p.err(format!("{}: {e}", dst.display()));
            }
        }
        Ok(())
    }

    /// Writes the data of a file to `part` (new, private until complete). Never more than `declared` bytes.
    fn write_file(
        &mut self,
        data: &mut dyn Read,
        part: &Path,
        declared: u64,
        encrypted: bool,
    ) -> Result<(), String> {
        let mut w = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(part)
            .map_err(|e| e.to_string())?;
        let mut written = 0u64;
        loop {
            self.p.pause_point();
            if self.p.cancelled() {
                return Err("cancelled".into());
            }
            // read to the end (a reader checks the CRC there), but never keep more than declared
            let k = match data.read(&mut self.buf) {
                Ok(0) => break,
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if super::PasswordProblem::of(&e).is_some() => return Err(e.to_string()),
                // decrypted with a wrong key, the data is garbage to the decompressor
                Err(_) if encrypted => return Err(super::WRONG_PASSWORD.into()),
                Err(e) => return Err(format!("damaged entry: {e}")),
            };
            written += k as u64;
            if written > declared {
                return Err(format!(
                    "more data than the archive declares ({declared} bytes) - not extracted"
                ));
            }
            w.write_all(&self.buf[..k]).map_err(|e| e.to_string())?;
            self.p.bytes_done.fetch_add(k as u64, Relaxed);
        }
        if written < declared {
            return Err(format!(
                "entry ends early ({written} of {declared} bytes) - not extracted"
            ));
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
        let Some((node, dst)) = self.want.get(&entry).cloned() else {
            return Ok(());
        };
        self.left = self.left.saturating_sub(1);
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
        self.left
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
        assert_eq!(a.index.rejected.len(), 2, "{:?}", a.index.rejected);
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        run(&a, &all(&a), &out, &p);
        let errs = errors(&p);
        assert_eq!(
            errs.len(),
            4,
            "two unsafe paths, two links that point outside: {errs:?}"
        );
        assert!(!d.join("escaped.txt").exists() && !out.join("../escaped.txt").exists());
        assert_eq!(names(&out.join("ok")), ["file.txt", "hard", "in"]);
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

    /// Made by GNU tar itself (skipped where `tar` is another one, as on macOS).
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
            left: 0,
            buf: vec![0; CHUNK],
        };
        let part = d.join("part");
        let big = vec![0u8; 5000];
        let r = x.write_file(&mut big.as_slice(), &part, 100, false);
        assert!(r.unwrap_err().contains("more data"));
        let _ = fs::remove_file(&part);
        let r = x.write_file(&mut big.as_slice(), &part, 9000, false);
        assert!(r.unwrap_err().contains("ends early"));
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
