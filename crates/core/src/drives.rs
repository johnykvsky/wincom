//! Lists mounted block-device filesystems (system drive, partitions, USB sticks) from /proc/self/mountinfo.
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub mount: PathBuf,
    /// Short name for the button: `/` for the root, otherwise the last mount-point component (usually the volume label).
    pub label: String,
    pub device: String,
    pub fstype: String,
}

/// Mount points that are system plumbing, never shown.
const HIDDEN_PREFIXES: &[&str] = &[
    "/boot", "/snap", "/var", "/etc", "/usr", "/sys", "/proc", "/dev", "/tmp", "/root",
];

fn unescape(s: &str) -> String {
    // mountinfo escapes space, tab, newline and backslash as \040 \011 \012 \134
    let (mut out, b) = (String::new(), s.as_bytes());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 4], 8) {
                out.push(v as char);
                i += 4;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

pub fn parse(mountinfo: &str) -> Vec<Drive> {
    let mut out: Vec<Drive> = Vec::new();
    for line in mountinfo.lines() {
        let Some((pre, post)) = line.split_once(" - ") else {
            continue;
        };
        let mount = match pre.split(' ').nth(4) {
            Some(m) => unescape(m),
            None => continue,
        };
        let mut it = post.split(' ');
        let (fstype, device) = (it.next().unwrap_or(""), unescape(it.next().unwrap_or("")));
        if !device.starts_with("/dev/")
            || device.starts_with("/dev/loop")
            || device.starts_with("/dev/ram")
        {
            continue;
        }
        if matches!(
            fstype,
            "squashfs" | "tmpfs" | "devtmpfs" | "overlay" | "swap"
        ) {
            continue;
        }
        let under_run_media = mount.starts_with("/run/media/");
        if mount != "/"
            && !under_run_media
            && HIDDEN_PREFIXES
                .iter()
                .any(|p| mount == *p || mount.starts_with(&format!("{p}/")))
        {
            continue;
        }
        if mount.starts_with("/run/") && !under_run_media {
            continue;
        }
        if out.iter().any(|d| d.mount == Path::new(&mount)) {
            continue;
        }
        let label = if mount == "/" {
            "/".to_string()
        } else {
            mount.rsplit('/').next().unwrap_or(&mount).to_string()
        };
        out.push(Drive {
            mount: mount.into(),
            label,
            device,
            fstype: fstype.to_string(),
        });
    }
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

pub fn list() -> Vec<Drive> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|s| parse(&s))
        .unwrap_or_default()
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

#[cfg(test)]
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
}
