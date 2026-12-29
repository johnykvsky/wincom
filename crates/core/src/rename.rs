//! Multi-rename: name templates, search & replace, case changes, counters, collision checks and safe application.
use crate::fsx;
use chrono::{DateTime, Datelike, Local, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Opts {
    /// Template for the name part. Tags: [N] name, [N2-5] chars 2..5, [N3,2] 2 chars from 3, [N-5-] the last 5,
    /// [N-5,2] 2 chars from the 5th last, [N2--3] char 2 to the 3rd last; [E] extension, with the same ranges; [C] counter, [Y] [M] [D] [h] [m] [s] modification date/time.
    pub name_mask: String,
    pub ext_mask: String,
    pub find: String,
    pub replace: String,
    /// `find` is a regular expression; `$1` in `replace` is its first group
    pub regex: bool,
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
            regex: false,
            find_case_sensitive: false,
            case: CaseMode::Keep,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 1,
        }
    }
}

pub struct Item {
    /// see [`to_text`]
    name: String,
    /// the name on disk is valid UTF-8, so `name` is exactly that
    utf8: bool,
    is_dir: bool,
    mtime: Option<SystemTime>,
}

impl Item {
    /// `name` is the name on disk.
    pub fn new(name: &OsStr, is_dir: bool, mtime: Option<SystemTime>) -> Item {
        Item {
            name: to_text(name),
            utf8: name.to_str().is_some(),
            is_dir,
            mtime,
        }
    }

    /// The name on disk for this new name.
    fn disk_name(&self, text: &str) -> OsString {
        if self.utf8 {
            text.into()
        } else {
            to_name(text)
        }
    }
}

/// Characters nobody uses (a private area of Unicode), which stand for bytes that are not valid UTF-8.
const BYTES: u32 = 0x10F000;

/// The name as text. Bytes that are not valid UTF-8 are kept as characters of their own, so that they can be cut,
/// moved and put back by [`to_name`].
fn to_text(name: &OsStr) -> String {
    let mut s = String::new();
    for c in name.as_bytes().utf8_chunks() {
        s += c.valid();
        s.extend(
            c.invalid()
                .iter()
                .filter_map(|&b| char::from_u32(BYTES + u32::from(b))),
        );
    }
    s
}

fn to_name(text: &str) -> OsString {
    let mut v = Vec::with_capacity(text.len());
    for c in text.chars() {
        match (c as u32).checked_sub(BYTES).map(u8::try_from) {
            Some(Ok(b)) if b >= 0x80 => v.push(b),
            _ => v.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    OsString::from_vec(v)
}

fn split_name(item: &Item) -> (String, String) {
    match item.name.rfind('.') {
        // (a dot at the very end belongs to the name)
        Some(i) if i > 0 && i + 1 < item.name.len() && !item.is_dir => {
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
        "C" => {
            return Some(format!(
                "{:0w$}",
                counter,
                w = o.counter_digits.clamp(1, 20)
            ))
        }
        "Y" => return Some(dt.map(|d| format!("{:04}", d.year())).unwrap_or_default()),
        "M" => return Some(dt.map(|d| num2(d.month())).unwrap_or_default()),
        "D" => return Some(dt.map(|d| num2(d.day())).unwrap_or_default()),
        "h" => return Some(dt.map(|d| num2(d.hour())).unwrap_or_default()),
        "m" => return Some(dt.map(|d| num2(d.minute())).unwrap_or_default()),
        "s" => return Some(dt.map(|d| num2(d.second())).unwrap_or_default()),
        "N" => return Some(stem.iter().collect()),
        _ => {}
    }
    if let Some(r) = tag.strip_prefix('E') {
        return cut(&ext.chars().collect::<Vec<_>>(), r);
    }
    cut(stem, tag.strip_prefix('N')?)
}

/// The characters of `s` that a range picks: `3` the third, `2-5`, `2-`, `-5` (the first five), `3,2` two from the third.
/// Counted from the end: `-5-` the last five, `-5-3` or `-5--3`, `2--3`, `-5,2`. `None` if it is not a range.
fn cut(s: &[char], range: &str) -> Option<String> {
    let n = i64::try_from(s.len()).ok()?;
    let num = |t: &str| {
        let digits = !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        digits
            .then(|| t.parse::<u32>().ok())
            .flatten()
            .map(i64::from)
    };
    let back = |k: i64| n - k.max(1); // index of the k-th last
                                      // (from, to): indexes, `to` is not included
    let (from, to) = if let Some((a, count)) = range.split_once(',') {
        let from = match a.strip_prefix('-') {
            Some(a) => back(num(a)?),
            None => num(a)?.max(1) - 1,
        };
        (from, from + num(count)?)
    } else if let Some(r) = range.strip_prefix('-') {
        match r.split_once('-') {
            None => (0, num(r)?),
            Some((a, "")) => (back(num(a)?), n),
            Some((a, b)) => (
                back(num(a)?),
                back(num(b.strip_prefix('-').unwrap_or(b))?) + 1,
            ),
        }
    } else {
        match range.split_once('-') {
            None => {
                let k = num(range)?.max(1);
                (k - 1, k)
            }
            Some((a, "")) => (num(a)?.max(1) - 1, n),
            Some((a, b)) => {
                let to = match b.strip_prefix('-') {
                    Some(b) => back(num(b)?) + 1,
                    None => num(b)?,
                };
                (num(a)?.max(1) - 1, to)
            }
        }
    };
    let (from, to) = (from.clamp(0, n), to.clamp(0, n));
    Some(s[from as usize..to.max(from) as usize].iter().collect())
}

/// `$1` and `\1` (a group), `$0` (everything found) and `${name}` in the form the regex library wants: it would take
/// `$1_` for a group called "1_". Any other `$` is just that.
fn groups(replace: &str) -> String {
    let mut out = String::new();
    let mut rest = replace;
    while let Some(i) = rest.find(['$', '\\']) {
        out += &rest[..i];
        let sign = &rest[i..i + 1];
        rest = &rest[i + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            out += &format!("${{{}}}", &rest[..digits]);
            rest = &rest[digits..];
        } else if sign == "$" && rest.starts_with('{') && rest.contains('}') {
            out.push('$');
        } else if rest.starts_with(sign) {
            out += if sign == "$" { "$$" } else { sign }; // written twice: the character itself
            rest = &rest[1..];
        } else {
            out += if sign == "$" { "$$" } else { sign };
        }
    }
    out + rest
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

/// Makes new names with one set of options.
pub struct Namer<'a> {
    o: &'a Opts,
    /// with the text to put in
    regex: Option<(regex::Regex, String)>,
}

impl Namer<'_> {
    /// Fails if the regular expression is wrong.
    pub fn new(o: &Opts) -> Result<Namer<'_>, String> {
        let regex = if o.regex && !o.find.is_empty() {
            let re = regex::RegexBuilder::new(&o.find)
                .case_insensitive(!o.find_case_sensitive)
                .build()
                .map_err(|e| {
                    // a drawing of the place comes first
                    let e = e.to_string();
                    let last = e.lines().last().unwrap_or_default();
                    format!(
                        "Regular expression: {}",
                        last.strip_prefix("error: ").unwrap_or(last)
                    )
                })?;
            Some((re, groups(&o.replace)))
        } else {
            None
        };
        Ok(Namer { o, regex })
    }

    /// New name for `item` (the `index`-th in the list).
    pub fn name(&self, item: &Item, index: usize) -> OsString {
        let o = self.o;
        let (stem, ext) = split_name(item);
        let counter = o
            .counter_start
            .saturating_add(o.counter_step.saturating_mul(index as u64));
        let n = expand(&o.name_mask, &stem, &ext, counter, o, item.mtime);
        let e = if item.is_dir {
            String::new()
        } else {
            expand(&o.ext_mask, &stem, &ext, counter, o, item.mtime)
        };
        let full = if e.is_empty() { n } else { format!("{n}.{e}") };
        let replaced = match &self.regex {
            Some((re, with)) => re.replace_all(&full, with).into_owned(),
            None => replace_str(&full, &o.find, &o.replace, o.find_case_sensitive),
        };
        item.disk_name(&apply_case(&replaced, o.case))
    }
}

/// A list of names, one in a line, to change in a text editor. Fails for names that do not fit in a line.
pub fn write_list(names: &[OsString]) -> Result<String, String> {
    let mut s = String::new();
    for n in names {
        let text = to_text(n);
        if text.contains(['\n', '\r']) {
            return Err(format!("{:?} has a line break in its name", n));
        }
        s += &text;
        s.push('\n');
    }
    Ok(s)
}

/// The names in the changed `list`, for `items` in the same order.
pub fn read_list(list: &str, items: &[Item]) -> Result<Vec<OsString>, String> {
    let list = list.strip_prefix('\u{FEFF}').unwrap_or(list);
    let lines: Vec<&str> = list.lines().collect();
    if lines.len() != items.len() {
        return Err(format!(
            "the list has {} lines for {} files: each file needs its own line",
            lines.len(),
            items.len()
        ));
    }
    let names = items.iter().zip(lines).map(|(i, l)| i.disk_name(l));
    Ok(names.collect())
}

/// [`fsx::invalid_name`] for any name.
fn invalid(name: &OsStr) -> Option<&'static str> {
    match name.to_str() {
        Some(n) => fsx::invalid_name(n),
        // one character for one byte, for the length
        None => fsx::invalid_name(&name.to_string_lossy().replace('\u{FFFD}', "?")),
    }
}

/// Per-item problem with the proposed names (invalid, duplicate, or colliding with an existing file).
/// `olds` are the current names exactly as on disk.
pub fn check(dir: &Path, olds: &[OsString], news: &[OsString]) -> Vec<Option<String>> {
    // on FAT / exFAT / casefolded folders "a.txt" and "A.txt" are one file: compare names the way the disk does
    let ci = olds
        .iter()
        .filter_map(|o| o.to_str())
        .find_map(|o| fsx::case_insensitive_with(dir, o))
        .unwrap_or(false);
    let key = |s: &OsStr| match s.to_str() {
        Some(s) if ci => OsString::from(s.to_lowercase()),
        _ => s.to_os_string(),
    };
    let old_keys: HashSet<OsString> = olds.iter().map(|o| key(o)).collect();
    let mut seen: HashMap<OsString, usize> = HashMap::new();
    for n in news {
        *seen.entry(key(n)).or_default() += 1;
    }
    olds.iter()
        .zip(news)
        .map(|(o, n)| {
            if let Some(p) = invalid(n) {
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
pub fn apply(dir: &Path, pairs: &[(OsString, OsString)]) -> Vec<String> {
    let mut errs = Vec::new();
    let mut parked = Vec::new();
    for (i, (o, n)) in pairs.iter().enumerate() {
        if o.as_bytes() == n.as_bytes() {
            continue;
        }
        if let Some(p) = invalid(n) {
            errs.push(format!(
                "{} → {}: {p}",
                o.to_string_lossy(),
                n.to_string_lossy()
            ));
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
            errs.push(format!(
                "{} → {}: {e}",
                o.to_string_lossy(),
                n.to_string_lossy()
            ));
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
    fn new_name(item: &Item, index: usize, o: &Opts) -> OsString {
        Namer::new(o).unwrap().name(item, index)
    }
    fn it(n: &str) -> Item {
        Item::new(n.as_ref(), false, None)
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
                &Item::new("dir.v2".as_ref(), true, None),
                0,
                &Opts::default()
            ),
            "dir.v2"
        );
    }
    #[test]
    fn ranges() {
        let cut = |r: &str| cut(&"abcdefgh".chars().collect::<Vec<_>>(), r);
        for (range, want) in [
            ("3", "c"),
            ("9", ""),
            ("2-5", "bcde"),
            ("0-2", "ab"),
            ("5-2", ""),
            ("2-", "bcdefgh"),
            ("-3", "abc"),
            ("3,2", "cd"),
            ("7,9", "gh"),
            ("-3-", "fgh"),
            ("-99-", "abcdefgh"),
            ("-5-3", "def"),
            ("-5--3", "def"),
            ("2--3", "bcdef"),
            ("-5,2", "de"),
            ("-9,3", "ab"),
        ] {
            assert_eq!(cut(range).as_deref(), Some(want), "{range}");
        }
        for bad in [
            "",
            "-",
            "--",
            "--3",
            "a",
            "2-x",
            "2,",
            ",2",
            "+3",
            "99999999999999999999",
        ] {
            assert_eq!(cut(bad), None, "{bad}");
        }
        let o = Opts {
            name_mask: "[N-2-]-[E1-2]".into(),
            ..Default::default()
        };
        assert_eq!(new_name(&it("żółw.jpeg"), 0, &o), "łw-jp.jpeg");
        let o = Opts {
            name_mask: "[note][N]".into(),
            ..Default::default()
        };
        assert_eq!(new_name(&it("a.b"), 0, &o), "[note]a.b", "not a tag");
    }

    #[test]
    fn regular_expressions() {
        let new = |name: &str, find: &str, replace: &str| {
            let o = Opts {
                find: find.into(),
                replace: replace.into(),
                regex: true,
                ..Default::default()
            };
            new_name(&it(name), 0, &o)
        };
        assert_eq!(new("a-b.txt", r"(\w)-(\w)", "$2_$1_"), "b_a_.txt");
        assert_eq!(new("a-b.txt", r"(\w)-(\w)", r"\2x\1"), "bxa.txt");
        assert_eq!(new("IMG_01.jpg", r"^img_0*", ""), "1.jpg");
        assert_eq!(new("ŻÓŁW.txt", r"żół\w", "[$0]"), "[ŻÓŁW].txt");
        assert_eq!(new("a.txt", "a", r"$ $$5 $x \\"), r"$ $5 $x \.txt");
        assert_eq!(new("ab.txt", "(?<first>.)b", "${first}"), "a.txt");
        assert_eq!(new("a.txt", "", "x"), "a.txt");
        let bad = Opts {
            find: "(a".into(),
            regex: true,
            ..Default::default()
        };
        assert_eq!(
            Namer::new(&bad).err().unwrap(),
            "Regular expression: unclosed group"
        );
    }

    #[test]
    fn names_go_through_a_list() {
        let raws = [
            OsString::from("a b.txt"),
            OsString::from_vec(b"caf\xe9".to_vec()),
        ];
        let items: Vec<Item> = raws.iter().map(|r| Item::new(r, false, None)).collect();
        let list = write_list(&raws).unwrap();
        assert_eq!(read_list(&list, &items).unwrap(), raws);
        let changed = list.replace('\n', "!\r\n");
        let want = [
            OsString::from("a b.txt!"),
            OsString::from_vec(b"caf\xe9!".to_vec()),
        ];
        assert_eq!(read_list(&changed, &items).unwrap(), want);
        assert!(read_list("one\n", &items)
            .unwrap_err()
            .contains("1 lines for 2"));
        assert!(write_list(&["a\nb".into()]).is_err());
    }

    #[test]
    fn a_dot_at_the_end_stays() {
        for n in ["foo.", "a..", ".hidden", "a.b", "x"] {
            assert_eq!(new_name(&it(n), 0, &Opts::default()), n);
        }
    }

    /// Regression: bytes that are not UTF-8 were replaced, even in names nobody wanted to change.
    #[test]
    fn bytes_that_are_not_utf8_stay() {
        let raw = |b: &[u8]| OsString::from_vec(b.to_vec());
        let new = |b: &[u8], o: &Opts| new_name(&Item::new(&raw(b), false, None), 0, o);
        let same = Opts::default();
        assert_eq!(new(b"caf\xe9.txt", &same), raw(b"caf\xe9.txt"));
        let o = Opts {
            name_mask: "[N3-4]_[N]".into(),
            case: CaseMode::Upper,
            ..Default::default()
        };
        assert_eq!(new(b"caf\xe9.txt", &o), raw(b"F\xe9_CAF\xe9.TXT"));
        // two such names are not the same, and one byte counts as one
        let d = std::env::temp_dir();
        let long = [b'\xe9'; 200];
        let olds = [raw(b"a"), raw(b"b"), raw(b"c")];
        let news = [raw(b"\xe9"), raw(b"\xe8"), raw(&long)];
        assert_eq!(check(&d, &olds, &news), [None, None, None]);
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
            check(&d, &olds, &["b".into(), long.clone().into()])[1].is_some(),
            "too long is caught early"
        );
        // apply on its own (as if the check had been bypassed) must still lose nothing
        let errs = apply(&d, &[("a".into(), "b".into()), ("b".into(), long.into())]);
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
