//! Where a panel tab is. Today that is always a folder on disk; archives opened as folders will be another
//! kind of location. Everything that lists, navigates or names a tab's place goes through [`Location`], so a
//! new kind only has to answer these questions. File operations, the watcher, tools and the terminal need a
//! real folder: they ask [`Location::fs_dir`] and must cope with `None`.
use crate::entry::{self, Entry};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// A folder on a mounted filesystem.
    Dir(PathBuf),
}

impl Location {
    /// The folder itself, when this location is a folder on disk (copy/move targets, new folders, renames,
    /// inotify, folder sizes need one).
    pub fn fs_dir(&self) -> Option<&Path> {
        match self {
            Location::Dir(p) => Some(p),
        }
    }

    /// The nearest real folder: the folder itself, or (for a location inside a file) the folder holding that
    /// file. Working directory for tools and terminals, base for relative paths, drive highlighting.
    pub fn host_dir(&self) -> &Path {
        match self {
            Location::Dir(p) => p,
        }
    }

    /// Full text for the path bar, the tab tooltip and state.json.
    pub fn display(&self) -> String {
        match self {
            Location::Dir(p) => p.display().to_string(),
        }
    }

    /// Short text for a tab.
    pub fn title(&self) -> String {
        match self {
            Location::Dir(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".into()),
        }
    }

    /// The location one level up, and the name of this one in it (to put the cursor on). `None` at the top.
    pub fn parent(&self) -> Option<(Location, String)> {
        match self {
            Location::Dir(p) => {
                let parent = p.parent()?;
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Some((Location::Dir(parent.to_path_buf()), name))
            }
        }
    }

    /// The location of the folder entry `e` listed here.
    pub fn child(&self, e: &Entry) -> Location {
        match self {
            Location::Dir(p) => Location::Dir(e.path_in(p)),
        }
    }

    /// Where the entry `e` listed here is on disk, if it has a path of its own (a file inside an archive
    /// will not).
    pub fn entry_path(&self, e: &Entry) -> Option<PathBuf> {
        match self {
            Location::Dir(p) => Some(e.path_in(p)),
        }
    }

    /// The entries (no `..`, unsorted). Blocking: called on a worker thread.
    pub fn list(&self, show_hidden: bool) -> io::Result<Vec<Entry>> {
        match self {
            Location::Dir(p) => entry::read_dir(p, show_hidden),
        }
    }

    /// Last change of the listing itself, to notice that a reload is due.
    pub fn mtime(&self) -> Option<SystemTime> {
        match self {
            Location::Dir(p) => std::fs::metadata(p).and_then(|m| m.modified()).ok(),
        }
    }

    /// Free and total bytes of the filesystem the location is on.
    pub fn space(&self) -> Option<(u64, u64)> {
        match self {
            Location::Dir(p) => entry::disk_space(p),
        }
    }

    /// Does it (still) exist?
    pub fn exists(&self) -> bool {
        match self {
            Location::Dir(p) => p.is_dir(),
        }
    }
}

impl From<PathBuf> for Location {
    fn from(p: PathBuf) -> Location {
        Location::Dir(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_navigation() {
        let l = Location::from(PathBuf::from("/usr/share"));
        assert_eq!(l.title(), "share");
        assert_eq!(l.display(), "/usr/share");
        assert_eq!(l.fs_dir(), Some(Path::new("/usr/share")));
        let (up, name) = l.parent().unwrap();
        assert_eq!(up, Location::from(PathBuf::from("/usr")));
        assert_eq!(name, "share");
        let root = Location::from(PathBuf::from("/"));
        assert!(root.parent().is_none());
        assert_eq!(root.title(), "/");
    }

    #[test]
    fn lists_and_finds_children() {
        let d = std::env::temp_dir().join(format!("wincom_loc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let l = Location::from(d.clone());
        assert!(l.exists() && l.mtime().is_some() && l.space().is_some());
        let v = l.list(true).unwrap();
        let sub = v.iter().find(|e| e.name == "sub").unwrap();
        assert_eq!(l.child(sub), Location::from(d.join("sub")));
        assert_eq!(l.entry_path(sub), Some(d.join("sub")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
