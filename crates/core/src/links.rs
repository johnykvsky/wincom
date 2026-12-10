//! Symbolic and hard links.
use std::io;
use std::path::Path;

/// Creates `link` pointing at `target`. A symlink stores `target` as given (made absolute by the caller);
/// a hard link needs an existing file on the same filesystem.
pub fn create(target: &Path, link: &Path, hard: bool) -> io::Result<()> {
    if link.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", link.display()),
        ));
    }
    if hard {
        if target.is_dir() {
            return Err(io::Error::other(
                "hard links to directories are not allowed",
            ));
        }
        std::fs::hard_link(target, link)
    } else {
        std::os::unix::fs::symlink(target, link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn make_links() {
        let d = std::env::temp_dir().join(format!("wc_links_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("f.txt");
        std::fs::write(&f, "hi").unwrap();
        create(&f, &d.join("s"), false).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("s")).unwrap(), "hi");
        assert!(std::fs::symlink_metadata(d.join("s"))
            .unwrap()
            .file_type()
            .is_symlink());
        create(&f, &d.join("h"), true).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("h")).unwrap(), "hi");
        assert!(create(&f, &d.join("h"), true).is_err());
        assert!(create(&d, &d.join("hd"), true).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
