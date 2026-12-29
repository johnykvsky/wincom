//! Directory watcher (inotify): a background thread records which watched directories changed,
//! then calls `wake` so the UI can repaint.
mod linux;
pub use linux::Watcher;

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

    /// Both panels in one folder, one of them through a symlink.
    #[test]
    fn two_paths_to_one_folder_are_both_watched() {
        let d = std::env::temp_dir().join(format!("wc_watch2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (real, link) = (d.join("real"), d.join("link"));
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink("real", &link).unwrap();
        let mut w = Watcher::new(|| {}).unwrap();
        let changed = |w: &Watcher, name: &str| {
            std::fs::write(real.join(name), "x").unwrap();
            for _ in 0..100 {
                if w.has_dirty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            w.take_dirty()
        };
        let both = [real.clone(), link.clone()];
        w.set_paths(&both);
        assert_eq!(w.watched(), both.iter().cloned().collect());
        assert_eq!(changed(&w, "a"), both.iter().cloned().collect());
        // one panel leaves: the other is still watched
        w.set_paths(std::slice::from_ref(&link));
        std::thread::sleep(std::time::Duration::from_millis(100)); // late events of "a"
        w.take_dirty();
        assert_eq!(changed(&w, "b"), [link.clone()].into());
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
