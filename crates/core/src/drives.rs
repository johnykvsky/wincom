//! Lists mounted block-device filesystems (system drive, partitions, USB sticks): on Linux from
//! `/proc/self/mountinfo`, on macOS from `getmntinfo`.
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub mount: PathBuf,
    /// Short name for the button: `/` for the root, otherwise the last mount-point component (usually the volume label).
    pub label: String,
    pub device: String,
    pub fstype: String,
}

/// Mount points that are system plumbing, never shown (Linux).
#[cfg(target_os = "linux")]
const HIDDEN_PREFIXES: &[&str] = &[
    "/boot", "/snap", "/var", "/etc", "/usr", "/sys", "/proc", "/dev", "/tmp", "/root",
];

/// One line of `/proc/self/mountinfo`.
pub struct Mount {
    pub mount: PathBuf,
    pub fstype: String,
    pub device: String,
}

/// Undoes mountinfo's escaping (space, tab, newline and backslash are written as `\ooo`). Works on bytes:
/// a mount point is not necessarily UTF-8, and a non-ASCII one (`Zdjęcia`) must come back unchanged.
fn unescape(f: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(f.len());
    let mut i = 0;
    while i < f.len() {
        if f[i] == b'\\'
            && i + 3 < f.len()
            && f[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((f[i + 1] - b'0') * 64 + (f[i + 2] - b'0') * 8 + (f[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(f[i]);
            i += 1;
        }
    }
    out
}

/// Parses mountinfo text (raw bytes: it is not always valid UTF-8).
pub fn parse_mounts(mountinfo: &[u8]) -> Vec<Mount> {
    let mut out = Vec::new();
    for line in mountinfo.split(|&b| b == b'\n') {
        let Some(sep) = line.windows(3).position(|w| w == b" - ") else {
            continue;
        };
        let (pre, post) = (&line[..sep], &line[sep + 3..]);
        let Some(mount) = pre.split(|&b| b == b' ').nth(4) else {
            continue;
        };
        let mut it = post.split(|&b| b == b' ');
        let fstype = String::from_utf8_lossy(it.next().unwrap_or(b"")).into_owned();
        let device = String::from_utf8_lossy(&unescape(it.next().unwrap_or(b""))).into_owned();
        out.push(Mount {
            mount: PathBuf::from(OsString::from_vec(unescape(mount))),
            fstype,
            device,
        });
    }
    out
}

#[cfg(target_os = "linux")]
fn read_mounts() -> Vec<Mount> {
    std::fs::read("/proc/self/mountinfo")
        .map(|b| parse_mounts(&b))
        .unwrap_or_default()
}

/// macOS mount table via `getfsstat(2)` into our own buffer. (Not `getmntinfo(3)`: it returns a
/// static buffer shared by all threads, and the delete thread reads the mounts while the UI lists drives.)
#[cfg(target_os = "macos")]
fn read_mounts() -> Vec<Mount> {
    let mut entries: Vec<libc::statfs> = Vec::new();
    // the mount count can change between the two calls: retry with room to spare
    for _ in 0..4 {
        let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if n <= 0 {
            return Vec::new();
        }
        let cap = n as usize + 8;
        entries = vec![unsafe { std::mem::zeroed() }; cap];
        let bytes = (cap * std::mem::size_of::<libc::statfs>()) as libc::c_int;
        let got = unsafe { libc::getfsstat(entries.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        if got < 0 {
            return Vec::new();
        }
        if (got as usize) < cap {
            entries.truncate(got as usize);
            break;
        }
    }
    let cstr = |b: &[libc::c_char]| -> String {
        unsafe { std::ffi::CStr::from_ptr(b.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };
    entries
        .iter()
        .map(|m| Mount {
            mount: PathBuf::from(cstr(&m.f_mntonname)),
            fstype: cstr(&m.f_fstypename),
            device: cstr(&m.f_mntfromname),
        })
        .collect()
}

/// Every mount point (e.g. so that a permanent delete never empties a mounted drive).
pub fn mount_points() -> HashSet<PathBuf> {
    read_mounts().into_iter().map(|m| m.mount).collect()
}

/// The drives worth a button, from mountinfo text.
pub fn parse(mountinfo: impl AsRef<[u8]>) -> Vec<Drive> {
    drives_from(parse_mounts(mountinfo.as_ref()))
}

fn drives_from(mounts: Vec<Mount>) -> Vec<Drive> {
    let mut out: Vec<Drive> = Vec::new();
    for Mount {
        mount,
        fstype,
        device,
    } in mounts
    {
        if !device.starts_with("/dev/")
            || device.starts_with("/dev/loop")
            || device.starts_with("/dev/ram")
        {
            continue;
        }
        if matches!(
            fstype.as_str(),
            "squashfs" | "tmpfs" | "devtmpfs" | "overlay" | "swap"
        ) {
            continue;
        }
        let root = mount == Path::new("/");
        #[cfg(target_os = "macos")]
        {
            // macOS has many system mounts under /System/Volumes, /private/var, ...;
            // show the boot volume and external/local volumes under /Volumes only.
            if !root && !mount.starts_with("/Volumes/") {
                continue;
            }
            if matches!(fstype.as_str(), "autofs" | "devfs" | "nullfs" | "volfs") {
                continue;
            }
        }
        #[cfg(target_os = "linux")]
        {
            let under_run_media = mount.starts_with("/run/media");
            if !root && !under_run_media && HIDDEN_PREFIXES.iter().any(|p| mount.starts_with(p)) {
                continue;
            }
            if mount.starts_with("/run") && !under_run_media {
                continue;
            }
        }
        if out.iter().any(|d| d.mount == mount) {
            continue;
        }
        let label = if root {
            "/".to_string()
        } else {
            mount
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| mount.display().to_string())
        };
        out.push(Drive {
            mount,
            label,
            device,
            fstype,
        });
    }
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

pub fn list() -> Vec<Drive> {
    drives_from(read_mounts())
}

/// Index of the drive whose mount point is the longest prefix of `path`.
pub fn containing(drives: &[Drive], path: &Path) -> Option<usize> {
    drives
        .iter()
        .enumerate()
        .filter(|(_, d)| path.starts_with(&d.mount))
        .max_by_key(|(_, d)| d.mount.as_os_str().len())
        .map(|(i, _)| i)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    const SAMPLE: &str = "\
26 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
27 26 259:1 / /boot/efi rw shared:2 - vfat /dev/nvme0n1p1 rw
50 26 7:3 / /var/lib/snapd/snap/bare/5 ro - squashfs /dev/loop3 ro
60 26 8:17 / /run/media/user/MY\\040STICK rw - vfat /dev/sdb1 rw
61 26 0:50 / /run/user/1000/doc rw - fuse.portal portal rw
62 26 259:3 / /home rw - btrfs /dev/nvme0n1p3 rw
63 26 259:3 /etc/hosts /etc/hosts rw - ext4 /dev/nvme0n1p2 rw
64 26 0:60 / /tmp rw - tmpfs tmpfs rw";
    #[test]
    fn filters_and_labels() {
        let d = parse(SAMPLE);
        let names: Vec<_> = d.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(names, vec!["/", "home", "MY STICK"]);
        assert_eq!(containing(&d, Path::new("/home/user/x")), Some(1));
        assert_eq!(containing(&d, Path::new("/opt")), Some(0));
        assert_eq!(
            containing(&d, Path::new("/run/media/user/MY STICK/a")),
            Some(2)
        );
    }

    #[test]
    fn non_ascii_and_non_utf8_mount_points() {
        let mut text =
            b"60 26 8:17 / /run/media/user/Zdj\xc4\x99cia rw - vfat /dev/sdb1 rw\n".to_vec();
        text.extend_from_slice(b"61 26 8:18 / /run/media/user/bad\xff rw - vfat /dev/sdc1 rw\n");
        let d = parse(&text);
        assert_eq!(d[0].label, "Zdj\u{119}cia");
        assert_eq!(d[0].mount, Path::new("/run/media/user/Zdj\u{119}cia"));
        assert_eq!(d.len(), 2, "a non-UTF-8 line does not hide the others");
        let m: HashSet<_> = parse_mounts(&text).into_iter().map(|m| m.mount).collect();
        assert!(m.contains(Path::new("/run/media/user/Zdj\u{119}cia")));
        assert!(m.contains(&PathBuf::from(OsString::from_vec(
            b"/run/media/user/bad\xff".to_vec()
        ))));
    }

    #[test]
    fn mount_table_is_parsed_with_escapes() {
        let m: HashSet<_> = parse_mounts(
            b"22 1 0:21 / / rw - ext4 /dev/sda1 rw\n36 22 8:17 / /mnt/my\\040disk rw - vfat /dev/sdb1 rw\n",
        )
        .into_iter()
        .map(|m| m.mount)
        .collect();
        assert!(m.contains(Path::new("/")));
        assert!(m.contains(Path::new("/mnt/my disk")));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;
    #[test]
    fn lists_the_boot_volume_and_volumes_only() {
        let d = list();
        assert!(
            d.iter()
                .any(|x| x.mount == Path::new("/") && x.label == "/"),
            "{d:?}"
        );
        assert!(d
            .iter()
            .all(|x| x.mount == Path::new("/") || x.mount.starts_with("/Volumes/")));
        assert_eq!(containing(&d, Path::new("/Users/x")), Some(0));
    }
}
