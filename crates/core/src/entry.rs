use std::cmp::Ordering;
use std::ffi::OsString;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug)]
pub struct Entry {
    /// Full file name (with extension) for display, sorting and selection. Unique within its folder.
    /// For names that are not valid UTF-8 this is only an approximation: use [`Entry::raw`] / [`Entry::path_in`]
    /// to reach the file.
    pub name: String,
    /// The name exactly as on disk.
    pub raw: OsString,
    /// Lower-cased name, cached for sorting and searching.
    pub name_lower: String,
    /// Byte index in `name` where the extension starts (without the dot); `name.len()` if none.
    pub ext_start: usize,
    pub is_dir: bool,
    pub is_link: bool,
    pub is_parent: bool,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub mode: u32,
    /// Listed but its details could not be read (e.g. a folder with read but no search permission):
    /// size, date and permissions are unknown.
    pub unknown: bool,
}

impl Entry {
    /// Full path of this entry inside `dir` (uses the exact on-disk name).
    pub fn path_in(&self, dir: &Path) -> PathBuf {
        dir.join(&self.raw)
    }
    /// The name is not valid UTF-8, so `name` differs from what is on disk.
    pub fn lossy(&self) -> bool {
        self.raw.to_str().is_none()
    }
    pub fn stem(&self) -> &str {
        if self.ext_start >= self.name.len() {
            &self.name
        } else {
            &self.name[..self.ext_start - 1]
        }
    }
    pub fn ext(&self) -> &str {
        if self.ext_start >= self.name.len() {
            ""
        } else {
            &self.name[self.ext_start..]
        }
    }
    pub fn parent_entry() -> Entry {
        Entry {
            name: "..".into(),
            raw: "..".into(),
            name_lower: "..".into(),
            ext_start: 2,
            is_dir: true,
            is_link: false,
            is_parent: true,
            size: 0,
            mtime: None,
            mode: 0,
            unknown: false,
        }
    }
    /// `drwxr-xr-x` style attribute string.
    pub fn attr_string(&self) -> String {
        if self.is_parent {
            return String::new();
        }
        let m = self.mode;
        let mut s = String::with_capacity(10);
        s.push(if self.is_link {
            'l'
        } else if self.is_dir {
            'd'
        } else {
            '-'
        });
        if self.unknown {
            s.push_str("?????????");
            return s;
        }
        for (i, c) in "rwxrwxrwx".chars().enumerate() {
            s.push(if m & (1 << (8 - i)) != 0 { c } else { '-' });
        }
        s
    }
}

/// An entry with only its name and kind known.
fn bare_entry(name: String, raw: OsString, is_link: bool, is_dir: bool) -> Entry {
    let ext_start = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => i + 1,
        _ => name.len(),
    };
    Entry {
        name_lower: name.to_lowercase(),
        name,
        raw,
        ext_start,
        is_dir,
        is_link,
        is_parent: false,
        size: 0,
        mtime: None,
        mode: 0,
        unknown: true,
    }
}

impl Entry {
    /// An entry that is not a file on disk (inside an archive): everything is given.
    pub fn virtual_entry(
        name: String,
        is_dir: bool,
        is_link: bool,
        size: u64,
        mtime: Option<SystemTime>,
        mode: u32,
    ) -> Entry {
        Entry {
            size,
            mtime,
            mode,
            unknown: false,
            raw: OsString::from(&name),
            ..bare_entry(name, OsString::new(), is_link, is_dir)
        }
    }
}

fn make_entry(
    name: String,
    raw: OsString,
    md: &std::fs::Metadata,
    is_link: bool,
    is_dir: bool,
) -> Entry {
    Entry {
        size: md.len(),
        mtime: sane_time(md.modified().ok()),
        mode: md.permissions().mode(),
        unknown: false,
        ..bare_entry(name, raw, is_link, is_dir)
    }
}

/// `t`, unless it is so far off (over 250 000 years) that it cannot be shown as a date: damaged archives and
/// some filesystems hold such times, and the date library panics on them.
pub fn sane_time(t: Option<SystemTime>) -> Option<SystemTime> {
    const LIMIT: u64 = 8_000_000_000_000;
    t.filter(|t| {
        let off = match t.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => d,
            Err(e) => e.duration(),
        };
        off.as_secs() < LIMIT
    })
}

/// Reads a directory (no `..` entry, unsorted).
pub fn read_dir(path: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut lossy = Vec::new();
    for de in std::fs::read_dir(path)? {
        let Ok(de) = de else { continue };
        let raw = de.file_name();
        let name = raw.to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        if raw.to_str().is_none() {
            lossy.push(out.len());
        }
        let md = match de.metadata() {
            Ok(md) => md,
            Err(_) => {
                // still listed (it exists, and can be renamed or deleted), just without details;
                // the kind comes from the directory entry itself where the filesystem records it
                let ft = de.file_type().ok();
                let is_link = ft.is_some_and(|t| t.is_symlink());
                let is_dir = ft.is_some_and(|t| t.is_dir());
                out.push(bare_entry(name, raw, is_link, is_dir));
                continue;
            }
        };
        let is_link = md.file_type().is_symlink();
        let (md, is_dir) = if is_link {
            match std::fs::metadata(de.path()) {
                Ok(t) => {
                    let d = t.is_dir();
                    (t, d)
                }
                Err(_) => (md, false),
            }
        } else {
            let d = md.is_dir();
            (md, d)
        };
        out.push(make_entry(name, raw, &md, is_link, is_dir));
    }
    // Two different byte names can look the same once made displayable ("f\xff" and "f\u{FFFD}").
    // Give each such name a visible suffix so that selection and the cursor never mix them up.
    if !lossy.is_empty() {
        let mut taken: std::collections::HashSet<String> = out
            .iter()
            .filter(|e| !e.lossy())
            .map(|e| e.name.clone())
            .collect();
        for i in lossy {
            let base = out[i].name.clone();
            let mut name = base.clone();
            let mut k = 1;
            while !taken.insert(name.clone()) {
                k += 1;
                name = format!("{base} ~{k}");
            }
            if name != base {
                let e = &mut out[i];
                e.name_lower = name.to_lowercase();
                e.ext_start = name.len();
                e.name = name;
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SortKey {
    Name,
    Ext,
    Size,
    Date,
}

#[derive(Clone, Copy, Debug)]
pub struct Sort {
    pub key: SortKey,
    pub reverse: bool,
}
impl Default for Sort {
    fn default() -> Self {
        Sort {
            key: SortKey::Name,
            reverse: false,
        }
    }
}

/// The accented lower-case letters, each group behind the letter it is sorted after.
const ACCENTED: &[&str] = &[
    "aàáâãäåæāăą",
    "cçćĉċč",
    "dðďđ",
    "eèéêëēĕėęě",
    "gĝğġģ",
    "hĥħ",
    "iìíîïĩīĭįı",
    "jĵ",
    "kķ",
    "lĺļľŀł",
    "nñńņňŋ",
    "oòóôõöøōŏőœ",
    "rŕŗř",
    "sßśŝşšș",
    "tþţťŧț",
    "uùúûüũūŭůűų",
    "wŵ",
    "yýÿŷ",
    "zźżž",
];

/// Where a lower-case letter is sorted: an accented one right after its plain letter, as a letter of its own
/// (`l`, `ł`, `m`), instead of after `z`.
fn letter_key(c: char) -> (char, char) {
    if c.is_ascii() {
        return (c, c);
    }
    let group = ACCENTED.iter().find(|g| g.contains(c));
    (group.and_then(|g| g.chars().next()).unwrap_or(c), c)
}

/// The character of `s` that byte `i` belongs to.
fn char_at(s: &str, mut i: usize) -> Option<char> {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    s[i..].chars().next()
}

/// "Natural" comparison of lower-case names: digit runs compare numerically, accented letters follow their plain
/// letter.
pub fn natural_cmp(sa: &str, sb: &str) -> Ordering {
    let (a, b) = (sa.as_bytes(), sb.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let si = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let (na, nb) = (trim0(&a[si..i]), trim0(&b[sj..j]));
            let o = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if o != Ordering::Equal {
                return o;
            }
        } else {
            if a[i] != b[j] {
                if a[i].is_ascii() && b[j].is_ascii() {
                    return a[i].cmp(&b[j]);
                }
                // everything before is equal, so both are inside the character that differs
                let key = |s, i| char_at(s, i).map(letter_key);
                return key(sa, i).cmp(&key(sb, j));
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}
fn trim0(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|&&c| c == b'0').count();
    &s[n..]
}

fn lower(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().flat_map(char::to_lowercase)
}

/// By name; only the same name is equal, so the order never depends on how the disk lists the files.
fn by_name(a: &Entry, b: &Entry) -> Ordering {
    natural_cmp(&a.name_lower, &b.name_lower)
        .then_with(|| a.name_lower.cmp(&b.name_lower))
        .then_with(|| a.name.cmp(&b.name))
}

/// Sorts entries: directories always first, then by the chosen key. Equal sizes and dates are sorted by name, always
/// from A to Z.
pub fn sort_entries(v: &mut [Entry], s: Sort) {
    v.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let o = match s.key {
                SortKey::Name => by_name(a, b),
                SortKey::Ext => lower(a.ext())
                    .map(letter_key)
                    .cmp(lower(b.ext()).map(letter_key))
                    .then_with(|| by_name(a, b)),
                SortKey::Size => {
                    if a.is_dir {
                        by_name(a, b)
                    } else {
                        a.size.cmp(&b.size)
                    }
                }
                SortKey::Date => a.mtime.cmp(&b.mtime),
            };
            let o = if s.reverse { o.reverse() } else { o };
            o.then_with(|| by_name(a, b))
        })
    });
}

/// Returns (free, total) bytes of the filesystem containing `path`; `None` when it does not tell (some FUSE
/// filesystems and /proc report a size of 0, which does not mean that they are full).
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    if st.f_blocks == 0 {
        return None;
    }
    let bs = st.f_frsize as u64;
    Some((st.f_bavail as u64 * bs, st.f_blocks as u64 * bs))
}

/// Human readable size: `123`, `1.5 K`, `12.3 M` ...
pub fn format_size(n: u64) -> String {
    if n < 1024 {
        return n.to_string();
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 5 {
        v /= 1024.0;
        i += 1;
    }
    format!("{:.1} {}", v, ['B', 'K', 'M', 'G', 'T', 'P'][i])
}

/// Exact byte count with thousands separators: 1234567 -> "1 234 567".
pub fn format_size_full(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with read but no search permission can be listed, but its entries cannot be stat'ed:
    /// they must still show up (with unknown details), not vanish.
    #[test]
    fn entries_that_cannot_be_stated_are_listed() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return; // root can stat anything
        }
        let d = std::env::temp_dir().join(format!("wincom_e_nox_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "x").unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o644)).unwrap();
        let v = read_dir(&d, true);
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        let v = v.unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(v.len(), 2);
        let a = v.iter().find(|e| e.name == "a.txt").unwrap();
        assert!(a.unknown && !a.is_dir && a.ext() == "txt");
        assert_eq!(a.attr_string(), "-?????????");
        let sub = v.iter().find(|e| e.name == "sub").unwrap();
        assert!(sub.unknown && sub.is_dir);
    }
    /// Regression: "f\xff" and "f\u{FFFD}" used to be one entry name, so deleting one removed the other.
    #[test]
    fn non_utf8_names_stay_distinct() {
        use std::os::unix::ffi::OsStrExt;
        let d = std::env::temp_dir().join(format!("wincom_e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let raw = std::ffi::OsStr::from_bytes(b"f\xff");
        std::fs::write(d.join(raw), "RAW").unwrap();
        std::fs::write(d.join("f\u{FFFD}"), "OTHER").unwrap();
        let v = read_dir(&d, true).unwrap();
        assert_eq!(v.len(), 2);
        assert_ne!(v[0].name, v[1].name, "display names are unique");
        for e in &v {
            let want = if e.lossy() { "RAW" } else { "OTHER" };
            assert_eq!(std::fs::read_to_string(e.path_in(&d)).unwrap(), want);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn full_size() {
        assert_eq!(format_size_full(0), "0");
        assert_eq!(format_size_full(1234567), "1 234 567");
        assert_eq!(format_size_full(999), "999");
    }
    #[test]
    fn natural() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(
            natural_cmp("a01", "a1"),
            Ordering::Equal.then(Ordering::Equal)
        );
        assert_eq!(natural_cmp("abc", "abd"), Ordering::Less);
    }
    #[test]
    fn accented_letters_follow_their_plain_letter() {
        let sorted = [
            "1", "ala", "azot", "ąb", "bal", "cz", "ćma", "lis", "lz", "łoś", "mak", "oz", "óz",
            "zebra", "źle", "żaba", "żaba2", "żaba10", "жук",
        ];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                assert_eq!(natural_cmp(a, b), i.cmp(&j), "{a} {b}");
            }
        }
    }
    #[test]
    fn equal_sizes_and_dates_are_sorted_by_name() {
        let d = std::env::temp_dir().join(format!("wincom_e_ties_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for n in ["c", "a1", "B", "a01", "a10", "big"] {
            std::fs::write(d.join(n), if n == "big" { "xx" } else { "x" }).unwrap();
            let f = std::fs::File::open(d.join(n)).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        }
        let listed = read_dir(&d, true).unwrap();
        let names = |key, reverse, turned: bool| {
            let mut v = listed.clone();
            if turned {
                v.reverse(); // another order on disk
            }
            sort_entries(&mut v, Sort { key, reverse });
            v.into_iter().map(|e| e.name).collect::<Vec<_>>().join(" ")
        };
        for turned in [false, true] {
            assert_eq!(names(SortKey::Name, false, turned), "a01 a1 a10 B big c");
            assert_eq!(names(SortKey::Name, true, turned), "c big B a10 a1 a01");
            assert_eq!(names(SortKey::Size, false, turned), "a01 a1 a10 B c big");
            assert_eq!(names(SortKey::Size, true, turned), "big a01 a1 a10 B c");
            assert_eq!(names(SortKey::Date, true, turned), "a01 a1 a10 B big c");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn sizes() {
        assert_eq!(format_size(512), "512");
        assert_eq!(format_size(1536), "1.5 K");
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    #[test]
    #[ignore]
    fn big_dir() {
        let p = std::path::Path::new(&std::env::var("WC_BIG").unwrap()).to_path_buf();
        let t = std::time::Instant::now();
        let mut v = read_dir(&p, true).unwrap();
        let t_read = t.elapsed();
        let t = std::time::Instant::now();
        sort_entries(&mut v, Sort::default());
        println!(
            "entries={} read+stat={:?} sort={:?}",
            v.len(),
            t_read,
            t.elapsed()
        );
    }
}
