use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The settings file in [`config_dir`].
pub const CONFIG_FILE: &str = "config.toml";
/// The settings file of versions up to 0.0.19, converted once to [`CONFIG_FILE`].
const OLD_CONFIG_FILE: &str = "config.json";

/// Default command that opens a file or folder with the desktop's default application.
pub const OPEN_CMD: &str = "xdg-open";

pub const DARK_THEME: &str = include_str!("../../../themes/dark.json");
pub const LIGHT_THEME: &str = include_str!("../../../themes/light.json");

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct ButtonCfg {
    pub label: String,
    pub action: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Theme name: file `themes/<name>.json` in the config dir.
    pub theme: String,
    pub show_hidden: bool,
    /// Info line under the panels: type, permissions, owner, size and date of the file under the cursor.
    pub status_bar: bool,
    /// A second launch opens its folders as tabs in the running window and exits.
    pub single_instance: bool,
    /// Show a system tray icon; the window's close button then minimizes to the tray (Exit/F10 really quits).
    pub tray: bool,
    /// Typing letters jumps to the first file starting with them (Total Commander style).
    /// When off, only Ctrl+S starts quick search.
    pub quick_search_letters: bool,
    /// Space (`toggle_select`) moves the cursor to the next item after selecting. Insert (`select_down`)
    /// always moves.
    pub space_moves_down: bool,
    /// After a copy finishes without problems, the copied items are no longer selected.
    pub clear_selection_after_copy: bool,
    /// Commands for F3 / F4. `{file}` is replaced by the path; otherwise the path is appended.
    /// F3 opens the built-in text/hex viewer; set false to use `viewer` instead.
    pub internal_viewer: bool,
    pub viewer: String,
    pub editor: String,
    /// Command (argv) that opens a terminal in a folder; `{dir}` is replaced by the folder.
    /// Empty = autodetect a terminal emulator. Example: ["ghostty", "--working-directory={dir}"]
    pub terminal_open: Vec<String>,
    /// Command (argv) that runs a shell command in a terminal; `{cmd}` is replaced by the command, `{dir}` by the folder.
    /// Empty = autodetect. Example: ["ghostty", "-e", "sh", "-c", "{cmd}"]
    pub terminal_run: Vec<String>,
    pub confirm_delete: bool,
    /// Ask before F10 / Exit quits.
    pub confirm_quit: bool,
    pub hotlist: Vec<String>,
    /// key combo -> action name. Empty string unbinds a default key.
    pub keys: BTreeMap<String, String>,
    pub buttons: Vec<ButtonCfg>,
    /// The toolbar under the menu, left to right: action names (as in "keys"), "drives" for the drives
    /// menu, "|" for a separator. An empty list hides the toolbar.
    pub toolbar: Vec<String>,
}

/// The default toolbar.
pub fn default_toolbar() -> Vec<String> {
    [
        "drives",
        "hotlist",
        "refresh",
        "|",
        "pack",
        "extract_archive",
        "|",
        "search",
        "multi_rename",
        "terminal",
        "|",
        "operations",
    ]
    .map(String::from)
    .to_vec()
}

fn b(l: &str, a: &str) -> ButtonCfg {
    ButtonCfg {
        label: l.into(),
        action: a.into(),
    }
}

pub fn default_keys() -> BTreeMap<String, String> {
    let m: BTreeMap<String, String> = [
        ("F2", "rename"),
        ("Shift+F6", "rename"),
        ("F3", "view"),
        ("Alt+F3", "view_external"),
        ("F4", "edit"),
        ("Shift+F4", "new_file"),
        ("F5", "copy"),
        ("F6", "move"),
        ("F7", "mkdir"),
        ("F8", "delete"),
        ("Delete", "delete"),
        ("Shift+F8", "delete_permanent"),
        ("Shift+Delete", "delete_permanent"),
        ("F10", "quit"),
        ("Tab", "switch_panel"),
        ("Insert", "select_down"),
        ("Space", "toggle_select"),
        ("Shift+Up", "select_up"),
        ("Shift+Down", "select_down"),
        ("Up", "up"),
        ("Down", "down"),
        ("PageUp", "page_up"),
        ("PageDown", "page_down"),
        ("Home", "home"),
        ("End", "end"),
        ("Enter", "open"),
        ("Backspace", "parent"),
        ("Ctrl+PageUp", "parent"),
        ("Ctrl+PageDown", "open_archive"),
        ("Ctrl+Backslash", "root"),
        ("Ctrl+Home", "home_dir"),
        ("Ctrl+C", "clip_copy"),
        ("Ctrl+X", "clip_cut"),
        ("Ctrl+V", "clip_paste"),
        ("Ctrl+A", "select_all"),
        ("Ctrl+Shift+A", "unselect_all"),
        ("Ctrl+R", "refresh"),
        ("Ctrl+U", "swap_panels"),
        ("Alt+Left", "prev_tab"),
        ("Alt+Right", "next_tab"),
        ("Ctrl+Shift+E", "history_back"),
        ("Ctrl+Shift+W", "history_forward"),
        ("Ctrl+Left", "open_in_left"),
        ("Ctrl+Right", "open_in_right"),
        ("Ctrl+Up", "open_in_new_tab"),
        ("Ctrl+Shift+Up", "open_in_other_new_tab"),
        ("Shift+F10", "context_menu"),
        ("Alt+F9", "extract_archive"),
        ("F9", "terminal"),
        ("Ctrl+T", "new_tab"),
        ("Ctrl+W", "close_tab"),
        ("Ctrl+Tab", "next_tab"),
        ("Ctrl+Shift+Tab", "prev_tab"),
        ("Ctrl+Period", "toggle_hidden"),
        ("Ctrl+F3", "sort_name"),
        ("Ctrl+F4", "sort_ext"),
        ("Ctrl+F5", "sort_date"),
        ("Ctrl+F6", "sort_size"),
        ("Ctrl+S", "quick_search"),
        ("Ctrl+L", "edit_path"),
        ("Alt+Enter", "properties"),
        ("Alt+F7", "search"),
        // Total Commander's keys. Cinnamon, GNOME and others take Alt+F5 for "unmaximize window" by default:
        // free it in the desktop's keyboard settings, or bind "pack" to another key in config.toml
        ("Shift+F5", "copy_here"),
        ("Alt+F5", "pack"),
        ("Ctrl+M", "multi_rename"),
        ("Alt+Shift+Enter", "calc_sizes"),
        ("Ctrl+D", "hotlist"),
        ("Ctrl+Shift+T", "terminal"),
        ("Ctrl+Shift+F5", "symlink"),
        ("Ctrl+Shift+H", "checksum"),
        ("Ctrl+Shift+Q", "operations"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    m
}

impl Default for Config {
    fn default() -> Self {
        Config {
            theme: "dark".into(),
            show_hidden: false,
            status_bar: true,
            single_instance: true,
            tray: true,
            quick_search_letters: true,
            space_moves_down: false,
            clear_selection_after_copy: false,
            internal_viewer: true,
            viewer: OPEN_CMD.into(),
            editor: OPEN_CMD.into(),
            terminal_open: vec![],
            terminal_run: vec![],
            confirm_delete: true,
            confirm_quit: true,
            hotlist: vec!["~".into(), "/".into(), "/tmp".into(), "~/Downloads".into()],
            keys: default_keys(),
            buttons: vec![
                b("F3 View", "view"),
                b("F4 Edit", "edit"),
                b("F5 Copy", "copy"),
                b("F6 Move", "move"),
                b("F7 NewDir", "mkdir"),
                b("F8 Delete", "delete"),
                b("F10 Exit", "quit"),
            ],
            toolbar: default_toolbar(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("wincom")
}

pub fn config_path() -> PathBuf {
    config_dir().join(CONFIG_FILE)
}

impl Config {
    /// Loads `config.toml`; writes defaults if missing. User keys are merged over the defaults.
    pub fn load() -> (Config, Option<String>) {
        let dir = config_dir();
        let _ = std::fs::create_dir_all(dir.join("themes"));
        for (n, t) in [("dark", DARK_THEME), ("light", LIGHT_THEME)] {
            let p = dir.join("themes").join(format!("{n}.json"));
            if !p.exists() {
                let _ = std::fs::write(p, t);
            }
        }
        Self::load_from(&dir.join(CONFIG_FILE))
    }

    /// [`Config::load`] for a given file. Problems give the defaults plus a warning; only a missing file is
    /// (re)created - an unreadable or broken one is never replaced.
    pub fn load_from(path: &Path) -> (Config, Option<String>) {
        match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let old = path.with_file_name(OLD_CONFIG_FILE);
                if old.exists() {
                    return Self::migrate(&old, path);
                }
                let c = Config::default();
                let _ = crate::fsx::write_atomic(
                    path,
                    toml_edit::ser::to_string_pretty(&c).unwrap().as_bytes(),
                );
                (c, None)
            }
            Err(e) => (
                Config::default(),
                Some(format!("{CONFIG_FILE}: {e}\nUsing defaults.")),
            ),
            Ok(s) => match Self::parse(&s) {
                Ok(c) => (c, None),
                Err(e) => (
                    Config::default(),
                    Some(format!("{CONFIG_FILE}: {e}\nUsing defaults.")),
                ),
            },
        }
    }

    /// Writes the settings of an old `config.json` to `path` and says so. The old file stays as a backup.
    fn migrate(old: &Path, path: &Path) -> (Config, Option<String>) {
        let converted = std::fs::read_to_string(old)
            .map_err(|e| e.to_string())
            .and_then(|json| {
                let (toml, dropped) = json_to_toml(&json)?;
                let cfg = Self::parse(&toml).map_err(|e| e.to_string())?;
                Ok((cfg, toml, dropped))
            });
        let (cfg, toml, dropped) = match converted {
            Ok(c) => c,
            Err(e) => {
                let msg = format!(
                    "{}: {e}\nIt could not be converted to {CONFIG_FILE}. Using defaults.",
                    old.display()
                );
                return (Config::default(), Some(msg));
            }
        };
        let mut msg = match crate::fsx::write_atomic(path, toml.as_bytes()) {
            Ok(()) => format!(
                "Your settings are now in {}.\nThe old {OLD_CONFIG_FILE} is no longer used and was left as a backup.",
                path.display()
            ),
            Err(e) => format!("{}: {e}\nStill using {OLD_CONFIG_FILE}.", path.display()),
        };
        if !dropped.is_empty() {
            msg += &format!("\nUnknown settings left out: {}.", dropped.join(", "));
        }
        (cfg, Some(msg))
    }

    /// For "Reload settings": the file must be readable and valid, otherwise the error is returned and the
    /// caller keeps the settings it has (a typo must not reset everything to defaults).
    pub fn reload_from(path: &Path) -> Result<Config, String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&s).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(s: &str) -> Result<Config, toml_edit::de::Error> {
        let mut c = toml_edit::de::from_str::<Config>(s)?;
        let mut keys = default_keys();
        keys.extend(std::mem::take(&mut c.keys));
        keys.retain(|_, v| !v.is_empty());
        c.keys = keys;
        Ok(c)
    }

    /// Sets one boolean key in config.toml. Comments, key order and formatting of the file are kept.
    /// The error says why it could not be saved.
    pub fn set_bool(key: &str, val: bool) -> Result<(), String> {
        Self::set_bool_at(&config_path(), key, val)
    }

    /// [`Config::set_bool`] for a given file.
    pub fn set_bool_at(path: &Path, key: &str, val: bool) -> Result<(), String> {
        Self::set_value_at(path, key, val.into())
    }

    /// Sets one string key in config.toml, like [`Config::set_bool`].
    pub fn set_string(key: &str, val: &str) -> Result<(), String> {
        Self::set_value_at(&config_path(), key, val.into())
    }

    fn set_value_at(path: &Path, key: &str, mut val: toml_edit::Value) -> Result<(), String> {
        let fail = |e: String| format!("{}: {e}", path.display());
        // a file that cannot be read now (permissions, I/O error) must not be replaced by a one-key file
        let txt = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // a new file here would hide the old settings for good
                if path.with_file_name(OLD_CONFIG_FILE).exists() {
                    return Err(fail(format!("{OLD_CONFIG_FILE} is not converted yet")));
                }
                String::new()
            }
            Err(e) => return Err(fail(e.to_string())),
        };
        let mut doc: toml_edit::DocumentMut = txt
            .parse()
            .map_err(|e: toml_edit::TomlError| fail(e.to_string()))?;
        match doc.get_mut(key) {
            Some(toml_edit::Item::Value(old)) => {
                *val.decor_mut() = old.decor().clone(); // a comment behind the value
                *old = val;
            }
            Some(_) => return Err(fail(format!("cannot set \"{key}\"; please edit the file"))),
            None => {
                doc.insert(key, toml_edit::Item::Value(val));
            }
        }
        crate::fsx::write_atomic(path, doc.to_string().as_bytes()).map_err(|e| fail(e.to_string()))
    }
}

/// Converts the text of an old config.json. Only settings that are in it are written, so the others keep
/// following the defaults. Also returns the names of unknown settings, which are left out.
fn json_to_toml(json: &str) -> Result<(String, Vec<String>), String> {
    let given: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(json).map_err(|e| e.to_string())?;
    let cfg: Config = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let text = toml_edit::ser::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let dropped = given
        .keys()
        .filter(|k| !doc.contains_key(k))
        .cloned()
        .collect();
    doc.retain(|k, _| given.contains_key(k));
    Ok((doc.to_string(), dropped))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FontCfg {
    pub ui: String,
    pub mono: String,
    pub size: f32,
}
impl Default for FontCfg {
    fn default() -> Self {
        FontCfg {
            ui: "DejaVu Sans".into(),
            mono: "DejaVu Sans Mono".into(),
            size: 14.0,
        }
    }
}

/// Colors as `#rrggbb` strings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Colors {
    pub window_bg: String,
    pub list_bg: String,
    pub text: String,
    pub cursor_bg: String,
    pub cursor_text: String,
    pub inactive_cursor_bg: String,
    pub inactive_cursor_text: String,
    pub mark: String,
    pub inactive_mark: String,
    pub grid_line: String,
    pub header_bg: String,
    pub header_text: String,
    pub path_active_bg: String,
    pub path_active_text: String,
    pub path_inactive_bg: String,
    pub path_inactive_text: String,
    pub button_bg: String,
    pub button_hover_bg: String,
    pub button_text: String,
    pub error: String,
    pub row_alt_bg: String,
    pub border: String,
    pub folder_icon: String,
}
impl Default for Colors {
    fn default() -> Self {
        let d = |s: &str| s.to_string();
        Colors {
            window_bg: d("#31363b"),
            list_bg: d("#232629"),
            text: d("#eff0f1"),
            cursor_bg: d("#3daee9"),
            cursor_text: d("#eff0f1"),
            inactive_cursor_bg: d("#3b4045"),
            inactive_cursor_text: d("#eff0f1"),
            mark: d("#ff0000"),
            inactive_mark: d("#800000"),
            grid_line: d("#484848"),
            header_bg: d("#2a2e32"),
            header_text: d("#bdc3c7"),
            path_active_bg: d("#3daee9"),
            path_active_text: d("#eff0f1"),
            path_inactive_bg: d("#3b4045"),
            path_inactive_text: d("#9aa0a6"),
            button_bg: d("#3b4045"),
            button_hover_bg: d("#4a5057"),
            button_text: d("#eff0f1"),
            error: d("#c06661"),
            row_alt_bg: d("#272b2e"),
            border: d("#4a5057"),
            folder_icon: d("#e3b341"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    pub name: String,
    pub dark: bool,
    pub font: FontCfg,
    /// List row height in pixels; 0 = automatic (1.8 x font size).
    pub row_height: f32,
    pub colors: Colors,
}
impl Default for Theme {
    fn default() -> Self {
        Theme {
            name: "dark".into(),
            dark: true,
            font: FontCfg::default(),
            row_height: 0.0,
            colors: Colors::default(),
        }
    }
}

impl Theme {
    pub fn load(name: &str) -> (Theme, Option<String>) {
        let p = config_dir().join("themes").join(format!("{name}.json"));
        let txt = std::fs::read_to_string(&p).ok().or_else(|| match name {
            "light" => Some(LIGHT_THEME.into()),
            "dark" => Some(DARK_THEME.into()),
            _ => None,
        });
        match txt {
            None => (Theme::default(), Some(format!("theme '{name}' not found"))),
            Some(t) => match serde_json::from_str(&t) {
                Ok(th) => (th, None),
                Err(e) => (Theme::default(), Some(format!("theme '{name}': {e}"))),
            },
        }
    }
}

/// Session state (last directories), kept separate from the hand-edited config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub left: Vec<String>,
    pub right: Vec<String>,
    pub left_active: usize,
    pub right_active: usize,
    pub active_panel: usize,
    /// per-panel columns and sorting
    pub views: [PanelView; 2],
    /// left panel's share of the width (0.2..0.8)
    pub split: f32,
    pub window: WindowSize,
    /// saved settings of the multi-rename tool
    pub rename_presets: BTreeMap<String, crate::rename::Opts>,
}

/// Size of the main window, for the next start. Its position is left to the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSize {
    /// when not maximized
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}
impl Default for WindowSize {
    fn default() -> Self {
        WindowSize {
            width: 1500.0,
            height: 900.0,
            maximized: false,
        }
    }
}

/// Per-panel view settings, remembered in state.json.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelView {
    /// visibility of Ext, Size, Date, Attr (Name is always shown)
    pub show: [bool; 4],
    /// widths in pixels of Name, Ext, Size, Date, Attr; 0 = automatic
    pub widths: [f32; 5],
    /// show sizes as exact byte counts
    pub size_full: bool,
    pub sort: crate::entry::SortKey,
    pub reverse: bool,
}
impl Default for PanelView {
    fn default() -> Self {
        PanelView {
            show: [true; 4],
            widths: [0.0; 5],
            size_full: false,
            sort: crate::entry::SortKey::Name,
            reverse: false,
        }
    }
}
impl Default for State {
    fn default() -> Self {
        State {
            left: vec![],
            right: vec![],
            left_active: 0,
            right_active: 0,
            active_panel: 0,
            views: [PanelView::default(), PanelView::default()],
            split: 0.5,
            window: WindowSize::default(),
            rename_presets: BTreeMap::new(),
        }
    }
}
impl State {
    pub fn path() -> PathBuf {
        config_dir().join("state.json")
    }

    /// The saved session. A file that cannot be used is kept as `state.json.broken` and reported: it would be
    /// overwritten soon.
    pub fn load_from(path: &Path) -> (State, Option<String>) {
        let problem = match std::fs::read_to_string(path) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(state) => return (state, None),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (State::default(), None),
            Err(e) => e.to_string(),
        };
        let kept = path.with_file_name("state.json.broken");
        let kept = match std::fs::rename(path, &kept) {
            Ok(()) => format!("The old file was kept as {}.", kept.display()),
            Err(e) => format!("The old file could not be kept: {e}"),
        };
        (
            State::default(),
            Some(format!(
                "state.json: {problem}\nOpen tabs, columns and multi-rename presets start anew. {kept}"
            )),
        )
    }

    pub fn save_to(&self, path: &Path) {
        let text = serde_json::to_string_pretty(self).unwrap();
        if let Err(e) = crate::fsx::write_atomic(path, text.as_bytes()) {
            eprintln!("wincom: cannot save {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setting_a_value_keeps_comments_and_order() {
        let d = tmp("inplace");
        let p = d.join("config.toml");
        let text = "# mine\ntheme = \"dark\" # at night\nshow_hidden = false\n\n# my keys\n[keys]\nF2 = \"rename\"\n";
        std::fs::write(&p, text).unwrap();
        Config::set_value_at(&p, "theme", "light".into()).unwrap();
        let want = text.replace("\"dark\"", "\"light\"");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), want);
        // a new key must not end up in [keys]
        Config::set_bool_at(&p, "tray", false).unwrap();
        let c = Config::reload_from(&p).unwrap();
        assert!(!c.tray);
        assert!(!c.keys.contains_key("tray"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn old_json_settings_are_converted() {
        let d = tmp("migrate");
        let (old, p) = (d.join("config.json"), d.join("config.toml"));
        let json = r#"{ "editor": "'/a b/ed' \"x\"", "show_hidden": true, "gone": 1, "toolbar": [],
            "keys": { "Alt+F4": "", "F8": "", "F5": "move" },
            "buttons": [{ "label": "F3 View", "action": "view" }], "terminal_run": ["sh", "{cmd}"] }"#;
        std::fs::write(&old, json).unwrap();
        let (c, msg) = Config::load_from(&p);
        assert!(msg.unwrap().contains("left out: gone"));
        assert_eq!(std::fs::read_to_string(&old).unwrap(), json, "a backup");
        assert_eq!(c.editor, "'/a b/ed' \"x\"");
        assert!(c.show_hidden && c.toolbar.is_empty());
        assert_eq!(c.terminal_run, ["sh", "{cmd}"]);
        assert_eq!((c.buttons.len(), &*c.buttons[0].action), (1, "view"));
        assert_eq!(c.keys["F5"], "move");
        assert!(!c.keys.contains_key("F8"), "an unbound key stays unbound");
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("hotlist"), "only what was set: {text}");
        let (again, msg) = Config::load_from(&p);
        assert!(msg.is_none(), "converted only once");
        assert_eq!(again.keys, c.keys);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn broken_json_settings_are_reported_and_not_hidden() {
        let d = tmp("migrate_broken");
        let p = d.join("config.toml");
        std::fs::write(d.join("config.json"), "{ oops").unwrap();
        assert!(Config::load_from(&p).1.unwrap().contains("Using defaults"));
        assert!(Config::set_bool_at(&p, "show_hidden", true).is_err());
        assert!(!p.exists(), "the next start tries again");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn tmp(n: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("wincom_cfg_{}_{}", n, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn missing_config_is_created_with_defaults() {
        let d = tmp("new");
        let p = d.join("config.toml");
        let (c, w) = Config::load_from(&p);
        assert!(w.is_none());
        assert!(c.confirm_delete);
        assert!(Config::reload_from(&p).is_ok(), "the written file is valid");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn broken_config_is_reported_and_never_replaced() {
        let d = tmp("broken");
        let p = d.join("config.toml");
        let text = "theme = \"dark\"\noops";
        std::fs::write(&p, text).unwrap();
        let (c, w) = Config::load_from(&p);
        assert!(w.unwrap().contains("Using defaults"));
        assert!(c.confirm_delete, "defaults are used meanwhile");
        assert!(
            Config::reload_from(&p).is_err(),
            "reload refuses instead of resetting"
        );
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            text,
            "the user's file is untouched"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unreadable_config_is_never_replaced() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let d = tmp("unreadable");
        let p = d.join("config.toml");
        std::fs::write(&p, "show_hidden = true\ntheme = \"light\"\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (_, w) = Config::load_from(&p);
        assert!(w.is_some());
        assert!(Config::reload_from(&p).is_err());
        assert!(Config::set_bool_at(&p, "show_hidden", false).is_err());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "show_hidden = true\ntheme = \"light\"\n",
            "not replaced by a one-key file"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_setting_is_never_written_into_another_key() {
        let d = tmp("wrongkey");
        let p = d.join("config.toml");
        let text = "hotlist = [\"theme\"]\n[keys]\ntheme = \"rename\"\n";
        std::fs::write(&p, text).unwrap();
        Config::set_value_at(&p, "theme", "light".into()).unwrap();
        let c = Config::reload_from(&p).unwrap();
        assert_eq!((&*c.theme, &*c.keys["theme"]), ("light", "rename"));
        assert_eq!(c.hotlist, ["theme"]);
        assert!(Config::set_value_at(&p, "keys", "x".into()).is_err());
        std::fs::remove_file(&p).unwrap();
        Config::set_value_at(&p, "theme", "light".into()).unwrap();
        assert_eq!(Config::reload_from(&p).unwrap().theme, "light");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_presets_are_remembered() {
        let d = tmp("presets");
        let p = d.join("state.json");
        std::fs::write(&p, r#"{ "left": ["/a"] }"#).unwrap();
        let (mut st, problem) = State::load_from(&p);
        assert!(problem.is_none(), "a file from before there were presets");
        let o = crate::rename::Opts {
            find: r"(\d+)".into(),
            regex: true,
            case: crate::rename::CaseMode::Words,
            ..Default::default()
        };
        st.rename_presets.insert("My \"photos\"".into(), o);
        st.save_to(&p);
        assert_eq!(State::load_from(&p), (st, None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_broken_state_is_kept_and_reported() {
        let d = tmp("state");
        let p = d.join("state.json");
        assert_eq!(
            State::load_from(&p),
            (State::default(), None),
            "first start"
        );
        std::fs::write(&p, "{ \"left\": [\"/x\"], oops").unwrap();
        let (st, problem) = State::load_from(&p);
        assert_eq!(st, State::default());
        assert!(problem.unwrap().contains("state.json.broken"));
        let kept = std::fs::read_to_string(d.join("state.json.broken")).unwrap();
        assert!(kept.contains("oops"));
        let mut st = State::default();
        st.window.maximized = true;
        st.save_to(&p);
        assert_eq!(State::load_from(&p), (st, None));
        // written by a version without "window"
        std::fs::write(&p, "{ \"left\": [\"/x\"] }").unwrap();
        assert_eq!(State::load_from(&p).0.window, WindowSize::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn set_bool_keeps_the_rest_of_the_file() {
        let d = tmp("setbool");
        let p = d.join("config.toml");
        std::fs::write(&p, "hotlist = [\"/x\"]\nshow_hidden = false\n").unwrap();
        Config::set_bool_at(&p, "show_hidden", true).unwrap();
        let c = Config::reload_from(&p).unwrap();
        assert!(c.show_hidden);
        assert_eq!(c.hotlist, ["/x"]);
        assert_eq!(
            c.toolbar,
            default_toolbar(),
            "a config without \"toolbar\" gets the default"
        );
        let c = Config::parse("toolbar = []").unwrap();
        assert!(c.toolbar.is_empty(), "an empty list hides the toolbar");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn user_keys_are_merged_and_empty_ones_unbind() {
        let c = Config::parse("[keys]\nF5 = \"move\"\n\"Alt+F4\" = \"\"\n").unwrap();
        assert_eq!(c.keys.get("F5").map(String::as_str), Some("move"));
        assert!(!c.keys.contains_key("Alt+F4"));
        assert!(c.keys.contains_key("F6"), "defaults stay");
    }
}
