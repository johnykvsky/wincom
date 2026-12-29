//! Safe filesystem primitives: renames that never replace, name checks, atomic writes, filesystem quirks.
use std::ffi::{CString, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Longest file name (bytes) on the Linux filesystems we care about.
pub const NAME_MAX: usize = 255;

fn cstr(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
}

/// True when something (file, folder, symlink - even a dangling one) is at `p`. Never follows links.
pub fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn rename_noreplace_native(from: &Path, to: &Path) -> io::Result<()> {
    let (a, b) = (cstr(from)?, cstr(to)?);
    // a raw syscall: the libc wrapper is missing on musl
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Renames `from` to `to`, failing with `AlreadyExists` instead of replacing anything at `to`.
///
/// Uses `renameat2(RENAME_NOREPLACE)`, which is atomic: there is no window in which another program (or another
/// of our own operations) could create `to` and then lose it. On a filesystem without it, a non-directory is
/// moved with `link` + `unlink` (also atomic); only where neither works is it an exists-check followed by `rename`.
/// On a case-insensitive filesystem a name that differs only by case counts as existing.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    noreplace_impl(from, to, true, true)
}

/// `kernel` / `links` switch the first two strategies off, so tests can reach the fallbacks.
fn noreplace_impl(from: &Path, to: &Path, kernel: bool, links: bool) -> io::Result<()> {
    if kernel {
        match rename_noreplace_native(from, to) {
            Ok(()) => return Ok(()),
            // filesystem does not support atomic no-replace rename: fall through to the fallbacks
            Err(e)
                if !matches!(
                    e.raw_os_error(),
                    Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::ENOTSUP)
                ) =>
            {
                return Err(e)
            }
            Err(_) => {}
        }
    }
    let md = std::fs::symlink_metadata(from)?;
    if links && !md.is_dir() {
        match std::fs::hard_link(from, to) {
            Ok(()) => {
                return std::fs::remove_file(from).inspect_err(|_| {
                    let _ = std::fs::remove_file(to);
                })
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {} // no hard links here (FAT, some FUSE): last resort below
        }
    }
    if exists(to) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    std::fs::rename(from, to)
}

/// Sets the modification time of `path` itself, not of what a symlink points to.
pub fn set_link_time(path: &Path, time: std::time::SystemTime) -> io::Result<()> {
    let c = cstr(path)?;
    let (secs, nanos) = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        // before 1970: whole seconds down, the rest up
        Err(e) => {
            let d = e.duration();
            let up = (1_000_000_000 - d.subsec_nanos()) % 1_000_000_000;
            (-(d.as_secs() as i64) - i64::from(up > 0), up)
        }
    };
    let mut t: [libc::timespec; 2] = unsafe { std::mem::zeroed() };
    t[0].tv_nsec = libc::UTIME_OMIT; // access time
    t[1].tv_sec = secs as _;
    t[1].tv_nsec = nanos as _;
    // SAFETY: `c` is NUL-terminated and `t` holds the two times the call reads
    let r = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c.as_ptr(),
            t.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Same file (device + inode), without following symlinks.
pub fn same_inode(a: &Path, b: &Path) -> bool {
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// Renames a file to a name that differs only by case, on a filesystem that sees both names as one file
/// (FAT, exFAT, casefolded ext4): goes through a temporary name, like Double Commander does.
pub fn rename_case_only(from: &Path, to: &Path) -> io::Result<()> {
    let tmp = from.with_file_name(format!(
        ".wincom_case_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    rename_noreplace(from, &tmp)?;
    if let Err(e) = rename_noreplace(&tmp, to) {
        let _ = rename_noreplace(&tmp, from);
        return Err(e);
    }
    Ok(())
}

/// Why `name` cannot be a single file name, or `None` when it can.
pub fn invalid_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("empty name")
    } else if name == "." || name == ".." {
        Some("invalid name")
    } else if name.contains('/') {
        Some("name contains '/'")
    } else if name.contains('\0') {
        Some("name contains a NUL character")
    } else if name.len() > NAME_MAX {
        Some("name is too long (more than 255 bytes)")
    } else {
        None
    }
}

/// Does the filesystem holding `dir` treat names that differ only by case as the same file?
/// Probes an existing entry (`sample`, a name in `dir` that contains letters); `None` = cannot tell.
pub fn case_insensitive_with(dir: &Path, sample: &str) -> Option<bool> {
    let flipped: String = sample
        .chars()
        .map(|c| {
            if c.is_lowercase() {
                c.to_uppercase().next().unwrap_or(c)
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        })
        .collect();
    if flipped == sample {
        return None;
    }
    Some(same_inode(&dir.join(sample), &dir.join(flipped)))
}

const MSDOS_SUPER_MAGIC: i64 = 0x4d44;

/// Filesystem type magic of the filesystem holding `p` (`statfs.f_type` on Linux).
pub fn fs_type(p: &Path) -> Option<i64> {
    let c = cstr(p).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_type as i64)
}

const EXFAT_SUPER_MAGIC: i64 = 0x2011_BAB0;

/// A folder with this name counts as FAT in tests, which cannot mount one.
#[cfg(test)]
pub const PRETEND_FAT: &str = "pretend_fat";

/// Is `dir` on a FAT or exFAT drive, which cannot store every name?
pub fn has_dos_names(dir: &Path) -> bool {
    #[cfg(test)]
    if dir.ends_with(PRETEND_FAT) {
        return true;
    }
    matches!(fs_type(dir), Some(MSDOS_SUPER_MAGIC | EXFAT_SUPER_MAGIC))
}

pub const DOS_NAME_PROBLEM: &str =
    "FAT and exFAT drives cannot store a name with \\ : * ? \" < > | or a control character";

/// Can FAT and exFAT not store this name? (See [`DOS_NAME_PROBLEM`].)
pub fn bad_dos_name(name: &std::ffi::OsStr) -> bool {
    let bad = |b: &u8| *b < 0x20 || b"\\:*?\"<>|".contains(b);
    name.as_encoded_bytes().iter().any(bad)
}

/// Largest file the filesystem holding `dir` can store, when it has a small limit (FAT: 4 GiB - 1).
pub fn max_file_size(dir: &Path) -> Option<u64> {
    (fs_type(dir)? == MSDOS_SUPER_MAGIC).then_some(u32::MAX as u64)
}

/// Writes `data` to `path` atomically: a crash leaves either the old or the new content, never a cut-off file.
/// A symlink at `path` (e.g. a dotfiles manager's link to config.toml) is kept and its target is written instead.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let real = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    write_atomic_here(&real, data)
}

/// Like [`write_atomic`] but replaces whatever is at `path`, a symlink included, without writing through it.
pub fn write_atomic_here(path: &Path, data: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut tmp_name = OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".wincom_tmp_{}", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let r = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        if let Ok(m) = std::fs::metadata(path) {
            let _ = f.set_permissions(m.permissions()); // keep a private config private
        }
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        sync_dir(path.parent().unwrap_or(Path::new(".")));
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Makes renames / creations / deletions inside `dir` durable (best effort).
pub fn sync_dir(dir: &Path) {
    if let Ok(f) = std::fs::File::open(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    }) {
        let _ = f.sync_all();
    }
}

/// Opens a regular file for reading. A pipe, socket or device is refused: opening a pipe would wait until
/// somebody writes to it (forever, usually), and reading a device may never end.
pub fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let refuse = || io::Error::other("not a regular file (pipe, socket or device)");
    if !std::fs::metadata(path)?.is_file() {
        return Err(refuse());
    }
    // O_NONBLOCK (no effect on regular files): never waits, even if a pipe took the file's place just now
    let f = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(refuse());
    }
    Ok(f)
}

/// Runs `f` on its own thread and waits for it at most `limit`; `None` when it takes longer. For small disk
/// checks made by the UI: on a network drive that stopped answering they would block for minutes.
pub fn within<T: Send + 'static>(
    limit: std::time::Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(limit).ok()
}

/// Is the process `pid` still running?
pub fn pid_alive(pid: u32) -> bool {
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    fn tmp(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wincom_fsx_{}_{}", n, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn noreplace_never_replaces() {
        let d = tmp("nr");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let e = rename_noreplace(&d.join("a"), &d.join("b")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
        // a dangling symlink is "something" too
        std::os::unix::fs::symlink(d.join("nowhere"), d.join("link")).unwrap();
        assert!(rename_noreplace(&d.join("a"), &d.join("link")).is_err());
        // an empty folder is not replaced either (plain rename would do that)
        std::fs::create_dir(d.join("d1")).unwrap();
        std::fs::create_dir(d.join("d2")).unwrap();
        assert!(rename_noreplace(&d.join("d1"), &d.join("d2")).is_err());
        rename_noreplace(&d.join("a"), &d.join("c")).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("c")).unwrap(), "A");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pipes_are_refused_without_waiting() {
        let d = tmp("pipe");
        let p = d.join("pipe.zip");
        let c = cstr(&p).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let limit = std::time::Duration::from_secs(5);
        let (a, b, c) = (p.clone(), p.clone(), p.clone());
        assert!(within(limit, move || open_regular(&a).is_err()).unwrap());
        assert!(within(limit, move || crate::viewer::Doc::open(&b).is_err()).unwrap());
        assert!(within(limit, move || crate::archive::detect(&c).is_none()).unwrap());
        std::fs::write(d.join("f"), "x").unwrap();
        assert!(open_regular(&d.join("f")).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn within_gives_up() {
        use std::time::Duration;
        assert_eq!(within(Duration::from_secs(5), || 1), Some(1));
        let slow = || std::thread::sleep(Duration::from_millis(500));
        assert_eq!(within(Duration::from_millis(10), slow), None);
    }

    #[test]
    fn names() {
        assert!(invalid_name("").is_some());
        assert!(invalid_name("..").is_some());
        assert!(invalid_name("a/b").is_some());
        assert!(invalid_name(&"x".repeat(256)).is_some());
        assert!(invalid_name(&"x".repeat(255)).is_none());
        assert!(invalid_name(" spaced ").is_none());
    }

    #[test]
    fn atomic_write_keeps_symlinks() {
        let d = tmp("aw");
        std::fs::write(d.join("real.json"), "old").unwrap();
        std::os::unix::fs::symlink(d.join("real.json"), d.join("cfg.json")).unwrap();
        write_atomic(&d.join("cfg.json"), b"new").unwrap();
        assert!(std::fs::symlink_metadata(d.join("cfg.json"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(d.join("real.json")).unwrap(), "new");
        // the "here" variant replaces the link and leaves its target alone
        write_atomic_here(&d.join("cfg.json"), b"own").unwrap();
        assert_eq!(std::fs::read_to_string(d.join("real.json")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(d.join("cfg.json")).unwrap(), "own");
        assert_eq!(
            std::fs::read_dir(&d).unwrap().count(),
            2,
            "no temp file left"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn case_probe_matches_the_filesystem() {
        let d = tmp("ci");
        std::fs::write(d.join("abc"), "").unwrap();
        let insensitive = d.join("ABC").exists();
        assert_eq!(case_insensitive_with(&d, "abc"), Some(insensitive));
        assert_eq!(case_insensitive_with(&d, "123"), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The fallbacks used where the kernel has no no-replace rename (or no hard links) never replace either.
    #[test]
    fn noreplace_fallbacks() {
        let d = tmp("fb");
        for (kernel, links) in [(false, true), (false, false)] {
            std::fs::write(d.join("a"), "A").unwrap();
            std::fs::write(d.join("b"), "B").unwrap();
            let e = noreplace_impl(&d.join("a"), &d.join("b"), kernel, links).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
            std::os::unix::fs::symlink("nowhere", d.join("dangling")).unwrap();
            assert!(noreplace_impl(&d.join("a"), &d.join("dangling"), kernel, links).is_err());
            noreplace_impl(&d.join("a"), &d.join("c"), kernel, links).unwrap();
            assert_eq!(std::fs::read_to_string(d.join("c")).unwrap(), "A");
            assert!(
                !d.join("a").exists(),
                "moved, not copied (no second name left behind)"
            );
            // a symlink is moved as itself
            noreplace_impl(&d.join("dangling"), &d.join("moved_link"), kernel, links).unwrap();
            assert!(std::fs::symlink_metadata(d.join("moved_link"))
                .unwrap()
                .file_type()
                .is_symlink());
            // folders
            std::fs::create_dir(d.join("d1")).unwrap();
            std::fs::create_dir(d.join("d2")).unwrap();
            assert!(noreplace_impl(&d.join("d1"), &d.join("d2"), kernel, links).is_err());
            noreplace_impl(&d.join("d1"), &d.join("d3"), kernel, links).unwrap();
            for n in ["b", "c", "moved_link"] {
                std::fs::remove_file(d.join(n)).unwrap();
            }
            for n in ["d2", "d3"] {
                std::fs::remove_dir(d.join(n)).unwrap();
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
