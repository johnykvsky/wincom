//! "Start at login": launches wincom hidden in the system tray.
//! Linux: an XDG autostart entry (`~/.config/autostart/wincom.desktop`).
//! macOS: a LaunchAgent (`~/Library/LaunchAgents/com.wincom.plist`).
use std::io;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autostart")
        .join("wincom.desktop")
}

#[cfg(target_os = "macos")]
pub fn path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("LaunchAgents")
        .join("com.wincom.plist")
}

/// Contents of the autostart entry for the executable `exe`.
#[cfg(target_os = "linux")]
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

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Contents of the LaunchAgent plist for the executable `exe`.
#[cfg(target_os = "macos")]
pub fn launch_agent_plist(exe: &Path) -> String {
    let e = xml_escape(&exe.display().to_string());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\
  <key>Label</key>\n  <string>com.wincom</string>\n\
  <key>ProgramArguments</key>\n  <array>\n    <string>{e}</string>\n    <string>--hidden</string>\n  </array>\n\
  <key>RunAtLoad</key>\n  <true/>\n\
</dict>\n</plist>\n"
    )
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
        #[cfg(target_os = "linux")]
        return std::fs::write(&p, desktop_entry(exe));
        #[cfg(target_os = "macos")]
        return std::fs::write(&p, launch_agent_plist(exe));
    } else {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    #[test]
    fn plist_text() {
        let t = launch_agent_plist(Path::new("/Users/u/Applications/wincom"));
        assert!(t.contains("<key>ProgramArguments</key>"));
        assert!(t.contains("<string>/Users/u/Applications/wincom</string>"));
        assert!(t.contains("<string>--hidden</string>"));
        assert!(launch_agent_plist(Path::new("/a&b/wincom")).contains("/a&amp;b/wincom"));
    }
}
