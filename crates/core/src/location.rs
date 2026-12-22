//! Where a panel tab is: a folder on disk, or a folder inside an archive. Everything that lists, navigates or
//! names a tab's place goes through [`Location`]. File operations, the watcher, tools and the terminal need a
//! real folder: they ask [`Location::fs_dir`] and must cope with `None`.
use crate::archive::{self, Archive};
use crate::entry::{self, Entry};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// A folder on a mounted filesystem.
    Dir(PathBuf),
    /// A folder inside the archive `file`; `inner` is `""` at the archive root, else names separated by `/`
    /// (the names panels show, see [`archive::Index`]).
    Archive { file: PathBuf, inner: String },
}

/// What a listing produced: the entries, and (inside an archive) the opened archive, which the tab keeps while
/// it shows it - so the archive cache never drops it meanwhile, and drops it soon after (performance rule 3).
pub struct Listing {
    pub entries: Vec<Entry>,
    pub archive: Option<Arc<Archive>>,
}

impl Location {
    /// The root of the archive `file`.
    pub fn archive_root(file: PathBuf) -> Location {
        Location::Archive {
            file,
            inner: String::new(),
        }
    }

    /// The location of a typed or saved path: a folder, or a folder inside an archive
    /// (`/data/backup.zip/docs`). `None` when neither exists. Reads at most one file (to recognise the archive).
    pub fn from_path(p: &Path) -> Option<Location> {
        if p.is_dir() {
            return Some(Location::Dir(p.to_path_buf()));
        }
        // the archive is the path itself, or the nearest part of it that exists
        let file = p.ancestors().find(|a| a.exists())?;
        if !file.is_file() || archive::detect(file).is_none() {
            return None;
        }
        let inner = p.strip_prefix(file).ok()?;
        Some(Location::Archive {
            file: file.to_path_buf(),
            inner: inner.to_string_lossy().trim_matches('/').to_string(),
        })
    }

    /// Where to go when this was taken for a folder (the disk was too slow to say) but is not one, and the name
    /// to put the cursor on: the folder holding the file, or a folder inside an archive. `enter` = a path that
    /// is itself an archive means the inside of it, as in saved tabs. Blocking: called on a worker thread.
    pub fn instead(&self, enter: bool) -> Option<(Location, Option<String>)> {
        let Location::Dir(p) = self else { return None };
        if p.is_dir() {
            return None;
        }
        if p.exists() && !(enter && archive::detect(p).is_some()) {
            let name = p.file_name()?.to_string_lossy().into_owned();
            return Some((Location::Dir(p.parent()?.to_path_buf()), Some(name)));
        }
        Location::from_path(p).map(|l| (l, None))
    }

    /// The folder itself, when this location is a folder on disk (copy/move targets, new folders, renames,
    /// inotify, folder sizes need one).
    pub fn fs_dir(&self) -> Option<&Path> {
        match self {
            Location::Dir(p) => Some(p),
            Location::Archive { .. } => None,
        }
    }

    /// The nearest real folder: the folder itself, or the folder holding the archive. Working directory for
    /// tools and terminals, base for relative paths, drive highlighting.
    pub fn host_dir(&self) -> &Path {
        match self {
            Location::Dir(p) => p,
            Location::Archive { file, .. } => file.parent().unwrap_or(Path::new("/")),
        }
    }

    /// The archive file, when the location is inside one.
    pub fn archive_file(&self) -> Option<&Path> {
        match self {
            Location::Dir(_) => None,
            Location::Archive { file, .. } => Some(file),
        }
    }

    /// Full text for the path bar, the tab tooltip and state.json.
    pub fn display(&self) -> String {
        match self {
            Location::Dir(p) => p.display().to_string(),
            Location::Archive { file, inner } if inner.is_empty() => file.display().to_string(),
            Location::Archive { file, inner } => format!("{}/{inner}", file.display()),
        }
    }

    /// Short text for a tab.
    pub fn title(&self) -> String {
        match self {
            Location::Dir(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "/".into()),
            Location::Archive { file, inner } => match inner.rsplit_once('/') {
                Some((_, last)) => last.to_string(),
                None if !inner.is_empty() => inner.clone(),
                None => file
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            },
        }
    }

    /// The location one level up, and the name of this one in it (to put the cursor on). `None` at the top.
    /// From an archive's root that is the folder holding the archive, with the cursor on the archive.
    pub fn parent(&self) -> Option<(Location, String)> {
        let name_of = |p: &Path| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        match self {
            Location::Dir(p) => Some((Location::Dir(p.parent()?.to_path_buf()), name_of(p))),
            Location::Archive { file, inner } if inner.is_empty() => {
                Some((Location::Dir(file.parent()?.to_path_buf()), name_of(file)))
            }
            Location::Archive { file, inner } => {
                let (up, name) = inner.rsplit_once('/').unwrap_or(("", inner));
                Some((
                    Location::Archive {
                        file: file.clone(),
                        inner: up.to_string(),
                    },
                    name.to_string(),
                ))
            }
        }
    }

    /// The location of the folder entry `e` listed here.
    pub fn child(&self, e: &Entry) -> Location {
        match self {
            Location::Dir(p) => Location::Dir(e.path_in(p)),
            Location::Archive { file, inner } => Location::Archive {
                file: file.clone(),
                inner: if inner.is_empty() {
                    e.name.clone()
                } else {
                    format!("{inner}/{}", e.name)
                },
            },
        }
    }

    /// Where the entry `e` listed here is on disk, if it has a path of its own (entries inside an archive
    /// do not).
    pub fn entry_path(&self, e: &Entry) -> Option<PathBuf> {
        match self {
            Location::Dir(p) => Some(e.path_in(p)),
            Location::Archive { .. } => None,
        }
    }

    /// The entries (no `..`, unsorted). Blocking (an archive may have to be read): called on a worker thread.
    pub fn list(&self, show_hidden: bool) -> io::Result<Listing> {
        match self {
            Location::Dir(p) => Ok(Listing {
                entries: entry::read_dir(p, show_hidden)?,
                archive: None,
            }),
            Location::Archive { file, inner } => {
                let a = archive::cached(file)?;
                let ix = &a.index;
                let dir = ix
                    .lookup(inner)
                    .filter(|&n| ix.node(n).is_dir())
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("{inner}: not in the archive"),
                        )
                    })?;
                let entries = ix
                    .children(dir)
                    .iter()
                    .map(|&k| ix.node(k))
                    .filter(|n| show_hidden || !n.name.starts_with('.'))
                    .map(|n| {
                        Entry::virtual_entry(
                            n.name.clone(),
                            n.is_dir(),
                            matches!(n.kind, archive::Kind::Symlink(_)),
                            n.size,
                            n.mtime,
                            n.mode,
                        )
                    })
                    .collect();
                Ok(Listing {
                    entries,
                    archive: Some(a),
                })
            }
        }
    }

    /// Last change of the listing itself, to notice that a reload is due (inside an archive: the archive file).
    pub fn mtime(&self) -> Option<SystemTime> {
        let p = match self {
            Location::Dir(p) => p,
            Location::Archive { file, .. } => file,
        };
        std::fs::metadata(p).and_then(|m| m.modified()).ok()
    }

    /// Free and total bytes of the filesystem the location is on.
    pub fn space(&self) -> Option<(u64, u64)> {
        entry::disk_space(self.host_dir())
    }

    /// Does it (still) exist? Cheap: for an archive only the file is checked (its folders show up when it is
    /// listed, on a worker thread).
    pub fn exists(&self) -> bool {
        match self {
            Location::Dir(p) => p.is_dir(),
            Location::Archive { file, .. } => file.is_file(),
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
    use crate::archive::testdata::{tmp, write_zip};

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
        let d = tmp("loc");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let l = Location::from(d.clone());
        assert!(l.exists() && l.mtime().is_some() && l.space().is_some());
        let v = l.list(true).unwrap().entries;
        let sub = v.iter().find(|e| e.name == "sub").unwrap();
        assert_eq!(l.child(sub), Location::from(d.join("sub")));
        assert_eq!(l.entry_path(sub), Some(d.join("sub")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn into_an_archive_and_back_out() {
        let d = tmp("loc_arc");
        let z = d.join("b.zip");
        write_zip(
            &z,
            &[("docs/a.txt", b"aa"), ("top.txt", b"t"), (".hidden", b"h")],
        );
        let root = Location::archive_root(z.clone());
        assert_eq!(root.fs_dir(), None);
        assert_eq!(root.host_dir(), d.as_path());
        assert_eq!(root.title(), "b.zip");
        let l = root.list(false).unwrap();
        assert!(
            l.archive.is_some(),
            "the listing hands the archive to the tab"
        );
        let mut names: Vec<_> = l.entries.iter().map(|e| e.name.clone()).collect();
        names.sort();
        assert_eq!(
            names,
            ["docs", "top.txt"],
            "hidden entries follow the setting"
        );
        let docs = l.entries.iter().find(|e| e.name == "docs").unwrap();
        assert!(docs.is_dir && root.entry_path(docs).is_none());
        let inside = root.child(docs);
        assert_eq!(inside.display(), format!("{}/docs", z.display()));
        assert_eq!(inside.title(), "docs");
        let a = inside.list(true).unwrap().entries;
        assert_eq!(a.len(), 1);
        assert_eq!((a[0].name.as_str(), a[0].size), ("a.txt", 2));
        assert_eq!(inside.parent().unwrap(), (root.clone(), "docs".to_string()));
        assert_eq!(
            root.parent().unwrap(),
            (Location::Dir(d.clone()), "b.zip".to_string())
        );
        // typed / saved paths
        assert_eq!(Location::from_path(&z.join("docs")), Some(inside.clone()));
        assert_eq!(Location::from_path(&z), Some(root.clone()));
        assert_eq!(Location::from_path(&d), Some(Location::Dir(d.clone())));
        assert_eq!(Location::from_path(&d.join("nothing/here")), None);
        // a folder that is not in the archive is an error of the listing, not a crash
        let gone = Location::Archive {
            file: z.clone(),
            inner: "nope".into(),
        };
        assert!(gone.exists() && gone.list(true).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Performance rule 1: listing a folder never opens its files (an archive-looking FIFO would block forever).
    #[test]
    fn listing_a_folder_never_opens_files() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp("loc_fifo");
        let c = std::ffi::CString::new(d.join("trap.zip").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let l = Location::from(d.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(l.list(true).map(|x| x.entries.len()).ok());
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(
            got.ok().flatten(),
            Some(1),
            "listed without opening the file"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
