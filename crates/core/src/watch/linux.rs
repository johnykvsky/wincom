//! Linux directory watcher: inotify. A background thread waits on the inotify fd and records
//! which watched directories changed, then calls `wake` so the UI can repaint.
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

const MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

struct Shared {
    /// the watched paths by watch; two paths to the same folder (one through a symlink) share a watch
    wds: Mutex<HashMap<i32, Vec<PathBuf>>>,
    dirty: Mutex<HashSet<PathBuf>>,
    stop: AtomicBool,
}

pub struct Watcher {
    fd: i32,
    sh: Arc<Shared>,
}

impl Watcher {
    /// `None` if inotify is unavailable.
    pub fn new(wake: impl Fn() + Send + 'static) -> Option<Watcher> {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let sh = Arc::new(Shared {
            wds: Mutex::new(HashMap::new()),
            dirty: Mutex::new(HashSet::new()),
            stop: AtomicBool::new(false),
        });
        let s2 = sh.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            while !s2.stop.load(Relaxed) {
                let mut p = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut p, 1, 500) } <= 0 {
                    continue;
                }
                let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut _, buf.len()) };
                if n <= 0 {
                    continue;
                }
                let (mut i, n) = (0usize, n as usize);
                let mut any = false;
                while i + 16 <= n {
                    let wd = i32::from_ne_bytes(buf[i..i + 4].try_into().unwrap());
                    let mask = u32::from_ne_bytes(buf[i + 4..i + 8].try_into().unwrap());
                    let len = u32::from_ne_bytes(buf[i + 12..i + 16].try_into().unwrap()) as usize;
                    let mut wds = s2.wds.lock().unwrap();
                    if mask & libc::IN_Q_OVERFLOW != 0 {
                        // events were lost: any watched folder may have changed
                        s2.dirty
                            .lock()
                            .unwrap()
                            .extend(wds.values().flatten().cloned());
                        any = true;
                    } else if mask & libc::IN_IGNORED != 0 {
                        // the kernel dropped the watch (folder deleted or unmounted): forget it, so that
                        // `set_paths` watches the path again once it exists anew
                        if let Some(paths) = wds.remove(&wd) {
                            s2.dirty.lock().unwrap().extend(paths);
                            any = true;
                        }
                    } else if let Some(paths) = wds.get(&wd) {
                        s2.dirty.lock().unwrap().extend(paths.iter().cloned());
                        any = true;
                    }
                    drop(wds);
                    i += 16 + len;
                }
                if any {
                    wake();
                }
            }
            unsafe {
                libc::close(fd);
            }
        });
        Some(Watcher { fd, sh })
    }

    /// Watches exactly these directories (adds new ones, drops the rest).
    pub fn set_paths(&mut self, paths: &[PathBuf]) {
        let mut wds = self.sh.wds.lock().unwrap();
        let want: HashSet<&PathBuf> = paths.iter().collect();
        wds.retain(|w, watched| {
            watched.retain(|p| want.contains(p));
            if watched.is_empty() {
                unsafe {
                    libc::inotify_rm_watch(self.fd, *w);
                }
            }
            !watched.is_empty()
        });
        for p in paths {
            if wds.values().flatten().any(|q| q == p) {
                continue;
            }
            let Ok(c) = CString::new(Path::new(p).as_os_str().as_bytes()) else {
                continue;
            };
            let wd =
                unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), MASK | libc::IN_ONLYDIR) };
            if wd >= 0 {
                wds.entry(wd).or_default().push(p.clone());
            }
        }
    }

    pub fn watched(&self) -> HashSet<PathBuf> {
        let wds = self.sh.wds.lock().unwrap();
        wds.values().flatten().cloned().collect()
    }

    /// Directories that changed since the last call.
    pub fn take_dirty(&self) -> HashSet<PathBuf> {
        std::mem::take(&mut *self.sh.dirty.lock().unwrap())
    }
    pub fn has_dirty(&self) -> bool {
        !self.sh.dirty.lock().unwrap().is_empty()
    }
    pub fn mark_dirty(&self, p: &Path) {
        self.sh.dirty.lock().unwrap().insert(p.to_path_buf());
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.sh.stop.store(true, Relaxed);
    }
}
