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

/// Parses "<hex>  <name>" / "<hex> *<name>" lines (as written by md5sum, sha256sum, ...). Other lines are ignored.
pub fn parse_sums(text: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some((hash, rest)) = line.split_once(' ') else {
            continue;
        };
        if hash.is_empty()
            || !hash.chars().all(|c| c.is_ascii_hexdigit())
            || Algo::from_hex_len(hash.len()).is_none()
        {
            continue;
        }
        let name = rest
            .strip_prefix(' ')
            .or_else(|| rest.strip_prefix('*'))
            .unwrap_or(rest);
        if !name.is_empty() {
            out.push((hash.to_ascii_lowercase(), name.to_string()));
        }
    }
    out
}

/// Text for a checksum file.
pub fn format_sums(lines: &[Line]) -> String {
    lines
        .iter()
        .filter_map(|l| match &l.outcome {
            Outcome::Hash(h) => Some(format!("{h}  {}\n", l.name)),
            _ => None,
        })
        .collect()
}

/// Verifies the files listed in `sumfile` (names are relative to the checksum file's folder).
pub fn spawn_verify(sumfile: PathBuf) -> Arc<Job> {
    let job = Arc::new(Job::default());
    let j = job.clone();
    let dir = sumfile.parent().map(Path::to_path_buf).unwrap_or_default();
    let entries = std::fs::read(&sumfile)
        .map(|b| parse_sums(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    job.total.store(
        entries
            .iter()
            .filter_map(|(_, n)| std::fs::metadata(dir.join(n)).ok())
            .map(|m| m.len())
            .sum(),
        Relaxed,
    );
    if entries.is_empty() {
        j.results.lock().unwrap().push(Line {
            name: sumfile.display().to_string(),
            outcome: Outcome::Error("no checksums found in this file".into()),
        });
    }
    std::thread::spawn(move || {
        for (hash, name) in entries {
            if j.cancel.load(Relaxed) {
                break;
            }
            let path = dir.join(&name);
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
}
