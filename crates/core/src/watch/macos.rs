//! macOS directory watcher: FSEvents through the `notify` crate. A background thread receives
//! events for the watched directories and records which ones changed, then calls `wake`.
//!
//! FSEvents reports paths under the canonical (symlink-resolved) path, so watched directories
//! are stored canonicalized and mapped back to the path the caller gave (e.g. `/var/...` vs
//! `/private/var/...` on macOS, where the temp dir lives under a symlink).
use notify::{RecursiveMode, Watcher as NotifyWatcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

struct Shared {
    /// canonical watch path -> path as given by the caller
    watched: Mutex<HashMap<PathBuf, PathBuf>>,
    dirty: Mutex<HashSet<PathBuf>>,
    /// canonical paths of watched folders that were deleted: still registered with `notify`, which only
    /// `set_paths` can reach, so it unwatches them there
    gone: Mutex<Vec<PathBuf>>,
    wake: Mutex<Box<dyn Fn() + Send>>,
    stop: AtomicBool,
}

pub struct Watcher {
    inner: Option<notify::RecommendedWatcher>,
    sh: Arc<Shared>,
}

impl Watcher {
    /// `None` if the platform watcher cannot be created.
    pub fn new(wake: impl Fn() + Send + 'static) -> Option<Watcher> {
        let sh = Arc::new(Shared {
            watched: Mutex::new(HashMap::new()),
            dirty: Mutex::new(HashSet::new()),
            gone: Mutex::new(Vec::new()),
            wake: Mutex::new(Box::new(wake)),
            stop: AtomicBool::new(false),
        });
        let s2 = sh.clone();
        let inner = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if s2.stop.load(Relaxed) {
                return;
            }
            let Ok(ev) = res else {
                return;
            };
            let mut any = false;
            let mut watched = s2.watched.lock().unwrap();
            let mut dirty = s2.dirty.lock().unwrap();
            for ep in &ev.paths {
                // non-recursive watch: the folder itself or a direct child
                let matched: Vec<(PathBuf, PathBuf)> = watched
                    .iter()
                    .filter(|(canon, _)| *canon == ep || ep.parent() == Some(canon.as_path()))
                    .map(|(c, o)| (c.clone(), o.clone()))
                    .collect();
                for (canon, orig) in matched {
                    // the watched folder itself is gone: forget the watch, like inotify's IN_IGNORED
                    if canon == *ep && std::fs::symlink_metadata(&canon).is_err() {
                        watched.remove(&canon);
                        s2.gone.lock().unwrap().push(canon.clone());
                    }
                    dirty.insert(orig);
                    any = true;
                }
            }
            drop(dirty);
            drop(watched);
            if any {
                (s2.wake.lock().unwrap())();
            }
        })
        .ok()?;
        Some(Watcher {
            inner: Some(inner),
            sh,
        })
    }

    /// Watches exactly these directories (adds new ones, drops the rest).
    pub fn set_paths(&mut self, paths: &[PathBuf]) {
        let want: HashSet<PathBuf> = paths.iter().cloned().collect();
        let stale: Vec<PathBuf> = {
            let g = self.sh.watched.lock().unwrap();
            g.iter()
                .filter(|(_, orig)| !want.contains(*orig))
                .map(|(canon, _)| canon.clone())
                .collect()
        };
        let gone = std::mem::take(&mut *self.sh.gone.lock().unwrap());
        if let Some(w) = self.inner.as_mut() {
            // deleted folders too, or a recreated folder would be registered twice
            for c in stale.iter().chain(&gone) {
                let _ = w.unwatch(c);
            }
        }
        {
            let mut g = self.sh.watched.lock().unwrap();
            for c in &stale {
                g.remove(c);
            }
        }
        for p in &want {
            let already = self.sh.watched.lock().unwrap().values().any(|o| o == p);
            if already || !p.is_dir() {
                continue;
            }
            let Ok(canon) = std::fs::canonicalize(p) else {
                continue;
            };
            let ok = self
                .inner
                .as_mut()
                .is_some_and(|w| w.watch(&canon, RecursiveMode::NonRecursive).is_ok());
            if ok {
                self.sh.watched.lock().unwrap().insert(canon, p.clone());
            }
        }
    }

    pub fn watched(&self) -> HashSet<PathBuf> {
        self.sh.watched.lock().unwrap().values().cloned().collect()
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
