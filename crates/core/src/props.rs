//! File properties and permission changes (chmod).
use std::ffi::CStr;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Props {
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_link: bool,
    pub link_target: Option<String>,
    pub size: u64,
    pub mode: u32,
    pub owner: String,
    pub group: String,
    pub nlink: u64,
    pub mtime: Option<SystemTime>,
    pub atime: Option<SystemTime>,
    pub ctime: Option<SystemTime>,
}

fn user_name(uid: u32) -> String {
    unsafe {
        let p = libc::getpwuid(uid);
        if p.is_null() {
            uid.to_string()
        } else {
            CStr::from_ptr((*p).pw_name).to_string_lossy().into_owned()
        }
    }
}
fn group_name(gid: u32) -> String {
    unsafe {
        let g = libc::getgrgid(gid);
        if g.is_null() {
            gid.to_string()
        } else {
            CStr::from_ptr((*g).gr_name).to_string_lossy().into_owned()
        }
    }
}
fn ts(secs: i64) -> Option<SystemTime> {
    let s = u64::try_from(secs).ok()?;
    crate::entry::sane_time(UNIX_EPOCH.checked_add(Duration::from_secs(s)))
}

pub fn stat(path: &Path) -> io::Result<Props> {
    let md = std::fs::symlink_metadata(path)?;
    let is_link = md.file_type().is_symlink();
    let link_target = if is_link {
        std::fs::read_link(path)
            .ok()
            .map(|t| t.display().to_string())
    } else {
        None
    };
    Ok(Props {
        path: path.to_path_buf(),
        is_dir: md.is_dir(),
        is_link,
        link_target,
        size: md.len(),
        mode: md.mode() & 0o7777,
        owner: user_name(md.uid()),
        group: group_name(md.gid()),
        nlink: md.nlink(),
        mtime: ts(md.mtime()),
        atime: ts(md.atime()),
        ctime: ts(md.ctime()),
    })
}

/// Sets the bits in `on` and clears the bits in `off` (only permission/special bits 0o7777).
pub fn chmod(path: &Path, on: u32, off: u32) -> io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if md.file_type().is_symlink() {
        return Ok(());
    } // chmod would change the target
    let new = ((md.mode() & 0o7777) | on) & !off & 0o7777;
    if new == md.mode() & 0o7777 {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(new))
}

/// Applies `chmod` to all `paths`, optionally recursing into directories. Returns error messages.
///
/// When recursing, a folder that ends up readable also stays enterable (like `chmod X`): applying `644`
/// gives files `644` and folders `755`.
pub fn chmod_all(paths: &[PathBuf], on: u32, off: u32, recursive: bool) -> Vec<String> {
    let mut errs = Vec::new();
    for p in paths {
        if recursive {
            chmod_tree(p, on, off, &mut errs);
        } else if let Err(e) = chmod(p, on, off) {
            errs.push(format!("{}: {e}", p.display()));
        }
    }
    errs
}

/// Contents first, the folder itself last: removing permissions must not lock us out halfway.
fn chmod_tree(p: &Path, on: u32, off: u32, errs: &mut Vec<String>) {
    let fail = |e: io::Error| format!("{}: {e}", p.display());
    let md = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) => return errs.push(fail(e)),
    };
    if !md.is_dir() {
        if let Err(e) = chmod(p, on, off) {
            errs.push(fail(e));
        }
        return;
    }
    // added permissions go in before listing, so that an unreadable folder can be opened up
    if let Err(e) = chmod(p, on, 0) {
        errs.push(fail(e));
    }
    match std::fs::read_dir(p) {
        Ok(rd) => {
            for entry in rd.flatten() {
                chmod_tree(&entry.path(), on, off, errs);
            }
        }
        Err(e) => errs.push(fail(e)),
    }
    let mode = match std::fs::symlink_metadata(p) {
        Ok(m) => m.mode() & 0o7777,
        Err(e) => return errs.push(fail(e)),
    };
    let mut new = (mode | on) & !off & 0o7777;
    new |= (new & 0o444) >> 2; // read implies enter
    if new != mode {
        if let Err(e) = std::fs::set_permissions(p, std::fs::Permissions::from_mode(new)) {
            errs.push(fail(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recursive_644_keeps_folders_enterable() {
        let d = std::env::temp_dir().join(format!("wincom_p644_{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        let f = d.join("a/b/f");
        std::fs::write(&f, "x").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o777)).unwrap();
        let errs = chmod_all(std::slice::from_ref(&d), 0o644, !0o644 & 0o7777, true);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(stat(&f).unwrap().mode, 0o644);
        for dir in [d.clone(), d.join("a"), d.join("a/b")] {
            assert_eq!(stat(&dir).unwrap().mode, 0o755);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn chmod_bits() {
        let d = std::env::temp_dir().join(format!("wincom_p_{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let f = d.join("sub/f");
        std::fs::write(&f, "x").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(chmod_all(std::slice::from_ref(&d), 0o100, 0o044, true).is_empty());
        assert_eq!(stat(&f).unwrap().mode, 0o700);
        assert_eq!(stat(&d).unwrap().mode & 0o100, 0o100);
        let _ = std::fs::remove_dir_all(&d);
    }
}
