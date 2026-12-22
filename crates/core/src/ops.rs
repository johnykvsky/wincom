//! Background file operations (copy / move / delete) with progress, cancellation and conflict resolution.
//!
//! Safety rules this module keeps:
//! - nothing existing is replaced unless the user said "Overwrite" for it: every final rename is a
//!   no-replace rename, so a file that appears meanwhile (another operation, another program) is asked about;
//! - new data is written under a temporary name and only renamed into place once complete;
//! - before a move deletes a source, or an overwrite drops the old file, the new copy is flushed to disk;
//! - folders are never followed through symlinks, never copied into themselves, never deleted across mounts.
use crate::fsx;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Trash,
    DeletePermanent,
    /// entries of an archive into a folder (see [`crate::archive::extract`])
    Extract,
    /// files and folders into a new archive (see [`crate::archive::pack`])
    Pack,
}

/// What to do when a target file already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Ask,
    Overwrite,
    Skip,
    Newer,
    Rename,
}

/// What to do when a target folder already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirPolicy {
    Ask,
    /// copy into the existing folder (files inside follow [`Policy`])
    Merge,
    Skip,
    Rename,
}

#[derive(Clone, Debug)]
pub enum Decision {
    /// for a folder: merge into it
    Overwrite,
    Skip,
    Newer,
    /// new file name (in the same folder)
    Rename(String),
}

/// A pending question for the user.
#[derive(Clone, Debug)]
pub struct Conflict {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub src_size: u64,
    pub src_mtime: Option<SystemTime>,
    pub dst_size: u64,
    pub dst_mtime: Option<SystemTime>,
    pub suggested: String,
    /// both are folders: the choices are merge / skip / rename
    pub is_dir: bool,
    /// why the previous answer was not accepted (e.g. an invalid new name)
    pub problem: Option<String>,
}

pub(crate) enum Resolved {
    Overwrite,
    Skip,
    To(PathBuf),
}

/// What is about to be written somewhere, as far as conflict questions need to know: a file on disk being
/// copied or moved, or an entry being extracted from an archive.
pub(crate) struct Origin<'a> {
    /// shown to the user
    pub path: &'a Path,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    /// `path` is a real file, so it may be the very file at the destination (hard link, bind mount)
    pub on_disk: bool,
}

impl<'a> Origin<'a> {
    pub fn of(path: &'a Path, md: &fs::Metadata) -> Origin<'a> {
        Origin {
            path,
            size: md.len(),
            mtime: md.modified().ok(),
            on_disk: true,
        }
    }
}

pub struct Progress {
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    pub items_done: AtomicU64,
    pub items_total: AtomicU64,
    pub skipped: AtomicU64,
    pub cancel: AtomicBool,
    /// while set the worker idles at the next opportunity (between files / buffers)
    pub paused: AtomicBool,
    pub finished: AtomicBool,
    pub current: Mutex<String>,
    pub errors: Mutex<Vec<String>>,
    pub policy: Mutex<Policy>,
    pub dir_policy: Mutex<DirPolicy>,
    /// Set by the worker while it waits for the user; the UI answers with [`Progress::resolve`].
    pub conflict: Mutex<Option<Conflict>>,
    decision: Mutex<Option<(Decision, bool)>>,
    cv: Condvar,
}

impl Progress {
    /// `policy` is for existing files. Existing folders are asked about only when `policy` is `Ask`;
    /// otherwise they are merged.
    pub fn new(policy: Policy) -> Progress {
        Progress {
            bytes_done: 0.into(),
            bytes_total: 0.into(),
            items_done: 0.into(),
            items_total: 0.into(),
            skipped: 0.into(),
            cancel: false.into(),
            paused: false.into(),
            finished: false.into(),
            current: Mutex::new(String::new()),
            errors: Mutex::new(vec![]),
            policy: Mutex::new(policy),
            dir_policy: Mutex::new(if policy == Policy::Ask {
                DirPolicy::Ask
            } else {
                DirPolicy::Merge
            }),
            conflict: Mutex::new(None),
            decision: Mutex::new(None),
            cv: Condvar::new(),
        }
    }
    pub(crate) fn err(&self, msg: String) {
        self.errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(msg);
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    /// Blocks while paused (returns early when cancelled).
    pub(crate) fn pause_point(&self) {
        while self.paused.load(Relaxed) && !self.cancelled() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    pub(crate) fn set_current(&self, p: &Path) {
        *self.current.lock().unwrap() = p.display().to_string();
    }
    pub fn fraction(&self) -> f32 {
        let bt = self.bytes_total.load(Relaxed);
        if bt > 0 {
            return (self.bytes_done.load(Relaxed) as f64 / bt as f64).min(1.0) as f32;
        }
        let it = self.items_total.load(Relaxed).max(1);
        (self.items_done.load(Relaxed) as f64 / it as f64).min(1.0) as f32
    }
    /// Answers the pending conflict. `all` applies the choice to every further conflict of the same kind
    /// (files or folders).
    pub fn resolve(&self, d: Decision, all: bool) {
        *self.decision.lock().unwrap() = Some((d, all));
        self.cv.notify_all();
    }

    /// Shows `c` to the user and waits. A "Rename to" with an unusable name is sent back with a problem.
    /// `None` when the operation was cancelled.
    fn question(&self, mut c: Conflict) -> Option<(Decision, bool)> {
        loop {
            *self.decision.lock().unwrap() = None;
            *self.conflict.lock().unwrap() = Some(c.clone());
            let mut g = self.decision.lock().unwrap();
            let answer = loop {
                if let Some(a) = g.take() {
                    break Some(a);
                }
                if self.cancelled() {
                    break None;
                }
                g = self
                    .cv
                    .wait_timeout(g, Duration::from_millis(100))
                    .unwrap()
                    .0;
            };
            drop(g);
            *self.conflict.lock().unwrap() = None;
            if let Some((Decision::Rename(n), _)) = &answer {
                if let Some(p) = fsx::invalid_name(n) {
                    c.problem = Some(format!("\"{n}\": {p}"));
                    continue;
                }
            }
            return answer;
        }
    }

    fn conflict_for(o: &Origin, dst: &Path, is_dir: bool) -> Conflict {
        let dm = fs::symlink_metadata(dst).ok();
        Conflict {
            src: o.path.to_path_buf(),
            dst: dst.to_path_buf(),
            src_size: o.size,
            src_mtime: crate::entry::sane_time(o.mtime),
            dst_size: dm.as_ref().map(|m| m.len()).unwrap_or(0),
            dst_mtime: crate::entry::sane_time(dm.as_ref().and_then(|m| m.modified().ok())),
            suggested: unique_name(dst)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_dir,
            problem: None,
        }
    }

    /// Decides what to do about an existing file `dst` (blocks while waiting for the user when the policy is `Ask`).
    fn ask(&self, o: &Origin, dst: &Path) -> Resolved {
        let newer = || match (
            o.mtime,
            fs::symlink_metadata(dst).and_then(|m| m.modified()).ok(),
        ) {
            (Some(a), Some(b)) => a > b,
            _ => false,
        };
        let policy = *self.policy.lock().unwrap();
        let d = match policy {
            Policy::Overwrite => Decision::Overwrite,
            Policy::Skip => Decision::Skip,
            Policy::Newer => Decision::Newer,
            Policy::Rename => return Resolved::To(unique_name(dst)),
            Policy::Ask => {
                let Some((d, all)) = self.question(Self::conflict_for(o, dst, false)) else {
                    return Resolved::Skip;
                };
                if all {
                    *self.policy.lock().unwrap() = match d {
                        Decision::Overwrite => Policy::Overwrite,
                        Decision::Skip => Policy::Skip,
                        Decision::Newer => Policy::Newer,
                        Decision::Rename(_) => Policy::Rename,
                    };
                }
                d
            }
        };
        match d {
            Decision::Overwrite => Resolved::Overwrite,
            Decision::Skip => Resolved::Skip,
            Decision::Newer if newer() => Resolved::Overwrite,
            Decision::Newer => Resolved::Skip,
            Decision::Rename(n) => Resolved::To(free_name(&dst.with_file_name(n))),
        }
    }

    /// Decides what to do about an existing folder `dst`: `Overwrite` = merge into it.
    pub(crate) fn ask_dir(&self, o: &Origin, dst: &Path) -> Resolved {
        let policy = *self.dir_policy.lock().unwrap(); // not held while asking: "all" sets it
        let d = match policy {
            DirPolicy::Merge => return Resolved::Overwrite,
            DirPolicy::Skip => return Resolved::Skip,
            DirPolicy::Rename => return Resolved::To(unique_name(dst)),
            DirPolicy::Ask => {
                let Some((d, all)) = self.question(Self::conflict_for(o, dst, true)) else {
                    return Resolved::Skip;
                };
                if all {
                    *self.dir_policy.lock().unwrap() = match d {
                        Decision::Overwrite | Decision::Newer => DirPolicy::Merge,
                        Decision::Skip => DirPolicy::Skip,
                        Decision::Rename(_) => DirPolicy::Rename,
                    };
                }
                d
            }
        };
        match d {
            Decision::Overwrite | Decision::Newer => Resolved::Overwrite,
            Decision::Skip => Resolved::Skip,
            Decision::Rename(n) => Resolved::To(free_name(&dst.with_file_name(n))),
        }
    }
}

/// `t`, or a numbered variant of it when `t` is taken.
fn free_name(t: &Path) -> PathBuf {
    if fsx::exists(t) {
        unique_name(t)
    } else {
        t.to_path_buf()
    }
}

/// `name (1).ext`, `name (2).ext`, ... — the first variant that does not exist.
pub fn unique_name(p: &Path) -> PathBuf {
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|i| p.with_file_name(format!("{stem} ({i}){ext}")))
        .find(|c| !fsx::exists(c))
        .unwrap()
}

/// Starts an operation on a background thread.
pub fn spawn(
    kind: OpKind,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
    policy: Policy,
) -> Arc<Progress> {
    spawn_with(Arc::new(Progress::new(policy)), kind, sources, dest)
}

/// Like [`spawn`] with a caller-made `Progress` (e.g. one that starts paused).
pub fn spawn_with(
    p: Arc<Progress>,
    kind: OpKind,
    sources: Vec<PathBuf>,
    dest: Option<PathBuf>,
) -> Arc<Progress> {
    start_worker(p, move |p| run(kind, &sources, dest.as_deref(), p))
}

/// Runs `work` on an operation thread; `p` is marked finished when it returns.
pub(crate) fn start_worker(
    p: Arc<Progress>,
    work: impl FnOnce(&Progress) + Send + 'static,
) -> Arc<Progress> {
    let p2 = p.clone();
    let worker = move || {
        // a bug (or a damaged archive that trips a decoder) must not leave the operation running forever
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&p2)));
        if let Err(e) = r {
            let why = e
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| e.downcast_ref::<&str>().copied())
                .unwrap_or("unknown");
            p2.err(format!("the operation stopped: internal error ({why})"));
        }
        p2.finished.store(true, Relaxed);
    };
    // folder trees are walked recursively: a roomy stack makes even PATH_MAX-deep trees safe
    if let Err(e) = std::thread::Builder::new()
        .name("wincom-op".into())
        .stack_size(64 << 20)
        .spawn(worker)
    {
        p.err(format!("cannot start the operation: {e}"));
        p.finished.store(true, Relaxed);
    }
    p
}

/// Size of everything in `path`; stops early (with a partial sum) when the operation is cancelled.
fn tree_size(path: &Path, p: &Progress) -> u64 {
    p.pause_point();
    if p.cancelled() {
        return 0;
    }
    let Ok(md) = fs::symlink_metadata(path) else {
        return 0;
    };
    if md.is_dir() {
        fs::read_dir(path)
            .map(|rd| rd.flatten().map(|e| tree_size(&e.path(), p)).sum())
            .unwrap_or(0)
    } else {
        md.len()
    }
}

/// True when `dst` is the very file that `src` is (or points to): a hard link, or the same folder reached
/// through another path such as a bind mount. Copying over it, or "moving" onto it, would destroy the data.
fn same_file(src: &Path, dst: &Path) -> bool {
    match (fs::metadata(src), fs::symlink_metadata(dst)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

const PART_PREFIX: &str = ".wincom_part_";

/// What identifies this computer: its machine id, or its name where there is none (macOS). Not both: the name
/// may change with the network, and leftovers written under the old one would never be cleaned up.
fn host_key(machine: Vec<u8>, name: Vec<u8>) -> Vec<u8> {
    if machine.trim_ascii().is_empty() {
        name
    } else {
        machine
    }
}

/// Tells this computer from others that share a network folder (a hash of [`host_key`]).
fn host_id() -> u64 {
    static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        let mut name = [0u8; 256];
        unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) };
        let machine = fs::read("/etc/machine-id").unwrap_or_default();
        // FNV-1a
        host_key(machine, name.to_vec())
            .iter()
            .fold(0xcbf2_9ce4_8422_2325, |h, &b| {
                (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
            })
    })
}

/// A new name next to `dst` for data that is still being written.
pub(crate) fn part_path(dst: &Path) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    dst.with_file_name(format!(
        "{PART_PREFIX}{:016x}-{}_{}",
        host_id(),
        std::process::id(),
        N.fetch_add(1, Relaxed)
    ))
}

/// Removes half-written files left in `dir` by a wincom that crashed or was killed
/// (`.wincom_part_<host>-<pid>_<n>` of a process that no longer runs). Returns how many were removed.
///
/// Another computer's parts in a shared folder are left alone: whether its processes run cannot be seen from
/// here. Parts of older versions do not say whose they are, so they go only after a day without a write.
pub fn clean_stale_parts(dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    let me = std::process::id();
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(rest) = name.to_str().and_then(|s| s.strip_prefix(PART_PREFIX)) else {
            continue;
        };
        let owner = rest.split('_').next().unwrap_or("");
        let (host, pid) = match owner.split_once('-') {
            Some((h, pid)) => (Some(h), pid),
            None => (None, owner),
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        let ours = match host {
            Some(h) => u64::from_str_radix(h, 16) == Ok(host_id()),
            None => e
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 24 * 3600)),
        };
        if !ours {
            continue;
        }
        let is_file = e
            .file_type()
            .map(|t| t.is_file() || t.is_symlink())
            .unwrap_or(false);
        if pid != me && is_file && !fsx::pid_alive(pid) && fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// Target path of `src` for a copy/move into `dest`.
fn target_for(src: &Path, dest: &Path, multiple: bool) -> Result<PathBuf, String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("{}: invalid name", src.display()))?;
    if dest.is_dir() {
        Ok(dest.join(name))
    } else if !multiple {
        Ok(dest.to_path_buf())
    } else {
        Err(format!(
            "{}: destination is not a directory",
            dest.display()
        ))
    }
}

/// Where `target` would really be: its nearest existing folder resolved through symlinks / `..`,
/// plus the components that do not exist yet.
fn resolved_target(target: &Path) -> Option<PathBuf> {
    let anchor = existing_anchor(target.parent()?)?;
    let rest = target.strip_prefix(&anchor).ok()?;
    Some(fs::canonicalize(&anchor).ok()?.join(rest))
}

/// Per top-level item: folders on the current path (to stop loops through bind mounts) and the folder
/// being written (so it is never read back as part of the source).
#[derive(Default)]
struct Walk {
    ancestors: Vec<(u64, u64)>,
    skip: HashSet<(u64, u64)>,
}

fn run(kind: OpKind, sources: &[PathBuf], dest: Option<&Path>, p: &Progress) {
    p.items_total.store(sources.len() as u64, Relaxed);
    match kind {
        OpKind::Copy | OpKind::Move => {
            let Some(dest) = dest else {
                p.err("no destination".into());
                return;
            };
            if dest.is_dir() {
                clean_stale_parts(dest);
            }
            let mut sizes = Vec::with_capacity(sources.len());
            for s in sources {
                p.set_current(s);
                sizes.push(tree_size(s, p));
                if p.cancelled() {
                    return;
                }
            }
            p.bytes_total.store(sizes.iter().sum(), Relaxed);
            if let Err(e) = check_space(kind, sources, &sizes, dest) {
                p.err(e);
                return;
            }
            for (src, size) in sources.iter().zip(sizes) {
                p.pause_point();
                if p.cancelled() {
                    break;
                }
                p.set_current(src);
                let target = match target_for(src, dest, sources.len() > 1) {
                    Ok(t) => t,
                    Err(e) => {
                        p.err(e);
                        continue;
                    }
                };
                let src_canon = fs::canonicalize(src).ok();
                let is_dir = fs::symlink_metadata(src)
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
                if let (true, Some(a), Some(b)) = (is_dir, &src_canon, resolved_target(&target)) {
                    // also when the target folder (or some of its parents) does not exist yet
                    if b != *a && b.starts_with(a) {
                        p.err(format!(
                            "{}: cannot copy/move a directory into itself",
                            src.display()
                        ));
                        continue;
                    }
                }
                if src_canon.is_some() && fs::canonicalize(&target).ok() == src_canon {
                    p.err(format!(
                        "{}: source and destination are the same",
                        src.display()
                    ));
                    continue;
                }
                let mut walk = Walk::default();
                if kind == OpKind::Move {
                    move_one(src, &target, Some(size), p, &mut walk)
                } else {
                    copy_tree(src, &target, false, p, &mut walk)
                }
                p.items_done.fetch_add(1, Relaxed);
            }
        }
        OpKind::Extract | OpKind::Pack => {
            p.err("this operation needs its archive settings (internal error)".into())
        }
        OpKind::Trash | OpKind::DeletePermanent => {
            let mounts = if kind == OpKind::DeletePermanent {
                // a permanent delete never empties a mounted drive
                crate::drives::mount_points()
            } else {
                HashSet::new()
            };
            for src in sources {
                p.pause_point();
                if p.cancelled() {
                    break;
                }
                p.set_current(src);
                if kind == OpKind::Trash {
                    if let Err(e) = trash_one(src) {
                        p.err(format!("{}: {}", src.display(), e));
                    }
                } else {
                    delete_tree(src, &mounts, p);
                }
                p.items_done.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Moves one file or folder to the desktop's trash.
#[cfg(not(target_os = "macos"))]
fn trash_one(p: &Path) -> Result<(), trash::Error> {
    trash::delete(p)
}

/// macOS: through `NSFileManager`, not the crate's default of scripting Finder - that asks the user to let
/// wincom control Finder (and Trash fails if they say no) and plays Finder's sound. The cost: Finder offers
/// no "Put Back" for these items (they are in the Trash as usual and can be dragged out).
#[cfg(target_os = "macos")]
fn trash_one(p: &Path) -> Result<(), trash::Error> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    let mut ctx = trash::TrashContext::default();
    ctx.set_delete_method(DeleteMethod::NsFileManager);
    ctx.delete(p)
}

/// Deletes `top` permanently. Keeps going after errors (reporting each), never follows symlinks and never
/// descends into another filesystem or a mount point: those are reported and left alone.
fn delete_tree(top: &Path, mounts: &HashSet<PathBuf>, p: &Progress) {
    let md = match fs::symlink_metadata(top) {
        Ok(m) => m,
        Err(e) => return p.err(format!("{}: {e}", top.display())),
    };
    if !md.is_dir() {
        if let Err(e) = fs::remove_file(top) {
            p.err(format!("{}: {e}", top.display()));
        }
        return;
    }
    // walk the real path so it can be compared with the mount table
    let real = fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf());
    delete_dir(&real, md.dev(), mounts, p);
}

/// Returns true when `dir` is gone.
fn delete_dir(dir: &Path, dev: u64, mounts: &HashSet<PathBuf>, p: &Progress) -> bool {
    if mounts.contains(dir) {
        p.err(format!(
            "{}: is a mount point - not deleted (unmount it first)",
            dir.display()
        ));
        return false;
    }
    match fs::symlink_metadata(dir) {
        Ok(m) if m.dev() != dev => {
            p.err(format!(
                "{}: is on another filesystem - not deleted",
                dir.display()
            ));
            return false;
        }
        Ok(_) => {}
        Err(e) => {
            p.err(format!("{}: {e}", dir.display()));
            return false;
        }
    }
    let mut all_gone = true;
    match fs::read_dir(dir) {
        Ok(rd) => {
            for e in rd {
                if p.cancelled() {
                    return false;
                }
                p.pause_point();
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        p.err(format!("{}: {err}", dir.display()));
                        all_gone = false;
                        continue;
                    }
                };
                let path = e.path();
                let gone = match e.file_type() {
                    Ok(t) if t.is_dir() => delete_dir(&path, dev, mounts, p),
                    _ => match fs::remove_file(&path) {
                        Ok(()) => true,
                        Err(err) => {
                            p.err(format!("{}: {err}", path.display()));
                            false
                        }
                    },
                };
                all_gone &= gone;
            }
        }
        Err(e) => {
            p.err(format!("{}: {e}", dir.display()));
            return false;
        }
    }
    if !all_gone {
        return false; // the reason was reported already; the folder is not empty
    }
    match fs::remove_dir(dir) {
        Ok(()) => true,
        Err(e) => {
            p.err(format!("{}: {e}", dir.display()));
            false
        }
    }
}

/// Nearest existing folder at or above `p`.
fn existing_anchor(p: &Path) -> Option<PathBuf> {
    let mut cur = p.to_path_buf();
    loop {
        if cur.is_dir() {
            return Some(cur);
        }
        if !cur.pop() || cur.as_os_str().is_empty() {
            return None;
        }
    }
}

/// Fails early when the destination does not have room for the data that will actually be written
/// (a move within one filesystem only renames, so it needs no space).
fn check_space(
    kind: OpKind,
    sources: &[PathBuf],
    sizes: &[u64],
    dest: &Path,
) -> Result<(), String> {
    let Some(anchor) = existing_anchor(dest) else {
        return Ok(());
    };
    let dev = fs::metadata(&anchor).map(|m| m.dev()).ok();
    let max_file = fsx::max_file_size(&anchor);
    let needed: u64 = sources
        .iter()
        .zip(sizes)
        .filter(|(s, _)| {
            kind == OpKind::Copy
                || fs::symlink_metadata(s)
                    .map(|m| Some(m.dev()) != dev)
                    .unwrap_or(true)
        })
        // a file the destination cannot hold at all (FAT: over 4 GiB) is refused on its own with a clearer
        // message, and is never written, so it needs no space
        .filter(|(s, z)| {
            !(max_file.is_some_and(|max| **z > max)
                && fs::symlink_metadata(s).is_ok_and(|m| m.is_file()))
        })
        .map(|(_, z)| *z)
        .sum();
    if needed == 0 {
        return Ok(());
    }
    match crate::entry::disk_space(&anchor) {
        Some((free, _)) if needed > free => Err(format!(
            "Not enough free space on the destination: {} needed, {} free",
            crate::entry::format_size(needed),
            crate::entry::format_size(free)
        )),
        _ => Ok(()),
    }
}

/// Moves `src` to `target`: a rename when possible (same filesystem, target free), otherwise copy + delete,
/// which also asks about / merges an existing target. `size` is known for top-level items.
fn move_one(src: &Path, target: &Path, size: Option<u64>, p: &Progress, walk: &mut Walk) {
    if p.cancelled() {
        return;
    }
    match fsx::rename_noreplace(src, target) {
        Ok(()) => {
            // measured only now: a nested item that ends up copied (another filesystem) is counted while
            // copying, and walking it up front at every level would stat each file once per parent folder
            let size = size.unwrap_or_else(|| tree_size(target, p));
            p.bytes_done.fetch_add(size, Relaxed);
        }
        // the target exists (merge folders / resolve file conflicts) or is on another filesystem
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::CrossesDevices
            ) || e.raw_os_error() == Some(libc::ENOTEMPTY) =>
        {
            copy_tree(src, target, true, p, walk)
        }
        Err(e) => p.err(format!("{}: {}", src.display(), e)),
    }
}

/// Copies `src` to `dst`; with `remove_src` every successfully copied item is deleted from the source (move).
fn copy_tree(src: &Path, dst: &Path, remove_src: bool, p: &Progress, walk: &mut Walk) {
    if p.cancelled() {
        return;
    }
    let md = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) => {
            p.err(format!("{}: {}", src.display(), e));
            return;
        }
    };
    if md.is_dir() {
        copy_dir(src, dst, &md, remove_src, p, walk)
    } else {
        copy_entry(src, dst, &md, remove_src, p)
    }
}

fn copy_dir(
    src: &Path,
    dst: &Path,
    md: &fs::Metadata,
    remove_src: bool,
    p: &Progress,
    walk: &mut Walk,
) {
    let id = (md.dev(), md.ino());
    if walk.ancestors.contains(&id) {
        p.err(format!(
            "{}: folder loop (a mount of one of its own parents) - not copied",
            src.display()
        ));
        return;
    }
    // create the target folder, or decide what to do about an existing one
    let mut dst = dst.to_path_buf();
    let created = loop {
        if walk.ancestors.is_empty() {
            if let Some(parent) = dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
        }
        match fs::create_dir(&dst) {
            Ok(()) => break true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                match fs::symlink_metadata(&dst) {
                    Ok(m) if m.is_dir() => {}
                    _ => {
                        p.err(format!("{}: exists and is not a directory", dst.display()));
                        return;
                    }
                }
                if same_file(src, &dst) {
                    p.err(format!(
                        "{}: source and destination are the same folder",
                        src.display()
                    ));
                    return;
                }
                match p.ask_dir(&Origin::of(src, md), &dst) {
                    Resolved::Overwrite => break false,
                    Resolved::Skip => {
                        p.skipped.fetch_add(1, Relaxed);
                        p.bytes_done.fetch_add(tree_size(src, p), Relaxed);
                        return;
                    }
                    Resolved::To(t) => dst = t,
                }
            }
            Err(e) => {
                p.err(format!("{}: {}", dst.display(), e));
                return;
            }
        }
    };
    if let Ok(m) = fs::symlink_metadata(&dst) {
        // never read the folder we are writing (copy into a subfolder of itself)
        walk.skip.insert((m.dev(), m.ino()));
    }
    walk.ancestors.push(id);
    match fs::read_dir(src) {
        Ok(rd) => {
            for e in rd {
                if p.cancelled() {
                    break;
                }
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        // an entry that cannot be read must not vanish silently from the copy
                        p.err(format!("{}: {err} (some items not copied)", src.display()));
                        continue;
                    }
                };
                let child = e.path();
                if let Ok(cm) = fs::symlink_metadata(&child) {
                    if walk.skip.contains(&(cm.dev(), cm.ino())) {
                        continue;
                    }
                }
                let to = dst.join(e.file_name());
                if remove_src {
                    move_one(&child, &to, None, p, walk);
                } else {
                    copy_tree(&child, &to, false, p, walk);
                }
            }
        }
        Err(e) => p.err(format!("{}: {}", src.display(), e)),
    }
    walk.ancestors.pop();
    if created {
        // a merged (existing) folder keeps its own owner, permissions and time
        if remove_src {
            let _ = std::os::unix::fs::lchown(&dst, Some(md.uid()), Some(md.gid()))
                .or_else(|_| std::os::unix::fs::lchown(&dst, None, Some(md.gid())));
        }
        copy_xattrs(src, &dst);
        let _ = fs::set_permissions(&dst, md.permissions());
        if let Ok(t) = md.modified() {
            let _ = fs::File::open(&dst).and_then(|f| f.set_modified(t));
        }
    }
    if remove_src && !p.cancelled() {
        // fails if something was skipped or failed: that is reported already, and the source stays
        let _ = fs::remove_dir(src);
    }
}

/// Copies (or moves) a file or symlink.
fn copy_entry(src: &Path, dst: &Path, md: &fs::Metadata, remove_src: bool, p: &Progress) {
    // opening a pipe blocks until somebody writes to it, and a device may never end
    if !md.is_file() && !md.file_type().is_symlink() {
        p.err(format!(
            "{}: not copied (pipe, socket or device)",
            src.display()
        ));
        return;
    }
    let mut dst = dst.to_path_buf();
    if md.is_file() {
        if let Some(max) = dst.parent().and_then(fsx::max_file_size) {
            if md.len() > max {
                p.err(format!(
                    "{}: too big for the destination filesystem (FAT: 4 GiB per file at most)",
                    src.display()
                ));
                return;
            }
        }
    }
    let mut replace = false;
    let origin = Origin::of(src, md);
    if fsx::exists(&dst) && !resolve_existing(&origin, &mut dst, &mut replace, p) {
        return;
    }
    p.set_current(src);
    // a move within one filesystem renames the file itself (after a conflict was resolved)
    if remove_src {
        match place(src, &mut dst, &mut replace, &origin, p) {
            Ok(true) => {
                p.bytes_done.fetch_add(md.len(), Relaxed);
                return;
            }
            Ok(false) => return, // skipped (counted by `resolve_existing`)
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {} // copy + delete below
            Err(e) => return p.err(format!("{}: {}", src.display(), e)),
        }
    }
    // the data goes to a temporary name first, so a cancelled or failed copy leaves an existing `dst` intact
    let part = part_path(&dst);
    let r = if md.file_type().is_symlink() {
        fs::read_link(src).and_then(|t| std::os::unix::fs::symlink(t, &part))
    } else {
        // durable before a source is deleted or an old file is dropped
        copy_file(src, &part, md, p, remove_src || replace, remove_src)
    };
    let placed = r.and_then(|()| place(&part, &mut dst, &mut replace, &origin, p));
    match placed {
        Ok(true) => {}
        Ok(false) => {
            let _ = fs::remove_file(&part); // skipped after all
            return;
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            if !p.cancelled() {
                p.err(format!("{}: {}", src.display(), e));
            }
            return;
        }
    }
    if remove_src || replace {
        if let Some(d) = dst.parent() {
            fsx::sync_dir(d);
        }
    }
    if remove_src {
        if let Err(e) = fs::remove_file(src) {
            p.err(format!("{}: {}", src.display(), e));
        }
    }
}

/// Renames `staged` to `dst`: replacing only when `replace`, otherwise asking again when something appeared
/// at `dst` meanwhile. `Ok(false)` = the user chose to skip.
pub(crate) fn place(
    staged: &Path,
    dst: &mut PathBuf,
    replace: &mut bool,
    o: &Origin,
    p: &Progress,
) -> io::Result<bool> {
    loop {
        let r = if *replace {
            fs::rename(staged, &*dst)
        } else {
            fsx::rename_noreplace(staged, dst)
        };
        match r {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !resolve_existing(o, dst, replace, p) {
                    return Ok(false);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// `dst` exists: asks / applies the policy. Updates `dst` (rename) and `replace`. False = do not write.
pub(crate) fn resolve_existing(
    o: &Origin,
    dst: &mut PathBuf,
    replace: &mut bool,
    p: &Progress,
) -> bool {
    loop {
        if !fsx::exists(dst) {
            return true;
        }
        if fs::symlink_metadata(&*dst)
            .map(|m| m.is_dir())
            .unwrap_or(false)
        {
            p.err(format!(
                "{}: a directory with this name exists",
                dst.display()
            ));
            return false;
        }
        if o.on_disk && same_file(o.path, dst) {
            p.err(format!(
                "{}: source and destination are the same file",
                o.path.display()
            ));
            return false;
        }
        match p.ask(o, dst) {
            Resolved::Skip => {
                p.skipped.fetch_add(1, Relaxed);
                p.bytes_done.fetch_add(o.size, Relaxed);
                return false;
            }
            Resolved::Overwrite => {
                *replace = true;
                return true;
            }
            Resolved::To(t) => {
                *dst = t;
                *replace = false;
            }
        }
    }
}

/// Extended attributes (incl. ACLs and file capabilities), best effort: filesystems without them just skip.
#[cfg(target_os = "linux")]
fn copy_xattrs(src: &Path, dst: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(s), Ok(d)) = (
        std::ffi::CString::new(src.as_os_str().as_bytes()),
        std::ffi::CString::new(dst.as_os_str().as_bytes()),
    ) else {
        return;
    };
    let len = unsafe { libc::llistxattr(s.as_ptr(), std::ptr::null_mut(), 0) };
    if len <= 0 {
        return;
    }
    let mut names = vec![0u8; len as usize];
    let len = unsafe { libc::llistxattr(s.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if len <= 0 {
        return;
    }
    for name in names[..len as usize]
        .split(|&b| b == 0)
        .filter(|n| !n.is_empty())
    {
        let Ok(n) = std::ffi::CString::new(name) else {
            continue;
        };
        let vlen = unsafe { libc::lgetxattr(s.as_ptr(), n.as_ptr(), std::ptr::null_mut(), 0) };
        if vlen < 0 {
            continue;
        }
        let mut v = vec![0u8; vlen as usize];
        let vlen =
            unsafe { libc::lgetxattr(s.as_ptr(), n.as_ptr(), v.as_mut_ptr().cast(), v.len()) };
        if vlen < 0 {
            continue;
        }
        unsafe {
            libc::lsetxattr(d.as_ptr(), n.as_ptr(), v.as_ptr().cast(), vlen as usize, 0);
        }
    }
}

/// macOS has no `l*xattr` calls: the `*xattr` ones follow symlinks unless `XATTR_NOFOLLOW` is passed.
#[cfg(target_os = "macos")]
fn copy_xattrs(src: &Path, dst: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(s), Ok(d)) = (
        std::ffi::CString::new(src.as_os_str().as_bytes()),
        std::ffi::CString::new(dst.as_os_str().as_bytes()),
    ) else {
        return;
    };
    let len = unsafe { libc::listxattr(s.as_ptr(), std::ptr::null_mut(), 0, libc::XATTR_NOFOLLOW) };
    if len <= 0 {
        return;
    }
    let mut names = vec![0u8; len as usize];
    let len = unsafe {
        libc::listxattr(
            s.as_ptr(),
            names.as_mut_ptr().cast(),
            names.len(),
            libc::XATTR_NOFOLLOW,
        )
    };
    if len <= 0 {
        return;
    }
    for name in names[..len as usize]
        .split(|&b| b == 0)
        .filter(|n| !n.is_empty())
    {
        let Ok(n) = std::ffi::CString::new(name) else {
            continue;
        };
        let vlen = unsafe {
            libc::getxattr(
                s.as_ptr(),
                n.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        if vlen < 0 {
            continue;
        }
        let mut v = vec![0u8; vlen as usize];
        let vlen = unsafe {
            libc::getxattr(
                s.as_ptr(),
                n.as_ptr(),
                v.as_mut_ptr().cast(),
                v.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        if vlen < 0 {
            continue;
        }
        unsafe {
            libc::setxattr(
                d.as_ptr(),
                n.as_ptr(),
                v.as_ptr().cast(),
                vlen as usize,
                0,
                libc::XATTR_NOFOLLOW,
            );
        }
    }
}

fn copy_file(
    src: &Path,
    dst: &Path,
    md: &fs::Metadata,
    p: &Progress,
    sync: bool,
    keep_owner: bool,
) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let r = fs::File::open(src)?;
    // private until complete: half-written data of a private file is never readable by others
    let mut w = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)?;
    // between two files `io::copy` lets the kernel move the data (copy_file_range), which can share blocks
    // instead of copying them on btrfs and XFS. Going in chunks keeps progress, pause and cancel working.
    const CHUNK: u64 = 4 << 20;
    let mut copied = 0u64;
    loop {
        p.pause_point();
        if p.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = io::copy(&mut (&r).take(CHUNK), &mut w)?;
        if n == 0 {
            break;
        }
        copied += n;
        p.bytes_done.fetch_add(n, Relaxed);
    }
    if copied < md.len() {
        return Err(io::Error::other(format!(
            "the file got shorter while it was copied ({copied} of {} bytes) - not copied",
            md.len()
        )));
    }
    if keep_owner {
        // a move keeps the owner where allowed (as a normal user: at least the group, if we are in it)
        let _ = std::os::unix::fs::fchown(&w, Some(md.uid()), Some(md.gid()))
            .or_else(|_| std::os::unix::fs::fchown(&w, None, Some(md.gid())));
    }
    copy_xattrs(src, dst);
    // setuid / setgid mean "run as the owner": they stay only while the owner does (a move that could keep it),
    // or a copy of somebody else's program would run as whoever copied it
    let mut mode = md.mode() & 0o7777;
    let now = w.metadata()?;
    if !keep_owner || now.uid() != md.uid() {
        mode &= !0o4000;
    }
    if !keep_owner || now.gid() != md.gid() {
        mode &= !0o2000;
    }
    let _ = w.set_permissions(fs::Permissions::from_mode(mode)); // after chown, which may clear those bits
    if let Ok(t) = md.modified() {
        let _ = w.set_modified(t);
    }
    if sync {
        w.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wait(p: &Progress) {
        while !p.finished.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn tmp(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wincom_t_{}_{}", n, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn setup(d: &Path) {
        fs::create_dir_all(d.join("src/sub")).unwrap();
        fs::write(d.join("src/a.txt"), "hello").unwrap();
        fs::write(d.join("src/sub/b.txt"), "world").unwrap();
        fs::create_dir_all(d.join("dst")).unwrap();
    }

    #[test]
    fn copy_skip_overwrite_rename_and_guards() {
        let d = tmp("ops");
        setup(&d);
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(d.join("dst/src/sub/b.txt")).unwrap(),
            "world"
        );
        fs::write(d.join("src/a.txt"), "CHANGED").unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert_eq!(p.skipped.load(Relaxed), 2);
        assert_eq!(
            fs::read_to_string(d.join("dst/src/a.txt")).unwrap(),
            "hello"
        );
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Overwrite,
        );
        wait(&p);
        assert_eq!(
            fs::read_to_string(d.join("dst/src/a.txt")).unwrap(),
            "CHANGED"
        );
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Rename,
        );
        wait(&p);
        assert_eq!(
            fs::read_to_string(d.join("dst/src/a (1).txt")).unwrap(),
            "CHANGED"
        );
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("src/sub")),
            Policy::Skip,
        );
        wait(&p);
        assert_eq!(p.errors.lock().unwrap().len(), 1);
        let p = spawn(
            OpKind::DeletePermanent,
            vec![d.join("dst")],
            None,
            Policy::Ask,
        );
        wait(&p);
        assert!(!d.join("dst").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn ask_waits_for_user_and_applies_to_all() {
        let d = tmp("ask");
        setup(&d);
        fs::create_dir_all(d.join("dst/src/sub")).unwrap();
        fs::write(d.join("dst/src/a.txt"), "old").unwrap();
        fs::write(d.join("dst/src/sub/b.txt"), "old").unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        let mut asked = 0;
        while !p.finished.load(Relaxed) {
            let c = p.conflict.lock().unwrap().clone();
            if let Some(c) = c {
                asked += 1;
                assert!(c.dst.starts_with(d.join("dst")));
                assert_eq!(c.is_dir, asked == 1, "the folder is asked about first");
                p.resolve(Decision::Overwrite, true);
                while p
                    .conflict
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|x| x.dst == c.dst)
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            asked, 2,
            "one question for the existing folder, one for the files: apply-to-all stops the rest"
        );
        assert_eq!(
            fs::read_to_string(d.join("dst/src/a.txt")).unwrap(),
            "hello"
        );
        assert_eq!(
            fs::read_to_string(d.join("dst/src/sub/b.txt")).unwrap(),
            "world"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn pause_blocks_until_resumed_and_dirs_keep_mtime() {
        let d = tmp("pause");
        setup(&d);
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::open(d.join("src/sub"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let prog = Arc::new(Progress::new(Policy::Skip));
        prog.paused.store(true, Relaxed);
        let p = spawn_with(prog, OpKind::Copy, vec![d.join("src")], Some(d.join("dst")));
        std::thread::sleep(Duration::from_millis(250));
        assert!(!p.finished.load(Relaxed), "must wait while paused");
        p.paused.store(false, Relaxed);
        wait(&p);
        assert_eq!(
            fs::metadata(d.join("dst/src/sub"))
                .unwrap()
                .modified()
                .unwrap(),
            old
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn refuses_when_no_space() {
        let d = tmp("space");
        assert!(check_space(OpKind::Copy, std::slice::from_ref(&d), &[u64::MAX / 2], &d).is_err());
        assert!(check_space(OpKind::Copy, std::slice::from_ref(&d), &[10], &d).is_ok());
        // same-filesystem move needs no space
        assert!(check_space(OpKind::Move, std::slice::from_ref(&d), &[u64::MAX / 2], &d).is_ok());
        assert_eq!(existing_anchor(&d.join("a/b/c")).unwrap(), d);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn copies_large_files_exactly() {
        let d = tmp("large");
        setup(&d);
        let data: Vec<u8> = (0..(9 << 20) + 123).map(|i: u32| (i % 251) as u8).collect();
        fs::write(d.join("big"), &data).unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("big")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        assert_eq!(p.bytes_done.load(Relaxed), data.len() as u64);
        assert!(fs::read(d.join("dst/big")).unwrap() == data);
        let _ = fs::remove_dir_all(&d);
    }

    fn names(d: &Path) -> Vec<String> {
        fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn cancelled_overwrite_keeps_the_old_file() {
        let d = tmp("cancel");
        setup(&d);
        fs::write(d.join("dst/a.txt"), "old").unwrap();
        fs::File::create(d.join("src/a.txt"))
            .unwrap()
            .set_len(256 << 20)
            .unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Overwrite,
        );
        while p.bytes_done.load(Relaxed) == 0 && !p.finished.load(Relaxed) {
            std::hint::spin_loop();
        }
        p.cancel.store(true, Relaxed);
        wait(&p);
        assert_eq!(fs::read_to_string(d.join("dst/a.txt")).unwrap(), "old");
        assert_eq!(
            names(&d.join("dst")),
            ["a.txt"],
            "no partial file is left behind"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn refuses_to_overwrite_the_same_file() {
        let d = tmp("same");
        setup(&d);
        fs::hard_link(d.join("src/a.txt"), d.join("dst/a.txt")).unwrap();
        for kind in [OpKind::Copy, OpKind::Move] {
            let p = spawn(
                kind,
                vec![d.join("src/a.txt")],
                Some(d.join("dst")),
                Policy::Overwrite,
            );
            wait(&p);
            assert_eq!(p.errors.lock().unwrap().len(), 1);
            assert_eq!(fs::read_to_string(d.join("src/a.txt")).unwrap(), "hello");
            assert_eq!(fs::read_to_string(d.join("dst/a.txt")).unwrap(), "hello");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn overwrite_replaces_a_symlink_not_its_target() {
        let d = tmp("link");
        setup(&d);
        fs::write(d.join("target"), "keep").unwrap();
        std::os::unix::fs::symlink(d.join("target"), d.join("dst/a.txt")).unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Overwrite,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        assert!(!fs::symlink_metadata(d.join("dst/a.txt"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(d.join("dst/a.txt")).unwrap(), "hello");
        assert_eq!(fs::read_to_string(d.join("target")).unwrap(), "keep");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn skips_named_pipes() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp("fifo");
        setup(&d);
        let c = std::ffi::CString::new(d.join("src/pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        for _ in 0..1000 {
            if p.finished.load(Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(p.finished.load(Relaxed), "must not block on the pipe");
        assert_eq!(p.errors.lock().unwrap().len(), 1);
        assert!(!d.join("dst/src/pipe").exists());
        assert_eq!(
            fs::read_to_string(d.join("dst/src/a.txt")).unwrap(),
            "hello",
            "other files are still copied"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn move_merges_and_removes_sources() {
        let d = tmp("mv");
        setup(&d);
        fs::create_dir_all(d.join("dst/src")).unwrap();
        fs::write(d.join("dst/src/a.txt"), "old").unwrap();
        let p = spawn(
            OpKind::Move,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert_eq!(p.skipped.load(Relaxed), 1);
        assert_eq!(fs::read_to_string(d.join("dst/src/a.txt")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(d.join("dst/src/sub/b.txt")).unwrap(),
            "world"
        );
        assert!(
            d.join("src/a.txt").exists(),
            "skipped file stays in the source"
        );
        assert!(
            !d.join("src/sub").exists(),
            "moved folder is removed from the source"
        );
        let p = spawn(
            OpKind::Move,
            vec![d.join("dst/src/sub")],
            Some(d.join("renamed")),
            Policy::Ask,
        );
        wait(&p);
        assert!(d.join("renamed/b.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    fn answer_all(p: &Progress, d: Decision) -> usize {
        let mut asked = 0;
        while !p.finished.load(Relaxed) {
            let c = p.conflict.lock().unwrap().clone();
            if let Some(c) = c {
                asked += 1;
                p.resolve(d.clone(), false);
                while p
                    .conflict
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|x| x.dst == c.dst)
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        asked
    }

    /// Regression: two operations copying different files with the same name into one folder at the same
    /// time used to replace each other's file without a question.
    #[test]
    fn parallel_copies_never_overwrite_silently() {
        let d = tmp("par");
        for x in ["a", "b", "dst"] {
            fs::create_dir_all(d.join(x)).unwrap();
        }
        fs::write(d.join("a/f"), vec![b'A'; 16 << 20]).unwrap();
        fs::write(d.join("b/f"), vec![b'B'; 16 << 20]).unwrap();
        let p1 = spawn(
            OpKind::Copy,
            vec![d.join("a/f")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        let p2 = spawn(
            OpKind::Copy,
            vec![d.join("b/f")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        let (a1, a2) = std::thread::scope(|s| {
            let h1 = s.spawn(|| answer_all(&p1, Decision::Rename("second".into())));
            let h2 = s.spawn(|| answer_all(&p2, Decision::Rename("second".into())));
            (h1.join().unwrap(), h2.join().unwrap())
        });
        assert_eq!(
            a1 + a2,
            1,
            "exactly one of them finds the other's file and asks"
        );
        let mut got = [
            fs::read(d.join("dst/f")).unwrap()[0],
            fs::read(d.join("dst/second")).unwrap()[0],
        ];
        got.sort();
        assert_eq!(got, [b'A', b'B'], "both files arrive");
        let _ = fs::remove_dir_all(&d);
    }

    /// Regression: a folder copied into a not-yet-existing subfolder of itself recursed until the stack
    /// overflowed and the whole program aborted.
    #[test]
    fn copy_into_new_subfolder_of_itself_is_refused() {
        let d = tmp("selfsub");
        setup(&d);
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("src/new/deeper")),
            Policy::Skip,
        );
        wait(&p);
        assert_eq!(p.errors.lock().unwrap().len(), 1);
        assert!(!d.join("src/new").exists());
        // and the walk itself never reads the folder it writes, even if the check is bypassed
        let p = Progress::new(Policy::Skip);
        copy_tree(
            &d.join("src"),
            &d.join("src/sub/inner"),
            false,
            &p,
            &mut Walk::default(),
        );
        assert!(d.join("src/sub/inner/a.txt").exists());
        assert!(
            !d.join("src/sub/inner/sub/inner").exists(),
            "no recursion into the copy"
        );
        let _ = fs::remove_dir_all(&d);
    }

    /// Regression: "Rename to" accepted any text, so "../x" wrote outside the destination folder.
    #[test]
    fn conflict_rename_rejects_paths() {
        let d = tmp("crn");
        setup(&d);
        fs::write(d.join("dst/a.txt"), "old").unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        let next = |prev: Option<String>| loop {
            let c = p.conflict.lock().unwrap().clone();
            if let Some(c) = c {
                if c.problem != prev || prev.is_none() {
                    return c;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let c = next(None);
        assert!(c.problem.is_none());
        p.resolve(Decision::Rename("../escaped.txt".into()), false);
        std::thread::sleep(Duration::from_millis(50));
        let c = loop {
            let c = p.conflict.lock().unwrap().clone();
            if let Some(c) = c.filter(|c| c.problem.is_some()) {
                break c;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!(c.problem.unwrap().contains('/'));
        p.resolve(Decision::Rename(String::new()), false);
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            p.conflict.lock().unwrap().is_some(),
            "empty name is refused too"
        );
        p.resolve(Decision::Rename("fine.txt".into()), false);
        wait(&p);
        assert!(!d.join("escaped.txt").exists());
        assert_eq!(fs::read_to_string(d.join("dst/fine.txt")).unwrap(), "hello");
        assert_eq!(fs::read_to_string(d.join("dst/a.txt")).unwrap(), "old");
        let _ = fs::remove_dir_all(&d);
    }

    /// Regression: copying into an existing folder replaced that folder's permissions and time.
    #[test]
    fn merge_keeps_the_existing_folders_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("mergeperm");
        setup(&d);
        fs::create_dir_all(d.join("dst/src")).unwrap();
        fs::set_permissions(d.join("dst/src"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(d.join("src"), fs::Permissions::from_mode(0o755)).unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        let mode = fs::metadata(d.join("dst/src")).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let _ = fs::remove_dir_all(&d);
    }

    /// A move into an existing folder on the same filesystem renames the files (no copying, no extra space).
    #[test]
    fn same_fs_merge_renames_instead_of_copying() {
        let d = tmp("mvren");
        setup(&d);
        fs::create_dir_all(d.join("dst/src")).unwrap();
        let ino = fs::metadata(d.join("src/sub/b.txt")).unwrap().ino();
        let p = spawn(
            OpKind::Move,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        assert_eq!(
            fs::metadata(d.join("dst/src/sub/b.txt")).unwrap().ino(),
            ino
        );
        assert!(!d.join("src").exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// Unreadable things are reported instead of being silently left out (needs a non-root user).
    #[test]
    fn unreadable_folder_is_reported_and_kept_on_move() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let d = tmp("unread");
        setup(&d);
        fs::create_dir_all(d.join("src/locked")).unwrap();
        fs::write(d.join("src/locked/secret"), "s").unwrap();
        fs::set_permissions(d.join("src/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        assert!(
            !p.errors.lock().unwrap().is_empty(),
            "the unreadable folder is reported"
        );
        fs::set_permissions(d.join("src/locked"), fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    /// Regression: permanent delete stopped at the first error; now it deletes everything it can.
    #[test]
    fn delete_continues_after_errors() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let d = tmp("delerr");
        setup(&d);
        fs::create_dir_all(d.join("src/zz_locked")).unwrap();
        fs::write(d.join("src/zz_locked/keep"), "k").unwrap();
        fs::write(d.join("src/zzz"), "z").unwrap();
        fs::set_permissions(d.join("src/zz_locked"), fs::Permissions::from_mode(0o555)).unwrap();
        let p = spawn(
            OpKind::DeletePermanent,
            vec![d.join("src")],
            None,
            Policy::Ask,
        );
        wait(&p);
        assert!(!p.errors.lock().unwrap().is_empty());
        assert!(d.join("src/zz_locked/keep").exists());
        assert!(
            !d.join("src/a.txt").exists()
                && !d.join("src/zzz").exists()
                && !d.join("src/sub").exists()
        );
        fs::set_permissions(d.join("src/zz_locked"), fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_copy_is_not_setuid() {
        let d = tmp("setuid");
        let src = d.join("prog");
        fs::write(&src, "x").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o6755)).unwrap();
        fs::create_dir(d.join("out")).unwrap();
        let p = Arc::new(Progress::new(Policy::Ask));
        let dest = Some(d.join("out"));
        spawn_with(p.clone(), OpKind::Copy, vec![src.clone()], dest);
        while !p.finished.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mode = |f: &Path| fs::metadata(f).unwrap().mode() & 0o7777;
        assert_eq!(mode(&d.join("out/prog")), 0o755);
        assert_eq!(mode(&src), 0o6755);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_crash_ends_the_operation_with_an_error() {
        let p = Arc::new(Progress::new(Policy::Ask));
        start_worker(p.clone(), |_| panic!("boom"));
        for _ in 0..1000 {
            if p.finished.load(Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(p.finished.load(Relaxed));
        assert!(p.errors.lock().unwrap()[0].contains("boom"));
    }

    #[test]
    fn a_cancelled_scan_stops() {
        let d = tmp("scan");
        fs::write(d.join("f"), "12345").unwrap();
        let p = Progress::new(Policy::Ask);
        assert_eq!(tree_size(&d, &p), 5);
        p.cancel.store(true, Relaxed);
        assert_eq!(tree_size(&d, &p), 0);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_computer_name_does_not_change_the_host() {
        let key = |m: &str, n: &str| host_key(m.into(), n.into());
        assert_eq!(key("id\n", "home"), key("id\n", "work"));
        assert_ne!(key("id\n", "home"), key("other\n", "home"));
        assert_ne!(key("\n", "home"), key("", "work"));
    }

    /// Leftovers of a crashed wincom are removed; parts of a running one (ours) are not.
    #[test]
    fn stale_parts_are_cleaned() {
        let d = tmp("parts");
        let (host, pid) = (host_id(), std::process::id());
        let dead = format!(".wincom_part_{host:016x}-999999999_0");
        let old = ".wincom_part_999999999_0"; // by a version that did not write the host
        let keep = [
            format!(".wincom_part_{host:016x}-{pid}_7"),
            // another computer's, in a shared folder
            format!(".wincom_part_{:016x}-999999999_0", host ^ 1),
            ".wincom_part_999999999_1".to_string(), // no host, and written just now
            ".wincom_part_notapid".to_string(),
        ];
        for n in keep.iter().map(String::as_str).chain([dead.as_str(), old]) {
            fs::write(d.join(n), "x").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
        let f = fs::File::options().write(true).open(d.join(old)).unwrap();
        f.set_modified(long_ago).unwrap();
        assert_eq!(clean_stale_parts(&d), 2);
        assert!(!d.join(&dead).exists() && !d.join(old).exists());
        assert!(keep.iter().all(|n| d.join(n).exists()));
        let part = part_path(&d.join("f"));
        assert!(part
            .to_string_lossy()
            .contains(&format!("{host:016x}-{pid}_")));
        let _ = fs::remove_dir_all(&d);
    }

    /// Moving between two filesystems (when /dev/shm is another one) keeps data and removes the source.
    #[test]
    fn cross_device_move() {
        let shm = Path::new("/dev/shm");
        let d = tmp("xdev");
        setup(&d);
        let Ok(m) = fs::metadata(shm) else { return };
        if m.dev() == fs::metadata(&d).unwrap().dev() {
            return;
        }
        let t = shm.join(format!("wincom_x_{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        fs::create_dir_all(&t).unwrap();
        let p = spawn(
            OpKind::Move,
            vec![d.join("src")],
            Some(t.clone()),
            Policy::Ask,
        );
        wait(&p);
        assert!(
            p.errors.lock().unwrap().is_empty(),
            "{:?}",
            p.errors.lock().unwrap()
        );
        assert_eq!(
            fs::read_to_string(t.join("src/sub/b.txt")).unwrap(),
            "world"
        );
        assert!(!d.join("src").exists());
        let _ = fs::remove_dir_all(&t);
        let _ = fs::remove_dir_all(&d);
    }

    fn set_mtime(p: &Path, secs: u64) {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    /// Overwrite during a same-filesystem move replaces the target with the file itself (no copy).
    #[test]
    fn same_fs_move_overwrite_renames_over_the_target() {
        let d = tmp("mvow");
        setup(&d);
        fs::write(d.join("dst/a.txt"), "old").unwrap();
        let ino = fs::metadata(d.join("src/a.txt")).unwrap().ino();
        let p = spawn(
            OpKind::Move,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Overwrite,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        assert_eq!(fs::read_to_string(d.join("dst/a.txt")).unwrap(), "hello");
        assert_eq!(fs::metadata(d.join("dst/a.txt")).unwrap().ino(), ino);
        assert!(!d.join("src/a.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn overwrite_if_newer() {
        let d = tmp("newer");
        setup(&d);
        fs::write(d.join("dst/a.txt"), "newer target").unwrap();
        set_mtime(&d.join("src/a.txt"), 1_000_000_000);
        set_mtime(&d.join("dst/a.txt"), 1_500_000_000);
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Newer,
        );
        wait(&p);
        assert_eq!(p.skipped.load(Relaxed), 1);
        assert_eq!(
            fs::read_to_string(d.join("dst/a.txt")).unwrap(),
            "newer target"
        );
        set_mtime(&d.join("dst/a.txt"), 900_000_000);
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Newer,
        );
        wait(&p);
        assert_eq!(fs::read_to_string(d.join("dst/a.txt")).unwrap(), "hello");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn folder_conflict_skip_and_rename() {
        let d = tmp("dirc");
        setup(&d);
        fs::create_dir_all(d.join("dst/src")).unwrap();
        fs::write(d.join("dst/src/a.txt"), "old").unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        assert_eq!(
            answer_all(&p, Decision::Skip),
            1,
            "only the folder is asked about"
        );
        assert_eq!(p.skipped.load(Relaxed), 1);
        assert_eq!(fs::read_to_string(d.join("dst/src/a.txt")).unwrap(), "old");
        assert!(
            !d.join("dst/src/sub").exists(),
            "nothing copied into a skipped folder"
        );
        let p = spawn(
            OpKind::Move,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        assert_eq!(answer_all(&p, Decision::Rename("src2".into())), 1);
        assert!(p.errors.lock().unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(d.join("dst/src2/sub/b.txt")).unwrap(),
            "world"
        );
        assert_eq!(fs::read_to_string(d.join("dst/src/a.txt")).unwrap(), "old");
        assert!(!d.join("src").exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// A source that gets shorter while being copied is an error, not a silently cut-off copy.
    #[test]
    fn shrinking_source_is_an_error() {
        let d = tmp("shrink");
        fs::write(d.join("small"), "abc").unwrap();
        fs::write(d.join("big"), "abcdefgh").unwrap();
        // the metadata as seen before the copy started: the file was bigger then
        let before = fs::metadata(d.join("big")).unwrap();
        let p = Progress::new(Policy::Skip);
        let e = copy_file(&d.join("small"), &d.join("out"), &before, &p, false, false).unwrap_err();
        assert!(e.to_string().contains("shorter"), "{e}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn extended_attributes_are_copied() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp("xattr");
        setup(&d);
        let c = std::ffi::CString::new(d.join("src/a.txt").as_os_str().as_bytes()).unwrap();
        #[cfg(target_os = "macos")]
        let name = c"com.wincom.test";
        #[cfg(not(target_os = "macos"))]
        let name = c"user.wincom";
        #[cfg(target_os = "macos")]
        let r =
            unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), b"42".as_ptr().cast(), 2, 0, 0) };
        #[cfg(not(target_os = "macos"))]
        let r = unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), b"42".as_ptr().cast(), 2, 0) };
        if r != 0 {
            return; // this filesystem has no user xattrs
        }
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src/a.txt")],
            Some(d.join("dst")),
            Policy::Skip,
        );
        wait(&p);
        let t = std::ffi::CString::new(d.join("dst/a.txt").as_os_str().as_bytes()).unwrap();
        let mut v = [0u8; 8];
        #[cfg(target_os = "macos")]
        let n = unsafe {
            libc::getxattr(
                t.as_ptr(),
                name.as_ptr(),
                v.as_mut_ptr().cast(),
                v.len(),
                0,
                0,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let n =
            unsafe { libc::getxattr(t.as_ptr(), name.as_ptr(), v.as_mut_ptr().cast(), v.len()) };
        assert_eq!(&v[..n.max(0) as usize], b"42");
        let _ = fs::remove_dir_all(&d);
    }

    /// Cancelling a move between filesystems mid-file keeps the source and leaves nothing half-written.
    #[test]
    fn cancelled_cross_device_move_keeps_the_source() {
        let shm = Path::new("/dev/shm");
        let d = tmp("xcancel");
        let Ok(m) = fs::metadata(shm) else { return };
        if m.dev() == fs::metadata(&d).unwrap().dev() {
            return;
        }
        let t = shm.join(format!("wincom_xc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        fs::create_dir_all(&t).unwrap();
        fs::File::create(d.join("big"))
            .unwrap()
            .set_len(256 << 20)
            .unwrap();
        let p = spawn(
            OpKind::Move,
            vec![d.join("big")],
            Some(t.clone()),
            Policy::Ask,
        );
        while p.bytes_done.load(Relaxed) == 0 && !p.finished.load(Relaxed) {
            std::hint::spin_loop();
        }
        p.cancel.store(true, Relaxed);
        wait(&p);
        assert_eq!(
            fs::metadata(d.join("big")).unwrap().len(),
            256 << 20,
            "source intact"
        );
        assert_eq!(
            fs::read_dir(&t).unwrap().count(),
            0,
            "no partial file at the target"
        );
        let _ = fs::remove_dir_all(&t);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn deleting_a_link_to_a_folder_removes_only_the_link() {
        let d = tmp("dellink");
        setup(&d);
        std::os::unix::fs::symlink(d.join("src"), d.join("link")).unwrap();
        let p = spawn(
            OpKind::DeletePermanent,
            vec![d.join("link")],
            None,
            Policy::Ask,
        );
        wait(&p);
        assert!(p.errors.lock().unwrap().is_empty());
        assert!(fs::symlink_metadata(d.join("link")).is_err());
        assert_eq!(
            fs::read_to_string(d.join("src/sub/b.txt")).unwrap(),
            "world"
        );
        let _ = fs::remove_dir_all(&d);
    }

    /// A mounted drive inside a deleted folder is reported and left alone, with everything else deleted.
    #[test]
    fn delete_never_enters_a_mount_point() {
        let d = tmp("delmnt");
        setup(&d);
        let real = fs::canonicalize(d.join("src/sub")).unwrap();
        let mounts: HashSet<PathBuf> = [real].into_iter().collect();
        let p = Progress::new(Policy::Ask);
        delete_tree(&d.join("src"), &mounts, &p);
        let errs = p.errors.lock().unwrap().clone();
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("mount point"));
        assert_eq!(
            fs::read_to_string(d.join("src/sub/b.txt")).unwrap(),
            "world"
        );
        assert!(!d.join("src/a.txt").exists());
        // the selected folder itself being a mount point: nothing is touched
        let mounts: HashSet<PathBuf> = [fs::canonicalize(d.join("src")).unwrap()]
            .into_iter()
            .collect();
        let p = Progress::new(Policy::Ask);
        delete_tree(&d.join("src"), &mounts, &p);
        assert!(d.join("src/sub/b.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// Trash goes to the freedesktop trash (pointed at a temporary one here) and keeps the data.
    /// Runs in a child process: changing the environment while other test threads read it is unsafe.
    /// macOS uses the Finder trash (`~/.Trash`), which a test must not touch, so it is Linux-only.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn trash_moves_into_the_trash_folder() {
        let d = std::env::temp_dir().join(format!("wincom_t_trash_{}", std::process::id()));
        if let Some(dir) = std::env::var_os("WINCOM_TRASH_TEST_DIR") {
            let d = PathBuf::from(dir);
            let p = spawn(OpKind::Trash, vec![d.join("src/a.txt")], None, Policy::Ask);
            wait(&p);
            assert!(
                p.errors.lock().unwrap().is_empty(),
                "{:?}",
                p.errors.lock().unwrap()
            );
            return;
        }
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        setup(&d);
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ops::tests::trash_moves_into_the_trash_folder",
                "--quiet",
            ])
            .env("WINCOM_TRASH_TEST_DIR", &d)
            .env("XDG_DATA_HOME", d.join("data"))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
        assert!(!d.join("src/a.txt").exists());
        assert_eq!(
            fs::read_to_string(d.join("data/Trash/files/a.txt")).unwrap(),
            "hello"
        );
        assert!(d.join("data/Trash/info/a.txt.trashinfo").exists());
        let _ = fs::remove_dir_all(&d);
    }
}
