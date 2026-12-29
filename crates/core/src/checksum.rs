//! Checksums (MD5, SHA-1, SHA-256, SHA-512): create for files, verify against a .md5/.sha256/... file.
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Algo {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algo {
    pub const ALL: [Algo; 4] = [Algo::Md5, Algo::Sha1, Algo::Sha256, Algo::Sha512];
    pub fn name(self) -> &'static str {
        match self {
            Algo::Md5 => "MD5",
            Algo::Sha1 => "SHA-1",
            Algo::Sha256 => "SHA-256",
            Algo::Sha512 => "SHA-512",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Algo::Md5 => "md5",
            Algo::Sha1 => "sha1",
            Algo::Sha256 => "sha256",
            Algo::Sha512 => "sha512",
        }
    }
    pub fn from_ext(e: &str) -> Option<Algo> {
        Algo::ALL
            .into_iter()
            .find(|a| a.ext().eq_ignore_ascii_case(e))
    }
    pub fn from_hex_len(n: usize) -> Option<Algo> {
        match n {
            32 => Some(Algo::Md5),
            40 => Some(Algo::Sha1),
            64 => Some(Algo::Sha256),
            128 => Some(Algo::Sha512),
            _ => None,
        }
    }
}

fn run<D: sha2::Digest>(
    path: &Path,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> std::io::Result<Option<String>> {
    let mut f = crate::fsx::open_regular(path)?;
    let mut h = D::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancel.load(Relaxed) {
            return Ok(None);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done.fetch_add(n as u64, Relaxed);
    }
    Ok(Some(
        h.finalize().iter().map(|b| format!("{b:02x}")).collect(),
    ))
}

/// Hex digest of a file; `Ok(None)` when cancelled. `done` is advanced by the bytes read.
pub fn hash_file(
    path: &Path,
    algo: Algo,
    cancel: &AtomicBool,
    done: &AtomicU64,
) -> std::io::Result<Option<String>> {
    match algo {
        Algo::Md5 => run::<md5::Md5>(path, cancel, done),
        Algo::Sha1 => run::<sha1::Sha1>(path, cancel, done),
        Algo::Sha256 => run::<sha2::Sha256>(path, cancel, done),
        Algo::Sha512 => run::<sha2::Sha512>(path, cancel, done),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Hash(String),
    Ok,
    Failed,
    Missing,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct Line {
    pub name: String,
    pub outcome: Outcome,
}

#[derive(Default)]
pub struct Job {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    /// set while the folders are still being searched for files
    pub listing: AtomicBool,
    pub results: Mutex<Vec<Line>>,
}

impl Job {
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Relaxed);
        if t == 0 {
            1.0
        } else {
            (self.done.load(Relaxed) as f32 / t as f32).min(1.0)
        }
    }
}

/// Files (recursing into folders) as (name relative to `base`, full path), sorted by name.
pub fn collect(base: &Path, paths: &[PathBuf], cancel: &AtomicBool) -> Vec<(String, PathBuf)> {
    fn walk(base: &Path, p: &Path, cancel: &AtomicBool, out: &mut Vec<(String, PathBuf)>) {
        if cancel.load(Relaxed) {
            return;
        }
        let Ok(md) = std::fs::symlink_metadata(p) else {
            return;
        };
        if md.is_dir() {
            let Ok(rd) = std::fs::read_dir(p) else { return };
            let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            kids.sort();
            for k in kids {
                walk(base, &k, cancel, out);
            }
        } else if md.is_file() || (md.file_type().is_symlink() && p.is_file()) {
            let name = p
                .strip_prefix(base)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned();
            out.push((name, p.to_path_buf()));
        }
    }
    let mut out = vec![];
    for p in paths {
        walk(base, p, cancel, &mut out);
    }
    out
}

/// Hashes all files in `paths` (names relative to `base`) in the background.
pub fn spawn_create(base: PathBuf, paths: Vec<PathBuf>, algo: Algo) -> Arc<Job> {
    let job = Arc::new(Job::default());
    job.listing.store(true, Relaxed);
    let j = job.clone();
    std::thread::spawn(move || {
        let files = collect(&base, &paths, &j.cancel);
        j.total.store(
            files
                .iter()
                .filter_map(|(_, p)| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .sum(),
            Relaxed,
        );
        j.listing.store(false, Relaxed);
        for (name, path) in files {
            if j.cancel.load(Relaxed) {
                break;
            }
            let outcome = match hash_file(&path, algo, &j.cancel, &j.done) {
                Ok(Some(h)) => Outcome::Hash(h),
                Ok(None) => break,
                Err(e) => Outcome::Error(e.to_string()),
            };
            j.results.lock().unwrap().push(Line { name, outcome });
        }
        j.finished.store(true, Relaxed);
    });
    job
}

/// What a checksum file says.
#[derive(Debug, Default, PartialEq)]
pub struct Sums {
    /// (hash in lower case, file name)
    pub entries: Vec<(String, String)>,
    /// numbers (from 1) of the lines that are neither checksums, comments nor empty
    pub unread: Vec<usize>,
}

/// Parses "<hex>  <name>" / "<hex> *<name>" lines (as written by md5sum, sha256sum, ...) and the BSD style
/// "SHA256 (<name>) = <hex>".
pub fn parse_sums(text: &str) -> Sums {
    let mut out = Sums::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        match parse_line(line) {
            Some(e) => out.entries.push(e),
            None => out.unread.push(i + 1),
        }
    }
    out
}

fn parse_line(line: &str) -> Option<(String, String)> {
    // a backslash in front of the line: the name is escaped
    let (escaped, line) = match line.strip_prefix('\\') {
        Some(l) => (true, l),
        None => (false, line),
    };
    let (hash, name) = gnu_line(line).or_else(|| bsd_line(line))?;
    let name = if escaped {
        unescape(name)?
    } else {
        name.to_string()
    };
    (!name.is_empty()).then(|| (hash.to_ascii_lowercase(), name))
}

fn hash_algo(hash: &str) -> Option<Algo> {
    let hex = hash.bytes().all(|c| c.is_ascii_hexdigit());
    Algo::from_hex_len(hash.len()).filter(|_| hex)
}

fn gnu_line(line: &str) -> Option<(&str, &str)> {
    let (hash, rest) = line.split_once(' ')?;
    hash_algo(hash)?;
    let name = rest
        .strip_prefix(' ')
        .or_else(|| rest.strip_prefix('*'))
        .unwrap_or(rest);
    Some((hash, name))
}

/// "SHA256 (name) = hex" (BSD, `sha256sum --tag`) or "SHA256(name)= hex" (openssl).
fn bsd_line(line: &str) -> Option<(&str, &str)> {
    let (algo, rest) = line.split_once('(')?;
    let (name, hash) = rest.rsplit_once(')')?;
    let hash = hash.trim_start().strip_prefix('=')?.trim();
    let algo = match algo.trim_end() {
        "MD5" => Algo::Md5,
        "SHA1" => Algo::Sha1,
        "SHA256" | "SHA2-256" => Algo::Sha256,
        "SHA512" | "SHA2-512" => Algo::Sha512,
        _ => return None, // others have hashes of the same lengths
    };
    (hash_algo(hash) == Some(algo)).then_some((hash, name))
}

/// Undoes the escaping of `sha256sum`; `None` when it is not valid.
fn unescape(name: &str) -> Option<String> {
    let mut out = String::new();
    let mut it = name.chars();
    while let Some(c) = it.next() {
        out.push(match c {
            '\\' => match it.next()? {
                '\\' => '\\',
                'n' => '\n',
                'r' => '\r',
                _ => return None,
            },
            c => c,
        });
    }
    Some(out)
}

/// Text for a checksum file, like `sha256sum` writes it: a name with a backslash or a line break is escaped, and a
/// backslash in front of the line says so.
pub fn format_sums(lines: &[Line]) -> String {
    lines
        .iter()
        .filter_map(|l| match &l.outcome {
            Outcome::Hash(h) if l.name.contains(['\\', '\n', '\r']) => {
                let name = l
                    .name
                    .replace('\\', "\\\\")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r");
                Some(format!("\\{h}  {name}\n"))
            }
            Outcome::Hash(h) => Some(format!("{h}  {}\n", l.name)),
            _ => None,
        })
        .collect()
}

/// The report about lines that were not understood: a file listed there was not checked.
fn unread_lines(sumfile: &Path, unread: &[usize]) -> Line {
    let mut which: Vec<String> = unread.iter().take(10).map(usize::to_string).collect();
    if unread.len() > which.len() {
        which.push("...".into());
    }
    Line {
        name: sumfile
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        outcome: Outcome::Error(format!(
            "{} line(s) not understood, so not checked: line {}",
            unread.len(),
            which.join(", ")
        )),
    }
}

/// The file that `name` in a checksum file in `dir` stands for. Windows programs write `sub\file`; a backslash may also
/// belong to the name, so that comes first.
fn listed_file(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    if name.contains('\\') && std::fs::symlink_metadata(&path).is_err() {
        let other = dir.join(name.replace('\\', "/"));
        if other.exists() {
            return other;
        }
    }
    path
}

/// Verifies the files listed in `sumfile` (names are relative to the checksum file's folder).
pub fn spawn_verify(sumfile: PathBuf) -> Arc<Job> {
    let job = Arc::new(Job::default());
    let j = job.clone();
    let dir = sumfile.parent().map(Path::to_path_buf).unwrap_or_default();
    let Sums { entries, unread } = std::fs::read(&sumfile)
        .map(|b| parse_sums(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    job.total.store(
        entries
            .iter()
            .filter_map(|(_, n)| std::fs::metadata(listed_file(&dir, n)).ok())
            .map(|m| m.len())
            .sum(),
        Relaxed,
    );
    if entries.is_empty() {
        j.results.lock().unwrap().push(Line {
            name: sumfile.display().to_string(),
            outcome: Outcome::Error("no checksums found in this file".into()),
        });
    } else if !unread.is_empty() {
        let line = unread_lines(&sumfile, &unread);
        j.results.lock().unwrap().push(line);
    }
    std::thread::spawn(move || {
        for (hash, name) in entries {
            if j.cancel.load(Relaxed) {
                break;
            }
            let path = listed_file(&dir, &name);
            let outcome = if !path.exists() {
                Outcome::Missing
            } else {
                let algo = Algo::from_hex_len(hash.len()).unwrap();
                match hash_file(&path, algo, &j.cancel, &j.done) {
                    Ok(Some(h)) => {
                        if h == hash {
                            Outcome::Ok
                        } else {
                            Outcome::Failed
                        }
                    }
                    Ok(None) => break,
                    Err(e) => Outcome::Error(e.to_string()),
                }
            };
            j.results.lock().unwrap().push(Line { name, outcome });
        }
        j.finished.store(true, Relaxed);
    });
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wait(j: &Job) {
        for _ in 0..500 {
            if j.finished.load(Relaxed) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timeout")
    }

    #[test]
    fn known_digests_and_verify() {
        let d = std::env::temp_dir().join(format!("wc_sum_{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "abc").unwrap();
        std::fs::write(d.join("sub/b.txt"), "").unwrap();
        let paths = vec![d.join("a.txt"), d.join("sub")];
        let files = collect(&d, &paths, &AtomicBool::new(false));
        let create = |a| spawn_create(d.clone(), paths.clone(), a);
        assert_eq!(
            files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(),
            ["a.txt", "sub/b.txt"]
        );
        let j = create(Algo::Sha256);
        wait(&j);
        let r = j.results.lock().unwrap().clone();
        assert_eq!(
            r[0].outcome,
            Outcome::Hash(
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()
            )
        );
        assert_eq!(
            r[1].outcome,
            Outcome::Hash(
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into()
            )
        );
        let j = create(Algo::Md5);
        wait(&j);
        assert_eq!(
            j.results.lock().unwrap()[0].outcome,
            Outcome::Hash("900150983cd24fb0d6963f7d28e17f72".into())
        );
        let j = create(Algo::Sha1);
        wait(&j);
        assert_eq!(
            j.results.lock().unwrap()[0].outcome,
            Outcome::Hash("a9993e364706816aba3e25717850c26c9cd0d89d".into())
        );
        // write a sum file, verify it, then break one file and delete another
        let sums = format_sums(&j.results.lock().unwrap());
        std::fs::write(d.join("x.sha1"), &sums).unwrap();
        let v = spawn_verify(d.join("x.sha1"));
        wait(&v);
        assert!(v
            .results
            .lock()
            .unwrap()
            .iter()
            .all(|l| l.outcome == Outcome::Ok));
        std::fs::write(d.join("a.txt"), "changed").unwrap();
        std::fs::remove_file(d.join("sub/b.txt")).unwrap();
        let v = spawn_verify(d.join("x.sha1"));
        wait(&v);
        let r = v.results.lock().unwrap().clone();
        assert_eq!(
            (r[0].outcome.clone(), r[1].outcome.clone()),
            (Outcome::Failed, Outcome::Missing)
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn parse() {
        let t = "# comment\nBA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD *dir/a b.txt\nnothex  file\n900150983cd24fb0d6963f7d28e17f72  c\r\n";
        let p = parse_sums(t);
        assert_eq!(p.unread, [3], "`nothex  file`");
        let p = p.entries;
        assert_eq!(p.len(), 2);
        assert_eq!(
            p[0],
            (
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string(),
                "dir/a b.txt".to_string()
            )
        );
        assert_eq!(p[1].1, "c");
    }

    #[test]
    fn parses_bom_bsd_style_and_escaped_names() {
        let h = "900150983cd24fb0d6963f7d28e17f72";
        let sha = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        let t = format!(
            "\u{feff}{h}  first\n\\{h}  a\\\\b\\nc\nMD5 (x (1).txt) = {h}\nSHA2-256(y)= {sha}\n\n; note\n"
        );
        let p = parse_sums(&t);
        assert_eq!(p.unread, [0; 0]);
        let names: Vec<_> = p.entries.iter().map(|e| e.1.as_str()).collect();
        assert_eq!(names, ["first", "a\\b\nc", "x (1).txt", "y"]);
        assert_eq!(p.entries[3].0, sha.to_ascii_lowercase());
        // another algorithm with hashes of the same length, a bad escape
        let t = format!("SHA3-256 (y) = {sha}\n\\{h}  a\\q\n");
        assert_eq!(parse_sums(&t).unread, [1, 2]);
    }

    /// Odd names survive writing and reading; `sha256sum` agrees with the format.
    #[test]
    fn odd_names_round_trip() {
        let hash = "900150983cd24fb0d6963f7d28e17f72";
        let names = ["plain", "a\\b", "two\nlines", "cr\r", " lead", "*star"];
        let lines = names.map(|n| Line {
            name: n.into(),
            outcome: Outcome::Hash(hash.into()),
        });
        let text = format_sums(&lines);
        assert!(text.contains(&format!("\\{hash}  a\\\\b\n")));
        let p = parse_sums(&text);
        assert_eq!(p.unread, [0; 0]);
        let back: Vec<_> = p.entries.iter().map(|e| e.1.as_str()).collect();
        assert_eq!(back, names);
    }

    /// A line that is not understood must not end in "all OK".
    #[test]
    fn verify_reports_lines_it_cannot_read() {
        let d = std::env::temp_dir().join(format!("wc_unread_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "abc").unwrap();
        let t = "900150983cd24fb0d6963f7d28e17f72  a\ngarbage\n";
        std::fs::write(d.join("x.md5"), t).unwrap();
        let v = spawn_verify(d.join("x.md5"));
        wait(&v);
        let r = v.results.lock().unwrap().clone();
        assert!(matches!(&r[0].outcome, Outcome::Error(e) if e.contains("line 2")));
        assert_eq!((r[1].name.as_str(), &r[1].outcome), ("a", &Outcome::Ok));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn names_from_windows() {
        let d = std::env::temp_dir().join(format!("wincom_ck_win_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub/deep")).unwrap();
        std::fs::write(d.join("sub/deep/f"), "abc").unwrap();
        std::fs::write(d.join("a\\b"), "abc").unwrap();
        std::fs::create_dir(d.join("a")).unwrap();
        std::fs::write(d.join("a/b"), "other").unwrap();
        let md5 = "900150983cd24fb0d6963f7d28e17f72"; // of "abc"
        let text = format!("{md5} *sub\\deep\\f\r\n{md5} *a\\b\r\n{md5} *sub\\none\r\n");
        std::fs::write(d.join("x.md5"), text).unwrap();
        let j = spawn_verify(d.join("x.md5"));
        while !j.finished.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let lines = j.results.lock().unwrap().clone();
        let got: Vec<_> = lines.iter().map(|l| (&*l.name, &l.outcome)).collect();
        assert_eq!(
            got,
            [
                ("sub\\deep\\f", &Outcome::Ok),
                ("a\\b", &Outcome::Ok), // the name itself goes first
                ("sub\\none", &Outcome::Missing),
            ]
        );
        assert_eq!(j.total.load(Relaxed), 6);
        let _ = std::fs::remove_dir_all(&d);
    }
}
