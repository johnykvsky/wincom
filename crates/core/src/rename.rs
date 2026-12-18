//! Multi-rename: name templates, search & replace, case changes, counters, collision checks and safe application.
use crate::fsx;
use chrono::{DateTime, Datelike, Local, Timelike};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaseMode {
    Keep,
    Lower,
    Upper,
    FirstUpper,
    Words,
}
impl CaseMode {
    pub const ALL: [(CaseMode, &'static str); 5] = [
        (CaseMode::Keep, "unchanged"),
        (CaseMode::Lower, "lower case"),
        (CaseMode::Upper, "UPPER CASE"),
        (CaseMode::FirstUpper, "First upper"),
        (CaseMode::Words, "Every Word Upper"),
    ];
}

#[derive(Clone, Debug, PartialEq)]
pub struct Opts {
    /// Template for the name part. Tags: [N] name, [N2-5] chars 2..5, [N3,2] 2 chars from 3, [E] extension,
    /// [C] counter, [Y] [M] [D] [h] [m] [s] modification date/time.
    pub name_mask: String,
    pub ext_mask: String,
    pub find: String,
    pub replace: String,
    pub find_case_sensitive: bool,
    pub case: CaseMode,
    pub counter_start: u64,
    pub counter_step: u64,
    pub counter_digits: usize,
}
impl Default for Opts {
    fn default() -> Self {
        Opts {
            name_mask: "[N]".into(),
            ext_mask: "[E]".into(),
            find: String::new(),
            replace: String::new(),
            find_case_sensitive: false,
            case: CaseMode::Keep,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 1,
        }
    }
}

pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub mtime: Option<SystemTime>,
}

fn split_name(item: &Item) -> (String, String) {
    match item.name.rfind('.') {
        Some(i) if i > 0 && !item.is_dir => {
            (item.name[..i].to_string(), item.name[i + 1..].to_string())
        }
        _ => (item.name.clone(), String::new()),
    }
}

fn expand(
    mask: &str,
    stem: &str,
    ext: &str,
    counter: u64,
    o: &Opts,
    mtime: Option<SystemTime>,
) -> String {
    let dt: Option<DateTime<Local>> = mtime.map(Into::into);
    let chars: Vec<char> = stem.chars().collect();
    let mut out = String::new();
    let m: Vec<char> = mask.chars().collect();
    let mut i = 0;
    while i < m.len() {
        if m[i] == '[' {
            if let Some(len) = m[i + 1..].iter().position(|&c| c == ']') {
                let tag: String = m[i + 1..i + 1 + len].iter().collect();
                if let Some(rep) = tag_value(&tag, &chars, ext, counter, o, &dt) {
                    out += &rep;
                    i += len + 2;
                    continue;
                }
            }
        }
        out.push(m[i]);
        i += 1;
    }
    out
}

fn tag_value(
    tag: &str,
    stem: &[char],
    ext: &str,
    counter: u64,
    o: &Opts,
    dt: &Option<DateTime<Local>>,
) -> Option<String> {
    let num2 = |v: u32| format!("{v:02}");
    match tag {
        "E" => return Some(ext.to_string()),
        "C" => return Some(format!("{:0w$}", counter, w = o.counter_digits.max(1))),
        "Y" => return Some(dt.map(|d| format!("{:04}", d.year())).unwrap_or_default()),
        "M" => return Some(dt.map(|d| num2(d.month())).unwrap_or_default()),
        "D" => return Some(dt.map(|d| num2(d.day())).unwrap_or_default()),
        "h" => return Some(dt.map(|d| num2(d.hour())).unwrap_or_default()),
        "m" => return Some(dt.map(|d| num2(d.minute())).unwrap_or_default()),
        "s" => return Some(dt.map(|d| num2(d.second())).unwrap_or_default()),
        "N" => return Some(stem.iter().collect()),
        _ => {}
    }
    let r = tag.strip_prefix('N')?;
    let n = stem.len();
    let (from, count): (usize, usize) = if let Some((a, b)) = r.split_once(',') {
        (a.parse::<usize>().ok()?.max(1) - 1, b.parse().ok()?)
    } else if let Some((a, b)) = r.split_once('-') {
        let from = if a.is_empty() {
            1
        } else {
            a.parse::<usize>().ok()?
        }
        .max(1)
            - 1;
        let to = if b.is_empty() {
            n
        } else {
            b.parse::<usize>().ok()?
        };
        (from, to.saturating_sub(from))
    } else {
        let k = r.parse::<usize>().ok()?.max(1);
        (k - 1, 1)
    };
    Some(stem.iter().skip(from).take(count).collect())
}

fn replace_str(s: &str, find: &str, rep: &str, case_sensitive: bool) -> String {
    if find.is_empty() {
        return s.to_string();
    }
    if case_sensitive {
        return s.replace(find, rep);
    }
    let (sl, fl): (Vec<char>, Vec<char>) = (s.chars().collect(), find.chars().collect());
    let low = |c: char| c.to_lowercase().next().unwrap_or(c);
    let mut out = String::new();
    let mut i = 0;
    while i < sl.len() {
        if i + fl.len() <= sl.len()
            && sl[i..i + fl.len()]
                .iter()
                .zip(&fl)
                .all(|(a, b)| low(*a) == low(*b))
        {
            out += rep;
            i += fl.len();
        } else {
            out.push(sl[i]);
            i += 1;
        }
    }
    out
}

fn apply_case(s: &str, c: CaseMode) -> String {
    match c {
        CaseMode::Keep => s.to_string(),
        CaseMode::Lower => s.to_lowercase(),
        CaseMode::Upper => s.to_uppercase(),
        CaseMode::FirstUpper => {
            let mut it = s.chars();
            it.next()
                .map(|f| f.to_uppercase().collect::<String>() + &it.as_str().to_lowercase())
                .unwrap_or_default()
        }
        CaseMode::Words => {
            let (mut out, mut up) = (String::new(), true);
            for ch in s.chars() {
                if up {
                    out.extend(ch.to_uppercase())
                } else {
                    out.extend(ch.to_lowercase())
                }
                up = matches!(ch, ' ' | '_' | '-' | '.' | '(' | '[');
            }
            out
        }
    }
}

/// New name for `item` (the `index`-th in the list).
pub fn new_name(item: &Item, index: usize, o: &Opts) -> String {
    let (stem, ext) = split_name(item);
    let counter = o.counter_start + o.counter_step * index as u64;
    let n = expand(&o.name_mask, &stem, &ext, counter, o, item.mtime);
    let e = if item.is_dir {
        String::new()
    } else {
        expand(&o.ext_mask, &stem, &ext, counter, o, item.mtime)
    };
    let full = if e.is_empty() { n } else { format!("{n}.{e}") };
    apply_case(
        &replace_str(&full, &o.find, &o.replace, o.find_case_sensitive),
        o.case,
    )
}

/// Per-item problem with the proposed names (invalid, duplicate, or colliding with an existing file).
/// `olds` are the current names exactly as on disk.
pub fn check(dir: &Path, olds: &[OsString], news: &[String]) -> Vec<Option<String>> {
    // on FAT / exFAT / casefolded folders "a.txt" and "A.txt" are one file: compare names the way the disk does
    let ci = olds
        .iter()
        .filter_map(|o| o.to_str())
        .find_map(|o| fsx::case_insensitive_with(dir, o))
        .unwrap_or(false);
    let key = |s: &str| if ci { s.to_lowercase() } else { s.to_string() };
    let old_keys: HashSet<String> = olds.iter().map(|o| key(&o.to_string_lossy())).collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for n in news {
        *seen.entry(key(n)).or_default() += 1;
    }
    olds.iter()
        .zip(news)
        .map(|(o, n)| {
            if let Some(p) = fsx::invalid_name(n) {
                return Some(p.to_string());
            }
            if seen[&key(n)] > 1 {
                return Some("duplicate name".into());
            }
            let unchanged = o.as_bytes() == n.as_bytes();
            let target = dir.join(n);
            if !unchanged
                && !old_keys.contains(&key(n))
                && fsx::exists(&target)
                && !fsx::same_inode(&dir.join(o), &target)
            {
                return Some("already exists".into());
            }
            None
        })
        .collect()
}

/// Renames files in `dir` (`(current name on disk, new name)` pairs). Every changed item first gets a temporary
/// name and then its new one, so swaps and chains (a→b, b→a) work, and no step ever replaces an existing file:
/// whatever fails is put back under its old name. Returns error messages (empty on success).
pub fn apply(dir: &Path, pairs: &[(OsString, String)]) -> Vec<String> {
    let mut errs = Vec::new();
    let mut parked = Vec::new();
    for (i, (o, n)) in pairs.iter().enumerate() {
        if o.as_bytes() == n.as_bytes() {
            continue;
        }
        if let Some(p) = fsx::invalid_name(n) {
            errs.push(format!("{} → {n}: {p}", o.to_string_lossy()));
            continue; // never moved, so it keeps its name and nobody can take it
        }
        let from = dir.join(o);
        let mut k = 0;
        loop {
            let t = dir.join(format!(".wincom_rename_{}_{}_{}", std::process::id(), i, k));
            match fsx::rename_noreplace(&from, &t) {
                Ok(()) => {
                    parked.push((t, o, n));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && k < 100 => k += 1,
                Err(e) => {
                    errs.push(format!("{}: {e}", o.to_string_lossy()));
                    break;
                }
            }
        }
    }
    for (t, o, n) in parked {
        if let Err(e) = fsx::rename_noreplace(&t, &dir.join(n)) {
            errs.push(format!("{} → {n}: {e}", o.to_string_lossy()));
            if let Err(e2) = fsx::rename_noreplace(&t, &dir.join(o)) {
                errs.push(format!(
                    "{}: could not restore the old name ({e2}); the file is now {}",
                    o.to_string_lossy(),
                    t.display()
                ));
            }
        }
    }
    fsx::sync_dir(dir);
    errs
}

/// Renames one file or folder (F2). Never replaces anything: an existing target - even a dangling symlink -
/// is an error. Renaming to the same name does nothing; a change of case only (on FAT / exFAT, where both
/// names are one file) goes through a temporary name.
pub fn rename_one(from: &Path, to: &Path) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    if let Some(n) = to.file_name().and_then(|n| n.to_str()) {
        if let Some(p) = fsx::invalid_name(n) {
            return Err(format!("{n}: {p}"));
        }
    }
    if fsx::same_inode(from, to) {
        let md = std::fs::symlink_metadata(to).map_err(|e| e.to_string())?;
        use std::os::unix::fs::MetadataExt;
        // one name of a hard-linked file pointing at another name is a different directory entry: refuse
        if md.is_dir() || md.nlink() == 1 {
            return fsx::rename_case_only(from, to).map_err(|e| e.to_string());
        }
    }
    match fsx::rename_noreplace(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(format!("{} already exists", to.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => Err(format!(
            "{}: is on another filesystem - use Move (F6)",
            to.display()
        )),
        Err(e) => Err(format!("{}: {e}", to.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn it(n: &str) -> Item {
        Item {
            name: n.into(),
            is_dir: false,
            mtime: None,
        }
    }
    #[test]
    fn templates() {
        let o = Opts {
            name_mask: "img_[C]_[N1-3]".into(),
            counter_digits: 3,
            counter_start: 7,
            ..Default::default()
        };
        assert_eq!(new_name(&it("holiday.JPG"), 0, &o), "img_007_hol.JPG");
        assert_eq!(new_name(&it("holiday.JPG"), 2, &o), "img_009_hol.JPG");
        let o = Opts {
            name_mask: "[N2,3]".into(),
            ext_mask: "txt".into(),
            ..Default::default()
        };
        assert_eq!(new_name(&it("abcdef.md"), 0, &o), "bcd.txt");
        let o = Opts {
            find: "OLD".into(),
            replace: "new".into(),
            case: CaseMode::Words,
            ..Default::default()
        };
        assert_eq!(new_name(&it("my_old file.txt"), 0, &o), "My_New File.Txt");
        assert_eq!(
            new_name(
                &Item {
                    name: "dir.v2".into(),
                    is_dir: true,
                    mtime: None
                },
                0,
                &Opts::default()
            ),
            "dir.v2"
        );
    }
    #[test]
    fn check_and_apply_swap() {
        let d = std::env::temp_dir().join(format!("wincom_r_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        std::fs::write(d.join("c"), "C").unwrap();
        let olds: Vec<OsString> = vec!["a".into(), "b".into()];
        assert_eq!(
            check(&d, &olds, &["b".into(), "a".into()]),
            vec![None, None],
            "swap is allowed"
        );
        assert!(
            check(&d, &olds, &["x".into(), "x".into()])[0].is_some(),
            "duplicates rejected"
        );
        assert!(
            check(&d, &olds, &["c".into(), "y".into()])[0].is_some(),
            "existing file rejected"
        );
        assert!(apply(&d, &[("a".into(), "b".into()), ("b".into(), "a".into())]).is_empty());
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "B");
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "A");
        // a 3-cycle
        assert!(apply(
            &d,
            &[
                ("a".into(), "b".into()),
                ("b".into(), "c".into()),
                ("c".into(), "a".into())
            ]
        )
        .is_empty());
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "C");
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
        assert_eq!(std::fs::read_to_string(d.join("c")).unwrap(), "A");

        let _ = std::fs::remove_dir_all(&d);
    }

    /// Regression: when one rename of a chain failed, the next one used to overwrite the file that stayed put.
    #[test]
    fn a_failed_rename_never_overwrites() {
        let d = std::env::temp_dir().join(format!("wincom_r2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let long = "x".repeat(300);
        let olds: Vec<OsString> = vec!["a".into(), "b".into()];
        assert!(
            check(&d, &olds, &["b".into(), long.clone()])[1].is_some(),
            "too long is caught early"
        );
        // apply on its own (as if the check had been bypassed) must still lose nothing
        let errs = apply(&d, &[("a".into(), "b".into()), ("b".into(), long)]);
        assert!(!errs.is_empty());
        let mut all: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        all.sort();
        assert_eq!(all, ["A", "B"], "both contents survive");
        assert_eq!(std::fs::read_to_string(d.join("b")).unwrap(), "B");
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "A");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Regression: a file created after the preview must not be overwritten by the rename.
    #[test]
    fn apply_does_not_overwrite_a_new_file() {
        let d = std::env::temp_dir().join(format!("wincom_r3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("z"), "appeared later").unwrap();
        assert_eq!(apply(&d, &[("a".into(), "z".into())]).len(), 1);
        assert_eq!(
            std::fs::read_to_string(d.join("z")).unwrap(),
            "appeared later"
        );
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "A");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_utf8_names_are_renamed_by_their_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let d = std::env::temp_dir().join(format!("wincom_r4_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let raw = std::ffi::OsStr::from_bytes(b"f\xff").to_os_string();
        std::fs::write(d.join(&raw), "RAW").unwrap();
        std::fs::write(d.join("f\u{FFFD}"), "OTHER").unwrap();
        assert!(apply(&d, &[(raw, "fixed".into())]).is_empty());
        assert_eq!(std::fs::read_to_string(d.join("fixed")).unwrap(), "RAW");
        assert_eq!(
            std::fs::read_to_string(d.join("f\u{FFFD}")).unwrap(),
            "OTHER"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_one_is_safe() {
        let d = std::env::temp_dir().join(format!("wincom_r5_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "A").unwrap();
        assert!(
            rename_one(&d.join("a"), &d.join("a")).is_ok(),
            "same name is a no-op"
        );
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "A");
        // a dangling symlink at the target is not silently replaced
        std::os::unix::fs::symlink(d.join("nowhere"), d.join("link")).unwrap();
        assert!(rename_one(&d.join("a"), &d.join("link")).is_err());
        assert!(std::fs::symlink_metadata(d.join("link")).is_ok());
        // a hard link of the same file is another name: not touched
        std::fs::hard_link(d.join("a"), d.join("h")).unwrap();
        assert!(rename_one(&d.join("a"), &d.join("h")).is_err());
        assert!(d.join("a").exists() && d.join("h").exists());
        // names with spaces are kept exactly
        rename_one(&d.join("a"), &d.join(" a ")).unwrap();
        assert_eq!(std::fs::read_to_string(d.join(" a ")).unwrap(), "A");
        assert!(rename_one(&d.join(" a "), &d.join("x".repeat(300))).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
