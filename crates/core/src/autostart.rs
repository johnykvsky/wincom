//! "Start at login": launches wincom hidden in the system tray.
//! An XDG autostart entry (`~/.config/autostart/wincom.desktop`).
use std::io;
use std::path::{Path, PathBuf};

pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autostart")
        .join("wincom.desktop")
}

/// Contents of the autostart entry for the executable `exe`.
pub fn desktop_entry(exe: &Path) -> String {
    let e = exe.display().to_string();
    // quote the path when it contains spaces (Exec= syntax)
    let exec = if e.contains(' ') {
        format!("\"{}\"", e.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        e
    };
    format!("[Desktop Entry]\nType=Application\nName=wincom\nComment=Start wincom in the system tray\nExec={exec} --hidden\nIcon=wincom\nTerminal=false\nX-GNOME-Autostart-enabled=true\n")
}

pub fn enabled() -> bool {
    path().is_file()
}

pub fn set(enable: bool, exe: &Path) -> io::Result<()> {
    let p = path();
    if enable {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, desktop_entry(exe))
    } else {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn entry_text() {
        let t = desktop_entry(Path::new("/home/u/.local/bin/wincom"));
        assert!(
            t.contains("Exec=/home/u/.local/bin/wincom --hidden\n")
                && t.starts_with("[Desktop Entry]\n")
        );
        assert!(desktop_entry(Path::new("/a b/wincom")).contains("Exec=\"/a b/wincom\" --hidden"));
    }
}
