//! Keeps the disk close behind a copy to a USB drive.
//!
//! Linux takes written data into memory first, often gigabytes of it. With a slow drive the progress then runs far
//! ahead of the disk, stops for a long time, and leaves a lot to write after a cancel or quit. Here only a little may
//! wait: for more, the copy waits for the disk.
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

/// So much may wait to be written: enough to keep a fast drive busy.
const MAX_BYTES: u64 = 32 << 20;
/// So many pieces may wait: each small file is one, and keeps a file open.
const MAX_PIECES: usize = 64;

/// A file being written, with a handle of its own: the kernel reports a failed write once per handle, and the copy's
/// own `sync_all` must still see it.
#[derive(Clone)]
pub(crate) struct Target {
    file: Arc<File>,
    /// shown to the user
    name: Arc<str>,
}

struct Piece {
    of: Target,
    start: u64,
    len: u64,
}

/// What one operation has written that may not be on the disk yet, oldest first.
#[derive(Default)]
pub(crate) struct Writeback {
    pieces: VecDeque<Piece>,
    bytes: u64,
    /// the last device asked about, and whether it is on USB
    device: Option<(u64, bool)>,
}

/// A write that failed, and the file it belongs to.
pub(crate) type Failed = (Target, io::Error);

impl Target {
    pub fn is(&self, other: &Target) -> bool {
        Arc::ptr_eq(&self.file, &other.file)
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Writeback {
    /// `None` when `w` (at `path`) needs no limit: it is not on a USB drive.
    pub fn target(&mut self, w: &File, path: &Path, name: &str) -> Option<Target> {
        let dev = w.metadata().ok()?.dev();
        let usb = match self.device {
            Some((d, usb)) if d == dev => usb,
            _ => on_usb(dev),
        };
        self.device = Some((dev, usb));
        if !usb {
            return None;
        }
        Some(Target {
            file: Arc::new(File::open(path).ok()?),
            name: name.into(),
        })
    }

    /// `len` bytes were written to `of`: the disk starts on them now.
    pub fn add(&mut self, of: &Target, start: u64, len: u64) {
        // a failure shows up when the piece is waited for
        let _ = sync_range(&of.file, start, len, libc::SYNC_FILE_RANGE_WRITE);
        self.bytes += len;
        self.pieces.push_back(Piece {
            of: of.clone(),
            start,
            len,
        });
    }

    pub fn is_full(&self) -> bool {
        self.bytes > MAX_BYTES || self.pieces.len() > MAX_PIECES
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Waits until the oldest piece is on the disk.
    pub fn wait_oldest(&mut self) -> Result<(), Failed> {
        let Some(p) = self.pieces.pop_front() else {
            return Ok(());
        };
        self.bytes -= p.len;
        let all = libc::SYNC_FILE_RANGE_WAIT_BEFORE
            | libc::SYNC_FILE_RANGE_WRITE
            | libc::SYNC_FILE_RANGE_WAIT_AFTER;
        match sync_range(&p.of.file, p.start, p.len, all) {
            // a filesystem that cannot do this is written as before, without a limit
            Err(e) if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => {
                Err((p.of, e))
            }
            _ => Ok(()),
        }
    }

    /// Does not wait for `of` any more.
    pub fn forget(&mut self, of: &Target) {
        self.pieces.retain(|p| !p.of.is(of));
        self.bytes = self.pieces.iter().map(|p| p.len).sum();
    }

    pub fn clear(&mut self) {
        self.pieces.clear();
        self.bytes = 0;
    }

    /// Treats everything on the device of `path` as on USB.
    #[cfg(test)]
    pub fn pretend_usb(&mut self, path: &Path) {
        self.device = Some((path.metadata().unwrap().dev(), true));
    }
}

fn sync_range(f: &File, start: u64, len: u64, flags: libc::c_uint) -> io::Result<()> {
    loop {
        // SAFETY: only takes numbers, and `f` keeps the descriptor open during the call.
        let r = unsafe { libc::sync_file_range(f.as_raw_fd(), start as i64, len as i64, flags) };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Is the block device `dev` connected by USB? (False for filesystems without one: network, tmpfs, btrfs.)
fn on_usb(dev: u64) -> bool {
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    sysfs_on_usb(
        Path::new(&format!("/sys/dev/block/{major}:{minor}")),
        4, // LUKS on LVM on a partition, and one more
    )
}

/// `block`: a device in sysfs. An encrypted or LVM volume is where the devices under it are.
fn sysfs_on_usb(block: &Path, depth: u32) -> bool {
    let Ok(real) = block.canonicalize() else {
        return false;
    };
    // .../usb2/2-2/2-2:1.0/host2/.../block/sda/sda1
    let is_bus = |name: &str| {
        name.strip_prefix("usb")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    if real.iter().any(|c| c.to_str().is_some_and(is_bus)) {
        return true;
    }
    depth > 0
        && std::fs::read_dir(real.join("slaves")).is_ok_and(|dir| {
            dir.flatten()
                .any(|under| sysfs_on_usb(&under.path(), depth - 1))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn usb_is_recognised_also_under_encryption() {
        let d = std::env::temp_dir().join(format!("wincom_t_sysfs_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let usb = d.join("pci0/usb2/2-2/host2/block/sda/sda1");
        let nvme = d.join("pci0/nvme0/nvme0n1/nvme0n1p2");
        fs::create_dir_all(&usb).unwrap();
        fs::create_dir_all(&nvme).unwrap();
        for (name, under) in [("dm-0", &usb), ("dm-1", &nvme)] {
            let slaves = d.join(name).join("slaves");
            fs::create_dir_all(&slaves).unwrap();
            std::os::unix::fs::symlink(under, slaves.join("part")).unwrap();
        }
        assert!(sysfs_on_usb(&usb, 4));
        assert!(sysfs_on_usb(&d.join("dm-0"), 4));
        assert!(!sysfs_on_usb(&nvme, 4));
        assert!(!sysfs_on_usb(&d.join("dm-1"), 4));
        assert!(!sysfs_on_usb(&d.join("gone"), 4));
        let _ = fs::remove_dir_all(&d);
    }
}
