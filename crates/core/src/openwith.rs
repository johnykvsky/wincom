//! "Open with...": applications for a file.
//! `.desktop` files that handle the file's MIME type (via `xdg-mime`).
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub exec: String,
    pub terminal: bool,
    pub mimes: Vec<String>,
    /// `TryExec`: the application is installed only if this program exists
    pub try_exec: Option<String>,
    /// not offered, unless the user has chosen it for the type (desktops store a typed command like this)
    pub no_display: bool,
}

/// The user's data folder, then the system's.
fn data_dirs() -> Vec<PathBuf> {
    let xdg = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let system = std::env::split_paths(&xdg).filter(|d| !d.as_os_str().is_empty());
    dirs::data_dir().into_iter().chain(system).collect()
}

/// Is `program` (a path, or a name looked up in PATH) there and executable?
fn installed(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runs = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return runs(Path::new(program));
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| runs(&d.join(program))))
}

pub fn parse_desktop(id: &str, text: &str) -> Option<App> {
    let (mut name, mut exec, mut mimes, mut terminal) = (None, None, vec![], false);
    let (mut try_exec, mut no_display) = (None, false);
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
            "TryExec" if !v.is_empty() => try_exec = Some(v.to_string()),
            "MimeType" => {
                mimes = v
                    .split(';')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            }
            "Terminal" => terminal = v == "true",
            "NoDisplay" => no_display = v == "true",
            "Hidden" if v == "true" => return None,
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
        try_exec,
        no_display,
    })
}

/// All installed applications.
pub fn all_apps() -> Vec<App> {
    apps_in(&data_dirs())
}

/// [`all_apps`] of these data folders. An entry replaces those with the same name in later folders, also when it only
/// hides them.
fn apps_in(data: &[PathBuf]) -> Vec<App> {
    let mut out: Vec<App> = vec![];
    let mut seen = HashSet::new();
    for d in data {
        let mut files = vec![];
        desktop_files(&d.join("applications"), "", 0, &mut files);
        for (id, file) in files {
            if seen.contains(&id) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(file) else {
                continue;
            };
            seen.insert(id.clone());
            let Some(app) = parse_desktop(&id, &text) else {
                continue;
            };
            let program = split_args(&app.exec).into_iter().next();
            if program.is_some_and(|p| installed(&p))
                && app.try_exec.as_deref().is_none_or(installed)
            {
                out.push(app);
            }
        }
    }
    out
}

/// The `.desktop` files in `dir` with their ids: in a subfolder its name comes first, `kde/a.desktop` is
/// `kde-a.desktop`.
fn desktop_files(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for de in rd.flatten() {
        let (name, path) = (de.file_name().to_string_lossy().into_owned(), de.path());
        if name.ends_with(".desktop") {
            out.push((format!("{prefix}{name}"), path));
        } else if depth < 5 && path.is_dir() {
            // (the limit ends loops through symlinks)
            desktop_files(&path, &format!("{prefix}{name}-"), depth + 1, out);
        }
    }
}

/// Which applications the user (or the system) has added to a type, or removed from it.
#[derive(Debug, Default)]
pub struct Associations {
    /// type -> application ids
    added: HashMap<String, HashSet<String>>,
    removed: HashMap<String, HashSet<String>>,
}

/// Reads the `mimeapps.list` files.
pub fn associations() -> Associations {
    let xdg = std::env::var_os("XDG_CONFIG_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    let config = dirs::config_dir()
        .into_iter()
        .chain(std::env::split_paths(&xdg).filter(|d| !d.as_os_str().is_empty()));
    let data = data_dirs().into_iter().map(|d| d.join("applications"));
    let texts = config
        .chain(data)
        .filter_map(|d| std::fs::read_to_string(d.join("mimeapps.list")).ok());
    parse_associations(texts)
}

/// `texts`: the files, the most important first - what one says is not changed by those after it.
fn parse_associations(texts: impl Iterator<Item = String>) -> Associations {
    fn has(m: &HashMap<String, HashSet<String>>, mime: &str, id: &str) -> bool {
        m.get(mime).is_some_and(|ids| ids.contains(id))
    }
    let mut out = Associations::default();
    for text in texts {
        // inside one file, adding wins
        for section in ["[Added Associations]", "[Removed Associations]"] {
            let adding = section.starts_with("[Added");
            let mut inside = false;
            for line in text.lines().map(str::trim) {
                if line.starts_with('[') {
                    inside = line == section;
                    continue;
                }
                let Some((mime, ids)) = line.split_once('=').filter(|_| inside) else {
                    continue;
                };
                let mime = mime.trim();
                for id in ids.split(';').map(str::trim).filter(|i| !i.is_empty()) {
                    let (to, other) = if adding {
                        (&mut out.added, &out.removed)
                    } else {
                        (&mut out.removed, &out.added)
                    };
                    if !has(other, mime, id) {
                        to.entry(mime.into()).or_default().insert(id.into());
                    }
                }
            }
        }
    }
    out
}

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

/// `mime` and the more general types it belongs to (a PHP script is also plain text), nearest first, each with its
/// other names.
pub fn mime_lineage(mime: &str) -> Vec<Vec<String>> {
    let read = |file: &str| -> String {
        data_dirs()
            .iter()
            .filter_map(|d| std::fs::read_to_string(d.join("mime").join(file)).ok())
            .collect::<Vec<_>>()
            .join("\n")
    };
    lineage(mime, &read("subclasses"), &read("aliases"))
}

/// [`mime_lineage`] from the text of the `subclasses` ("type parent") and `aliases` ("alias type") files.
fn lineage(mime: &str, subclasses: &str, aliases: &str) -> Vec<Vec<String>> {
    fn pairs(s: &str) -> impl Iterator<Item = (&str, &str)> {
        s.lines().filter_map(|l| l.trim().split_once(' '))
    }
    let mut out: Vec<Vec<String>> = vec![];
    let mut seen = HashSet::new();
    let mut level = vec![mime];
    while !level.is_empty() {
        // every name of the types of this level
        let mut names: Vec<&str> = vec![];
        for t in level {
            let t = pairs(aliases).find(|p| p.0 == t).map_or(t, |p| p.1);
            names.push(t);
            names.extend(pairs(aliases).filter(|p| p.1 == t).map(|p| p.0));
        }
        names.retain(|n| seen.insert(*n));
        level = pairs(subclasses)
            .filter(|p| names.contains(&p.0))
            .map(|p| p.1)
            .collect();
        if !names.is_empty() {
            out.push(names.into_iter().map(String::from).collect());
        }
    }
    // not in the files, as it goes without saying (or, for the last two, because they do not say it)
    let text = |t: &String| t.starts_with("text/") || t.ends_with("+xml") || t.ends_with("json");
    if !seen.contains("text/plain") && out.iter().flatten().any(text) {
        out.push(vec!["text/plain".into()]);
    }
    out
}

/// Apps able to open a file of the types `lineage` (see [`mime_lineage`]): the default app first, then those for the
/// nearest type, then by name.
pub fn apps_for(
    all: &[App],
    lineage: &[Vec<String>],
    default_id: Option<&str>,
    chosen: &Associations,
) -> Vec<App> {
    let is_default = |a: &App| Some(a.id.as_str()) == default_id;
    let distance = |a: &App| {
        for (i, names) in lineage.iter().enumerate() {
            let listed = |m: &HashMap<String, HashSet<String>>| {
                names
                    .iter()
                    .any(|n| m.get(n).is_some_and(|ids| ids.contains(&a.id)))
            };
            if listed(&chosen.added) {
                return Some(i);
            }
            // also not for the more general types: "not for PHP" must not come back as "for text"
            if listed(&chosen.removed) {
                return None;
            }
            if !a.no_display && names.iter().any(|n| a.mimes.contains(n)) {
                return Some(i);
            }
        }
        None
    };
    let mut v: Vec<(bool, usize, &App)> = all
        .iter()
        // the user may have chosen a default that does not list the type itself
        .filter_map(|a| match (is_default(a), distance(a)) {
            (true, d) => Some((false, d.unwrap_or(0), a)),
            (false, d) => Some((true, d?, a)),
        })
        .collect();
    v.sort_by_key(|(other, distance, a)| (*other, *distance, a.name.to_lowercase()));
    v.into_iter().map(|(_, _, a)| a.clone()).collect()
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
pub fn command(app: &App, path: &Path) -> Vec<OsString> {
    let p = path.as_os_str();
    let mut argv = vec![];
    let mut used = false;
    for a in split_args(&app.exec) {
        match a.as_str() {
            "%f" | "%F" | "%u" | "%U" => {
                argv.push(p.to_owned());
                used = true;
            }
            "%i" | "%c" | "%k" => {}
            _ => {
                let mut s = OsString::new();
                let mut it = a.chars();
                while let Some(c) = it.next() {
                    if c != '%' {
                        s.push(c.encode_utf8(&mut [0; 4]));
                        continue;
                    }
                    match it.next() {
                        Some('%') => s.push("%"),
                        Some('f' | 'F' | 'u' | 'U') => {
                            s.push(p);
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
        argv.push(p.to_owned());
    }
    argv
}

/// `template` with each `(placeholder, value)` filled in. A value is taken as it is: a placeholder inside it stays.
pub fn fill(template: &str, vars: &[(&str, &OsStr)]) -> OsString {
    let mut out = OsString::new();
    let mut rest = template;
    // the first placeholder from here on
    while let Some((at, key, value)) = vars
        .iter()
        .filter_map(|(k, v)| Some((rest.find(k)?, k, v)))
        .min_by_key(|(at, ..)| *at)
    {
        out.push(&rest[..at]);
        out.push(value);
        rest = &rest[at + key.len()..];
    }
    out.push(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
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
        let hidden = |key| {
            let text =
                format!("[Desktop Entry]\nName=a\nExec=a\nMimeType=text/plain;\n{key}=true\n");
            parse_desktop("n", &text)
        };
        assert!(hidden("Hidden").is_none());
        let text = lineage("text/plain", "", "");
        let none = Associations::default();
        assert!(apps_for(&[hidden("NoDisplay").unwrap()], &text, None, &none).is_empty());
        let odd = Path::new(OsStr::from_bytes(b"/x/\xff.txt"));
        assert_eq!(command(&a, odd)[2], odd.as_os_str(), "exact bytes");
        assert_eq!(
            command(&b, odd)[2].as_bytes(),
            b"echo /x/\xff.txt",
            "exact bytes"
        );
        let text = lineage("text/x-rust", "", "");
        assert_eq!(
            apps_for(std::slice::from_ref(&a), &text, None, &none).len(),
            1
        );
        assert!(apps_for(&[a], &lineage("image/png", "", ""), None, &none).is_empty());
    }

    #[test]
    fn fills_templates() {
        let odd = OsStr::from_bytes(b"/\xff{b}");
        let vars = [("{a}", odd), ("{b}", OsStr::new("B"))];
        assert_eq!(
            fill("x{b}={a}{a}.", &vars).as_bytes(),
            b"xB=/\xff{b}/\xff{b}."
        );
        assert_eq!(fill("plain", &vars), "plain");
    }

    #[test]
    fn general_types_count_too() {
        let subclasses = "application/x-php text/plain\napplication/loop application/loop\n\
                          application/yaml text/plain\na/b a/c\na/c a/b\n";
        let aliases = "application/x-yaml application/yaml\n";
        let l = |m: &str| lineage(m, subclasses, aliases);
        assert_eq!(
            l("application/x-php"),
            [["application/x-php"], ["text/plain"]]
        );
        assert_eq!(l("image/png"), [["image/png"]]);
        assert_eq!(l("application/loop"), [["application/loop"]]);
        assert_eq!(l("a/b"), [["a/b"], ["a/c"]]);
        assert_eq!(l("image/svg+xml"), [["image/svg+xml"], ["text/plain"]]);
        for m in ["application/yaml", "application/x-yaml"] {
            let names = vec!["application/yaml".to_string(), "application/x-yaml".into()];
            assert_eq!(l(m), [names, vec!["text/plain".into()]]);
        }
        let app = |id: &str, mime: &str| App {
            id: id.into(),
            name: id.into(),
            exec: id.into(),
            terminal: false,
            mimes: vec![mime.into()],
            try_exec: None,
            no_display: false,
        };
        let all = [
            app("any", "text/plain"),
            app("chosen", "image/png"),
            app("other", "image/png"),
            app("php", "application/x-php"),
            App {
                no_display: true,
                ..app("typed", "application/x-php")
            },
        ];
        let ids = |default, files: &[&str]| {
            let chosen = parse_associations(files.iter().map(|s| s.to_string()));
            let v = apps_for(&all, &l("application/x-php"), default, &chosen);
            v.into_iter().map(|a| a.id).collect::<Vec<_>>()
        };
        assert_eq!(ids(None, &[]), ["php", "any"]);
        assert_eq!(ids(Some("chosen"), &[]), ["chosen", "php", "any"]);
        // what the user added and removed
        let user = "[Default Applications]\napplication/x-php=other;\n\
                    [Added Associations]\napplication/x-php=typed;chosen;\n\
                    [Removed Associations]\napplication/x-php=any;\n";
        let system = "[Removed Associations]\napplication/x-php=chosen;php\n\
                      [Added Associations]\napplication/x-php=any\ntext/plain=other;\n";
        assert_eq!(ids(None, &[user]), ["chosen", "php", "typed"]);
        assert_eq!(ids(None, &[user, system]), ["chosen", "typed", "other"]);
        assert_eq!(ids(Some("any"), &[user]), ["any", "chosen", "php", "typed"]);
    }

    #[test]
    fn hidden_and_missing_applications_are_not_listed() {
        let d = std::env::temp_dir().join(format!("wincom_apps_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (user, system) = (d.join("user"), d.join("system"));
        let write = |dir: &Path, id: &str, exec: &str, more: &str| {
            let dir = dir.join("applications");
            std::fs::create_dir_all(&dir).unwrap();
            let text = format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec={exec} %f\nMimeType=text/plain;\n{more}\n"
            );
            std::fs::write(dir.join(format!("{id}.desktop")), text).unwrap();
        };
        write(&system, "hidden", "sh", "");
        write(&user, "hidden", "sh", "Hidden=true");
        write(&system, "changed", "sh", "");
        write(&user, "changed", "/bin/sh -x", "");
        write(&system, "gone", "/no/such/program", "");
        write(&system, "tried", "sh", "TryExec=no-such-program-here");
        write(&system, "good", "sh", "TryExec=sh");
        // in subfolders, also when the user's file is not in one
        write(&system.join("applications/kde/x"), "deep", "sh", "");
        write(&system.join("applications/kde"), "off", "sh", "");
        write(&user, "kde-applications-off", "sh", "Hidden=true");
        std::os::unix::fs::symlink(".", system.join("applications/loop")).unwrap();
        let mut apps = apps_in(&[user, system]);
        apps.retain(|a| !a.id.starts_with("loop-"));
        apps.sort_by(|a, b| a.id.cmp(&b.id));
        let found: Vec<_> = apps.iter().map(|a| (&*a.id, &*a.exec)).collect();
        assert_eq!(
            found,
            [
                ("changed.desktop", "/bin/sh -x %f"),
                ("good.desktop", "sh %f"),
                ("kde-x-applications-deep.desktop", "sh %f")
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
