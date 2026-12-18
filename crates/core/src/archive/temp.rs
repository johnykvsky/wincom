//! Private temporary copies of files inside archives, for viewing, editing and opening them (F3 / F4 / Enter).
//!
//! Each running wincom keeps its copies in its own folder `wincom-tmp-<pid>` (mode 0700, checked to be a real
//! folder of this user - never a symlink planted by someone else), under `$XDG_RUNTIME_DIR` (memory, private,
//! cleared at logout) when the file fits there comfortably, else under the user's cache folder on disk. Each copy
//! gets a numbered subfolder, so the file keeps its own name (applications pick their type by it). Everything is
//! removed by [`Temp::cleanup`] on exit; folders left by a wincom that crashed are removed by [`clean_stale`].
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const PREFIX: &str = "wincom-tmp-";

/// The folders that may hold temporary copies: memory first, then disk.
#[cfg(not(target_os = "macos"))]
fn bases() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(r) = std::env::var_os("XDG_RUNTIME_DIR").filter(|r| !r.is_empty()) {
        v.push(PathBuf::from(r));
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")));
    if let Some(c) = cache {
        v.push(c.join("wincom"));
    }
    v.push(std::env::temp_dir());
    v
}

/// macOS: `$TMPDIR` is a private per-user folder cleared at reboot (the XDG_RUNTIME_DIR analog);
/// `~/Library/Caches/wincom` holds bigger copies.
#[cfg(target_os = "macos")]
fn bases() -> Vec<PathBuf> {
    let mut v = vec![std::env::temp_dir()];
    if let Some(c) = dirs::cache_dir() {
        v.push(c.join("wincom"));
    }
    v
}

/// Is `p` a real folder (not a symlink) of this user that nobody else can enter?
fn private_dir(p: &Path) -> bool {
    fs::symlink_metadata(p)
        .is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0)
}

/// Creates `p` with mode 0700, or accepts it when it already is a private folder of this user.
fn make_private_dir(p: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && private_dir(p) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(io::Error::other(format!(
            "{}: exists and is not a private folder of this user",
            p.display()
        ))),
        Err(e) => Err(e),
    }
}

/// The temporary copies of this process.
#[derive(Default)]
pub struct Temp {
    /// session folders created so far (one per base)
    dirs: Vec<PathBuf>,
    next: u64,
}

impl Temp {
    /// A new empty private folder for one copy of `size` bytes. Memory (`$XDG_RUNTIME_DIR`) is used only while
    /// the copy takes at most a quarter of its free space; bigger files go to disk.
    pub fn slot(&mut self, size: u64) -> io::Result<PathBuf> {
        let mut last = io::Error::other("no folder for temporary files");
        for base in bases() {
            if !base.is_dir() && fs::create_dir_all(&base).is_err() {
                continue;
            }
            if let Some((free, _)) = crate::entry::disk_space(&base) {
                if size > free / 4 {
                    continue;
                }
            }
            let session = base.join(format!("{PREFIX}{}", std::process::id()));
            if let Err(e) = make_private_dir(&session) {
                last = e;
                continue;
            }
            if !self.dirs.contains(&session) {
                self.dirs.push(session.clone());
            }
            self.next += 1;
            let slot = session.join(self.next.to_string());
            match make_private_dir(&slot) {
                Ok(()) => return Ok(slot),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Removes every copy of this process.
    pub fn cleanup(&mut self) {
        for d in self.dirs.drain(..) {
            remove_private(&d);
        }
    }
}

fn remove_private(d: &Path) {
    if private_dir(d) {
        // make read-only copies (F4) and folders removable first; remove_dir_all never follows symlinks
        fn writable(p: &Path) {
            if let Ok(m) = fs::symlink_metadata(p) {
                if m.is_dir() {
                    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o700));
                    if let Ok(rd) = fs::read_dir(p) {
                        rd.flatten().for_each(|e| writable(&e.path()));
                    }
                }
            }
        }
        writable(d);
        let _ = fs::remove_dir_all(d);
    }
}

/// A private folder for one job (7z unpacks a RAR there before wincom places the files); removed when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        remove_private(&self.0);
    }
}

/// A new [`Scratch`] folder with room for `size` bytes (memory while that is at most a quarter of it, else disk).
pub fn scratch(size: u64) -> io::Result<Scratch> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut last = io::Error::other("no folder for temporary files");
    for base in bases() {
        if !base.is_dir() && fs::create_dir_all(&base).is_err() {
            continue;
        }
        if crate::entry::disk_space(&base).is_some_and(|(free, _)| size > free / 4) {
            continue;
        }
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = base.join(format!("{PREFIX}{}-{n}", std::process::id()));
        match make_private_dir(&d) {
            Ok(()) => return Ok(Scratch(d)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Does a process with this id exist? `kill(pid, 0)` checks without sending a signal: it fails with
/// `ESRCH` when there is no such process and `EPERM` when it exists but belongs to someone else.
/// (Not `/proc/<pid>`: macOS has no `/proc`, so every other wincom would look dead.)
fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Removes temporary folders left by wincom processes that no longer run (a crash, a power cut).
pub fn clean_stale() {
    for base in bases() {
        let Ok(rd) = fs::read_dir(&base) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|n| n.strip_prefix(PREFIX))
                // `<pid>` (copies) or `<pid>-<n>` (scratch folders)
                .and_then(|p| p.split('-').next()?.parse::<u32>().ok())
            else {
                continue;
            };
            if pid != std::process::id() && !process_alive(pid) {
                remove_private(&e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_alive_without_proc() {
        assert!(process_alive(std::process::id()));
        assert!(
            process_alive(1),
            "init/launchd runs as root: EPERM still means alive"
        );
        // spawn and reap a child: its pid is then free
        let mut c = std::process::Command::new("true").spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        assert!(!process_alive(pid));
    }

    #[test]
    fn slots_are_private_and_removed() {
        let mut t = Temp::default();
        let a = t.slot(10).unwrap();
        let b = t.slot(10).unwrap();
        assert_ne!(a, b);
        for s in [&a, &b] {
            assert!(private_dir(s) && private_dir(s.parent().unwrap()));
        }
        // a read-only copy inside a read-only folder is still removed
        fs::write(a.join("x.txt"), "x").unwrap();
        fs::set_permissions(a.join("x.txt"), fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&a, fs::Permissions::from_mode(0o500)).unwrap();
        let session = a.parent().unwrap().to_path_buf();
        t.cleanup();
        assert!(!session.exists());
    }

    #[test]
    fn a_foreign_or_symlinked_folder_is_refused() {
        let d = crate::archive::testdata::tmp("temp_foreign");
        let open = d.join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(make_private_dir(&open).is_err(), "readable by others");
        let link = d.join("link");
        std::os::unix::fs::symlink(&open, &link).unwrap();
        assert!(make_private_dir(&link).is_err(), "a symlink is never used");
        let ok = d.join("ok");
        make_private_dir(&ok).unwrap();
        assert_eq!(fs::metadata(&ok).unwrap().mode() & 0o777, 0o700);
        make_private_dir(&ok).unwrap(); // existing and private: fine
        let _ = fs::remove_dir_all(&d);
    }
}
