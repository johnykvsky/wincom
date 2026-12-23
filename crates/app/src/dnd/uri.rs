//! `text/uri-list`, the format files are dragged in.
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub fn encode(paths: &[PathBuf]) -> String {
    let mut s = String::new();
    for p in paths {
        s += "file://";
        for &b in p.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                s.push(b as char);
            } else {
                s += &format!("%{b:02X}");
            }
        }
        s += "\r\n";
    }
    s
}

/// The files of this computer in the list; anything else (web links, other hosts) is left out.
pub fn decode(list: &[u8], hostname: &[u8]) -> Vec<PathBuf> {
    list.split(|&b| b == b'\n' || b == b'\r' || b == 0)
        .filter_map(|l| {
            let rest = l.strip_prefix(b"file:")?;
            let path = match rest.strip_prefix(b"//") {
                Some(r) => {
                    let (host, path) = r.split_at(r.iter().position(|&b| b == b'/')?);
                    if !(host.is_empty() || host == b"localhost" || host == hostname) {
                        return None;
                    }
                    path
                }
                None => rest,
            };
            let path = unescape(path);
            Path::new(&path).is_absolute().then(|| path.into())
        })
        .collect()
}

fn unescape(s: &[u8]) -> OsString {
    let hex = |b: Option<&u8>| (*b? as char).to_digit(16);
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match (s[i], hex(s.get(i + 1)), hex(s.get(i + 2))) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    OsString::from_vec(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_file_name_survives_the_round_trip() {
        let paths: Vec<PathBuf> = [
            &b"/a b/100%.txt"[..],
            b"/za\xc5\xbc\xc3\xb3\xc5\x82\xc4\x87",
            b"/not utf8 \xff",
            b"/new\nline\r#?&",
            b"/%41",
        ]
        .iter()
        .map(|b| OsString::from_vec(b.to_vec()).into())
        .collect();
        let s = encode(&paths);
        assert!(s.is_ascii());
        assert_eq!(decode(s.as_bytes(), b"pc"), paths);
    }

    #[test]
    fn only_local_files_are_taken() {
        let l = b"# comment\r\nfile:///a\r\nhttps://x.org/b\r\nfile://localhost/c\r\nfile://pc/d\r\nfile://nas/e\r\nfile:/f\nfile:g\r\n";
        let want: Vec<PathBuf> = ["/a", "/c", "/d", "/f"].iter().map(PathBuf::from).collect();
        assert_eq!(decode(l, b"pc"), want);
    }
}
