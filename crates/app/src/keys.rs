use eframe::egui::{Key, Modifiers};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    View,
    Edit,
    Copy,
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
    /// pack the selection into a new archive (Shift+F5)
    Pack,
    /// extract the archive under the cursor (or, inside an archive, the selection)
    ExtractArchive,
    Parent,
    Root,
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
    ("edit", Action::Edit),
    ("copy", Action::Copy),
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

fn normalize(s: &str) -> String {
    s.split('+')
        .map(|p| p.trim().to_lowercase())
        .collect::<Vec<_>>()
        .join("+")
}

/// Builds the lower-cased combo string, e.g. `ctrl+shift+f5`, in the order ctrl, alt, shift.
pub fn combo(key: Key, m: &Modifiers) -> String {
    let mut s = String::new();
    if m.ctrl {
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
