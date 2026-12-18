//! Directory watcher: Linux uses inotify, macOS uses FSEvents (`notify`). Both implementations
//! keep the same API: a background thread records which watched directories changed, then
//! calls `wake` so the UI can repaint.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::Watcher;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::Watcher;

#[cfg(test)]
mod tests {
    use super::Watcher;
    #[test]
    fn sees_new_file() {
        let d = std::env::temp_dir().join(format!("wc_watch_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut w = Watcher::new(|| {}).unwrap();
        w.set_paths(std::slice::from_ref(&d));
        std::fs::write(d.join("a.txt"), "x").unwrap();
        for _ in 0..100 {
            if w.has_dirty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(w.take_dirty().contains(&d));
        w.set_paths(&[]);
        assert!(w.watched().is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A watched folder that is deleted and created again is watched again.
    #[test]
    fn rewatches_a_recreated_folder() {
        let d = std::env::temp_dir().join(format!("wc_rewatch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut w = Watcher::new(|| {}).unwrap();
        w.set_paths(std::slice::from_ref(&d));
        std::fs::remove_dir(&d).unwrap();
        for _ in 0..100 {
            if w.watched().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(w.watched().is_empty(), "the dropped watch is forgotten");
        std::fs::create_dir_all(&d).unwrap();
        w.set_paths(std::slice::from_ref(&d));
        w.take_dirty();
        std::fs::write(d.join("a.txt"), "x").unwrap();
        for _ in 0..100 {
            if w.has_dirty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(w.take_dirty().contains(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
