//! "Open with...": applications for a file.
//! Linux: `.desktop` files that handle the file's MIME type (via `xdg-mime`).
//! macOS: `.app` bundles from the standard application folders, launched with `open -a`.
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub exec: String,
    pub terminal: bool,
    pub mimes: Vec<String>,
}

#[cfg(target_os = "linux")]
fn app_dirs() -> Vec<PathBuf> {
    let mut v = vec![dirs::data_dir().unwrap_or_default().join("applications")];
    let xdg =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for d in xdg.split(':').filter(|d| !d.is_empty()) {
        v.push(Path::new(d).join("applications"));
    }
    v
}

pub fn parse_desktop(id: &str, text: &str) -> Option<App> {
    let (mut name, mut exec, mut mimes, mut terminal) = (None, None, vec![], false);
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "Name" => name = Some(v.to_string()),
            "Exec" => exec = Some(v.to_string()),
            "MimeType" => {
                mimes = v
                    .split(';')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            }
            "Terminal" => terminal = v == "true",
            "NoDisplay" | "Hidden" if v == "true" => return None,
            "Type" if v != "Application" => return None,
            _ => {}
        }
    }
    Some(App {
        id: id.to_string(),
        name: name?,
        exec: exec?,
        terminal,
        mimes,
    })
}

/// All visible applications that declare MIME types (user dir first, so it overrides system ones).
#[cfg(target_os = "linux")]
pub fn all_apps() -> Vec<App> {
    let mut out: Vec<App> = vec![];
    for d in app_dirs() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for de in rd.flatten() {
            let id = de.file_name().to_string_lossy().into_owned();
            if !id.ends_with(".desktop") || out.iter().any(|a| a.id == id) {
                continue;
            }
            if let Some(app) = std::fs::read_to_string(de.path())
                .ok()
                .and_then(|t| parse_desktop(&id, &t))
            {
                if !app.mimes.is_empty() {
                    out.push(app);
                }
            }
        }
    }
    out
}

/// Quotes a path for the `.desktop`-style `Exec` parser in [`split_args`].
#[cfg(target_os = "macos")]
fn quote_exec(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(target_os = "macos")]
fn scan_bundles(dir: &Path, depth: usize, out: &mut Vec<App>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for de in rd.flatten() {
        let p = de.path();
        let name = de.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !p.is_dir() {
            continue;
        }
        if name.ends_with(".app") {
            let label = name.trim_end_matches(".app").to_string();
            if out.iter().any(|a| a.name == label) {
                continue;
            }
            out.push(App {
                id: p.display().to_string(),
                name: label,
                exec: format!("open -a {} %f", quote_exec(&p.display().to_string())),
                terminal: false,
                mimes: vec![],
            });
        } else if depth > 0 {
            scan_bundles(&p, depth - 1, out);
        }
    }
}

/// All `.app` bundles in `~/Applications`, `/Applications` and `/System/Applications`.
#[cfg(target_os = "macos")]
pub fn all_apps() -> Vec<App> {
    let mut out: Vec<App> = vec![];
    if let Some(h) = dirs::home_dir() {
        scan_bundles(&h.join("Applications"), 2, &mut out);
    }
    scan_bundles(Path::new("/Applications"), 2, &mut out);
    scan_bundles(Path::new("/System/Applications"), 2, &mut out);
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

#[cfg(target_os = "linux")]
pub fn mime_of(path: &Path) -> Option<String> {
    let o = std::process::Command::new("xdg-mime")
        .args(["query", "filetype"])
        .arg(path)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// macOS: the "Open with" menu lists all applications, so no MIME lookup is needed.
#[cfg(target_os = "macos")]
pub fn mime_of(_path: &Path) -> Option<String> {
    Some(String::new())
}

#[cfg(target_os = "linux")]
pub fn default_app_id(mime: &str) -> Option<String> {
    let o = std::process::Command::new("xdg-mime")
        .args(["query", "default", mime])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// macOS: no per-MIME default lookup; apps are listed alphabetically.
#[cfg(target_os = "macos")]
pub fn default_app_id(_mime: &str) -> Option<String> {
    None
}

/// Apps able to open `mime` (text/* files also match text/plain handlers); the default app first, then by name.
pub fn apps_for(all: &[App], mime: &str, default_id: Option<&str>) -> Vec<App> {
    let text = mime.starts_with("text/") || mime.ends_with("+xml") || mime.ends_with("json");
    let mut v: Vec<App> = all
        .iter()
        .filter(|a| {
            a.mimes.is_empty() // macOS bundles: no declared MIME list
                || a.mimes
                    .iter()
                    .any(|m| m == mime || (text && m == "text/plain"))
        })
        .cloned()
        .collect();
    v.sort_by_key(|a| (Some(a.id.as_str()) != default_id, a.name.to_lowercase()));
    v
}

/// Splits like a shell would for the simple quoting used in Exec lines.
pub fn split_args(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut has) = (vec![], String::new(), None::<char>, false);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (c, q) {
            ('\\', Some('"')) => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            ('"' | '\'', None) => {
                q = Some(c);
                has = true;
            }
            (c, Some(qc)) if c == qc => q = None,
            (c, None) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (c, _) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// argv for launching `app` on `path` (field codes expanded).
pub fn command(app: &App, path: &Path) -> Vec<String> {
    let p = path.display().to_string();
    let mut argv = vec![];
    let mut used = false;
    for a in split_args(&app.exec) {
        match a.as_str() {
            "%f" | "%F" | "%u" | "%U" => {
                argv.push(p.clone());
                used = true;
            }
            "%i" | "%c" | "%k" => {}
            _ => {
                let mut s = String::new();
                let mut it = a.chars();
                while let Some(c) = it.next() {
                    if c != '%' {
                        s.push(c);
                        continue;
                    }
                    match it.next() {
                        Some('%') => s.push('%'),
                        Some('f' | 'F' | 'u' | 'U') => {
                            s.push_str(&p);
                            used = true;
                        }
                        _ => {}
                    }
                }
                argv.push(s);
            }
        }
    }
    if !used {
        argv.push(p);
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_and_command() {
        let t = "[Desktop Entry]\nType=Application\nName=Gedit\nExec=gedit --new-window %U\nMimeType=text/plain;text/x-c;\n[Desktop Action x]\nName=No\n";
        let a = parse_desktop("gedit.desktop", t).unwrap();
        assert_eq!(a.name, "Gedit");
        assert_eq!(a.mimes, ["text/plain", "text/x-c"]);
        assert_eq!(
            command(&a, Path::new("/tmp/a b.txt")),
            ["gedit", "--new-window", "/tmp/a b.txt"]
        );
        let b = App {
            exec: "sh -c \"echo %f\" x".into(),
            ..a.clone()
        };
        assert_eq!(command(&b, Path::new("/x")), ["sh", "-c", "echo /x", "x"]);
        assert!(parse_desktop("n", "[Desktop Entry]\nName=a\nExec=a\nNoDisplay=true\n").is_none());
        assert_eq!(
            apps_for(std::slice::from_ref(&a), "text/x-rust", None).len(),
            1
        );
        assert!(apps_for(&[a], "image/png", None).is_empty());
    }
}
