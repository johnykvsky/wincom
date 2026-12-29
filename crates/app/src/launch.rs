//! Starting other programs: viewers, editors, terminals and "Open with".
use super::*;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use wincom_core::openwith::{fill, split_args};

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
pub(super) fn sh_quote(s: &OsStr) -> OsString {
    let plain = |c: &u8| c.is_ascii_alphanumeric() || b"/._-+=:,@%".contains(c);
    if !s.is_empty() && s.as_bytes().iter().all(plain) {
        return s.to_owned();
    }
    let mut out = vec![b'\''];
    for &b in s.as_bytes() {
        match b {
            b'\'' => out.extend(b"'\\''"),
            b => out.push(b),
        }
    }
    out.push(b'\'');
    OsString::from_vec(out)
}

fn fill_all(template: &[String], dir: &Path, cmd: &OsStr) -> Vec<OsString> {
    let vars = [("{dir}", dir.as_os_str()), ("{cmd}", cmd)];
    template.iter().map(|a| fill(a, &vars)).collect()
}

/// argv of the configured command `tool` on `path`, which replaces `{file}` or else goes last.
pub(super) fn tool_argv(tool: &str, path: &Path) -> Vec<OsString> {
    let parts = split_args(tool);
    let vars = [("{file}", path.as_os_str())];
    let mut argv: Vec<OsString> = parts.iter().map(|a| fill(a, &vars)).collect();
    if !argv.is_empty() && !parts.iter().any(|a| a.contains("{file}")) {
        argv.push(path.into());
    }
    argv
}

/// argv that opens a terminal in `dir` (config `terminal_open`, else an autodetected emulator).
pub(super) fn terminal_open_argv(cfg: &Config, dir: &Path) -> Option<Vec<OsString>> {
    if !cfg.terminal_open.is_empty() {
        return Some(fill_all(&cfg.terminal_open, dir, OsStr::new("")));
    }
    find_terminal().map(|t| vec![t.into()])
}

/// argv that runs `cmd` (a shell command line) in a terminal (config `terminal_run`, else an autodetected emulator).
pub(super) fn terminal_run_argv(cfg: &Config, dir: &Path, cmd: &OsStr) -> Option<Vec<OsString>> {
    if !cfg.terminal_run.is_empty() {
        return Some(fill_all(&cfg.terminal_run, dir, cmd));
    }
    let t = find_terminal()?;
    let sep = if t.contains("gnome-terminal") {
        "--"
    } else {
        "-e"
    };
    Some(vec![
        t.into(),
        sep.into(),
        "sh".into(),
        "-c".into(),
        cmd.into(),
    ])
}

pub(super) fn spawn_argv(argv: &[OsString], dir: &Path) -> std::io::Result<()> {
    let Some(prog) = argv.first() else {
        return Err(std::io::Error::other("no command configured"));
    };
    let mut c = std::process::Command::new(prog);
    c.args(&argv[1..]).current_dir(dir);
    spawn_detached(c)
}

pub(super) const NO_TERMINAL: &str =
    "no terminal emulator found: set \"terminal_open\" / \"terminal_run\" in config.toml";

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

impl App {
    pub(super) fn run_tool(&mut self, tool: &str, path: &Path) -> std::io::Result<()> {
        spawn_argv(&tool_argv(tool, path), &self.host_dir())
    }

    pub(super) fn open_terminal(&mut self) {
        let cwd = self.host_dir();
        match terminal_open_argv(&self.cfg, &cwd) {
            Some(argv) => {
                if let Err(e) = spawn_argv(&argv, &cwd) {
                    self.msg("Error", format!("{}: {e}", argv[0].to_string_lossy()));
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
                .join(OsStr::new(" "));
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
