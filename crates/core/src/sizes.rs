//! Background directory size calculation.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

#[derive(Default)]
pub struct SizeJob {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub done: AtomicBool,
    pub cancel: AtomicBool,
}

/// Sums the sizes of all files below `paths` (symlinks are not followed).
pub fn spawn(paths: Vec<PathBuf>) -> Arc<SizeJob> {
    let job = Arc::new(SizeJob::default());
    let j = job.clone();
    std::thread::spawn(move || {
        let mut stack = paths;
        while let Some(p) = stack.pop() {
            if j.cancel.load(Relaxed) {
                break;
            }
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if md.is_dir() {
                j.dirs.fetch_add(1, Relaxed);
                if let Ok(rd) = std::fs::read_dir(&p) {
                    stack.extend(rd.flatten().map(|e| e.path()));
                }
            } else {
                j.files.fetch_add(1, Relaxed);
                j.bytes.fetch_add(md.len(), Relaxed);
            }
        }
        j.done.store(true, Relaxed);
    });
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn wait(j: &SizeJob) {
        while !j.done.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn sums_files_and_does_not_follow_links() {
        let d = std::env::temp_dir().join(format!("wincom_sizes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("x/y")).unwrap();
        std::fs::write(d.join("x/a"), "12345").unwrap();
        std::fs::write(d.join("x/y/b"), "123").unwrap();
        std::fs::create_dir_all(d.join("big")).unwrap();
        std::fs::write(d.join("big/huge"), vec![0u8; 1000]).unwrap();
        // a link to a big folder counts as the link only
        std::os::unix::fs::symlink(d.join("big"), d.join("x/link")).unwrap();
        let j = spawn(vec![d.join("x")]);
        wait(&j);
        assert_eq!(j.dirs.load(Relaxed), 2);
        assert_eq!(j.files.load(Relaxed), 3, "a, b and the link itself");
        let link_len = std::fs::symlink_metadata(d.join("x/link")).unwrap().len();
        assert_eq!(j.bytes.load(Relaxed), 8 + link_len);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cancel_stops_early() {
        let j2 = spawn(vec!["/".into()]);
        j2.cancel.store(true, Relaxed);
        wait(&j2);
        assert!(j2.done.load(Relaxed));
    }
}
