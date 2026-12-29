//! The tree of an archive's entries, built once when the archive is opened.
//!
//! Archives list paths (`a/b/c.txt`), not folders: folders that only exist implicitly are created here. Every
//! name shown inside one folder is unique - a duplicate entry or a name that is not valid UTF-8 gets a visible
//! ` ~2` suffix, like [`crate::entry::read_dir`] does on disk - so that selection and the cursor can never
//! mix two entries up. The name used when extracting is kept separately ([`Node::raw`]).
use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// The link target, when the archive keeps it in the header (tar). ZIP and 7z store it as the entry's
    /// data, read while extracting.
    Symlink(Option<Vec<u8>>),
    /// A tar hard link to an earlier entry (its node), if that entry exists.
    HardLink(Option<usize>),
}

#[derive(Clone, Debug)]
pub struct Node {
    /// Unique among its siblings; what panels show and what [`super::Location`] paths are made of.
    pub name: String,
    /// The name to create on disk when it differs from `name` (non-UTF-8 bytes, duplicates).
    raw: Option<Box<[u8]>>,
    pub kind: Kind,
    pub size: u64,
    pub packed: u64,
    pub mtime: Option<SystemTime>,
    /// Permission bits; 0 = unknown.
    pub mode: u32,
    pub encrypted: bool,
    /// The archive entry this node comes from (`None` for folders that exist only implicitly).
    pub entry: Option<usize>,
    pub parent: usize,
    children: Vec<usize>,
}

impl Node {
    /// The file name to create when extracting.
    pub fn raw(&self) -> &[u8] {
        self.raw.as_deref().unwrap_or(self.name.as_bytes())
    }
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }
}

/// Metadata of one archive entry, as the format readers report it.
pub(crate) struct Meta {
    pub kind: Kind,
    pub size: u64,
    pub packed: u64,
    pub mtime: Option<SystemTime>,
    pub mode: u32,
    pub encrypted: bool,
}

/// An entry that is not listed and so never extracted.
#[derive(Clone, Debug)]
pub struct Rejected {
    /// as the archive has it
    path: Vec<u8>,
    why: String,
}

impl Rejected {
    /// Does its path start with the folder `dir` (real names, `/`-separated)?
    pub fn is_inside(&self, dir: &[u8]) -> bool {
        self.path
            .strip_prefix(dir)
            .is_some_and(|r| r.first() == Some(&b'/'))
    }
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}: {}", String::from_utf8_lossy(&self.path), self.why)
    }
}

#[derive(Debug)]
pub struct Index {
    nodes: Vec<Node>,
    /// Entries that are not listed, with the reason (unsafe paths, unsupported entry types).
    pub rejected: Vec<Rejected>,
}

pub const ROOT: usize = 0;

impl Index {
    pub fn node(&self, n: usize) -> &Node {
        &self.nodes[n]
    }
    pub fn children(&self, n: usize) -> &[usize] {
        &self.nodes[n].children
    }
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    /// The folder (or file) at `path`, made of the names panels show (`docs/a.txt`); `""` is the root.
    pub fn lookup(&self, path: &str) -> Option<usize> {
        let mut cur = ROOT;
        for c in path.split('/').filter(|c| !c.is_empty()) {
            cur = *self.nodes[cur]
                .children
                .iter()
                .find(|&&k| self.nodes[k].name == c)?;
        }
        Some(cur)
    }

    /// `docs/a.txt` - the path of `n` in names panels show.
    pub fn path_of(&self, mut n: usize) -> String {
        let mut parts = vec![];
        while n != ROOT {
            parts.push(self.nodes[n].name.as_str());
            n = self.nodes[n].parent;
        }
        parts.reverse();
        parts.join("/")
    }

    /// The path of `n` inside the archive, by real names.
    pub fn raw_path(&self, mut n: usize) -> Vec<u8> {
        let mut parts = vec![];
        while n != ROOT {
            parts.push(self.nodes[n].raw());
            n = self.nodes[n].parent;
        }
        parts.reverse();
        parts.join(&b'/')
    }

    /// The nodes in `n`'s subtree (with `n`), parents before children.
    pub fn subtree(&self, n: usize) -> Vec<usize> {
        let mut out = vec![n];
        let mut i = 0;
        while i < out.len() {
            out.extend_from_slice(&self.nodes[out[i]].children);
            i += 1;
        }
        out
    }

    /// Is anything in or below `n` encrypted?
    pub fn any_encrypted(&self, n: usize) -> bool {
        self.subtree(n).into_iter().any(|k| self.nodes[k].encrypted)
    }

    /// Total size of the files in `n`'s subtree.
    pub fn tree_size(&self, n: usize) -> u64 {
        self.subtree(n)
            .into_iter()
            .map(|k| &self.nodes[k])
            .filter(|k| !k.is_dir())
            .map(|k| k.size)
            .sum()
    }
}

/// Builds an [`Index`]; the lookup maps it needs are dropped afterwards (only the tree is kept in memory).
pub(crate) struct Builder {
    nodes: Vec<Node>,
    rejected: Vec<Rejected>,
    /// (parent, raw name) -> the folder node with that name
    dirs: HashMap<(usize, Box<[u8]>), usize>,
    /// (parent, raw name) -> the last non-folder node with that name (tar hard links point at it)
    files: HashMap<(usize, Box<[u8]>), usize>,
    /// (parent, shown name), to keep shown names unique
    shown: HashSet<(usize, String)>,
}

/// The components of `path`, or why it must not be extracted. An absolute path (`tar -P`) is taken from the top of the
/// archive, as tar does it.
fn split(path: &[u8]) -> Result<Vec<&[u8]>, &'static str> {
    if path.contains(&0) {
        return Err("contains a NUL byte");
    }
    let comps: Vec<&[u8]> = path
        .split(|&b| b == b'/')
        .filter(|c| !c.is_empty() && *c != b".")
        .collect();
    if comps.iter().any(|c| *c == b"..") {
        return Err("contains \"..\"");
    }
    if let Some(first) = comps.first() {
        if first.len() == 2 && first[0].is_ascii_alphabetic() && first[1] == b':' {
            return Err("drive letter");
        }
    }
    Ok(comps)
}

impl Builder {
    pub fn new() -> Builder {
        Builder {
            nodes: vec![Node {
                name: String::new(),
                raw: None,
                kind: Kind::Dir,
                size: 0,
                packed: 0,
                mtime: None,
                mode: 0,
                encrypted: false,
                entry: None,
                parent: ROOT,
                children: vec![],
            }],
            rejected: vec![],
            dirs: HashMap::new(),
            files: HashMap::new(),
            shown: HashSet::new(),
        }
    }

    pub fn finish(self) -> Index {
        Index {
            nodes: self.nodes,
            rejected: self.rejected,
        }
    }

    pub fn reject(&mut self, path: &[u8], why: &str) {
        self.rejected.push(Rejected {
            path: path.strip_prefix(b"./").unwrap_or(path).to_vec(),
            why: why.to_string(),
        });
    }

    /// A new child of `parent`, with a shown name that is unique there.
    fn push(&mut self, parent: usize, raw: &[u8], meta: Meta, entry: Option<usize>) -> usize {
        let base = String::from_utf8_lossy(raw).into_owned();
        let mut name = base.clone();
        let mut k = 1;
        while !self.shown.insert((parent, name.clone())) {
            k += 1;
            name = format!("{base} ~{k}");
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            raw: (name.as_bytes() != raw).then(|| raw.into()),
            name,
            kind: meta.kind,
            size: meta.size,
            packed: meta.packed,
            mtime: crate::entry::sane_time(meta.mtime),
            mode: meta.mode,
            encrypted: meta.encrypted,
            entry,
            parent,
            children: vec![],
        });
        self.nodes[parent].children.push(id);
        id
    }

    fn implicit_dir() -> Meta {
        Meta {
            kind: Kind::Dir,
            size: 0,
            packed: 0,
            mtime: None,
            mode: 0,
            encrypted: false,
        }
    }

    /// Size of node `n` so far (a hard link shows its target's size).
    pub fn size_of(&self, n: usize) -> u64 {
        self.nodes[n].size
    }

    /// The node of an earlier non-folder entry at `path` (for tar hard links).
    pub fn find_file(&self, path: &[u8]) -> Option<usize> {
        let comps = split(path).ok()?;
        let (last, dirs) = comps.split_last()?;
        let mut cur = ROOT;
        for c in dirs {
            cur = *self.dirs.get(&(cur, Box::from(*c)))?;
        }
        self.files.get(&(cur, Box::from(*last))).copied()
    }

    /// Adds archive entry `entry` at `path` (bytes as they will be named on disk, `/`-separated).
    pub fn add(&mut self, path: &[u8], meta: Meta, entry: usize) {
        let comps = match split(path) {
            Ok(c) => c,
            Err(why) => return self.reject(path, why),
        };
        let Some((last, dirs)) = comps.split_last() else {
            return; // "./" - the archive root itself
        };
        let mut cur = ROOT;
        for c in dirs {
            let key = (cur, Box::from(*c));
            cur = match self.dirs.get(&key) {
                Some(&d) => d,
                None => {
                    let d = self.push(cur, c, Self::implicit_dir(), None);
                    self.dirs.insert(key, d);
                    d
                }
            };
        }
        let key = (cur, Box::from(*last));
        if meta.kind == Kind::Dir {
            if let Some(&d) = self.dirs.get(&key) {
                // a folder listed after its contents (or twice): it only brings its own details
                let n = &mut self.nodes[d];
                n.mtime = crate::entry::sane_time(meta.mtime);
                (n.mode, n.entry) = (meta.mode, Some(entry));
                return;
            }
            let d = self.push(cur, last, meta, Some(entry));
            self.dirs.insert(key, d);
        } else {
            let f = self.push(cur, last, meta, Some(entry));
            self.files.insert(key, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(size: u64) -> Meta {
        Meta {
            kind: Kind::File,
            size,
            packed: size,
            mtime: None,
            mode: 0o644,
            encrypted: false,
        }
    }
    fn dir() -> Meta {
        Meta {
            kind: Kind::Dir,
            ..file(0)
        }
    }

    #[test]
    fn implicit_folders_duplicates_and_unsafe_paths() {
        let mut b = Builder::new();
        b.add(b"a/b/c.txt", file(3), 0);
        b.add(b"a/", dir(), 1); // listed after its contents: details only
        b.add(b"./a/b/c.txt", file(5), 2); // duplicate name
        b.add(b"../evil", file(1), 3);
        b.add(b"/etc/passwd", file(1), 4);
        b.add(b"C:/x", file(1), 5);
        b.add(b"x/../../y", file(1), 6);
        b.add(b"f\xff", file(1), 7);
        b.add("f\u{FFFD}".as_bytes(), file(1), 8);
        let ix = b.finish();
        let a = ix.lookup("a").unwrap();
        assert_eq!(
            ix.node(a).entry,
            Some(1),
            "the explicit folder entry is merged in"
        );
        let names: Vec<_> = ix
            .children(ix.lookup("a/b").unwrap())
            .iter()
            .map(|&n| ix.node(n).name.clone())
            .collect();
        assert_eq!(names, ["c.txt", "c.txt ~2"]);
        assert_eq!(ix.node(ix.lookup("a/b/c.txt ~2").unwrap()).raw(), b"c.txt");
        assert_eq!(ix.rejected.len(), 3);
        assert_eq!(ix.tree_size(ROOT), 3 + 5 + 1 + 1 + 1);
        assert!(ix.lookup("etc/passwd").is_some(), "taken from the top");
        let lossy = ix.lookup("f\u{FFFD}").unwrap();
        let exact = ix.lookup("f\u{FFFD} ~2").unwrap();
        assert_eq!(ix.node(lossy).raw(), b"f\xff");
        assert_eq!(ix.node(exact).raw(), "f\u{FFFD}".as_bytes());
        assert_eq!(ix.path_of(ix.lookup("a/b/c.txt").unwrap()), "a/b/c.txt");
    }
}
