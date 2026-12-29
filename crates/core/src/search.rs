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
    let needle = (!p.text.is_empty()).then(|| Needles::new(&p.text, p.case_sensitive));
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
            if let Some(needle) = &needle {
                if !md.is_file() || !file_contains(&e.path(), needle, st) {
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

/// The text to look for.
enum Needle {
    /// these bytes; `fold`: in text whose ASCII letters are made lower-case
    Bytes {
        finder: Box<memchr::memmem::Finder<'static>>,
        fold: bool,
    },
    /// ignoring case, with letters outside ASCII: the ways to write each character, ASCII letters in lower case
    Letters(Vec<Vec<Vec<u8>>>),
}

/// What to look for in a file.
struct Needles {
    utf8: Needle,
    /// the same in old Central European encodings, for files that are not valid UTF-8
    old: Vec<Needle>,
}

impl Needles {
    fn new(text: &str, case_sensitive: bool) -> Needles {
        let utf8 = |s: &str| Some(s.as_bytes().to_vec());
        let mut old = vec![];
        if !text.is_ascii() {
            for e in [encoding_rs::WINDOWS_1250, encoding_rs::ISO_8859_2] {
                let encode = |s: &str| {
                    let (bytes, _, unknown) = e.encode(s);
                    (!unknown).then(|| bytes.into_owned())
                };
                old.extend(Needle::new(text, case_sensitive, encode));
            }
        }
        Needles {
            // (UTF-8 has every character; an empty text is never searched for)
            utf8: Needle::new(text, case_sensitive, utf8).unwrap_or(Needle::Letters(vec![])),
            old,
        }
    }
}

/// Is this part of a file, which may begin and end inside a character, something else than UTF-8?
fn not_utf8(part: &[u8]) -> bool {
    let inside = part.iter().take(3).take_while(|b| **b & 0xC0 == 0x80);
    let part = &part[inside.count()..];
    std::str::from_utf8(part).is_err_and(|e| e.error_len().is_some())
}

impl Needle {
    /// `encode` gives the bytes of a text, or `None` if the encoding lacks one of its characters.
    fn new(
        text: &str,
        case_sensitive: bool,
        encode: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<Needle> {
        if case_sensitive || text.is_ascii() {
            let text = if case_sensitive {
                text.to_string()
            } else {
                text.to_ascii_lowercase()
            };
            return Some(Needle::Bytes {
                finder: Box::new(memchr::memmem::Finder::new(&encode(&text)?).into_owned()),
                fold: !case_sensitive,
            });
        }
        let ways = |c: char| {
            let mut v: Vec<Vec<u8>> = [
                c.to_string(),
                c.to_lowercase().collect(),
                c.to_uppercase().collect(),
            ]
            .iter()
            .filter_map(|s| encode(&s.to_ascii_lowercase()))
            .collect();
            v.sort();
            v.dedup();
            (!v.is_empty()).then_some(v)
        };
        Some(Needle::Letters(
            text.chars().map(ways).collect::<Option<_>>()?,
        ))
    }

    fn fold(&self) -> bool {
        !matches!(self, Needle::Bytes { fold: false, .. })
    }

    /// The longest match, in bytes.
    fn len(&self) -> usize {
        match self {
            Needle::Bytes { finder, .. } => finder.needle().len(),
            Needle::Letters(l) => l
                .iter()
                .map(|w| w.iter().map(Vec::len).max().unwrap_or(0))
                .sum(),
        }
    }

    /// Is it in `text` (ASCII letters in lower case if [`Needle::fold`])?
    fn is_in(&self, text: &[u8]) -> bool {
        let letters = match self {
            Needle::Bytes { finder, .. } => return finder.find(text).is_some(),
            Needle::Letters(l) => l,
        };
        let Some((first, rest)) = letters.split_first() else {
            return true;
        };
        let after =
            |t: &[u8], ways: &[Vec<u8>]| ways.iter().find(|w| t.starts_with(w)).map(|w| w.len());
        first.iter().any(|way| {
            memchr::memmem::find_iter(text, way).any(|at| {
                let mut t = &text[at + way.len()..];
                rest.iter().all(|ways| match after(t, ways) {
                    Some(n) => {
                        t = &t[n..];
                        true
                    }
                    None => false,
                })
            })
        })
    }
}

/// Is this start of a file UTF-16 text without a byte-order mark? Its spaces, digits and Latin letters have a zero in
/// every second byte, always the same one; in binary data there are zeros in both, or control characters.
pub(crate) fn utf16_without_mark(head: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let zeros = |from: usize| head.iter().skip(from).step_by(2).filter(|b| **b == 0);
    let (encoding, unit, count): (_, fn([u8; 2]) -> u16, _) =
        match (zeros(0).count(), zeros(1).count()) {
            (0, n) => (encoding_rs::UTF_16LE, u16::from_le_bytes, n),
            (n, 0) => (encoding_rs::UTF_16BE, u16::from_be_bytes, n),
            _ => return None,
        };
    let units: Vec<u16> = head.as_chunks::<2>().0.iter().map(|c| unit(*c)).collect();
    let mut chars = char::decode_utf16(units.iter().copied()).peekable();
    let mut text = true;
    while let Some(c) = chars.next() {
        text &= match c {
            Ok(c) => !c.is_control() || matches!(c, '\t' | '\n' | '\r' | '\x0c'),
            Err(_) => chars.peek().is_none(), // the other half comes later
        };
    }
    (text && count * 10 >= units.len() && count > 0).then_some(encoding)
}

/// Streams the file in 1 MiB blocks (with overlap). UTF-16 is read as text; other files with a
/// NUL in the first 8 KiB are binary and skipped.
fn file_contains(path: &std::path::Path, needles: &Needles, st: &State) -> bool {
    let needle = &needles.utf8;
    let mut old = false;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 1 << 20];
    let mut chunk: Vec<u8> = Vec::new();
    let mut utf16: Option<encoding_rs::Decoder> = None;
    let mut first = true;
    loop {
        if st.cancel.load(Relaxed) {
            return false;
        }
        let n = match file.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        if std::mem::take(&mut first) {
            utf16 = match &buf[..n] {
                [0xFF, 0xFE, ..] => Some(encoding_rs::UTF_16LE),
                [0xFE, 0xFF, ..] => Some(encoding_rs::UTF_16BE),
                b => {
                    let head = &b[..n.min(8192)];
                    let found = utf16_without_mark(head);
                    if found.is_none() && head.contains(&0) {
                        return false;
                    }
                    found
                }
            }
            .map(|e| e.new_decoder_with_bom_removal());
        }
        let from = chunk.len();
        match &mut utf16 {
            Some(d) => {
                let mut text = String::new();
                // (`None`: the size does not fit a usize)
                text.reserve(d.max_utf8_buffer_length(n).unwrap_or(0));
                let _ = d.decode_to_string(&buf[..n], &mut text, false);
                chunk.extend_from_slice(text.as_bytes());
            }
            None => {
                old = old || (!needles.old.is_empty() && not_utf8(&buf[..n]));
                chunk.extend_from_slice(&buf[..n]);
            }
        }
        if needle.fold() {
            chunk[from..].make_ascii_lowercase();
        }
        if needle.is_in(&chunk) || (old && needles.old.iter().any(|o| o.is_in(&chunk))) {
            return true;
        }
        let keep = needle.len().saturating_sub(1).min(chunk.len());
        chunk.drain(..chunk.len() - keep);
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
    fn text_in_any_case_and_utf16() {
        let d = std::env::temp_dir().join(format!("wincom_s16_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // across the border of two blocks
        let text = "x".repeat((1 << 20) - 3) + "ŻÓŁW i Straße";
        let utf16 = |bom: [u8; 2], unit: fn(u16) -> [u8; 2]| {
            let mut v = bom.to_vec();
            v.extend(text.encode_utf16().flat_map(unit));
            v
        };
        std::fs::write(d.join("8"), &text).unwrap();
        for (name, unit) in [
            ("be0", u16::to_be_bytes as fn(u16) -> [u8; 2]),
            ("le0", u16::to_le_bytes),
        ] {
            std::fs::write(d.join(name), &utf16([0, 0], unit)[2..]).unwrap();
        }
        // UTF-8 whose bytes would also be an old encoding's "ż" (the second one of "ÿ")
        std::fs::write(d.join("other"), "ÿ".repeat(1 << 20)).unwrap();
        for e in [encoding_rs::WINDOWS_1250, encoding_rs::ISO_8859_2] {
            std::fs::write(d.join(e.name()), e.encode(&(text.clone() + "ąś")).0).unwrap();
        }
        std::fs::write(d.join("be"), utf16([0xFE, 0xFF], u16::to_be_bytes)).unwrap();
        std::fs::write(d.join("le"), utf16([0xFF, 0xFE], u16::to_le_bytes)).unwrap();
        let find = |text: &str, case_sensitive| {
            let s = spawn(Params {
                root: d.clone(),
                mask: "*".into(),
                text: text.into(),
                case_sensitive,
                recursive: true,
                hidden: false,
                min_size: None,
                max_size: None,
            });
            wait(&s);
            let n = s.results.lock().unwrap().len();
            n
        };
        for (text, case_sensitive, files) in [
            ("żółw", false, 7),
            ("xŻóŁw I s", false, 7),
            ("STRAßE", false, 7),
            ("żółw", true, 0),
            ("ŻÓŁW", true, 7),
            ("żółwx", false, 0),
            ("STRA", false, 7),
            ("ŻÓŁW я", false, 0),
            ("ż", false, 7),
            ("ĄŚ", false, 2),
        ] {
            assert_eq!(find(text, case_sensitive), files, "{text} {case_sensitive}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn tells_utf16_from_binary_data() {
        let le = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        let found = |b: &[u8]| utf16_without_mark(b).map(|e| e.name());
        assert_eq!(found(&le("hi")), Some("UTF-16LE"));
        assert_eq!(found(&le("Привет, мир 1 2 3")), Some("UTF-16LE"));
        assert_eq!(
            found(&le("smile 😀")[..14]),
            Some("UTF-16LE"),
            "cut in a character"
        );
        assert_eq!(found(&[0, b'h', 0, b'i']), Some("UTF-16BE"));
        assert_eq!(found(b"hello"), None);
        assert_eq!(found(b""), None);
        let numbers: Vec<u8> = (0..200u16).flat_map(u16::to_le_bytes).collect();
        assert_eq!(found(&numbers), None);
        assert_eq!(found(&[1, 0, 2, 0, 3, 0]), None);
        assert_eq!(found(b"\x7fELF\x02\x01\x01\0\0\0"), None);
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
