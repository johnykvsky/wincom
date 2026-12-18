//! Starting other programs: viewers, editors, terminals and "Open with".
use super::*;

pub(super) fn spawn_detached(mut cmd: std::process::Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Quotes `s` for a POSIX shell.
pub(super) fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub(super) fn fill(template: &[String], dir: &Path, cmd: &str) -> Vec<String> {
    template
        .iter()
        .map(|a| {
            a.replace("{dir}", &dir.display().to_string())
                .replace("{cmd}", cmd)
        })
        .collect()
}

/// argv that opens a terminal in `dir` (config `terminal_open`, else an autodetected emulator).
#[cfg(not(target_os = "macos"))]
pub(super) fn terminal_open_argv(cfg: &Config, dir: &Path) -> Option<Vec<String>> {
    if !cfg.terminal_open.is_empty() {
        return Some(fill(&cfg.terminal_open, dir, ""));
    }
    find_terminal().map(|t| vec![t])
}

/// argv that runs `cmd` (a shell command line) in a terminal (config `terminal_run`, else an autodetected emulator).
#[cfg(not(target_os = "macos"))]
pub(super) fn terminal_run_argv(cfg: &Config, dir: &Path, cmd: &str) -> Option<Vec<String>> {
    if !cfg.terminal_run.is_empty() {
        return Some(fill(&cfg.terminal_run, dir, cmd));
    }
    let t = find_terminal()?;
    let sep = if t.contains("gnome-terminal") {
        "--"
    } else {
        "-e"
    };
    Some(vec![t, sep.into(), "sh".into(), "-c".into(), cmd.into()])
}

/// macOS: configured command, else a terminal emulator from PATH, else Terminal.app opened on the folder.
#[cfg(target_os = "macos")]
pub(super) fn terminal_open_argv(cfg: &Config, dir: &Path) -> Option<Vec<String>> {
    if !cfg.terminal_open.is_empty() {
        return Some(fill(&cfg.terminal_open, dir, ""));
    }
    if let Some(t) = find_terminal() {
        return Some(vec![t]);
    }
    Some(vec![
        "open".into(),
        "-a".into(),
        "Terminal".into(),
        dir.display().to_string(),
    ])
}

/// macOS: configured command, else a terminal emulator from PATH, else Terminal.app driven by osascript.
#[cfg(target_os = "macos")]
pub(super) fn terminal_run_argv(cfg: &Config, dir: &Path, cmd: &str) -> Option<Vec<String>> {
    if !cfg.terminal_run.is_empty() {
        return Some(fill(&cfg.terminal_run, dir, cmd));
    }
    if let Some(t) = find_terminal() {
        return Some(vec![t, "-e".into(), "sh".into(), "-c".into(), cmd.into()]);
    }
    let line = format!("cd {} && {}", sh_quote(&dir.display().to_string()), cmd);
    let escaped = line.replace('\\', "\\\\").replace('"', "\\\"");
    Some(vec![
        "osascript".into(),
        "-e".into(),
        format!("tell application \"Terminal\" to do script \"{escaped}\""),
        "-e".into(),
        "tell application \"Terminal\" to activate".into(),
    ])
}

pub(super) fn spawn_argv(argv: &[String], dir: &Path) -> std::io::Result<()> {
    let Some(prog) = argv.first() else {
        return Err(std::io::Error::other("empty command"));
    };
    let mut c = std::process::Command::new(prog);
    c.args(&argv[1..]).current_dir(dir);
    spawn_detached(c)
}

pub(super) const NO_TERMINAL: &str =
    "no terminal emulator found: set \"terminal_open\" / \"terminal_run\" in config.json";

#[cfg(not(target_os = "macos"))]
pub(super) fn find_terminal() -> Option<String> {
    let path = std::env::var_os("PATH")?;
    [
        "kitty",
        "alacritty",
        "konsole",
        "gnome-terminal",
        "xfce4-terminal",
        "foot",
        "wezterm",
        "xterm",
    ]
    .iter()
    .find(|t| std::env::split_paths(&path).any(|d| d.join(t).is_file()))
    .map(|s| s.to_string())
}

/// macOS terminal emulators installed as command-line binaries (`Terminal.app` is the fallback).
/// Apps started from Finder or the Dock get a minimal PATH (`/usr/bin:/bin:/usr/sbin:/sbin`), so the
/// Homebrew folders are searched too, and a binary found there is returned with its full path.
#[cfg(target_os = "macos")]
pub(super) fn find_terminal() -> Option<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path).collect();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let extra = std::path::PathBuf::from(extra);
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    ["kitty", "alacritty", "wezterm", "ghostty", "xterm"]
        .iter()
        .find_map(|t| dirs.iter().map(|d| d.join(t)).find(|p| p.is_file()))
        .map(|p| p.display().to_string())
}

impl App {
    pub(super) fn run_tool(&mut self, tool: &str, path: &Path) -> std::io::Result<()> {
        let mut parts: Vec<String> = tool.split_whitespace().map(String::from).collect();
        if parts.is_empty() {
            return Err(std::io::Error::other("no command configured"));
        }
        let p = path.display().to_string();
        let mut replaced = false;
        for a in &mut parts {
            if a.contains("{file}") {
                *a = a.replace("{file}", &p);
                replaced = true;
            }
        }
        if !replaced {
            parts.push(p);
        }
        let mut c = std::process::Command::new(&parts[0]);
        c.args(&parts[1..]).current_dir(self.host_dir());
        spawn_detached(c)
    }

    pub(super) fn open_terminal(&mut self) {
        let cwd = self.host_dir();
        match terminal_open_argv(&self.cfg, &cwd) {
            Some(argv) => {
                if let Err(e) = spawn_argv(&argv, &cwd) {
                    self.msg("Error", format!("{}: {e}", argv[0]));
                }
            }
            None => self.msg("Error", NO_TERMINAL.into()),
        }
    }

    pub(super) fn launch_app(&mut self, app: &wincom_core::openwith::App, path: &Path) {
        let mut argv = wincom_core::openwith::command(app, path);
        let cwd = self.host_dir();
        if app.terminal {
            let line = argv
                .iter()
                .map(|a| sh_quote(a))
                .collect::<Vec<_>>()
                .join(" ");
            match terminal_run_argv(&self.cfg, &cwd, &line) {
                Some(v) => argv = v,
                None => return self.msg("Error", NO_TERMINAL.into()),
            }
        }
        if let Err(e) = spawn_argv(&argv, &cwd) {
            self.msg("Error", format!("{}: {e}", app.name));
        }
    }
}
