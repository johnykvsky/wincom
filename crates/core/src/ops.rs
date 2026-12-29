//! Background file operations (copy / move / delete) with progress, cancellation and conflict resolution.
//!
//! Safety rules this module keeps:
//! - nothing existing is replaced unless the user said "Overwrite" for it: every final rename is a
//!   no-replace rename, so a file that appears meanwhile (another operation, another program) is asked about;
//! - new data is written under a temporary name and only renamed into place once complete;
//! - before a move deletes a source, or an overwrite drops the old file, the new copy is flushed to disk;
//! - folder symlinks in the source are copied as links, never followed (an existing one at the destination may be
//!   merged into, after asking); folders are never copied into themselves, never deleted across mounts.
use crate::fsx;
use crate::writeback::{Target, Writeback};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Seek};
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
    /// overwrite when the new file is larger
    Larger,
    /// overwrite when the new file is smaller
    Smaller,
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
    Larger,
    Smaller,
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
    /// `dst` is a symbolic link to a folder: merging writes into the folder it points to
    pub link_to: Option<PathBuf>,
    /// why the previous answer was not accepted (e.g. an invalid new name)
    pub problem: Option<String>,
}

/// The files need more space than the destination says it has. Only an estimate: sparse files and shared blocks
/// may need less, so the user decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoSpace {
    pub needed: u64,
    pub free: u64,
}

impl std::fmt::Display for NoSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "Not enough free space on the destination: {} needed, {} free",
            crate::entry::format_size(self.needed),
            crate::entry::format_size(self.free)
        )
    }
}

/// Something that could not be moved to the trash.
#[derive(Clone, Debug)]
pub struct TrashFailure {
    pub path: PathBuf,
    pub error: String,
    /// device and inode: only this very item may be deleted instead
    id: (u64, u64),
}

/// Something that failed, but may work when tried again: a drive that is back, a full disk with room again.
#[derive(Clone, Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnFailure {
    Retry,
    /// leave this one out; it is listed at the end
    Skip,
    /// the same for everything else that fails, without asking
    SkipAll,
}

/// Can trying again help? Not when the system says that it never will.
fn worth_retrying(e: &io::Error) -> bool {
    // without a number it comes from this program or a decoder, not from a disk or the network
    e.raw_os_error().is_some_and(|n| {
        ![
            libc::EPERM,
            libc::EEXIST,
            libc::EXDEV,
            libc::ENOTDIR,
            libc::EISDIR,
            libc::EINVAL,
            libc::EFBIG,
            libc::EMLINK,
            libc::ENAMETOOLONG,
            libc::ENOSYS,
            libc::ENOTEMPTY,
            libc::ELOOP,
            libc::EOPNOTSUPP,
        ]
        .contains(&n)
    })
}

/// Is `path` alone gone? Then somebody deleted it (files come and go in a folder in use), while a drive that was pulled
/// out takes the folder with it.
fn deleted(path: &Path) -> bool {
    let missing =
        |p: &Path| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    missing(path) && path.parent().is_some_and(|d| !missing(d))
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
    /// a file with data, so `size` can be compared (that of a symlink is the length of its target)
    pub regular: bool,
}

impl<'a> Origin<'a> {
    pub fn of(path: &'a Path, md: &fs::Metadata) -> Origin<'a> {
        Origin {
            path,
            size: md.len(),
            mtime: md.modified().ok(),
            on_disk: true,
            regular: md.is_file(),
        }
    }
}

pub struct Progress {
    /// dealt with: written, or left out
    pub bytes_done: AtomicU64,
    /// the part of `bytes_done` that was not written (skipped, failed, only renamed): it says nothing about the speed
    pub bytes_unwritten: AtomicU64,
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
    /// Set by the worker while it waits for the user: go on although space looks short? The UI answers with
    /// [`Progress::continue_anyway`] or by cancelling.
    pub no_space: Mutex<Option<NoSpace>>,
    /// Set by the worker while it waits for the user: delete these for good instead? The UI answers with
    /// [`Progress::answer_trash`].
    pub trash_failed: Mutex<Option<Arc<Vec<TrashFailure>>>>,
    trash_answer: Mutex<Option<bool>>,
    /// Set by the worker while it waits for the user: these names cannot be stored at the destination; go on with the
    /// rest? The UI answers with [`Progress::continue_anyway`] or by cancelling.
    pub bad_names: Mutex<Option<Arc<Vec<PathBuf>>>>,
    /// Set by the worker while it waits for the user; the UI answers with [`Progress::answer_failure`].
    pub failure: Mutex<Option<Failure>>,
    failure_answer: Mutex<Option<OnFailure>>,
    /// Ask about failures and bad names? Otherwise they are only listed at the end.
    ask_failures: AtomicBool,
    decision: Mutex<Option<(Decision, bool)>>,
    cv: Condvar,
    /// Used by the worker only.
    writeback: Mutex<Writeback>,
}

impl Progress {
    /// `policy` is for existing files. Existing folders are asked about only when `policy` is `Ask`;
    /// otherwise they are merged.
    pub fn new(policy: Policy) -> Progress {
        Progress {
            bytes_done: 0.into(),
            bytes_unwritten: 0.into(),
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
            no_space: Mutex::new(None),
            trash_failed: Mutex::new(None),
            trash_answer: Mutex::new(None),
            bad_names: Mutex::new(None),
            failure: Mutex::new(None),
            failure_answer: Mutex::new(None),
            ask_failures: false.into(),
            decision: Mutex::new(None),
            cv: Condvar::new(),
            writeback: Mutex::default(),
        }
    }
    /// For an operation with a user in front of it, who can answer every question.
    pub fn interactive() -> Progress {
        Progress {
            ask_failures: true.into(),
            ..Progress::new(Policy::Ask)
        }
    }
    /// `n` bytes need no writing any more.
    pub(crate) fn unwritten(&self, n: u64) {
        // in this order the speed never looks too high in between
        self.bytes_unwritten.fetch_add(n, Relaxed);
        self.bytes_done.fetch_add(n, Relaxed);
    }
    /// Bytes really written so far.
    pub fn bytes_written(&self) -> u64 {
        let done = self.bytes_done.load(Relaxed);
        done.saturating_sub(self.bytes_unwritten.load(Relaxed))
    }
    /// `n` bytes were written for nothing: their file failed.
    pub(crate) fn take_back(&self, n: u64) {
        if !self.cancelled() {
            self.bytes_done.fetch_sub(n, Relaxed);
        }
    }
    pub(crate) fn err(&self, msg: String) {
        self.errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(msg);
    }
    fn writeback(&self) -> std::sync::MutexGuard<'_, Writeback> {
        self.writeback.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Waits for the disk while too much is waiting to be written. `Err`: writing `current` failed; a failure of an
    /// earlier file, already in its place, is noted.
    fn keep_disk_close(&self, current: &Target) -> io::Result<()> {
        let mut wb = self.writeback();
        while wb.is_full() && !self.cancelled() {
            match wb.wait_oldest() {
                Err((of, e)) if of.is(current) => return Err(e),
                Err((of, e)) => self.not_written(&of, &e),
                Ok(()) => {}
            }
        }
        Ok(())
    }
    /// Waits for all that is left, and closes the files.
    fn finish_writeback(&self) {
        let mut wb = self.writeback();
        while !wb.is_empty() && !self.cancelled() {
            if let Err((of, e)) = wb.wait_oldest() {
                self.not_written(&of, &e);
            }
        }
        wb.clear();
    }
    fn not_written(&self, of: &Target, e: &io::Error) {
        self.err(format!("{}: the copy is damaged: {e}", of.name()));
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

    /// The operation waits for an answer.
    pub fn waiting_for_user(&self) -> bool {
        self.conflict.lock().unwrap().is_some()
            || self.no_space.lock().unwrap().is_some()
            || self.trash_failed.lock().unwrap().is_some()
            || self.bad_names.lock().unwrap().is_some()
            || self.failure.lock().unwrap().is_some()
    }

    /// Answers [`Progress::no_space`] or [`Progress::bad_names`]: go on.
    pub fn continue_anyway(&self) {
        *self.no_space.lock().unwrap() = None;
        *self.bad_names.lock().unwrap() = None;
    }

    /// Shows `question` in `slot` until there is an `answer`; `None` when cancelled.
    fn wait_answer<Q, A>(
        &self,
        question: Q,
        slot: &Mutex<Option<Q>>,
        answer: &Mutex<Option<A>>,
    ) -> Option<A> {
        *answer.lock().unwrap() = None;
        *slot.lock().unwrap() = Some(question);
        let got = loop {
            if self.cancelled() {
                break None;
            }
            let given = answer.lock().unwrap().take();
            if given.is_some() {
                break given;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        *slot.lock().unwrap() = None;
        got
    }

    /// Shows `question` in `slot` until [`Progress::continue_anyway`]; false when cancelled.
    fn wait_go_on<Q>(&self, question: Q, slot: &Mutex<Option<Q>>) -> bool {
        *slot.lock().unwrap() = Some(question);
        while slot.lock().unwrap().is_some() {
            if self.cancelled() {
                *slot.lock().unwrap() = None; // the question is gone
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        !self.cancelled()
    }

    /// Answers [`Progress::failure`].
    pub fn answer_failure(&self, a: OnFailure) {
        *self.failure_answer.lock().unwrap() = Some(a);
    }

    /// Is the user asked about this failure? (See [`Progress::retry`].)
    fn would_ask(&self, path: &Path, e: &io::Error) -> bool {
        !self.cancelled() && self.ask_failures.load(Relaxed) && worth_retrying(e) && !deleted(path)
    }

    /// `path` failed with `e`: true to try it again. Otherwise the error is noted (unless cancelled), and the caller
    /// goes on without `path`.
    pub(crate) fn retry(&self, path: &Path, e: &io::Error) -> bool {
        self.retry_or(path, e, "")
    }

    /// [`Progress::retry`]; `left_out` is added to the error: what giving up means.
    pub(crate) fn retry_or(&self, path: &Path, e: &io::Error, left_out: &str) -> bool {
        if self.cancelled() {
            return false;
        }
        if self.would_ask(path, e) {
            let f = Failure {
                path: path.to_path_buf(),
                error: e.to_string(),
            };
            match self.wait_answer(f, &self.failure, &self.failure_answer) {
                Some(OnFailure::Retry) => return true,
                Some(OnFailure::Skip) => {}
                Some(OnFailure::SkipAll) => self.ask_failures.store(false, Relaxed),
                None => return false,
            }
        }
        self.err(format!("{}: {e}{left_out}", path.display()));
        false
    }

    /// Does `what` until it works; `None` = given up, see [`Progress::retry`].
    pub(crate) fn attempt<T>(
        &self,
        path: &Path,
        mut what: impl FnMut() -> io::Result<T>,
    ) -> Option<T> {
        loop {
            match what() {
                Ok(v) => return Some(v),
                Err(e) if self.retry(path, &e) => {}
                Err(_) => return None,
            }
        }
    }

    /// The destination cannot store `names`: go on with the rest? (Each is reported when its turn comes.)
    pub(crate) fn accept_bad_names(&self, names: Vec<PathBuf>) -> bool {
        names.is_empty()
            || !self.ask_failures.load(Relaxed)
            || self.wait_go_on(Arc::new(names), &self.bad_names)
    }

    /// Answers [`Progress::trash_failed`]: delete these items permanently, or keep them.
    pub fn answer_trash(&self, delete: bool) {
        *self.trash_answer.lock().unwrap() = Some(delete);
    }

    /// Asks whether to delete `items` permanently, and waits; false when cancelled.
    fn ask_trash(&self, items: Arc<Vec<TrashFailure>>) -> bool {
        self.wait_answer(items, &self.trash_failed, &self.trash_answer)
            .unwrap_or(false)
    }

    /// Space looks short: go on? Without someone to ask, that is an error.
    pub(crate) fn accept_no_space(&self, n: NoSpace) -> bool {
        if *self.policy.lock().unwrap() != Policy::Ask {
            self.err(n.to_string());
            return false;
        }
        self.wait_go_on(n, &self.no_space)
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
            suggested: unique_name(dst, is_dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_dir,
            link_to: if is_dir {
                fs::read_link(dst).ok()
            } else {
                None
            },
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
        // how the size compares with that of the existing file, if both have one
        let size = || {
            let dm = fs::symlink_metadata(dst).ok()?;
            (o.regular && dm.is_file()).then(|| o.size.cmp(&dm.len()))
        };
        let policy = *self.policy.lock().unwrap();
        let d = match policy {
            Policy::Overwrite => Decision::Overwrite,
            Policy::Skip => Decision::Skip,
            Policy::Newer => Decision::Newer,
            Policy::Larger => Decision::Larger,
            Policy::Smaller => Decision::Smaller,
            Policy::Rename => return Resolved::To(unique_name(dst, false)),
            Policy::Ask => {
                let Some((d, all)) = self.question(Self::conflict_for(o, dst, false)) else {
                    return Resolved::Skip;
                };
                if all {
                    *self.policy.lock().unwrap() = match d {
                        Decision::Overwrite => Policy::Overwrite,
                        Decision::Skip => Policy::Skip,
                        Decision::Newer => Policy::Newer,
                        Decision::Larger => Policy::Larger,
                        Decision::Smaller => Policy::Smaller,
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
            Decision::Larger if size() == Some(Ordering::Greater) => Resolved::Overwrite,
            Decision::Smaller if size() == Some(Ordering::Less) => Resolved::Overwrite,
            Decision::Newer | Decision::Larger | Decision::Smaller => Resolved::Skip,
            Decision::Rename(n) => Resolved::To(free_name(&dst.with_file_name(n), false)),
        }
    }

    /// Decides what to do about an existing folder `dst`: `Overwrite` = merge into it.
    pub(crate) fn ask_dir(&self, o: &Origin, dst: &Path) -> Resolved {
        let policy = *self.dir_policy.lock().unwrap(); // not held while asking: "all" sets it
        let d = match policy {
            DirPolicy::Merge => return Resolved::Overwrite,
            DirPolicy::Skip => return Resolved::Skip,
            DirPolicy::Rename => return Resolved::To(unique_name(dst, true)),
            DirPolicy::Ask => {
                let Some((d, all)) = self.question(Self::conflict_for(o, dst, true)) else {
                    return Resolved::Skip;
                };
                if all {
                    *self.dir_policy.lock().unwrap() = match d {
                        Decision::Skip => DirPolicy::Skip,
                        Decision::Rename(_) => DirPolicy::Rename,
                        _ => DirPolicy::Merge,
                    };
                }
                d
            }
        };
        match d {
            Decision::Skip => Resolved::Skip,
            Decision::Rename(n) => Resolved::To(free_name(&dst.with_file_name(n), true)),
            _ => Resolved::Overwrite,
        }
    }
}

/// `t`, or a numbered variant of it when `t` is taken.
fn free_name(t: &Path, is_dir: bool) -> PathBuf {
    if fsx::exists(t) {
        unique_name(t, is_dir)
    } else {
        t.to_path_buf()
    }
}

/// `name (1).ext`, `name (2).ext`, ... — the first variant that does not exist. The name of a folder has no
/// extension: `my.app v1.2 (1)`.
pub fn unique_name(p: &Path, is_dir: bool) -> PathBuf {
    let (stem, ext) = if is_dir {
        (p.file_name(), None)
    } else {
        (p.file_stem(), p.extension())
    };
    (1..)
        .map(|i| {
            let mut name = stem.unwrap_or_default().to_os_string();
            name.push(format!(" ({i})"));
            if let Some(e) = ext {
                name.push(".");
                name.push(e);
            }
            p.with_file_name(name)
        })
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
        p2.finish_writeback();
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

/// What identifies this computer: its machine id, or its name where there is none. Not both: the name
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

/// Target path of `src` for a copy/move into `dest`. A `dest` that ends with `/`, or that is for several files, is a
/// folder, also when it does not exist yet (it is created then).
fn target_for(src: &Path, dest: &Path, multiple: bool) -> Result<PathBuf, String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("{}: invalid name", src.display()))?;
    if dest.is_dir() {
        return Ok(dest.join(name));
    }
    let as_folder = dest.as_os_str().as_encoded_bytes().ends_with(b"/");
    // without the slash: `file/` does not "exist" when `file` is a file
    let taken = fsx::exists(&dest.components().collect::<PathBuf>());
    // several files need a folder: if there is nothing yet, that is what the name is for
    if (as_folder || multiple) && !taken {
        Ok(dest.join(name))
    } else if !multiple && !as_folder {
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
    /// the destination is a FAT or exFAT drive
    dos: bool,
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
                if !p.accept_no_space(e) {
                    return;
                }
            }
            let dos = existing_anchor(dest).is_some_and(|d| fsx::has_dos_names(&d));
            if dos {
                let mut bad = vec![];
                for s in sources {
                    if let Ok(t) = target_for(s, dest, sources.len() > 1) {
                        find_dos_problems(s, &t, p, &mut bad);
                    }
                }
                if p.cancelled() || !p.accept_bad_names(bad) {
                    return;
                }
            }
            for (src, size) in sources.iter().zip(sizes) {
                p.pause_point();
                if p.cancelled() {
                    break;
                }
                p.set_current(src);
                let before = p.bytes_done.load(Relaxed);
                copy_or_move_one(kind, src, dest, sources.len() > 1, size, dos, p);
                // whatever was left out inside: nothing is left to do for this one
                let done = p.bytes_done.load(Relaxed).saturating_sub(before);
                if !p.cancelled() {
                    p.unwritten(size.saturating_sub(done));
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
            let mut not_trashed = vec![];
            for src in sources {
                p.pause_point();
                if p.cancelled() {
                    break;
                }
                p.set_current(src);
                if kind == OpKind::Trash {
                    if let Err(e) = trash_one(src) {
                        match fs::symlink_metadata(src) {
                            Ok(m) => not_trashed.push(TrashFailure {
                                path: src.clone(),
                                error: e.to_string(),
                                id: (m.dev(), m.ino()),
                            }),
                            // not there: nothing to delete either
                            Err(_) => p.err(format!("{}: {e}", src.display())),
                        }
                    }
                } else {
                    delete_tree(src, &mounts, p);
                }
                p.items_done.fetch_add(1, Relaxed);
            }
            if !not_trashed.is_empty() {
                delete_instead(not_trashed, p);
            }
        }
    }
}

/// Copies or moves one chosen item into (or to) `dest`; `size` is that of the whole tree.
fn copy_or_move_one(
    kind: OpKind,
    src: &Path,
    dest: &Path,
    multiple: bool,
    size: u64,
    dos: bool,
    p: &Progress,
) {
    let target = match target_for(src, dest, multiple) {
        Ok(t) => t,
        Err(e) => {
            p.err(e);
            return;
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
            return;
        }
    }
    if src_canon.is_some() && fs::canonicalize(&target).ok() == src_canon {
        p.err(format!(
            "{}: source and destination are the same",
            src.display()
        ));
        return;
    }
    // a folder that does not exist yet is created, for files as well as for folders
    if fs::symlink_metadata(src).is_ok() {
        let parent = target.parent().unwrap_or(&target);
        if p.attempt(&target, || fs::create_dir_all(parent)).is_none() {
            return;
        }
    }
    let mut walk = Walk {
        dos,
        ..Walk::default()
    };
    if kind == OpKind::Move {
        move_one(src, &target, Some(size), p, &mut walk)
    } else {
        copy_tree(src, &target, false, p, &mut walk)
    }
}

/// Collects what is in the tree `src` under a name that FAT cannot store when it becomes `dst`.
fn find_dos_problems(src: &Path, dst: &Path, p: &Progress, out: &mut Vec<PathBuf>) {
    p.pause_point();
    if p.cancelled() {
        return;
    }
    if dst.file_name().is_some_and(fsx::bad_dos_name) {
        out.push(src.to_path_buf()); // with everything in it
        return;
    }
    if fs::symlink_metadata(src).is_ok_and(|m| m.is_dir()) {
        for e in fs::read_dir(src).into_iter().flatten().flatten() {
            find_dos_problems(&e.path(), &dst.join(e.file_name()), p, out);
        }
    }
}

/// Reports a name the destination cannot store.
fn refuse_dos_name(src: &Path, dst: &Path, p: &Progress, walk: &Walk) -> bool {
    let bad = walk.dos && dst.file_name().is_some_and(fsx::bad_dos_name);
    if bad {
        p.err(format!("{}: {}", src.display(), fsx::DOS_NAME_PROBLEM));
    }
    bad
}

/// The trash did not take `items` (a drive without one, no rights, a full disk): asks whether to delete them for good.
fn delete_instead(items: Vec<TrashFailure>, p: &Progress) {
    let items = Arc::new(items);
    let can_ask = *p.policy.lock().unwrap() == Policy::Ask;
    if !(can_ask && p.ask_trash(items.clone())) {
        for i in items.iter() {
            p.err(format!("{}: {}", i.path.display(), i.error));
        }
        return;
    }
    let mounts = crate::drives::mount_points();
    for i in items.iter() {
        p.pause_point();
        if p.cancelled() {
            break;
        }
        p.set_current(&i.path);
        // the answer may have taken a while
        match fs::symlink_metadata(&i.path) {
            Ok(m) if (m.dev(), m.ino()) != i.id => p.err(format!(
                "{}: replaced by something else in the meantime - not deleted",
                i.path.display()
            )),
            _ => delete_tree(&i.path, &mounts, p),
        }
    }
}

/// Moves one file or folder to the desktop's trash.
fn trash_one(p: &Path) -> Result<(), trash::Error> {
    trash::delete(p)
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
pub(crate) fn existing_anchor(p: &Path) -> Option<PathBuf> {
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
) -> Result<(), NoSpace> {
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
        Some((free, _)) if needed > free => Err(NoSpace { needed, free }),
        _ => Ok(()),
    }
}

/// Moves `src` to `target`: a rename when possible (same filesystem, target free), otherwise copy + delete,
/// which also asks about / merges an existing target. `size` is known for top-level items.
fn move_one(src: &Path, target: &Path, size: Option<u64>, p: &Progress, walk: &mut Walk) {
    if p.cancelled() {
        return;
    }
    if refuse_dos_name(src, target, p, walk) {
        return;
    }
    loop {
        match fsx::rename_noreplace(src, target) {
            Ok(()) => {
                // measured only now: a nested item that ends up copied (another filesystem) is counted while
                // copying, and walking it up front at every level would stat each file once per parent folder
                return p.unwritten(size.unwrap_or_else(|| tree_size(target, p)));
            }
            // the target exists (merge folders / resolve file conflicts) or is on another filesystem
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::CrossesDevices
                ) || e.raw_os_error() == Some(libc::ENOTEMPTY) =>
            {
                return copy_tree(src, target, true, p, walk)
            }
            Err(e) if p.retry(src, &e) => {}
            Err(_) => return,
        }
    }
}

/// Copies `src` to `dst`; with `remove_src` every successfully copied item is deleted from the source (move).
fn copy_tree(src: &Path, dst: &Path, remove_src: bool, p: &Progress, walk: &mut Walk) {
    if p.cancelled() {
        return;
    }
    if refuse_dos_name(src, dst, p, walk) {
        return;
    }
    let Some(md) = p.attempt(src, || fs::symlink_metadata(src)) else {
        return;
    };
    if md.is_dir() {
        copy_dir(src, dst, &md, remove_src, p, walk)
    } else {
        copy_entry(src, dst, &md, remove_src, p)
    }
}

/// The names in the folder `dir`. All are read before anything is done with them, so that a failure in the middle can be
/// tried again. Given up, it is reported with `left_out`, and the names read so far are returned.
pub(crate) fn list_dir(dir: &Path, p: &Progress, left_out: &str) -> Vec<OsString> {
    loop {
        let mut names = vec![];
        let r = fs::read_dir(dir).and_then(|rd| {
            for e in rd {
                #[cfg(test)]
                tests::break_listing(names.len())?;
                names.push(e?.file_name());
            }
            Ok(())
        });
        match r {
            Err(e) if p.retry_or(dir, &e, left_out) => {}
            _ => return names,
        }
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
                // a symlink to a folder is a folder too; the question says where it leads
                let found = match fs::metadata(&dst) {
                    Ok(m) if m.is_dir() => (m.dev(), m.ino()),
                    _ => {
                        p.err(format!("{}: exists and is not a directory", dst.display()));
                        return;
                    }
                };
                if found == id {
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
                        p.unwritten(tree_size(src, p));
                        return;
                    }
                    Resolved::To(t) => dst = t,
                }
            }
            Err(e) if p.retry(&dst, &e) => {}
            Err(_) => return,
        }
    };
    if let Ok(m) = fs::metadata(&dst) {
        // never read the folder we are writing (copy into a subfolder of itself, also through a symlink)
        walk.skip.insert((m.dev(), m.ino()));
    }
    walk.ancestors.push(id);
    for name in list_dir(src, p, " (some items not copied)") {
        if p.cancelled() {
            break;
        }
        let child = src.join(&name);
        if let Ok(cm) = fs::symlink_metadata(&child) {
            if walk.skip.contains(&(cm.dev(), cm.ino())) {
                continue;
            }
        }
        let to = dst.join(&name);
        if remove_src {
            move_one(&child, &to, None, p, walk);
        } else {
            copy_tree(&child, &to, false, p, walk);
        }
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

/// Makes `dst` a symlink like `src`, with its time (and owner, for a move).
fn copy_link(src: &Path, dst: &Path, md: &fs::Metadata, keep_owner: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
    // like for files, what the filesystem or the user's rights do not allow is left as it is
    if keep_owner {
        let _ = std::os::unix::fs::lchown(dst, Some(md.uid()), Some(md.gid()))
            .or_else(|_| std::os::unix::fs::lchown(dst, None, Some(md.gid())));
    }
    let _ = md.modified().and_then(|t| fsx::set_link_time(dst, t));
    Ok(())
}

/// An unfinished copy under its temporary name, kept while the user is asked whether to try again.
struct Part {
    path: PathBuf,
    /// bytes copied so far, all counted in the progress
    copied: u64,
    /// size and time of the source it was copied from
    of: (u64, i64, i64),
    /// what is copied is safely on the disk: the next try may go on from there
    durable: bool,
}

/// Smaller copies start again: going on is not worth waiting for the disk.
const WORTH_KEEPING: u64 = 8 << 20;

impl Part {
    fn source_id(md: &fs::Metadata) -> (u64, i64, i64) {
        (md.len(), md.mtime(), md.mtime_nsec())
    }

    /// Creates the empty file, private until complete: half-written data of a private file is never readable by others.
    fn create(path: PathBuf, md: &fs::Metadata) -> io::Result<(Part, fs::File)> {
        use std::os::unix::fs::OpenOptionsExt;
        let w = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let part = Part {
            path,
            copied: 0,
            of: Part::source_id(md),
            durable: false,
        };
        Ok((part, w))
    }

    /// Opens the file to go on writing where it stopped, with `r`, the source, at the same place. `None` when it has to
    /// start again: the source is another one now, or the copy is not what it was. `Err`: the source cannot be read.
    fn reopen(&self, r: &mut fs::File, md: &fs::Metadata) -> io::Result<Option<fs::File>> {
        use std::os::unix::fs::FileExt;
        if !self.durable || self.of != Part::source_id(md) {
            return Ok(None);
        }
        // the end of the copy must still be that of the source
        let n = self.copied.min(1 << 20);
        let mut end = vec![0; n as usize];
        r.read_exact_at(&mut end, self.copied - n)?;
        let w = self.reopen_copy(&end).ok();
        if w.is_some() {
            r.seek(io::SeekFrom::Start(self.copied))?;
        }
        Ok(w)
    }

    /// The copy, ready to be written to, if it ends with `end`.
    fn reopen_copy(&self, end: &[u8]) -> io::Result<fs::File> {
        use std::os::unix::fs::{FileExt, OpenOptionsExt};
        let mut w = fs::File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)?;
        let mut there = vec![0; end.len()];
        w.read_exact_at(&mut there, self.copied - end.len() as u64)?;
        if there != end {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // a failed write may have left more than was counted
        w.set_len(self.copied)?;
        w.seek(io::SeekFrom::Start(self.copied))?;
        Ok(w)
    }

    fn discard(self, p: &Progress) {
        let _ = fs::remove_file(&self.path);
        p.take_back(self.copied);
    }
}

/// Copies (or moves) a file or symlink; what fails is tried again if the user wants.
fn copy_entry(src: &Path, dst: &Path, md: &fs::Metadata, remove_src: bool, p: &Progress) {
    let mut part = None;
    let done = copy_entry_with(src, dst, md, remove_src, &mut part, p);
    // left over: given up, cancelled, or skipped after all
    if let Some(part) = part {
        part.discard(p);
    }
    if let Err(size) = done {
        p.unwritten(size);
    }
}

/// [`copy_entry`]; what is in `part` in the end is of no use any more. `Err` is the size of a file given up.
fn copy_entry_with(
    src: &Path,
    dst: &Path,
    md: &fs::Metadata,
    remove_src: bool,
    part: &mut Option<Part>,
    p: &Progress,
) -> Result<(), u64> {
    let (mut dst, mut replace) = (dst.to_path_buf(), false);
    let mut md = md.clone();
    loop {
        match try_copy_entry(src, &mut dst, &mut replace, &md, remove_src, part, p) {
            Ok(()) => return Ok(()),
            Err(e) if p.retry(src, &e) => {}
            Err(_) => return Err(md.len()),
        }
        // the file may have changed since
        match p.attempt(src, || fs::symlink_metadata(src)) {
            Some(m) => md = m,
            None => return Err(md.len()),
        }
    }
}

/// One try of [`copy_entry`]. `dst` and `replace` keep the user's answer about an existing file for the next one, and
/// `part` what was copied.
/// `Err` is a failure that is not reported yet.
fn try_copy_entry(
    src: &Path,
    dst: &mut PathBuf,
    replace: &mut bool,
    md: &fs::Metadata,
    remove_src: bool,
    part: &mut Option<Part>,
    p: &Progress,
) -> io::Result<()> {
    // opening a pipe blocks until somebody writes to it, and a device may never end
    if !md.is_file() && !md.file_type().is_symlink() {
        p.err(format!(
            "{}: not copied (pipe, socket or device)",
            src.display()
        ));
        return Ok(());
    }
    if md.is_file() {
        if let Some(max) = dst.parent().and_then(fsx::max_file_size) {
            if md.len() > max {
                p.err(format!(
                    "{}: too big for the destination filesystem (FAT: 4 GiB per file at most)",
                    src.display()
                ));
                p.unwritten(md.len());
                return Ok(());
            }
        }
    }
    let origin = Origin::of(src, md);
    if !*replace && fsx::exists(dst) && !resolve_existing(&origin, dst, replace, p) {
        return Ok(());
    }
    p.set_current(src);
    // a move within one filesystem renames the file itself (after a conflict was resolved)
    if remove_src {
        match place(src, dst, replace, &origin, p) {
            Ok(true) => {
                p.unwritten(md.len());
                return Ok(());
            }
            Ok(false) => return Ok(()), // skipped (counted by `resolve_existing`)
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {} // copy + delete below
            Err(e) => return Err(e),
        }
    }
    // the data goes to a temporary name first, so a cancelled or failed copy leaves an existing `dst` intact
    if md.file_type().is_symlink() {
        let path = part_path(dst);
        let r = copy_link(src, &path, md, remove_src)
            .and_then(|()| place(&path, dst, replace, &origin, p));
        if !matches!(r, Ok(true)) {
            let _ = fs::remove_file(&path); // skipped after all, or failed
            return r.map(|_| ());
        }
    } else {
        let mut r = fs::File::open(src)?;
        // (an error here keeps the part for the next try)
        let kept = match part {
            Some(k) => k.reopen(&mut r, md)?,
            None => None,
        };
        let w = match kept {
            Some(w) => w,
            None => {
                if let Some(old) = part.take() {
                    old.discard(p);
                }
                let (new, w) = Part::create(part_path(dst), md)?;
                *part = Some(new);
                w
            }
        };
        let Some(this) = part.as_mut() else {
            return Err(io::Error::other("internal error: no copy"));
        };
        this.durable = false;
        // durable before a source is deleted or an old file is dropped
        let sync = remove_src || *replace;
        let placed = copy_data(&r, &w, this, md, p)
            .and_then(|()| finish_file(src, &w, &this.path, md, sync, remove_src))
            .and_then(|()| place(&this.path, dst, replace, &origin, p));
        match placed {
            Ok(true) => *part = None,
            Ok(false) => return Ok(()), // skipped after all
            Err(e) => {
                // A destination that is gone may have lost what it only promised to write. After an error of its own
                // in `finish_file`, this second look could miss it, so that starts again.
                this.durable = this.copied >= WORTH_KEEPING
                    && this.copied < md.len()
                    && p.would_ask(src, &e)
                    && w.sync_all().is_ok();
                return Err(e);
            }
        }
    }
    if remove_src || *replace {
        if let Some(d) = dst.parent() {
            fsx::sync_dir(d);
        }
    }
    // (cancelled while waiting for the disk: both are kept)
    if remove_src && !p.cancelled() {
        // the copy is complete: only this step is tried again
        p.attempt(src, || fs::remove_file(src));
    }
    Ok(())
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
        // A cancel may have come while the disk was busy, perhaps long ago: nothing appears or is replaced after it.
        if p.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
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
                p.unwritten(o.size);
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

/// Copies what is left of `r` to `w`, counting it in `part`.
fn copy_data(
    r: &fs::File,
    w: &fs::File,
    part: &mut Part,
    md: &fs::Metadata,
    p: &Progress,
) -> io::Result<()> {
    let name = p.current.lock().unwrap().clone();
    let slow = p.writeback().target(w, &part.path, &name);
    let r = copy_chunks(r, w, slow.as_ref(), part, md, p);
    if let (Err(_), Some(slow)) = (&r, &slow) {
        // this copy is reported by the caller. No file stays open while the user is asked: the drive may be gone.
        p.writeback().forget(slow);
        p.finish_writeback();
    }
    r
}

/// `slow`: the copy, when it must not get far ahead of the disk.
fn copy_chunks(
    r: &fs::File,
    mut w: &fs::File,
    slow: Option<&Target>,
    part: &mut Part,
    md: &fs::Metadata,
    p: &Progress,
) -> io::Result<()> {
    // between two files `io::copy` lets the kernel move the data (copy_file_range), which can share blocks
    // instead of copying them on btrfs and XFS. Going in chunks keeps progress, pause and cancel working.
    const CHUNK: u64 = 4 << 20;
    loop {
        p.pause_point();
        if p.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        #[cfg(test)]
        tests::break_copy(part.copied)?;
        let n = io::copy(&mut r.take(CHUNK), &mut w)?;
        if n == 0 {
            break;
        }
        if let Some(slow) = slow {
            p.writeback().add(slow, part.copied, n);
        }
        part.copied += n;
        p.bytes_done.fetch_add(n, Relaxed);
        if let Some(slow) = slow {
            p.keep_disk_close(slow)?;
        }
    }
    if part.copied < md.len() {
        return Err(io::Error::other(format!(
            "the file got shorter while it was copied ({} of {} bytes) - not copied",
            part.copied,
            md.len()
        )));
    }
    Ok(())
}

/// Gives the complete copy `w` (at `dst`) what else belongs to a file: owner, attributes, permissions, time.
fn finish_file(
    src: &Path,
    w: &fs::File,
    dst: &Path,
    md: &fs::Metadata,
    sync: bool,
    keep_owner: bool,
) -> io::Result<()> {
    if keep_owner {
        // a move keeps the owner where allowed (as a normal user: at least the group, if we are in it)
        let _ = std::os::unix::fs::fchown(w, Some(md.uid()), Some(md.gid()))
            .or_else(|_| std::os::unix::fs::fchown(w, None, Some(md.gid())));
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
pub(crate) mod tests {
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
    fn missing_target_folders_are_created() {
        for kind in [OpKind::Copy, OpKind::Move] {
            let d = tmp("newdirs");
            setup(&d);
            let go = |from: &str, to: &str| {
                let p = spawn(kind, vec![d.join(from)], Some(d.join(to)), Policy::Skip);
                wait(&p);
                let errors = p.errors.lock().unwrap().clone();
                errors
            };
            assert!(go("src/a.txt", "x/y/a.txt").is_empty(), "{kind:?} a file");
            assert_eq!(fs::read_to_string(d.join("x/y/a.txt")).unwrap(), "hello");
            assert!(go("src/sub", "v/w/sub").is_empty(), "{kind:?} a folder");
            assert_eq!(
                fs::read_to_string(d.join("v/w/sub/b.txt")).unwrap(),
                "world"
            );
            assert_eq!(d.join("src/sub").exists(), kind == OpKind::Copy);
            assert!(!go("src/gone", "q/r/gone").is_empty());
            assert!(
                !d.join("q").exists(),
                "nothing is created for a missing source"
            );
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// `newdir/` is a folder to create, for one file as well as for several.
    #[test]
    fn a_target_with_a_slash_is_a_folder() {
        for kind in [OpKind::Copy, OpKind::Move] {
            let d = tmp("slash");
            setup(&d);
            fs::write(d.join("src/c.txt"), "c").unwrap();
            let go = |from: &[&str], to: &str| {
                let from = from.iter().map(|f| d.join("src").join(f)).collect();
                let p = spawn(kind, from, Some(d.join(to)), Policy::Skip);
                wait(&p);
                let errors = p.errors.lock().unwrap().clone();
                errors
            };
            let text = |f: &str| fs::read_to_string(d.join(f)).unwrap();
            assert_eq!(go(&["a.txt"], "one/new/"), [""; 0], "{kind:?}");
            assert_eq!(text("one/new/a.txt"), "hello");
            fs::write(d.join("src/a.txt"), "hello").unwrap();
            assert_eq!(go(&["a.txt", "c.txt", "sub"], "many/"), [""; 0], "{kind:?}");
            assert_eq!(text("many/c.txt"), "c");
            assert_eq!(text("many/sub/b.txt"), "world");
            // a file is not a folder, whatever is typed after it
            fs::write(d.join("src/a.txt"), "hello").unwrap();
            fs::write(d.join("file"), "keep").unwrap();
            assert!(go(&["a.txt"], "file/")[0].contains("not a directory"));
            // several files go into a folder, also without the slash
            fs::write(d.join("src/c.txt"), "c").unwrap();
            assert!(go(&["a.txt", "c.txt"], "file")[0].contains("not a directory"));
            assert_eq!(go(&["a.txt", "c.txt"], "both"), [""; 0], "{kind:?}");
            assert_eq!(
                (text("both/a.txt"), text("both/c.txt")),
                ("hello".into(), "c".into())
            );
            fs::write(d.join("src/a.txt"), "hello").unwrap();
            assert_eq!(text("file"), "keep");
            assert_eq!(text("src/a.txt"), "hello", "the source stays");
            let _ = fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn a_folder_merges_into_a_symlinked_folder() {
        for kind in [OpKind::Copy, OpKind::Move] {
            let d = tmp("dirlink");
            setup(&d);
            fs::create_dir(d.join("real")).unwrap();
            fs::write(d.join("real/old"), "old").unwrap();
            let link = d.join("dst/src");
            std::os::unix::fs::symlink("../real", &link).unwrap();
            let p = spawn(kind, vec![d.join("src")], Some(d.join("dst")), Policy::Ask);
            let c = loop {
                if let Some(c) = p.conflict.lock().unwrap().clone() {
                    break c;
                }
                assert!(!p.finished.load(Relaxed), "{:?}", p.errors.lock().unwrap());
                std::thread::sleep(Duration::from_millis(5));
            };
            assert!(c.is_dir);
            assert_eq!(c.link_to.as_deref(), Some(Path::new("../real")));
            p.resolve(Decision::Overwrite, false);
            wait(&p);
            assert_eq!(*p.errors.lock().unwrap(), [""; 0]);
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
            assert_eq!(
                fs::read_to_string(d.join("real/sub/b.txt")).unwrap(),
                "world"
            );
            assert_eq!(fs::read_to_string(d.join("real/old")).unwrap(), "old");
            assert_eq!(d.join("src").exists(), kind == OpKind::Copy);
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// The link leads back to the source, or into it: nothing is lost and it does not go on forever.
    #[test]
    fn a_symlink_back_to_the_source_is_harmless() {
        for kind in [OpKind::Copy, OpKind::Move] {
            for to in ["../src", "../src/sub"] {
                let d = tmp("linkback");
                setup(&d);
                std::os::unix::fs::symlink(to, d.join("dst/src")).unwrap();
                let p = spawn(
                    kind,
                    vec![d.join("src")],
                    Some(d.join("dst")),
                    Policy::Overwrite,
                );
                wait(&p);
                let text = |f: &str| fs::read_to_string(d.join(f)).unwrap_or_default();
                assert_eq!(text("src/sub/b.txt"), "world", "{kind:?} {to}");
                let a = text("src/a.txt") + &text("src/sub/a.txt");
                assert!(a.contains("hello"), "{kind:?} {to}");
                assert!(!d.join("src/sub/sub").exists(), "{kind:?} {to}");
                let _ = fs::remove_dir_all(&d);
            }
        }
    }

    #[test]
    fn numbered_names() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp("numbered");
        let name = |n: &[u8], is_dir| {
            let p = unique_name(&d.join(std::ffi::OsStr::from_bytes(n)), is_dir);
            p.file_name().unwrap().as_bytes().to_vec()
        };
        assert_eq!(name(b"a.txt", false), b"a (1).txt");
        fs::write(d.join("a (1).txt"), "").unwrap();
        assert_eq!(name(b"a.txt", false), b"a (2).txt");
        assert_eq!(name(b".hidden", false), b".hidden (1)");
        assert_eq!(name(b"my.app v1.2", true), b"my.app v1.2 (1)");
        assert_eq!(name(b"b\xff.txt", false), b"b\xff (1).txt", "exact bytes");
        // a folder that exists is suggested like that too
        fs::create_dir_all(d.join("v1.2")).unwrap();
        fs::create_dir_all(d.join("to/v1.2")).unwrap();
        let p = Progress::new(Policy::Ask);
        *p.dir_policy.lock().unwrap() = DirPolicy::Rename;
        run(OpKind::Copy, &[d.join("v1.2")], Some(&d.join("to")), &p);
        assert!(d.join("to/v1.2 (1)").is_dir());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_copied_symlink_keeps_its_time() {
        let d = tmp("linktime");
        setup(&d);
        let link = d.join("src/link");
        std::os::unix::fs::symlink("a.txt", &link).unwrap();
        let times = [(1_000_000_000, 5000), (-3, 250_000_000), (-3, 0)];
        let time = |(secs, nanos): (i64, u32)| {
            std::time::UNIX_EPOCH - Duration::from_secs(10)
                + Duration::new((secs + 10) as u64, nanos)
        };
        for t in times {
            fsx::set_link_time(&link, time(t)).unwrap();
            let md = fs::symlink_metadata(&link).unwrap();
            assert_eq!((md.mtime(), md.mtime_nsec()), (t.0, t.1.into()));
        }
        fsx::set_link_time(&link, time(times[0])).unwrap();
        let p = spawn(
            OpKind::Copy,
            vec![d.join("src")],
            Some(d.join("dst")),
            Policy::Ask,
        );
        wait(&p);
        let md = fs::symlink_metadata(d.join("dst/src/link")).unwrap();
        assert!(md.is_symlink());
        assert_eq!((md.mtime(), md.mtime_nsec()), (1_000_000_000, 5000));
        let target = fs::metadata(d.join("src/a.txt")).unwrap();
        assert_ne!(target.mtime(), 1_000_000_000, "the target is left alone");
        let _ = fs::remove_dir_all(&d);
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

    /// Too little space is a question: "no" copies nothing, "yes" goes on.
    #[test]
    fn asks_when_space_looks_short() {
        let d = tmp("askspace");
        fs::create_dir(d.join("dst")).unwrap();
        let (free, _) = crate::entry::disk_space(&d).unwrap();
        // sparse: takes no space itself
        let big = fs::File::create(d.join("big")).unwrap();
        big.set_len(free + (1 << 40)).unwrap();
        for go_on in [false, true] {
            let p = spawn(
                OpKind::Copy,
                vec![d.join("big")],
                Some(d.join("dst")),
                Policy::Ask,
            );
            while !p.waiting_for_user() {
                assert!(!p.finished.load(Relaxed), "{:?}", p.errors.lock().unwrap());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(p.no_space.lock().unwrap().unwrap().needed > free);
            assert_eq!(fs::read_dir(d.join("dst")).unwrap().count(), 0);
            if go_on {
                p.continue_anyway();
                while p.bytes_done.load(Relaxed) == 0 {
                    assert!(!p.finished.load(Relaxed), "{:?}", p.errors.lock().unwrap());
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            p.cancel.store(true, Relaxed);
            wait(&p);
            assert!(!p.waiting_for_user());
            assert_eq!(*p.errors.lock().unwrap(), [""; 0]);
            assert_eq!(fs::read_dir(d.join("dst")).unwrap().count(), 0);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// /proc reports a size of 0, like some FUSE filesystems: that is "unknown", not "full".
    #[test]
    fn a_filesystem_without_a_size_is_not_full() {
        let proc = Path::new("/proc");
        assert_eq!(crate::entry::disk_space(proc), None);
        assert!(check_space(OpKind::Copy, &["/etc".into()], &[10], proc).is_ok());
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
        let (mut part, w) = Part::create(d.join("out"), &before).unwrap();
        let r = fs::File::open(d.join("small")).unwrap();
        let e = copy_data(&r, &w, &mut part, &before, &p).unwrap_err();
        assert!(e.to_string().contains("shorter"), "{e}");
        let _ = fs::remove_dir_all(&d);
    }

    /// A worker may come back from a slow disk long after the cancel: it must not finish the job then.
    #[test]
    fn nothing_is_put_in_place_after_a_cancel() {
        let d = tmp("latecancel");
        fs::write(d.join("part"), "new").unwrap();
        fs::write(d.join("old"), "old").unwrap();
        let part = d.join("part");
        let md = fs::metadata(&part).unwrap();
        let p = Progress::new(Policy::Overwrite);
        p.cancel.store(true, Relaxed);
        for (name, mut replace) in [("old", true), ("free", false)] {
            let o = Origin::of(&part, &md);
            place(&part, &mut d.join(name), &mut replace, &o, &p).unwrap_err();
        }
        assert_eq!(fs::read_to_string(d.join("old")).unwrap(), "old");
        assert!(!d.join("free").exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// On a USB drive little may wait to be written, for big files as for many small ones, and nothing in the end.
    #[test]
    fn a_copy_to_usb_stays_close_to_the_disk() {
        let d = tmp("usb");
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("dst")).unwrap();
        let big: Vec<u8> = (0..50u32 << 20).map(|i| (i >> 12) as u8).collect();
        fs::write(d.join("src/big"), &big).unwrap();
        for i in 0..100 {
            fs::write(d.join(format!("src/{i}")), i.to_string()).unwrap();
        }
        let p = Progress::new(Policy::Skip);
        p.writeback().pretend_usb(&d);
        for e in fs::read_dir(d.join("src")).unwrap().flatten() {
            let (src, dst) = (e.path(), d.join("dst").join(e.file_name()));
            copy_entry(&src, &dst, &e.metadata().unwrap(), false, &p);
            assert!(!p.writeback().is_empty(), "the limit is not in use");
            assert!(!p.writeback().is_full());
        }
        p.finish_writeback();
        assert!(p.writeback().is_empty());
        assert!(p.errors.lock().unwrap().is_empty());
        assert!(fs::read(d.join("dst/big")).unwrap() == big);
        for i in 0..100 {
            let copy = fs::read_to_string(d.join(format!("dst/{i}"))).unwrap();
            assert_eq!(copy, i.to_string());
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// A failed copy leaves no file open: the drive may have been pulled out.
    #[test]
    fn a_failed_copy_to_usb_waits_for_nothing() {
        let d = tmp("usbfail");
        fs::write(d.join("small"), "abc").unwrap();
        fs::write(d.join("big"), "abcdefgh").unwrap();
        let before = fs::metadata(d.join("big")).unwrap();
        let p = Progress::new(Policy::Skip);
        p.writeback().pretend_usb(&d);
        let (mut part, w) = Part::create(d.join("out"), &before).unwrap();
        let r = fs::File::open(d.join("small")).unwrap();
        copy_data(&r, &w, &mut part, &before, &p).unwrap_err();
        assert!(p.writeback().is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn extended_attributes_are_copied() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp("xattr");
        setup(&d);
        let c = std::ffi::CString::new(d.join("src/a.txt").as_os_str().as_bytes()).unwrap();
        let name = c"user.wincom";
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

    /// Waits for the question about a failure.
    pub(crate) fn failure(p: &Progress) -> Failure {
        loop {
            if let Some(f) = p.failure.lock().unwrap().clone() {
                return f;
            }
            assert!(!p.finished.load(Relaxed), "{:?}", p.errors.lock().unwrap());
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn answer_failure(p: &Progress, a: OnFailure) {
        p.answer_failure(a);
        // until it is taken, or the next question would look like this one
        while !p.finished.load(Relaxed) && p.failure_answer.lock().unwrap().is_some() {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    fn chmod(p: &Path, mode: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_failed_file_can_be_tried_again() {
        for kind in [OpKind::Copy, OpKind::Move] {
            let d = tmp("retry");
            fs::create_dir_all(d.join("src")).unwrap();
            fs::create_dir_all(d.join("dst/src")).unwrap();
            for n in ["a", "b", "c", "d"] {
                fs::write(d.join("src").join(n), "12345").unwrap();
                // (asked about first: the answer must last until the retry)
                fs::write(d.join("dst/src").join(n), "old").unwrap();
            }
            let locked = |mode| {
                if kind == OpKind::Move {
                    chmod(&d.join("dst/src"), if mode == 0 { 0o555 } else { 0o755 });
                } else {
                    for n in ["a", "b", "c", "d"] {
                        chmod(&d.join("src").join(n), mode);
                    }
                }
            };
            locked(0);
            let p = Arc::new(Progress::interactive());
            *p.policy.lock().unwrap() = Policy::Overwrite;
            *p.dir_policy.lock().unwrap() = DirPolicy::Merge;
            spawn_with(p.clone(), kind, vec![d.join("src")], Some(d.join("dst")));
            let first = failure(&p);
            assert!(first.error.contains("denied"), "{first:?}");
            answer_failure(&p, OnFailure::Retry);
            assert_eq!(failure(&p).path, first.path, "still locked: asked again");
            answer_failure(&p, OnFailure::Skip);
            let second = failure(&p);
            assert_ne!(second.path, first.path);
            locked(0o644);
            answer_failure(&p, OnFailure::Retry);
            wait(&p);
            let errors = p.errors.lock().unwrap().clone();
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].starts_with(&first.path.display().to_string()));
            let there = |n: &Path| fs::read_to_string(d.join("dst/src").join(n)).unwrap();
            for n in ["a", "b", "c", "d"].map(Path::new) {
                let skipped = first.path.file_name() == Some(n.as_os_str());
                assert_eq!(there(n), if skipped { "old" } else { "12345" }, "{n:?}");
                let gone = kind == OpKind::Move && !skipped;
                assert_eq!(d.join("src").join(n).exists(), !gone);
            }
            assert_eq!(
                fs::read_dir(d.join("dst/src")).unwrap().count(),
                4,
                "no part files"
            );
            assert_eq!(p.bytes_done.load(Relaxed), 20);
            let written = if kind == OpKind::Copy { 15 } else { 0 }; // the move only renames
            assert_eq!(p.bytes_written(), written, "{kind:?}");
            let _ = fs::remove_dir_all(&d);
        }
    }

    thread_local! {
        /// (fail once when this much is copied, where the copies started)
        static BREAK: std::cell::RefCell<(Option<u64>, Vec<u64>)> = const { std::cell::RefCell::new((None, vec![])) };
    }

    thread_local! {
        /// fail once after this many names
        static BREAK_LISTING: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn break_listing(read: usize) -> io::Result<()> {
        if BREAK_LISTING.get().is_some_and(|n| read >= n) {
            BREAK_LISTING.set(None);
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        Ok(())
    }

    /// Runs `what` on this thread; the first folder it lists fails after `names` names, and the question is answered
    /// with `answer`. Returns the errors.
    pub(crate) fn with_broken_listing(
        names: usize,
        answer: OnFailure,
        what: impl FnOnce(&Progress),
    ) -> Vec<String> {
        let p = Progress::interactive();
        BREAK_LISTING.set(Some(names));
        std::thread::scope(|s| {
            s.spawn(|| {
                failure(&p);
                p.answer_failure(answer);
            });
            what(&p);
        });
        let errors = p.errors.lock().unwrap().clone();
        errors
    }

    #[test]
    fn a_folder_that_stops_being_readable_can_be_tried_again() {
        for (remove_src, answer) in [
            (false, OnFailure::Retry),
            (true, OnFailure::Retry),
            (false, OnFailure::Skip),
            (true, OnFailure::Skip),
        ] {
            let d = tmp("listing");
            let (src, dst) = (d.join("src"), d.join("dst"));
            fs::create_dir(&src).unwrap();
            for n in ["a", "b", "c", "d"] {
                fs::write(src.join(n), n).unwrap();
            }
            let errors = with_broken_listing(2, answer, |p| {
                copy_tree(&src, &dst, remove_src, p, &mut Walk::default())
            });
            let count = |d: &Path| fs::read_dir(d).map_or(0, |rd| rd.count());
            if answer == OnFailure::Retry {
                assert_eq!(errors, [""; 0]);
                assert_eq!(count(&dst), 4);
                assert_eq!(src.exists(), !remove_src);
            } else {
                assert!(
                    errors.len() == 1 && errors[0].contains("some items"),
                    "{errors:?}"
                );
                assert_eq!(count(&dst), 2, "what could be read");
                assert_eq!(count(&src), if remove_src { 2 } else { 4 });
            }
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// Lets a copy on this thread fail like a broken drive.
    pub(super) fn break_copy(copied: u64) -> io::Result<()> {
        BREAK.with_borrow_mut(|(at, seen)| {
            seen.push(copied);
            if at.is_some_and(|n| copied >= n) {
                *at = None;
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            Ok(())
        })
    }

    /// Copies a 20 MB file that fails at `fail_at`; `during` runs before the answer. Returns whether the next try went
    /// on where it stopped.
    fn broken_copy(
        d: &Path,
        fail_at: u64,
        answer: OnFailure,
        during: impl FnOnce(&Path) + Send,
    ) -> (bool, Arc<Progress>) {
        let (src, dst) = (d.join("big"), d.join("dst/big"));
        let data: Vec<u8> = (0..20u32 << 20).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &data).unwrap();
        let _ = fs::remove_dir_all(d.join("dst"));
        fs::create_dir(d.join("dst")).unwrap();
        fs::write(&dst, "old").unwrap();
        let p = Arc::new(Progress::interactive());
        *p.policy.lock().unwrap() = Policy::Overwrite;
        BREAK.set((Some(fail_at), vec![]));
        std::thread::scope(|s| {
            s.spawn(|| {
                failure(&p);
                let part = fs::read_dir(d.join("dst"))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|f| *f != dst);
                assert_eq!(fs::read_to_string(&dst).unwrap(), "old");
                during(&part.unwrap());
                p.answer_failure(answer);
            });
            copy_entry(&src, &dst, &fs::symlink_metadata(&src).unwrap(), false, &p);
        });
        let starts = BREAK.with_borrow(|(_, seen)| seen.iter().filter(|n| **n == 0).count());
        let names = fs::read_dir(d.join("dst")).unwrap().count();
        assert_eq!(names, 1, "no part file");
        if answer == OnFailure::Retry {
            assert!(fs::read(&dst).unwrap() == fs::read(&src).unwrap());
            assert_eq!(p.bytes_written(), 20 << 20);
            let time = |f: &Path| fs::metadata(f).unwrap().modified().unwrap();
            assert_eq!(time(&dst), time(&src));
        }
        assert_eq!(p.bytes_done.load(Relaxed), 20 << 20);
        (starts == 1, p)
    }

    #[test]
    fn a_big_copy_goes_on_where_it_failed() {
        let d = tmp("goon");
        let retry = OnFailure::Retry;
        assert!(broken_copy(&d, 12 << 20, retry, |_| {}).0);
        // more was written than counted, even more than the whole file
        let more = |part: &Path| {
            let mut f = fs::File::options().append(true).open(part).unwrap();
            io::Write::write_all(&mut f, &[1; 9 << 20]).unwrap();
        };
        assert!(broken_copy(&d, 12 << 20, retry, more).0);
        assert!(
            !broken_copy(&d, 4 << 20, retry, |_| {}).0,
            "too small to keep"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_big_copy_starts_again_when_it_cannot_go_on() {
        let d = tmp("goon_not");
        let retry = OnFailure::Retry;
        let src = d.join("big");
        // the source is another file now, of the same size
        // (only at its start, where comparing the end does not show it)
        let changed = |_: &Path| {
            let mut f = fs::File::options().write(true).open(&src).unwrap();
            io::Write::write_all(&mut f, b"another").unwrap();
        };
        assert!(!broken_copy(&d, 12 << 20, retry, changed).0);
        let cut = |part: &Path| {
            let f = fs::File::options().write(true).open(part).unwrap();
            f.set_len(10 << 20).unwrap();
        };
        assert!(!broken_copy(&d, 12 << 20, retry, cut).0);
        let spoilt = |part: &Path| {
            cut(part);
            let f = fs::File::options().write(true).open(part).unwrap();
            f.set_len(12 << 20).unwrap(); // zeros at the end
        };
        assert!(!broken_copy(&d, 12 << 20, retry, spoilt).0);
        assert!(!broken_copy(&d, 12 << 20, retry, |part| fs::remove_file(part).unwrap()).0);
        // given up: the old file stays
        let (_, p) = broken_copy(&d, 12 << 20, OnFailure::Skip, |_| {});
        assert_eq!(fs::read_to_string(d.join("dst/big")).unwrap(), "old");
        assert_eq!(p.bytes_written(), 0);
        assert_eq!(p.errors.lock().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn skip_all_and_cancel_end_the_questions() {
        let d = tmp("skipall");
        fs::create_dir_all(d.join("src")).unwrap();
        for n in ["a", "b", "c"] {
            fs::write(d.join("src").join(n), "x").unwrap();
            chmod(&d.join("src").join(n), 0);
        }
        for (cancel, errors) in [(false, 3), (true, 0)] {
            let p = Arc::new(Progress::interactive());
            let dst = d.join(format!("dst{cancel}"));
            spawn_with(p.clone(), OpKind::Copy, vec![d.join("src")], Some(dst));
            failure(&p);
            if cancel {
                p.cancel.store(true, Relaxed);
            } else {
                p.answer_failure(OnFailure::SkipAll);
            }
            wait(&p);
            assert!(!p.waiting_for_user());
            assert_eq!(p.errors.lock().unwrap().len(), errors);
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn only_asks_when_trying_again_can_help() {
        let e = io::Error::from_raw_os_error;
        for n in [
            libc::EIO,
            libc::ENOSPC,
            libc::EACCES,
            libc::ENOENT,
            libc::ENODEV,
        ] {
            assert!(worth_retrying(&e(n)), "{}", e(n));
        }
        for n in [libc::EINVAL, libc::EPERM, libc::ENAMETOOLONG] {
            assert!(!worth_retrying(&e(n)), "{}", e(n));
        }
        assert!(!worth_retrying(&io::Error::other("damaged")));
        let d = tmp("deleted");
        assert!(deleted(&d.join("file")));
        assert!(!deleted(&d.join("drive/file")), "the drive may come back");
        assert!(!deleted(&d));
        let _ = fs::remove_dir_all(&d);
    }

    /// The question comes before anything is copied; then the good names are copied, the bad ones reported.
    #[test]
    fn names_fat_cannot_store_are_asked_about_first() {
        let d = tmp("dos");
        let src = d.join("src");
        fs::create_dir_all(src.join("what?/in")).unwrap();
        for n in ["ok", "a:b", "what?/in/x"] {
            fs::write(src.join(n), "x").unwrap();
        }
        let dst = d.join(fsx::PRETEND_FAT);
        fs::create_dir(&dst).unwrap();
        for go_on in [false, true] {
            let p = Arc::new(Progress::interactive());
            spawn_with(
                p.clone(),
                OpKind::Copy,
                vec![src.clone()],
                Some(dst.clone()),
            );
            let mut names = loop {
                if let Some(n) = p.bad_names.lock().unwrap().clone() {
                    break n.to_vec();
                }
                assert!(!p.finished.load(Relaxed), "{:?}", p.errors.lock().unwrap());
                std::thread::sleep(Duration::from_millis(2));
            };
            names.sort();
            assert_eq!(names, [src.join("a:b"), src.join("what?")]);
            assert_eq!(fs::read_dir(&dst).unwrap().count(), 0);
            if go_on {
                p.continue_anyway();
            } else {
                p.cancel.store(true, Relaxed);
            }
            wait(&p);
            let errors = p.errors.lock().unwrap().clone();
            assert_eq!(errors.len(), if go_on { 2 } else { 0 }, "{errors:?}");
            assert!(errors.iter().all(|e| e.contains("FAT")), "{errors:?}");
            assert_eq!(dst.join("src/ok").exists(), go_on);
        }
        assert_eq!(fs::read_dir(dst.join("src")).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn overwrites_by_size() {
        let d = tmp("bysize");
        fs::create_dir_all(d.join("src")).unwrap();
        for (n, s) in [("big", "12345"), ("same", "123"), ("small", "1")] {
            fs::write(d.join("src").join(n), s).unwrap();
        }
        std::os::unix::fs::symlink("a-long-target", d.join("src/link")).unwrap();
        let replaced = |policy: Option<Policy>, answer: Decision| {
            let dst = d.join("dst");
            let _ = fs::remove_dir_all(&dst);
            fs::create_dir(&dst).unwrap();
            let names = ["big", "link", "same", "small"];
            for n in names {
                fs::write(dst.join(n), "old").unwrap();
            }
            let from = names.map(|n| d.join("src").join(n)).to_vec();
            let p = spawn(
                OpKind::Copy,
                from,
                Some(dst.clone()),
                policy.unwrap_or(Policy::Ask),
            );
            if policy.is_none() {
                while p.conflict.lock().unwrap().is_none() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                p.resolve(answer, true); // for all files
            }
            wait(&p);
            assert_eq!(*p.errors.lock().unwrap(), [""; 0]);
            assert_eq!(p.skipped.load(Relaxed), 3);
            let changed = |n: &&str| {
                let is_link = dst.join(n).is_symlink();
                is_link || fs::read_to_string(dst.join(n)).unwrap() != "old"
            };
            // (contents of the same size differ too: "123")
            names.into_iter().filter(changed).collect::<Vec<_>>()
        };
        for policy in [Some(Policy::Larger), None] {
            assert_eq!(replaced(policy, Decision::Larger), ["big"]);
        }
        for policy in [Some(Policy::Smaller), None] {
            assert_eq!(replaced(policy, Decision::Smaller), ["small"]);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// When the trash does not work, the user decides; only a "yes" deletes, and only what the question was about.
    /// In a child process, like the next test.
    #[test]
    fn asks_to_delete_what_the_trash_refuses() {
        if let Some(dir) = std::env::var_os("WINCOM_NO_TRASH_TEST_DIR") {
            let d = PathBuf::from(dir);
            let from = ["src/a.txt", "src/sub", "src/gone", "src/new"].map(|n| d.join(n));
            let start = |policy| spawn(OpKind::Trash, from.to_vec(), None, policy);
            let ask = |p: &Progress| loop {
                if let Some(items) = p.trash_failed.lock().unwrap().clone() {
                    assert_eq!(items.len(), 3, "not the missing one");
                    return;
                }
                assert!(!p.finished.load(Relaxed), "{:?}", p.errors.lock().unwrap());
                std::thread::sleep(Duration::from_millis(2));
            };
            let kept = |p: &Progress| {
                wait(p);
                assert!(!p.waiting_for_user());
                assert_eq!(p.errors.lock().unwrap().len(), 4);
                assert!(from.iter().all(|f| f.exists() || f.ends_with("gone")));
            };
            kept(&start(Policy::Skip)); // nobody to ask
            let p = start(Policy::Ask);
            ask(&p);
            p.answer_trash(false);
            kept(&p);
            let p = start(Policy::Ask);
            ask(&p);
            p.cancel.store(true, Relaxed);
            kept(&p);
            let p = start(Policy::Ask);
            ask(&p);
            // (the old file stays, so that its inode is not used again)
            fs::rename(&from[3], d.join("src/old")).unwrap();
            fs::write(&from[3], "another file").unwrap();
            p.answer_trash(true);
            wait(&p);
            assert!(!from[0].exists() && !from[1].exists());
            assert!(from[3].exists() && d.join("src/old").exists());
            assert_eq!(p.errors.lock().unwrap().len(), 2);
            return;
        }
        let d = tmp("no_trash");
        fs::create_dir_all(d.join("src/sub/deep")).unwrap();
        for n in ["src/a.txt", "src/sub/deep/b", "src/new", "file"] {
            fs::write(d.join(n), "x").unwrap();
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ops::tests::asks_to_delete_what_the_trash_refuses",
                "--nocapture",
            ])
            .env("WINCOM_NO_TRASH_TEST_DIR", &d)
            .env("XDG_DATA_HOME", d.join("file/data")) // cannot be created
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = fs::remove_dir_all(&d);
    }

    /// Trash goes to the freedesktop trash (pointed at a temporary one here) and keeps the data.
    /// Runs in a child process: changing the environment while other test threads read it is unsafe.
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
