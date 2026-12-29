//! Text/hex file viewer model. Files are read on demand (pread), so any size opens instantly.
//! Positions are byte offsets; the view is "top row start offset", like Double Commander's lister.
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Lines longer than this are split (keeps every operation bounded).
pub const MAX_LINE: u64 = 256 * 1024;

/// Lets another thread follow and stop a scan through a file.
#[derive(Default)]
pub struct Scan {
    pub cancel: AtomicBool,
    /// bytes looked at so far
    pub done: AtomicU64,
}

impl Scan {
    /// Records progress; false when the scan should stop.
    fn step(&self, bytes: u64) -> bool {
        self.done.fetch_add(bytes, Relaxed);
        !self.cancel.load(Relaxed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// ISO-8859-1, also the guess for non-UTF-8 text
    Latin1,
    /// one of [`Encoding::CODE_PAGES`]
    Code(u8),
}

impl Encoding {
    /// Single-byte code pages offered besides Latin-1: (label, encoding_rs name).
    pub const CODE_PAGES: [(&'static str, &'static str); 6] = [
        ("Windows-1250 (Central European)", "windows-1250"),
        ("Windows-1251 (Cyrillic)", "windows-1251"),
        ("Windows-1252 (Western)", "windows-1252"),
        ("ISO-8859-2 (Latin-2)", "iso-8859-2"),
        ("ISO-8859-15 (Latin-9)", "iso-8859-15"),
        ("KOI8-R (Cyrillic)", "koi8-r"),
    ];
    /// Every encoding the viewer can switch to.
    pub const ALL: [Encoding; 10] = [
        Encoding::Utf8,
        Encoding::Utf16Le,
        Encoding::Utf16Be,
        Encoding::Latin1,
        Encoding::Code(0),
        Encoding::Code(1),
        Encoding::Code(2),
        Encoding::Code(3),
        Encoding::Code(4),
        Encoding::Code(5),
    ];
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Latin1 => "ISO-8859-1 (Latin-1)",
            Encoding::Code(i) => Self::CODE_PAGES[i as usize % 6].0,
        }
    }
    fn unit(self) -> u64 {
        if matches!(self, Encoding::Utf16Le | Encoding::Utf16Be) {
            2
        } else {
            1
        }
    }
    /// Text that is not Unicode: where Windows uses code page 1250, that one or ISO-8859-2, which Linux used before
    /// UTF-8. They differ in where they have some letters.
    fn guess(text: &[u8], central_european: bool) -> Encoding {
        if !central_european {
            return Encoding::Latin1;
        }
        let count = |set: &[u8]| text.iter().filter(|b| set.contains(b)).count();
        // Ą Ś Ź ą ś ź in both; ISO-8859-2 has no visible characters in 0x80..0xA0 at all
        let iso = count(&[0xA1, 0xA6, 0xAC, 0xB1, 0xB6, 0xBC]);
        let windows = count(&[0xA5, 0xB9]);
        if iso > windows && !text.iter().any(|b| (0x80..0xA0).contains(b)) {
            Encoding::Code(3)
        } else {
            Encoding::Code(0)
        }
    }
    fn single_byte(self) -> bool {
        matches!(self, Encoding::Latin1 | Encoding::Code(_))
    }
}

/// byte -> char table of a single-byte encoding.
fn build_table(enc: Encoding) -> [char; 256] {
    let mut t = ['\0'; 256];
    for (i, c) in t.iter_mut().enumerate() {
        *c = char::from_u32(i as u32).unwrap_or('\u{FFFD}');
    }
    if let Encoding::Code(i) = enc {
        if let Some(e) =
            encoding_rs::Encoding::for_label(Encoding::CODE_PAGES[i as usize % 6].1.as_bytes())
        {
            for b in 0x80..=0xFFu8 {
                let one = [b];
                let (s, _) = e.decode_without_bom_handling(&one);
                if let Some(c) = s.chars().next() {
                    t[b as usize] = c;
                }
            }
        }
    }
    t
}

/// What to search for, in the bytes of one encoding.
#[derive(Clone, Debug, PartialEq)]
pub enum Pattern {
    /// `ci`: ignoring the case of ASCII letters
    Bytes { bytes: Vec<u8>, ci: bool },
    /// ignoring case, with letters outside ASCII: the ways to write each character
    Letters(Vec<Vec<Vec<u8>>>),
}

impl Pattern {
    /// The longest match, in bytes.
    fn len(&self) -> u64 {
        let n = match self {
            Pattern::Bytes { bytes, .. } => bytes.len(),
            Pattern::Letters(l) => l
                .iter()
                .map(|ways| ways.iter().map(Vec::len).max().unwrap_or(0))
                .sum(),
        };
        n as u64
    }

    /// The first (`forward`) or last match in `hay` that starts where `allowed` says: its start and length.
    fn find_in(
        &self,
        hay: &[u8],
        forward: bool,
        allowed: impl Fn(usize) -> bool,
    ) -> Option<(usize, usize)> {
        let letters = match self {
            Pattern::Bytes { bytes, ci: false } => {
                let at = find_bytes(hay, bytes, forward, allowed)?;
                return Some((at, bytes.len()));
            }
            Pattern::Bytes { bytes, ci: true } => {
                let (hay, bytes) = (hay.to_ascii_lowercase(), bytes.to_ascii_lowercase());
                return Some((find_bytes(&hay, &bytes, forward, allowed)?, bytes.len()));
            }
            Pattern::Letters(l) => l,
        };
        let len_at = |at: usize| {
            letters.iter().try_fold(0, |n, ways| {
                let rest = &hay[at + n..];
                ways.iter()
                    .find(|w| rest.starts_with(w))
                    .map(|w| n + w.len())
            })
        };
        let hits = letters.first()?.iter().filter_map(|way| {
            find_bytes(hay, way, forward, |at| allowed(at) && len_at(at).is_some())
        });
        let at = if forward { hits.min() } else { hits.max() }?;
        Some((at, len_at(at)?))
    }
}

/// The first or last place of `needle` in `hay` that `allowed` accepts. Places may overlap.
fn find_bytes(
    hay: &[u8],
    needle: &[u8],
    forward: bool,
    allowed: impl Fn(usize) -> bool,
) -> Option<usize> {
    if forward {
        let f = memchr::memmem::Finder::new(needle);
        let mut from = 0;
        while let Some(i) = f.find(&hay[from..]) {
            if allowed(from + i) {
                return Some(from + i);
            }
            from += i + 1;
        }
    } else {
        let f = memchr::memmem::FinderRev::new(needle);
        let mut end = hay.len();
        while let Some(i) = f.rfind(&hay[..end]) {
            if allowed(i) {
                return Some(i);
            }
            end = (i + needle.len()).saturating_sub(1);
        }
    }
    None
}

/// What [`Doc::refresh`] found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    None,
    Grown,
    /// shorter than before, or another file under the same name (a rotated log)
    Restarted,
}

/// Reads at most this much of a file that does not tell its size.
const MAX_UNSIZED: u64 = 16 << 20;

/// Files of the kernel (`/proc`, `/sys`) give a wrong size, usually 0, and may change at every read: this takes a
/// copy in memory. `None` for ordinary files.
fn unsized_copy(path: &Path, file: &File) -> io::Result<Option<File>> {
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    const SYSFS_MAGIC: i64 = 0x6265_6572;
    let sysfs = crate::fsx::fs_type(path) == Some(SYSFS_MAGIC);
    if file.metadata()?.len() > 0 && !sysfs {
        return Ok(None);
    }
    let mut data = vec![];
    match file.take(MAX_UNSIZED).read_to_end(&mut data) {
        Err(e) if data.is_empty() => return Err(e),
        _ => {}
    }
    // an empty file, or one that somebody has just begun to write
    if !sysfs && (data.is_empty() || file.metadata()?.len() > 0) {
        return Ok(None);
    }
    // SAFETY: the name is a valid C string, and nothing else is passed.
    let fd = unsafe { libc::memfd_create(c"wincom-view".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened here, and nobody else has it.
    let mut copy = unsafe { File::from_raw_fd(fd) };
    copy.write_all(&data)?;
    Ok(Some(copy))
}

pub struct Doc {
    file: File,
    /// to notice that another file took its place; `None`: not looked at
    path: Option<PathBuf>,
    /// the byte that ends a line: `\r` in files of old Macs
    newline: u8,
    pub size: u64,
    pub enc: Encoding,
    pub bom: u64,
    pub binary: bool,
    table: [char; 256],
}

pub struct Row {
    pub start: u64,
    pub text: String,
}
pub struct Layout {
    pub rows: Vec<Row>,
    /// start of the next line (== size at EOF)
    pub next: u64,
}

impl Doc {
    pub fn open(path: &Path) -> io::Result<Doc> {
        let file = crate::fsx::open_regular(path)?;
        let copy = unsized_copy(path, &file)?;
        let watch = copy.is_none().then(|| path.to_path_buf());
        let file = copy.unwrap_or(file);
        let size = file.metadata()?.len();
        let mut d = Doc {
            file,
            path: watch,
            newline: b'\n',
            size,
            enc: Encoding::Utf8,
            bom: 0,
            binary: false,
            table: build_table(Encoding::Latin1),
        };
        let s = d.read_at(0, 64 * 1024);
        if s.starts_with(&[0xEF, 0xBB, 0xBF]) {
            d.bom = 3;
        } else if s.starts_with(&[0xFF, 0xFE]) {
            d.enc = Encoding::Utf16Le;
            d.bom = 2;
        } else if s.starts_with(&[0xFE, 0xFF]) {
            d.enc = Encoding::Utf16Be;
            d.bom = 2;
        } else if s.contains(&0) {
            match crate::search::utf16_without_mark(&s[..s.len().min(8192)]) {
                Some(e) if e == encoding_rs::UTF_16LE => d.enc = Encoding::Utf16Le,
                Some(_) => d.enc = Encoding::Utf16Be,
                None => d.binary = true,
            }
        } else if let Err(e) = std::str::from_utf8(&s) {
            if e.error_len().is_some() {
                d.enc = Encoding::guess(&s, crate::locale::is_central_european());
                d.table = build_table(d.enc);
            }
        }
        d.find_newline();
        Ok(d)
    }

    pub fn unit(&self) -> u64 {
        self.enc.unit()
    }

    fn find_newline(&mut self) {
        let head = self.read_at(self.bom, 64 * 1024);
        self.newline = b'\n';
        if self.find_nl(&head).is_none() {
            self.newline = b'\r';
            if self
                .find_nl(&head)
                .is_none_or(|i| i as u64 + self.unit() == self.size - self.bom)
            {
                self.newline = b'\n'; // at most one, at the very end: nothing to see
            }
        }
    }

    /// A second handle on the same file, for scanning on another thread.
    pub fn try_clone(&self) -> io::Result<Doc> {
        Ok(Doc {
            file: self.file.try_clone()?,
            path: None,
            newline: self.newline,
            size: self.size,
            enc: self.enc,
            bom: self.bom,
            binary: self.binary,
            table: self.table,
        })
    }

    /// Looks again at the file, which may have grown, been cut or been replaced.
    pub fn refresh(&mut self) -> Change {
        use std::os::unix::fs::MetadataExt;
        let Ok(m) = self.file.metadata() else {
            return Change::None;
        };
        if let Some(p) = &self.path {
            let other = std::fs::metadata(p)
                .is_ok_and(|n| n.is_file() && (n.dev(), n.ino()) != (m.dev(), m.ino()));
            if let Some(mut new) = other.then(|| Doc::open(p).ok()).flatten() {
                if new.size > 0 {
                    new.set_encoding(self.enc);
                }
                *self = new;
                return Change::Restarted;
            }
        }
        let old = std::mem::replace(&mut self.size, m.len());
        match self.size.cmp(&old) {
            std::cmp::Ordering::Less => Change::Restarted,
            std::cmp::Ordering::Equal => Change::None,
            std::cmp::Ordering::Greater => Change::Grown,
        }
    }

    /// Switches the text encoding (the byte-order mark is skipped only when it matches the new encoding).
    pub fn set_encoding(&mut self, enc: Encoding) {
        let head = self.read_at(0, 3);
        self.bom = match enc {
            Encoding::Utf8 if head.starts_with(&[0xEF, 0xBB, 0xBF]) => 3,
            Encoding::Utf16Le if head.starts_with(&[0xFF, 0xFE]) => 2,
            Encoding::Utf16Be if head.starts_with(&[0xFE, 0xFF]) => 2,
            _ => 0,
        };
        self.enc = enc;
        if enc.single_byte() {
            self.table = build_table(enc);
        }
        self.find_newline();
    }

    /// `s` as a search pattern in the current encoding (`None` if a character cannot be represented).
    pub fn pattern(&self, s: &str, match_case: bool) -> Option<Pattern> {
        if match_case || s.is_ascii() {
            let bytes = self.encode_needle(s)?;
            return Some(Pattern::Bytes {
                bytes,
                ci: !match_case,
            });
        }
        let ways = |c: char| {
            let mut ways: Vec<Vec<u8>> = vec![self.encode_needle(&c.to_string())?];
            for other in [c.to_lowercase().to_string(), c.to_uppercase().to_string()] {
                // (a few letters become two)
                if other.chars().count() == 1 {
                    ways.extend(self.encode_needle(&other).filter(|w| !ways.contains(w)));
                }
            }
            Some(ways)
        };
        s.chars()
            .map(ways)
            .collect::<Option<_>>()
            .map(Pattern::Letters)
    }

    /// The search text as bytes in the current encoding (`None` if a character cannot be represented).
    fn encode_needle(&self, s: &str) -> Option<Vec<u8>> {
        Some(match self.enc {
            Encoding::Utf8 => s.as_bytes().to_vec(),
            Encoding::Utf16Le => s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect(),
            Encoding::Utf16Be => s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
            _ => {
                let mut v = vec![];
                for c in s.chars() {
                    v.push(self.table.iter().position(|&t| t == c)? as u8);
                }
                v
            }
        })
    }

    /// The next (`forward`) or previous match, starting at/after (or strictly before) `from`: its offset and length.
    /// Matches are aligned to the encoding's code unit.
    pub fn find(
        &self,
        pattern: &Pattern,
        from: u64,
        forward: bool,
        scan: &Scan,
    ) -> Option<(u64, u64)> {
        const CH: u64 = 1 << 20;
        let (n, u) = (pattern.len(), self.unit());
        if n == 0 {
            return None;
        }
        let aligned = |p: u64| p >= self.bom && (p - self.bom).is_multiple_of(u);
        if forward {
            let mut pos = from.max(self.bom);
            while pos < self.size && scan.step(CH.min(self.size - pos)) {
                let buf = self.read_at(pos, (CH + n - 1) as usize);
                let hit = pattern.find_in(&buf, true, |i| aligned(pos + i as u64));
                if let Some((i, len)) = hit {
                    return Some((pos + i as u64, len as u64));
                }
                if (buf.len() as u64) < CH + n - 1 {
                    return None;
                }
                pos += CH;
            }
            None
        } else {
            let mut hi = (from + n - 1).min(self.size);
            loop {
                let lo = hi.saturating_sub(CH);
                let buf = self.read_at(lo, (hi - lo) as usize);
                let hit = pattern.find_in(&buf, false, |i| {
                    let p = lo + i as u64;
                    p < from && aligned(p)
                });
                if let Some((i, len)) = hit {
                    return Some((lo + i as u64, len as u64));
                }
                if lo <= self.bom || !scan.step(hi - lo) {
                    return None;
                }
                hi = lo + n - 1;
            }
        }
    }

    /// Start offset of line number `n` (1-based); `None` when the file has fewer lines.
    pub fn offset_of_line(&self, n: u64, scan: &Scan) -> Option<u64> {
        if n <= 1 {
            return Some(self.bom);
        }
        let u = self.unit();
        let (mut pos, mut seen) = (self.bom, 0u64);
        while pos < self.size {
            let buf = self.read_at(pos, 1 << 20);
            if buf.is_empty() || !scan.step(buf.len() as u64) {
                break;
            }
            let units = buf.len() as u64 / u;
            for i in 0..units {
                let b = &buf[(i * u) as usize..((i + 1) * u) as usize];
                if self.is_nl(b) {
                    seen += 1;
                    if seen == n - 1 {
                        let off = pos + (i + 1) * u;
                        return if off < self.size { Some(off) } else { None };
                    }
                }
            }
            pos += units * u;
        }
        None
    }

    /// Display column of byte offset `off` within the row that starts at `row_start` (tabs expanded).
    pub fn column_at(&self, row_start: u64, off: u64) -> usize {
        let mut col = 0usize;
        for (c, _) in self.chars(row_start, off.max(row_start), usize::MAX) {
            col += if c == '\t' { 8 - col % 8 } else { 1 };
        }
        col
    }

    /// Byte offset under display column `col` of the row that starts at `row_start` and whose content
    /// ends at `end` (tabs expanded). A click on the right half of a character lands after it;
    /// past the end of the row it is `end`.
    pub fn offset_at_column(&self, row_start: u64, end: u64, col: usize) -> u64 {
        let end = end.max(row_start);
        let chars = self.chars(row_start, end, col.saturating_add(2));
        let mut c0 = 0usize;
        for (i, &(c, off)) in chars.iter().enumerate() {
            if c == '\r' && i + 1 == chars.len() {
                return off;
            }
            let w = if c == '\t' { 8 - c0 % 8 } else { 1 };
            if col < c0 + w.div_ceil(2) {
                return off;
            }
            if col < c0 + w {
                return chars.get(i + 1).map(|n| n.1).unwrap_or(end);
            }
            c0 += w;
        }
        end
    }

    /// Decodes the bytes in [start,end) as text in the current encoding, at most `max` bytes of them.
    pub fn text_range(&self, start: u64, end: u64, max: u64) -> String {
        let start = start.max(self.bom).min(self.size);
        let end = end.min(self.size).min(start.saturating_add(max)).max(start);
        self.chars(start, end, usize::MAX)
            .into_iter()
            .take_while(|&(_, o)| o < end)
            .map(|(c, _)| c)
            .collect()
    }

    pub fn read_at(&self, off: u64, len: usize) -> Vec<u8> {
        if off >= self.size {
            return vec![];
        }
        let len = len.min((self.size - off) as usize);
        let mut buf = vec![0u8; len];
        let mut got = 0;
        while got < len {
            match self.file.read_at(&mut buf[got..], off + got as u64) {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
        buf.truncate(got);
        buf
    }

    fn is_nl(&self, b: &[u8]) -> bool {
        match self.enc {
            Encoding::Utf16Le => b[0] == self.newline && b[1] == 0,
            Encoding::Utf16Be => b[0] == 0 && b[1] == self.newline,
            _ => b[0] == self.newline,
        }
    }
    fn find_nl(&self, buf: &[u8]) -> Option<usize> {
        let u = self.unit() as usize;
        (0..buf.len() / u)
            .map(|i| i * u)
            .find(|&i| self.is_nl(&buf[i..i + u]))
    }
    fn rfind_nl(&self, buf: &[u8]) -> Option<usize> {
        let u = self.unit() as usize;
        (0..buf.len() / u)
            .rev()
            .map(|i| i * u)
            .find(|&i| self.is_nl(&buf[i..i + u]))
    }
    fn is_cont(&self, b: u8) -> bool {
        self.enc == Encoding::Utf8 && b & 0xC0 == 0x80
    }

    /// Returns (end of line content, start of next line) for the line starting at `pos`.
    pub fn line_end(&self, pos: u64) -> (u64, u64) {
        if pos >= self.size {
            return (self.size, self.size);
        }
        let mut off = pos;
        while off - pos < MAX_LINE {
            let buf = self.read_at(off, 16 * 1024);
            if buf.is_empty() {
                break;
            }
            if let Some(i) = self.find_nl(&buf) {
                return (off + i as u64, off + i as u64 + self.unit());
            }
            off += (buf.len() as u64 / self.unit()) * self.unit();
            if off >= self.size {
                return (self.size, self.size);
            }
        }
        // forced split of an over-long line; don't cut a UTF-8 character in half
        let mut end = off;
        for b in self.read_at(off, 4) {
            if self.is_cont(b) {
                end += 1
            } else {
                break;
            }
        }
        (end, end)
    }

    /// Start of the line that contains the byte just before `pos` (`pos` itself if it follows a newline).
    pub fn line_start_of(&self, pos: u64) -> u64 {
        let pos = pos.min(self.size);
        if pos <= self.bom {
            return self.bom;
        }
        let (mut hi, mut chunk) = (pos, 4096u64);
        while pos - hi < MAX_LINE {
            let lo = hi.saturating_sub(chunk).max(self.bom);
            let lo = hi - ((hi - lo) / self.unit()) * self.unit();
            let buf = self.read_at(lo, (hi - lo) as usize);
            if let Some(i) = self.rfind_nl(&buf) {
                return lo + i as u64 + self.unit();
            }
            if lo <= self.bom {
                return self.bom;
            }
            hi = lo;
            chunk *= 2;
        }
        let mut s = hi;
        for b in self.read_at(s, 4) {
            if self.is_cont(b) {
                s += 1
            } else {
                break;
            }
        }
        s
    }

    /// Decodes [start,end) into (char, byte offset) pairs, at most `limit` chars.
    fn chars(&self, start: u64, end: u64, limit: usize) -> Vec<(char, u64)> {
        let want = ((end - start) as usize).min(limit.saturating_mul(4).saturating_add(8));
        let bytes = self.read_at(start, want);
        let mut out = Vec::new();
        match self.enc {
            Encoding::Latin1 | Encoding::Code(_) => {
                for (i, &b) in bytes.iter().enumerate().take(limit) {
                    out.push((self.table[b as usize], start + i as u64))
                }
            }
            Encoding::Utf8 => {
                let mut off = start;
                'o: for ch in bytes.utf8_chunks() {
                    for (i, c) in ch.valid().char_indices() {
                        if out.len() >= limit {
                            break 'o;
                        }
                        out.push((c, off + i as u64));
                    }
                    off += ch.valid().len() as u64;
                    for _ in ch.invalid() {
                        if out.len() >= limit {
                            break 'o;
                        }
                        out.push(('\u{FFFD}', off));
                        off += 1;
                    }
                }
            }
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let unit = |i: usize| -> u16 {
                    let (a, b) = (bytes[i], bytes[i + 1]);
                    if self.enc == Encoding::Utf16Le {
                        u16::from_le_bytes([a, b])
                    } else {
                        u16::from_be_bytes([a, b])
                    }
                };
                let mut i = 0;
                while i + 1 < bytes.len() && out.len() < limit {
                    let u = unit(i);
                    if (0xD800..0xDC00).contains(&u)
                        && i + 3 < bytes.len()
                        && (0xDC00..0xE000).contains(&unit(i + 2))
                    {
                        let c = char::decode_utf16([u, unit(i + 2)])
                            .next()
                            .and_then(|r| r.ok())
                            .unwrap_or('\u{FFFD}');
                        out.push((c, start + i as u64));
                        i += 4;
                    } else {
                        out.push((
                            char::from_u32(u as u32).unwrap_or('\u{FFFD}'),
                            start + i as u64,
                        ));
                        i += 2;
                    }
                }
            }
        }
        out
    }

    /// Lays out one logical line into display rows. Tabs expand to 8 columns, control chars become `·`.
    /// With `wrap`, rows end after a space if there is one. Without it there is a single row, horizontally scrolled by `hscroll` columns.
    pub fn layout_line(&self, ls: u64, cols: usize, wrap: bool, hscroll: usize) -> Layout {
        let cols = cols.max(1);
        let (end, next) = self.line_end(ls);
        let limit = if wrap { usize::MAX } else { hscroll + cols + 8 };
        let mut chars = self.chars(ls, end, limit);
        if chars.last().is_some_and(|c| c.0 == '\r') {
            chars.pop();
        }
        let mut rows = vec![Row {
            start: ls,
            text: String::new(),
        }];
        let mut col = 0usize;
        // the last place in the row to break it at: position in its text, and in the file
        let mut gap: Option<(usize, u64)> = None;
        let mut after_space = false;
        for (c, off) in chars {
            let text = &mut rows.last_mut().unwrap().text;
            if std::mem::take(&mut after_space) {
                gap = Some((text.len(), off));
            }
            let w = if c == '\t' { 8 - col % 8 } else { 1 };
            // (one space may hang over the edge: a word that just fits stays)
            if wrap && col + w > cols && col > 0 && !(c == ' ' && col == cols) {
                let (at, start) = gap.take().unwrap_or((text.len(), off));
                let text = text.split_off(at);
                col = text.chars().count(); // no tabs: they are places to break at
                rows.push(Row { start, text });
            }
            after_space = c == ' ' || c == '\t';
            let row = rows.last_mut().unwrap();
            if c == '\t' {
                for _ in 0..(if wrap { 8 - col % 8 } else { w }) {
                    row.text.push(' ');
                }
                col += w;
            } else {
                row.text.push(if c.is_control() { '·' } else { c });
                col += 1;
            }
        }
        if !wrap {
            let r = &mut rows[0];
            r.text = r.text.chars().skip(hscroll).take(cols + 1).collect();
        }
        Layout { rows, next }
    }

    /// Start of the row after the one starting at `top` (or `top` at EOF).
    pub fn advance(&self, top: u64, cols: usize, wrap: bool) -> u64 {
        let ls = self.line_start_of(top);
        let lay = self.layout_line(ls, cols, wrap, 0);
        let idx = lay.rows.iter().rposition(|r| r.start <= top).unwrap_or(0);
        if idx + 1 < lay.rows.len() {
            lay.rows[idx + 1].start
        } else if lay.next < self.size {
            lay.next
        } else {
            top
        }
    }

    /// Start of the row before the one starting at `top`.
    pub fn retreat(&self, top: u64, cols: usize, wrap: bool) -> u64 {
        if top <= self.bom {
            return self.bom;
        }
        let top = top.min(self.size);
        let ls = self.line_start_of(top);
        let lay = self.layout_line(ls, cols, wrap, 0);
        let r = match lay.rows.iter().rposition(|r| r.start < top) {
            Some(i) => lay.rows[i].start,
            None => {
                if ls <= self.bom {
                    return self.bom;
                }
                let prev = self.line_start_of(ls - self.unit());
                self.layout_line(prev, cols, wrap, 0)
                    .rows
                    .last()
                    .map(|r| r.start)
                    .unwrap_or(prev)
            }
        };
        if r >= top {
            top.saturating_sub(self.unit()).max(self.bom)
        } else {
            r
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn mk(name: &str, data: &[u8]) -> Doc {
        let p = std::env::temp_dir().join(format!("wincom_v_{}_{}", name, std::process::id()));
        std::fs::File::create(&p).unwrap().write_all(data).unwrap();
        let d = Doc::open(&p).unwrap();
        let _ = std::fs::remove_file(p);
        d
    }
    fn find(d: &Doc, n: &[u8], from: u64, forward: bool, ci: bool, scan: &Scan) -> Option<u64> {
        let bytes = n.to_vec();
        d.find(&Pattern::Bytes { bytes, ci }, from, forward, scan)
            .map(|m| m.0)
    }
    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }
    fn rows(d: &Doc, cols: usize) -> Vec<String> {
        let l = d.layout_line(d.bom, cols, true, 0);
        l.rows.into_iter().map(|r| r.text).collect()
    }
    #[test]
    fn detects_encodings() {
        assert_eq!(mk("a", "zażółć".as_bytes()).enc, Encoding::Utf8);
        let old = [0x7a, 0xe0, 0xf3];
        assert!(mk("b", &old).enc.single_byte());
        assert_eq!(Encoding::guess(&old, false), Encoding::Latin1);
        for (code, name) in [(0, "windows-1250"), (3, "iso-8859-2")] {
            let e = encoding_rs::Encoding::for_label(name.as_bytes()).unwrap();
            for text in ["zażółć gęślą jaźń", "ŚWIĄT", "są"] {
                let bytes = e.encode(text).0;
                assert_eq!(
                    Encoding::guess(&bytes, true),
                    Encoding::Code(code),
                    "{text}"
                );
            }
        }
        let d = mk("b2", &utf16("no mark"));
        assert_eq!((d.enc, d.binary), (Encoding::Utf16Le, false));
        assert_eq!(mk("c", &[0xFF, 0xFE, b'a', 0]).enc, Encoding::Utf16Le);
        assert!(mk("d", &[1, 0, 2, 0]).binary);
    }
    #[test]
    fn columns_to_offsets_and_text_ranges() {
        let d = mk("sel", "ab\tcż\r\nx".as_bytes());
        let (end, _) = d.line_end(0); // the \r is still part of the content
        assert_eq!(d.offset_at_column(0, end, 0), 0);
        assert_eq!(d.offset_at_column(0, end, 1), 1);
        assert_eq!(d.offset_at_column(0, end, 3), 2, "left half of the tab");
        assert_eq!(d.offset_at_column(0, end, 6), 3, "right half of the tab");
        assert_eq!(d.offset_at_column(0, end, 9), 4);
        assert_eq!(
            d.offset_at_column(0, end, 40),
            6,
            "past the end stops before \\r"
        );
        assert_eq!(d.text_range(1, 6, u64::MAX), "b\tcż");
        assert_eq!(d.text_range(0, 100, u64::MAX), "ab\tcż\r\nx");
        assert_eq!(d.text_range(0, 100, 2), "ab");
    }
    #[test]
    fn lines_and_tabs() {
        let d = mk("e", b"ab\tc\r\nsecond\nlast");
        let l = d.layout_line(0, 80, false, 0);
        assert_eq!(l.rows[0].text, "ab      c");
        assert_eq!(l.next, 6);
        assert_eq!(d.line_start_of(l.next + 3), l.next);
    }
    #[test]
    fn utf16_and_utf8() {
        let mut v = vec![0xFF, 0xFE];
        for u in "héj\nwó".encode_utf16() {
            v.extend(u.to_le_bytes());
        }
        let d = mk("f", &v);
        let l = d.layout_line(2, 80, false, 0);
        assert_eq!(l.rows[0].text, "héj");
        assert_eq!(d.layout_line(l.next, 80, false, 0).rows[0].text, "wó");
    }
    #[test]
    fn advance_retreat_roundtrip() {
        let mut s = String::new();
        for i in 0..200 {
            s += &format!("line {i} {}\n", "x".repeat(i % 70));
        }
        for &wrap in &[false, true] {
            let d = mk("g", s.as_bytes());
            let mut tops = vec![d.bom];
            for _ in 0..400 {
                let n = d.advance(*tops.last().unwrap(), 20, wrap);
                if n == *tops.last().unwrap() {
                    break;
                }
                tops.push(n);
            }
            assert!(tops.len() > 190);
            for w in tops.windows(2).rev() {
                assert_eq!(d.retreat(w[1], 20, wrap), w[0], "wrap={wrap}");
            }
        }
    }
    #[test]
    fn search_forward_backward_case_and_wrap_points() {
        let d = mk(
            "s",
            b"Hello world
hello again
HELLO end",
        );
        let n = b"hello";
        assert_eq!(find(&d, n, 0, true, true, &Scan::default()), Some(0));
        assert_eq!(find(&d, n, 1, true, true, &Scan::default()), Some(12));
        assert_eq!(find(&d, n, 13, true, true, &Scan::default()), Some(24));
        assert_eq!(find(&d, n, 25, true, true, &Scan::default()), None);
        assert_eq!(
            find(&d, n, 0, true, false, &Scan::default()),
            Some(12),
            "case sensitive: only the lowercase one"
        );
        assert_eq!(find(&d, n, 24, false, true, &Scan::default()), Some(12));
        assert_eq!(find(&d, n, 12, false, true, &Scan::default()), Some(0));
        assert_eq!(find(&d, n, 0, false, true, &Scan::default()), None);
        assert_eq!(find(&d, b"", 0, true, true, &Scan::default()), None);
    }
    #[test]
    fn search_big_file_crosses_chunks_and_utf16_alignment() {
        let mut big = vec![b'x'; (1 << 20) - 3];
        big.extend_from_slice(b"NEEDLE");
        big.extend(vec![b'y'; 100]);
        let d = mk("t", &big);
        assert_eq!(
            find(&d, b"NEEDLE", 0, true, false, &Scan::default()),
            Some((1 << 20) - 3)
        );
        assert_eq!(
            find(
                &d,
                b"NEEDLE",
                (1 << 20) + 10,
                false,
                false,
                &Scan::default()
            ),
            Some((1 << 20) - 3)
        );
        let mut v = vec![0xFF, 0xFE];
        for u in "ab\ncd".encode_utf16() {
            v.extend(u.to_le_bytes());
        }
        let d = mk("u", &v);
        assert_eq!(
            find(
                &d,
                &d.encode_needle("cd").unwrap(),
                0,
                true,
                false,
                &Scan::default()
            ),
            Some(8)
        );
        assert_eq!(d.offset_of_line(2, &Scan::default()), Some(8));
    }
    #[test]
    fn goto_line_column_and_encoding_switch() {
        let d = mk("v", b"one\ntwo\n\tx\nlast");
        assert_eq!(
            (
                d.offset_of_line(1, &Scan::default()),
                d.offset_of_line(2, &Scan::default()),
                d.offset_of_line(4, &Scan::default()),
                d.offset_of_line(5, &Scan::default())
            ),
            (Some(0), Some(4), Some(11), None)
        );
        assert_eq!(d.column_at(8, 9), 8);
        let mut d = mk("w", &[b'a', 0xB3, b'b']); // 0xB3 = ł in Windows-1250, ³ in Latin-1
        d.set_encoding(Encoding::Latin1);
        assert_eq!(d.layout_line(0, 80, false, 0).rows[0].text, "a\u{B3}b");
        d.set_encoding(Encoding::Code(0));
        assert_eq!(d.layout_line(0, 80, false, 0).rows[0].text, "a\u{142}b");
        assert_eq!(d.encode_needle("a\u{142}"), Some(vec![b'a', 0xB3]));
        assert_eq!(d.encode_needle("\u{4E2D}"), None);
    }
    #[test]
    fn cancelled_scan_stops() {
        let d = mk("x", b"a\nb\nneedle");
        let s = Scan::default();
        s.cancel.store(true, Relaxed);
        assert_eq!(find(&d, b"needle", 0, true, false, &s), None);
        assert_eq!(d.offset_of_line(3, &s), None);
    }
    #[test]
    fn huge_line_is_split() {
        let d = mk("h", &vec![b'a'; (MAX_LINE * 2 + 10) as usize]);
        let (e, n) = d.line_end(0);
        assert_eq!((e, n), (MAX_LINE, MAX_LINE));
    }
    #[test]
    fn search_ignores_the_case_of_every_letter() {
        let s = Scan::default();
        let text = "ŻÓŁW and żółw";
        let mut d = mk("ci", text.as_bytes());
        let p = d.pattern("żółw", false).unwrap();
        assert_eq!(d.find(&p, 0, true, &s), Some((0, 7)));
        assert_eq!(d.find(&p, 1, true, &s), Some((12, 7)));
        assert_eq!(d.find(&p, 12, false, &s), Some((0, 7)));
        let exact = d.pattern("żółw", true).unwrap();
        assert_eq!(d.find(&exact, 0, true, &s), Some((12, 7)));
        d = mk("ci2", &encoding_rs::WINDOWS_1250.encode(text).0);
        d.set_encoding(Encoding::Code(0));
        let p = d.pattern("Żółw", false).unwrap();
        assert_eq!(d.find(&p, 1, true, &s), Some((9, 4)));
        d = mk("ci3", &[&[0xFF, 0xFE][..], &utf16(text)].concat());
        let p = d.pattern("żółw", false).unwrap();
        assert_eq!(d.find(&p, 3, true, &s), Some((20, 8)));
        // across the blocks the file is read in
        let big = "x".repeat((1 << 20) - 3) + text;
        d = mk("ci4", big.as_bytes());
        let p = d.pattern("żółw", false).unwrap();
        assert_eq!(d.find(&p, 0, true, &s), Some(((1 << 20) - 3, 7)));
    }
    #[test]
    fn utf16_match_after_one_between_two_characters() {
        let mut d = mk("al", &utf16("\u{6100}\u{6161}\u{61}"));
        d.set_encoding(Encoding::Utf16Le);
        let p = d.pattern("\u{6161}", true).unwrap();
        assert_eq!(d.find(&p, 0, true, &Scan::default()), Some((2, 2)));
        assert_eq!(d.find(&p, 6, false, &Scan::default()), Some((2, 2)));
    }
    #[test]
    fn wraps_between_words() {
        let d = mk("ww", b"the quick brown fox jumps");
        assert_eq!(rows(&d, 12), ["the quick ", "brown fox ", "jumps"]);
        assert_eq!(rows(&d, 9), ["the quick ", "brown fox ", "jumps"]);
        let l = d.layout_line(0, 12, true, 0);
        let starts: Vec<u64> = l.rows.iter().map(|r| r.start).collect();
        assert_eq!(starts, [0, 10, 20]);
        let d = mk("ww2", b"a longestword b");
        assert_eq!(rows(&d, 6), ["a ", "longes", "tword ", "b"]);
    }
    #[test]
    fn old_mac_lines() {
        let d = mk("cr", b"one\rtwo\rthree");
        let l = d.layout_line(0, 80, false, 0);
        assert_eq!((l.rows[0].text.as_str(), l.next), ("one", 4));
        assert_eq!(d.offset_of_line(3, &Scan::default()), Some(8));
        let d = mk("cr2", b"one\rtwo\n");
        assert_eq!(d.layout_line(0, 80, false, 0).rows[0].text, "one\u{B7}two");
        assert_eq!(mk("cr3", b"").newline, b'\n');
    }
    #[test]
    fn kernel_files_have_content() {
        let d = Doc::open(Path::new("/proc/self/status")).unwrap();
        assert!(
            d.size > 0
                && d.layout_line(0, 80, false, 0).rows[0]
                    .text
                    .starts_with("Name:")
        );
        if let Ok(d) = Doc::open(Path::new("/sys/class/net/lo/mtu")) {
            assert!(d.size < 20, "the real size, not 4096");
        }
    }
    #[test]
    fn notices_a_replaced_file() {
        let p = std::env::temp_dir().join(format!("wincom_v_rot_{}", std::process::id()));
        let new = p.with_extension("new");
        std::fs::write(&p, "old\n").unwrap();
        let mut d = Doc::open(&p).unwrap();
        assert_eq!(d.refresh(), Change::None);
        std::fs::write(&p, "old\nmore\n").unwrap();
        assert_eq!(d.refresh(), Change::Grown);
        std::fs::write(&new, "a new and longer log\n").unwrap();
        std::fs::rename(&new, &p).unwrap();
        assert_eq!(d.refresh(), Change::Restarted);
        assert_eq!(d.text_range(0, 5, 99), "a new");
        std::fs::remove_file(&p).unwrap();
        assert_eq!(d.refresh(), Change::None, "deleted: keeps showing it");
    }
}
