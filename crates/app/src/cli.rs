//! Command-line arguments: `wincom [OPTIONS] [PATH]...`
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Active,
    Left,
    Right,
}

/// Open `path` as a tab (a file path opens its folder with the cursor on the file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Req {
    pub target: Target,
    pub path: PathBuf,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run {
        reqs: Vec<Req>,
        /// start minimized to the tray
        hidden: bool,
    },
    Version,
    Help,
    Error(String),
}

pub const USAGE: &str = "\
wincom - a fast two-panel file manager

Usage: wincom [OPTIONS] [PATH]...

Each PATH is opened as a new tab in the active panel (a file path opens its folder with the cursor on the file).

Options:
  -l, --left DIR    open DIR as a tab in the left panel
  -r, --right DIR   open DIR as a tab in the right panel
  --hidden          start minimized to the system tray (used by the Start at login option)
  -V, --version     print the version and exit
  -h, --help        print this help and exit

If wincom is already running (config option \"single_instance\"), the tabs are opened in that window instead.";

pub fn parse<I: IntoIterator<Item = String>>(args: I, cwd: &Path) -> Parsed {
    let abs = |s: &str| {
        let p = PathBuf::from(s);
        if p.is_absolute() {
            p
        } else {
            cwd.join(p)
        }
    };
    let mut reqs = vec![];
    let mut it = args.into_iter();
    let mut only_paths = false;
    let mut hidden = false;
    while let Some(a) = it.next() {
        if only_paths || !a.starts_with('-') || a == "-" {
            reqs.push(Req {
                target: Target::Active,
                path: abs(&a),
            });
            continue;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        match flag.as_str() {
            "--" => only_paths = true,
            "--hidden" => hidden = true,
            "-h" | "--help" => return Parsed::Help,
            "-V" | "--version" => return Parsed::Version,
            "-l" | "--left" | "-r" | "--right" => {
                let Some(v) = inline.or_else(|| it.next()) else {
                    return Parsed::Error(format!("{flag} needs a directory"));
                };
                let target = if flag == "-l" || flag == "--left" {
                    Target::Left
                } else {
                    Target::Right
                };
                reqs.push(Req {
                    target,
                    path: abs(&v),
                });
            }
            _ => return Parsed::Error(format!("unknown option {a}\n\n{USAGE}")),
        }
    }
    Parsed::Run { reqs, hidden }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(a: &[&str]) -> Parsed {
        parse(a.iter().map(|s| s.to_string()), Path::new("/home/u"))
    }
    #[test]
    fn parsing() {
        assert_eq!(p(&["--version"]), Parsed::Version);
        assert_eq!(p(&["a", "-h"]), Parsed::Help);
        let run = |reqs: Vec<Req>| Parsed::Run {
            reqs,
            hidden: false,
        };
        assert_eq!(
            p(&["/x", "rel"]),
            run(vec![
                Req {
                    target: Target::Active,
                    path: "/x".into()
                },
                Req {
                    target: Target::Active,
                    path: "/home/u/rel".into()
                }
            ])
        );
        assert_eq!(
            p(&["-l", "a", "--right=/b"]),
            run(vec![
                Req {
                    target: Target::Left,
                    path: "/home/u/a".into()
                },
                Req {
                    target: Target::Right,
                    path: "/b".into()
                }
            ])
        );
        assert_eq!(
            p(&["--", "-weird"]),
            run(vec![Req {
                target: Target::Active,
                path: "/home/u/-weird".into()
            }])
        );
        assert_eq!(
            p(&["--hidden"]),
            Parsed::Run {
                reqs: vec![],
                hidden: true
            }
        );
        assert!(matches!(p(&["--nope"]), Parsed::Error(_)));
        assert!(matches!(p(&["-l"]), Parsed::Error(_)));
        assert_eq!(p(&[]), run(vec![]));
    }
}
