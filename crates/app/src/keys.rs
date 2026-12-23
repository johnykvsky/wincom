use eframe::egui::{Key, Modifiers};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    View,
    /// view with the external `viewer` even when the built-in viewer is on (Alt+F3)
    ViewExternal,
    Edit,
    /// create a file in the current folder and open it in the editor (Shift+F4)
    NewFile,
    Copy,
    /// copy the file under the cursor to a new name in the same folder (Shift+F5 in Total Commander)
    CopyHere,
    /// remember the selection for [`Action::ClipPaste`] (Ctrl+C)
    ClipCopy,
    /// like [`Action::ClipCopy`], but pasting moves the files (Ctrl+X)
    ClipCut,
    /// copy (after a cut: move) the remembered files into the current folder (Ctrl+V)
    ClipPaste,
    Move,
    MkDir,
    Delete,
    DeletePermanent,
    Rename,
    Quit,
    SwitchPanel,
    SwapPanels,
    TargetEqualsSource,
    Refresh,
    ToggleHidden,
    SelectAll,
    UnselectAll,
    InvertSelection,
    ToggleSelect,
    SelectUp,
    SelectDown,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Open,
    /// open the file under the cursor as an archive, whatever its name (Ctrl+PgDn)
    OpenArchive,
    /// pack the selection into a new archive (Alt+F5)
    Pack,
    /// extract the archive under the cursor (or, inside an archive, the selection)
    ExtractArchive,
    Parent,
    Root,
    /// back / forward in the tab's folder history (Ctrl+Shift+E / Ctrl+Shift+W)
    HistoryBack,
    HistoryForward,
    /// show the folder under the cursor (or the current folder) in the left / right panel (Ctrl+Left / Ctrl+Right)
    OpenInLeft,
    OpenInRight,
    /// open the folder under the cursor (or the current folder) in a new tab here / in the other panel
    OpenInNewTab,
    OpenInOtherNewTab,
    /// the right-click menu of the entry under the cursor (Shift+F10)
    ContextMenu,
    HomeDir,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    SortName,
    SortExt,
    SortSize,
    SortDate,
    ReverseSort,
    QuickSearch,
    ToggleAutostart,
    ToggleStatusBar,
    Operations,
    Symlink,
    Hardlink,
    Checksum,
    EditPath,
    Hotlist,
    SelectMask,
    UnselectMask,
    CalcSizes,
    Properties,
    Search,
    MultiRename,
    Terminal,
    Settings,
    ReloadSettings,
    SettingsFolder,
    ThemeLight,
    ThemeDark,
    About,
}

const NAMES: &[(&str, Action)] = &[
    ("view", Action::View),
    ("view_external", Action::ViewExternal),
    ("edit", Action::Edit),
    ("new_file", Action::NewFile),
    ("copy", Action::Copy),
    ("copy_here", Action::CopyHere),
    ("clip_copy", Action::ClipCopy),
    ("clip_cut", Action::ClipCut),
    ("clip_paste", Action::ClipPaste),
    ("move", Action::Move),
    ("mkdir", Action::MkDir),
    ("delete", Action::Delete),
    ("delete_permanent", Action::DeletePermanent),
    ("rename", Action::Rename),
    ("quit", Action::Quit),
    ("switch_panel", Action::SwitchPanel),
    ("swap_panels", Action::SwapPanels),
    ("target_equals_source", Action::TargetEqualsSource),
    ("refresh", Action::Refresh),
    ("toggle_hidden", Action::ToggleHidden),
    ("select_all", Action::SelectAll),
    ("unselect_all", Action::UnselectAll),
    ("invert_selection", Action::InvertSelection),
    ("toggle_select", Action::ToggleSelect),
    ("select_up", Action::SelectUp),
    ("select_down", Action::SelectDown),
    ("up", Action::Up),
    ("down", Action::Down),
    ("page_up", Action::PageUp),
    ("page_down", Action::PageDown),
    ("home", Action::Home),
    ("end", Action::End),
    ("open", Action::Open),
    ("open_archive", Action::OpenArchive),
    ("pack", Action::Pack),
    ("extract_archive", Action::ExtractArchive),
    ("parent", Action::Parent),
    ("root", Action::Root),
    ("history_back", Action::HistoryBack),
    ("history_forward", Action::HistoryForward),
    ("open_in_left", Action::OpenInLeft),
    ("open_in_right", Action::OpenInRight),
    ("open_in_new_tab", Action::OpenInNewTab),
    ("open_in_other_new_tab", Action::OpenInOtherNewTab),
    ("context_menu", Action::ContextMenu),
    ("home_dir", Action::HomeDir),
    ("new_tab", Action::NewTab),
    ("close_tab", Action::CloseTab),
    ("next_tab", Action::NextTab),
    ("prev_tab", Action::PrevTab),
    ("sort_name", Action::SortName),
    ("sort_ext", Action::SortExt),
    ("sort_size", Action::SortSize),
    ("sort_date", Action::SortDate),
    ("reverse_sort", Action::ReverseSort),
    ("quick_search", Action::QuickSearch),
    ("edit_path", Action::EditPath),
    ("toggle_autostart", Action::ToggleAutostart),
    ("toggle_status_bar", Action::ToggleStatusBar),
    ("operations", Action::Operations),
    ("symlink", Action::Symlink),
    ("hardlink", Action::Hardlink),
    ("checksum", Action::Checksum),
    ("select_mask", Action::SelectMask),
    ("unselect_mask", Action::UnselectMask),
    ("calc_sizes", Action::CalcSizes),
    ("properties", Action::Properties),
    ("search", Action::Search),
    ("multi_rename", Action::MultiRename),
    ("hotlist", Action::Hotlist),
    ("terminal", Action::Terminal),
    ("settings", Action::Settings),
    ("reload_settings", Action::ReloadSettings),
    ("settings_folder", Action::SettingsFolder),
    ("theme_light", Action::ThemeLight),
    ("theme_dark", Action::ThemeDark),
    ("about", Action::About),
];

/// The config name of an action ("pack", "search", ...).
pub fn action_name(a: Action) -> &'static str {
    NAMES.iter().find(|(_, x)| *x == a).map_or("?", |(n, _)| n)
}

pub fn parse_action(s: &str) -> Option<Action> {
    NAMES.iter().find(|(n, _)| *n == s).map(|(_, a)| *a)
}

pub struct Keymap {
    pub by_key: HashMap<String, Action>,
    pub by_action: HashMap<Action, String>,
}

impl Keymap {
    pub fn new(keys: &std::collections::BTreeMap<String, String>) -> (Keymap, Vec<String>) {
        let (mut by_key, mut by_action, mut warn) = (HashMap::new(), HashMap::new(), vec![]);
        for (k, a) in keys {
            match parse_action(a) {
                Some(act) => {
                    by_key.insert(normalize(k), act);
                    // prefer the shortest binding for menu display
                    let e = by_action.entry(act).or_insert_with(|| k.clone());
                    if k.len() < e.len() {
                        *e = k.clone();
                    }
                }
                None => warn.push(unknown_action_msg(k, a)),
            }
        }
        (Keymap { by_key, by_action }, warn)
    }
}

/// Explains a key binding in config.json whose action does not exist (e.g. left over from an older version).
fn unknown_action_msg(key: &str, action: &str) -> String {
    let path = wincom_core::config::config_dir().join("config.json");
    format!(
        "Invalid setting in {}, section \"keys\":\n  \"{key}\": \"{action}\"\n\"{action}\" is not a known action, so this key binding is ignored.\nRemove the line or change it to a valid action name.",
        path.display()
    )
}

/// Shortcut text shown in menus and tooltips: `Ctrl+F5` on Linux, `⌘⇧F5` on macOS.
pub fn display_combo(k: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        let mut out = String::new();
        for p in k.split('+') {
            match p.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "cmd" | "command" => out.push('\u{2318}'),
                "shift" => out.push('\u{21e7}'),
                "alt" | "option" => out.push('\u{2325}'),
                _ => out.push_str(p.trim()),
            }
        }
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        k.to_string()
    }
}

fn normalize(s: &str) -> String {
    s.split('+')
        .map(|p| p.trim().to_lowercase())
        .collect::<Vec<_>>()
        .join("+")
}

/// Builds the lower-cased combo string, e.g. `ctrl+shift+f5`, in the order ctrl, alt, shift.
/// Uses egui's `command` modifier, which is Ctrl on Linux/Windows and Cmd on macOS, so the
/// canonical `ctrl+...` names in config.json and SHORTCUTS.md mean the platform's primary modifier.
pub fn combo(key: Key, m: &Modifiers) -> String {
    let mut s = String::new();
    if m.command {
        s += "ctrl+";
    }
    if m.alt {
        s += "alt+";
    }
    if m.shift {
        s += "shift+";
    }
    let n = key.name();
    let n = n.strip_prefix("Arrow").unwrap_or(n);
    s + &n.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The warning must say that it is about config.json and which line is wrong.
    #[test]
    fn unknown_action_is_reported_as_a_config_problem() {
        let mut keys = std::collections::BTreeMap::new();
        keys.insert("Ctrl+Enter".to_string(), "name_to_cmdline".to_string());
        keys.insert("F5".to_string(), "copy".to_string());
        let (map, warn) = Keymap::new(&keys);
        assert_eq!(warn.len(), 1);
        let w = &warn[0];
        assert!(w.contains("config.json") && w.contains("\"keys\""), "{w}");
        assert!(w.contains("\"Ctrl+Enter\": \"name_to_cmdline\""), "{w}");
        assert!(w.contains("ignored"), "{w}");
        assert!(map.by_key.contains_key("f5"), "valid bindings still work");
    }
}
