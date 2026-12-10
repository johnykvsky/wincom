//! Background file search: by name mask, size and (optionally) text content.
use crate::mask::Mask;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub const MAX_RESULTS: usize = 200_000;

#[derive(Clone)]
pub struct Params {
    pub root: PathBuf,
    /// e.g. `*.rs;*.toml | target*`; plain words match names containing them.
    pub mask: String,
    /// Text to look for inside files (empty = name search only).
    pub text: String,
    pub case_sensitive: bool,
    pub recursive: bool,
    pub hidden: bool,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

#[derive(Default)]
pub struct State {
    pub results: Mutex<Vec<PathBuf>>,
    pub scanned: AtomicU64,
    pub done: AtomicBool,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
}

/// Parses `10`, `10K`, `1.5M`, `2G` into bytes.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last()?.to_ascii_uppercase() {
        'K' => (&s[..s.len() - 1], 1u64 << 10),
        'M' => (&s[..s.len() - 1], 1 << 20),
        'G' => (&s[..s.len() - 1], 1 << 30),
        'B' => (&s[..s.len() - 1], 1),
        _ => (s, 1),
    };
    num.trim()
        .parse::<f64>()
        .ok()
        .map(|v| (v * mult as f64) as u64)
}

pub fn spawn(p: Params) -> Arc<State> {
    let st = Arc::new(State::default());
    let s = st.clone();
    std::thread::spawn(move || {
        run(&p, &s);
        s.done.store(true, Relaxed);
    });
    st
}

fn run(p: &Params, st: &State) {
    let mask = Mask::new(&p.mask, true);
    let needle: Vec<u8> = if p.case_sensitive {
        p.text.as_bytes().to_vec()
    } else {
        p.text.as_bytes().to_ascii_lowercase()
    };
    let finder = (!needle.is_empty()).then(|| memchr::memmem::Finder::new(&needle).into_owned());
    let mut stack = vec![p.root.clone()];
    while let Some(dir) = stack.pop() {
        if st.cancel.load(Relaxed) {
            return;
        }
        *st.current.lock().unwrap() = dir.display().to_string();
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        // alphabetical results; subfolders are pushed in reverse so the stack pops them in order
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        let mut subdirs = Vec::new();
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if !p.hidden && name.starts_with('.') {
                continue;
            }
            let Ok(md) = e.metadata() else { continue }; // lstat: symlinked dirs are not followed
            st.scanned.fetch_add(1, Relaxed);
            if md.is_dir() {
                if p.recursive {
                    subdirs.push(e.path());
                }
                if p.text.is_empty()
                    && mask.matches(&name)
                    && p.min_size.is_none()
                    && p.max_size.is_none()
                {
                    push(st, e.path());
                }
                continue;
            }
            if !mask.matches(&name) {
                continue;
            }
            if p.min_size.is_some_and(|m| md.len() < m) || p.max_size.is_some_and(|m| md.len() > m)
            {
                continue;
            }
            if let Some(f) = &finder {
                if !md.is_file()
                    || !file_contains(&e.path(), f, needle.len(), !p.case_sensitive, st)
                {
                    continue;
                }
            }
            push(st, e.path());
            if st.results.lock().unwrap().len() >= MAX_RESULTS {
                return;
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
}

fn push(st: &State, p: PathBuf) {
    st.results.lock().unwrap().push(p);
}

/// Streams the file in 1 MiB blocks (with overlap); binary files (NUL in the first 8 KiB) are skipped.
fn file_contains(
    path: &std::path::Path,
    f: &memchr::memmem::Finder<'static>,
    nlen: usize,
    fold: bool,
    st: &State,
) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 1 << 20];
    let mut carry: Vec<u8> = Vec::new();
    let mut first = true;
    loop {
        if st.cancel.load(Relaxed) {
            return false;
        }
        let n = match file.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        if first && buf[..n.min(8192)].contains(&0) {
            return false;
        }
        first = false;
        let mut chunk = std::mem::take(&mut carry);
        chunk.extend_from_slice(&buf[..n]);
        if fold {
            chunk.make_ascii_lowercase();
        }
        if f.find(&chunk).is_some() {
            return true;
        }
        let keep = nlen.saturating_sub(1).min(chunk.len());
        carry = chunk[chunk.len() - keep..].to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wait(s: &State) {
        while !s.done.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[test]
    fn finds_by_name_text_and_size() {
        let d = std::env::temp_dir().join(format!("wincom_s_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub/.hid")).unwrap();
        std::fs::write(d.join("a.rs"), "fn main() { println!(\"Hello World\"); }").unwrap();
        std::fs::write(d.join("sub/b.rs"), "nothing").unwrap();
        std::fs::write(d.join("sub/.hid/c.rs"), "hello").unwrap();
        std::fs::write(
            d.join("sub/bin.dat"),
            [0u8, 1, 2, b'h', b'e', b'l', b'l', b'o'],
        )
        .unwrap();
        let base = Params {
            root: d.clone(),
            mask: "*.rs".into(),
            text: String::new(),
            case_sensitive: false,
            recursive: true,
            hidden: false,
            min_size: None,
            max_size: None,
        };
        let s = spawn(base.clone());
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 2);
        let s = spawn(Params {
            hidden: true,
            ..base.clone()
        });
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 3);
        let s = spawn(Params {
            mask: "*".into(),
            text: "hello world".into(),
            ..base.clone()
        });
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 1);
        let s = spawn(Params {
            mask: "*".into(),
            text: "hello world".into(),
            case_sensitive: true,
            ..base.clone()
        });
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 0);
        let s = spawn(Params {
            mask: "*".into(),
            text: "hello".into(),
            hidden: true,
            ..base.clone()
        });
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 2, "binary file skipped");
        let s = spawn(Params {
            recursive: false,
            ..base.clone()
        });
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 1);
        let s = spawn(Params {
            mask: "*".into(),
            min_size: Some(30),
            ..base
        });
        wait(&s);
        assert_eq!(s.results.lock().unwrap().len(), 1);
        assert_eq!(parse_size("1.5K"), Some(1536));
        assert_eq!(parse_size(" 2m "), Some(2 << 20));
        assert_eq!(parse_size(""), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
