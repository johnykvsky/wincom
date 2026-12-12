//! RAR, read through an external 7-Zip (`7zz` or `7z` with RAR support) - RAR's own library has a non-free license,
//! so it is not built in. Nothing here runs unless a RAR archive is opened (performance rule 1).
//!
//! - The listing is `7z l -slt` (one `key = value` block per entry); entry numbers are block positions.
//! - Extraction unpacks the wanted entries into a private scratch folder ([`super::temp::scratch`]), then hands
//!   them to the sink one by one - so every rule of [`super::extract`] still applies to what lands in the target.
//! - A password goes to 7z on its standard input, never on the command line (visible to other users in `ps`).
use super::index::{Builder, Index, Kind, Meta};
use super::{PasswordProblem, Sink};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// Shown when no usable 7-Zip is installed.
pub const NEED_TOOL: &str =
    "Opening RAR archives needs 7-Zip with RAR support (the `7zz` or `7z` command). \
     Install it (for example the 7zip package) and try again.";

/// The 7-Zip that can read RAR, found once. Not found is not remembered: installing it later works without
/// restarting wincom.
pub fn tool() -> Option<&'static Path> {
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    if let Some(t) = FOUND.get() {
        return Some(t);
    }
    let path = std::env::var_os("PATH")?;
    for name in ["7zz", "7z"] {
        for dir in std::env::split_paths(&path) {
            let t = dir.join(name);
            if !t.is_file() {
                continue;
            }
            // `7z i` lists the formats; p7zip without its RAR plugin has none
            let out = Command::new(&t)
                .arg("i")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output();
            if out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("Rar5")) {
                return Some(FOUND.get_or_init(|| t));
            }
        }
    }
    None
}

fn need_tool() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, NEED_TOOL)
}

/// Starts 7z with `args`; the password (if any) is written to its standard input.
fn start(args: &[&std::ffi::OsStr], pw: Option<&str>) -> io::Result<Child> {
    let t = tool().ok_or_else(need_tool)?;
    let mut c = Command::new(t);
    c.args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(if pw.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn()?;
    if let (Some(pw), Some(mut stdin)) = (pw, child.stdin.take()) {
        // 7z reads it only when the archive needs one; a closed pipe otherwise is fine
        let _ = stdin.write_all(format!("{pw}\n").as_bytes());
    }
    Ok(child)
}

/// The password problem 7z's messages describe, if any.
fn password_problem(stderr: &str, pw: Option<&str>) -> Option<PasswordProblem> {
    let s = stderr.to_ascii_lowercase();
    (s.contains("wrong password") || s.contains("encrypted") || s.contains("password")).then_some(
        if pw.is_some() {
            PasswordProblem::Wrong
        } else {
            PasswordProblem::Required
        },
    )
}

fn first_error(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("ERROR") || l.contains("rror"))
        .unwrap_or("7z could not read the archive")
        .to_string()
}

/// `2026-12-11 16:02:59[.fraction]` in local time.
fn time(s: &str) -> Option<SystemTime> {
    use chrono::TimeZone;
    let s = s.split('.').next()?;
    let d = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()?;
    chrono::Local
        .from_local_datetime(&d)
        .earliest()
        .map(SystemTime::from)
}

/// Unix permission bits from 7z's `Attributes` (`D drwxr-xr-x`, ` -rw-r--r--`, or only `A` for Windows-made
/// archives), and whether it is a symlink.
fn unix_mode(attrs: &str) -> (u32, bool) {
    let Some(p) = attrs
        .split_whitespace()
        .find(|t| t.len() == 10 && t.starts_with(['-', 'd', 'l', 'c', 'b', 'p', 's']))
    else {
        return (0, false);
    };
    let b = p.as_bytes();
    let mut m = 0;
    for (i, bit) in [0o400, 0o200, 0o100, 0o40, 0o20, 0o10, 0o4, 0o2, 0o1]
        .into_iter()
        .enumerate()
    {
        if !matches!(b[i + 1], b'-' | b'S' | b'T') {
            m |= bit;
        }
    }
    (m, b[0] == b'l')
}

/// The entries of `7z l -slt` output: one map of fields per entry, in archive order.
fn parse_listing(out: &str) -> Vec<std::collections::HashMap<&str, &str>> {
    // the archive's own block comes before the `----------` line
    let Some(body) = out.split_once("\n----------\n").map(|x| x.1) else {
        return vec![];
    };
    body.split("\n\n")
        .map(|block| {
            block
                .lines()
                .filter_map(|l| {
                    l.split_once(" = ")
                        .or_else(|| l.strip_suffix(" =").map(|k| (k, "")))
                })
                .collect::<std::collections::HashMap<_, _>>()
        })
        .filter(|m| m.contains_key("Path"))
        .collect()
}

pub(super) fn index(path: &Path, pw: Option<&str>) -> io::Result<Index> {
    let child = start(
        &[
            "l".as_ref(),
            "-slt".as_ref(),
            "-sccUTF-8".as_ref(),
            "--".as_ref(),
            path.as_os_str(),
        ],
        pw,
    )?;
    let out = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        if let Some(p) = password_problem(&stderr, pw) {
            return Err(p.io());
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            first_error(&stderr),
        ));
    }
    let mut b = Builder::new();
    for (i, e) in parse_listing(&stdout).into_iter().enumerate() {
        if e.get("Alternate Stream") == Some(&"+") {
            continue; // NTFS streams: not files on Linux
        }
        let (mode, is_link) = unix_mode(e.get("Attributes").copied().unwrap_or(""));
        let kind = if e.get("Folder") == Some(&"+") {
            Kind::Dir
        } else if is_link {
            let t = e.get("Symbolic Link").copied().unwrap_or("");
            Kind::Symlink((!t.is_empty()).then(|| t.as_bytes().to_vec()))
        } else {
            Kind::File
        };
        let num = |k: &str| e.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
        let meta = Meta {
            size: if kind == Kind::Dir { 0 } else { num("Size") },
            kind,
            packed: num("Packed Size"),
            mtime: e.get("Modified").and_then(|t| time(t)),
            mode,
            encrypted: e.get("Encrypted") == Some(&"+"),
        };
        b.add(e["Path"].as_bytes(), meta, i);
    }
    Ok(b.finish())
}

/// The path of a node inside the archive, by real names.
fn raw_path(ix: &Index, mut n: usize) -> Vec<u8> {
    let mut parts = vec![];
    while n != super::index::ROOT {
        let node = ix.node(n);
        parts.push(node.raw().to_vec());
        n = node.parent;
    }
    parts.reverse();
    parts.join(&b'/')
}

pub(super) fn stream(a: &super::Archive, pw: Option<&str>, sink: &mut dyn Sink) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let ix = &a.index;
    // wanted entries in archive order, with their paths
    let mut wanted: Vec<(usize, usize, Vec<u8>)> = (0..ix.len())
        .filter_map(|n| Some((ix.node(n).entry?, n)))
        .filter(|&(e, _)| sink.wants(e))
        .map(|(e, n)| (e, n, raw_path(ix, n)))
        .collect();
    wanted.sort_by_key(|w| w.0);
    if wanted.is_empty() {
        return Ok(());
    }
    let size: u64 = wanted.iter().map(|w| ix.node(w.1).size).sum();
    let scratch = super::temp::scratch(size)?;
    let list = scratch.path().join("list");
    let out = scratch.path().join("out");
    std::fs::create_dir(&out)?;
    let mut names = vec![];
    for (_, _, p) in &wanted {
        names.extend_from_slice(p);
        names.push(b'\n');
    }
    std::fs::write(&list, names)?;
    let safe = if a.path.is_absolute() {
        a.path.clone()
    } else {
        Path::new(".").join(&a.path)
    };
    let mut o = std::ffi::OsString::from("-o");
    o.push(&out);
    let mut l = std::ffi::OsString::from("@");
    l.push(&list);
    let mut child = start(
        &[
            "x".as_ref(),
            "-y".as_ref(),
            "-spd".as_ref(), // names are names, not wildcards
            "-scsUTF-8".as_ref(),
            "-sccUTF-8".as_ref(),
            "-bso0".as_ref(),
            "-bsp0".as_ref(),
            o.as_os_str(),
            // no `--` here: after it, 7z would take `@list` for a file name; the archive path is made one
            // that cannot look like a switch instead
            safe.as_os_str(),
            l.as_os_str(),
        ],
        pw,
    )?;
    // stderr is read on a thread (a full pipe would stall 7z), while cancellation is watched here
    let mut err_pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err_pipe.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if sink.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let stderr = reader.join().unwrap_or_default();
    let errors: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("ERROR"))
        .collect();
    let blame = |path: &[u8]| -> Option<io::Error> {
        let p = String::from_utf8_lossy(path);
        let line = errors
            .iter()
            .find(|l| l.ends_with(&format!(" : {p}")) || l.ends_with(&format!(": {p}")))?;
        Some(match password_problem(line, pw) {
            Some(pp) => pp.io(),
            None => io::Error::new(io::ErrorKind::InvalidData, line.to_string()),
        })
    };
    // nothing at all came out of a failed run: the archive-wide reason
    let any = wanted
        .iter()
        .any(|w| std::fs::symlink_metadata(out.join(std::ffi::OsStr::from_bytes(&w.2))).is_ok());
    if !any && !errors.is_empty() {
        return Err(match password_problem(&stderr, pw) {
            Some(pp) => pp.io(),
            None => io::Error::new(io::ErrorKind::InvalidData, first_error(&stderr)),
        });
    }
    for (e, _, p) in &wanted {
        let f = out.join(std::ffi::OsStr::from_bytes(p));
        let md = std::fs::symlink_metadata(&f);
        if let Some(err) = blame(p) {
            sink.take(*e, &mut super::zip::Failing(Some(err)))?;
        } else if md.as_ref().is_ok_and(|m| m.file_type().is_symlink()) {
            let t = std::fs::read_link(&f)?;
            sink.take(*e, &mut t.as_os_str().as_bytes())?;
        } else if md.is_ok_and(|m| m.is_file()) {
            sink.take(*e, &mut std::fs::File::open(&f)?)?;
        } else {
            let why = errors.first().copied().unwrap_or("7z did not extract it");
            sink.take(
                *e,
                &mut super::zip::Failing(Some(io::Error::other(why.to_string()))),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::testdata::{tmp, write_rar};
    use crate::archive::{detect, extract, Archive, Format};
    use crate::ops::{Policy, Progress};

    #[test]
    fn lists_and_extracts_through_7zip() {
        let d = tmp("rar");
        let r = d.join("t.rar");
        write_rar(
            &r,
            &[
                ("docs/", b""),
                ("docs/a b*.txt", b"hello rar\n"),
                ("top.txt", b"top\n"),
            ],
        );
        assert_eq!(detect(&r), Some(Format::Rar), "recognised without any tool");
        if tool().is_none() {
            eprintln!("skipped: no 7-Zip with RAR support installed");
            let e = Archive::open(&r).unwrap_err();
            assert!(e.to_string().contains("7-Zip"), "{e}");
            return;
        }
        let a = Archive::open(&r).unwrap();
        let f = a.index.lookup("docs/a b*.txt").unwrap();
        let n = a.index.node(f);
        assert_eq!((n.size, n.mode, n.encrypted), (10, 0o644, false));
        assert!(n.mtime.is_some());
        assert!(a.index.node(a.index.lookup("docs").unwrap()).is_dir());
        // a name with `*` is a name, not a wildcard; a folder brings what is in it
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        let docs = a.index.lookup("docs").unwrap();
        let top = a.index.lookup("top.txt").unwrap();
        extract::run(&a, &[docs, top], &out, &p);
        assert!(
            p.errors.lock().unwrap().is_empty(),
            "{:?}",
            p.errors.lock().unwrap()
        );
        assert_eq!(
            std::fs::read(out.join("docs/a b*.txt")).unwrap(),
            b"hello rar\n"
        );
        assert_eq!(std::fs::read(out.join("top.txt")).unwrap(), b"top\n");
        // a damaged archive: an error, no file
        let mut bytes = std::fs::read(&r).unwrap();
        let at = bytes.windows(9).position(|w| w == b"hello rar").unwrap();
        bytes[at] = b'J';
        std::fs::write(&r, bytes).unwrap();
        let a = Archive::open(&r).unwrap();
        let out = d.join("out2");
        std::fs::create_dir(&out).unwrap();
        let p = Progress::new(Policy::Ask);
        extract::run(&a, &[a.index.lookup("docs/a b*.txt").unwrap()], &out, &p);
        assert_eq!(
            p.errors.lock().unwrap().len(),
            1,
            "{:?}",
            p.errors.lock().unwrap()
        );
        assert!(!out.join("a b*.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parses_attributes_and_times() {
        assert_eq!(unix_mode("D drwxr-xr-x"), (0o755, false));
        assert_eq!(unix_mode(" -rw-r--r--"), (0o644, false));
        assert_eq!(unix_mode("lrwxrwxrwx"), (0o777, true));
        assert_eq!(unix_mode("A"), (0, false));
        assert!(time("2026-12-11 16:02:59").is_some());
        assert!(time("2026-12-11 16:02:59.1234567").is_some());
        assert!(time("").is_none());
        let l = parse_listing(
            "Path = x.rar\nType = Rar5\n\n----------\nPath = a b.txt\nFolder = -\nSize = 3\nComment =\n\nPath = d\nFolder = +\n",
        );
        assert_eq!(l.len(), 2);
        assert_eq!(
            (l[0]["Path"], l[0]["Size"], l[0]["Comment"]),
            ("a b.txt", "3", "")
        );
        assert_eq!(l[1]["Folder"], "+");
    }
}
