//! The toolbar under the menu: icon buttons for actions, a drives menu and separators, as listed in
//! config.toml's "toolbar". Icons come from the Phosphor icon font (`egui-phosphor`), so they are sharp at any
//! size and take the theme's text colour.
use super::*;
use egui_phosphor::regular as ph;
use wincom_core::config::Config;

/// One toolbar item.
enum Item {
    Drives,
    Separator,
    Action(Action),
}

fn parse(name: &str) -> Option<Item> {
    match name {
        "drives" => Some(Item::Drives),
        "|" | "-" => Some(Item::Separator),
        n => keys::parse_action(n).map(Item::Action),
    }
}

/// Toolbar entries that are not known (shown once, like unknown key bindings).
pub(super) fn check(cfg: &Config) -> Vec<String> {
    let bad: Vec<&str> = cfg
        .toolbar
        .iter()
        .map(String::as_str)
        .filter(|n| parse(n).is_none())
        .collect();
    if bad.is_empty() {
        return vec![];
    }
    let path = wincom_core::config::config_path();
    vec![format!(
        "Invalid setting in {}, section \"toolbar\":\n  {}\n{} not a known action (or \"drives\", \"|\"), so the toolbar leaves {} out.",
        path.display(),
        bad.iter().map(|b| format!("\"{b}\"")).collect::<Vec<_>>().join(", "),
        if bad.len() == 1 { "This is" } else { "These are" },
        if bad.len() == 1 { "it" } else { "them" },
    )]
}

/// Icon and name of an action on the toolbar. Actions without an icon of their own show their name.
fn look(a: Action) -> (Option<&'static str>, &'static str) {
    use Action::*;
    let (icon, name) = match a {
        Hotlist => (ph::STAR, "Hotlist (favourite folders)"),
        Refresh => (ph::ARROWS_CLOCKWISE, "Refresh"),
        Pack => (ph::PACKAGE, "Create archive"),
        ExtractArchive => (ph::BOX_ARROW_UP, "Extract archive"),
        Search => (ph::MAGNIFYING_GLASS, "Find files"),
        MultiRename => (ph::TEXTBOX, "Multi-rename"),
        Terminal => (ph::TERMINAL_WINDOW, "Terminal here"),
        Operations => (ph::LIST_CHECKS, "Operations queue"),
        Settings => (ph::GEAR, "Settings"),
        Checksum => (ph::FINGERPRINT, "Checksums"),
        CalcSizes => (ph::CHART_PIE, "Calculate folder sizes"),
        SwapPanels => (ph::ARROWS_LEFT_RIGHT, "Swap panels"),
        TargetEqualsSource => (ph::EQUALS, "Same folder in the other panel"),
        ToggleHidden => (ph::EYE, "Show hidden files"),
        View => (ph::EYE, "View"),
        ViewExternal => (ph::EYE, "View with the external viewer"),
        HistoryBack => (ph::ARROW_LEFT, "Back"),
        HistoryForward => (ph::ARROW_RIGHT, "Forward"),
        OpenInNewTab => (ph::PLUS_SQUARE, "Open folder in a new tab"),
        Edit => (ph::PENCIL_SIMPLE, "Edit"),
        Copy => (ph::COPY, "Copy"),
        CopyHere => (ph::COPY_SIMPLE, "Copy here under a new name"),
        Move => (ph::ARROW_SQUARE_RIGHT, "Move"),
        MkDir => (ph::FOLDER_PLUS, "New folder"),
        NewFile => (ph::FILE_PLUS, "New file"),
        Delete => (ph::TRASH, "Delete (to the trash)"),
        DeletePermanent => (ph::X_SQUARE, "Delete permanently"),
        Rename => (ph::CURSOR_TEXT, "Rename"),
        Parent => (ph::ARROW_UP, "Parent folder"),
        Root => (ph::HARD_DRIVE, "Root folder"),
        HomeDir => (ph::HOUSE, "Home folder"),
        NewTab => (ph::PLUS_SQUARE, "New tab"),
        Properties => (ph::INFO, "Properties"),
        Symlink => (ph::LINK, "Create symbolic link"),
        Hardlink => (ph::LINK_SIMPLE, "Create hard link"),
        OpenArchive => (ph::FILE_ZIP, "Open as archive"),
        EditPath => (ph::TEXT_T, "Edit path"),
        SelectMask => (ph::PLUS_CIRCLE, "Select by mask"),
        UnselectMask => (ph::MINUS_CIRCLE, "Unselect by mask"),
        SelectAll => (ph::CHECK_SQUARE, "Select all"),
        InvertSelection => (ph::SWAP, "Invert selection"),
        ThemeLight => (ph::SUN, "Light theme"),
        ThemeDark => (ph::MOON, "Dark theme"),
        ThemeAuto => (ph::CIRCLE_HALF, "Theme of the desktop"),
        About => (ph::QUESTION, "About"),
        Quit => (ph::SIGN_OUT, "Exit"),
        _ => return (None, keys::action_name(a)),
    };
    (Some(icon), name)
}

impl App {
    /// Draws the toolbar; returns the action clicked.
    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut pick = None;
        let mut go: Option<PathBuf> = None;
        let size = 18.0;
        ui.horizontal(|ui| {
            // The padding is part of the button's background under the mouse, so it replaces most of the gap.
            ui.spacing_mut().button_padding = egui::vec2(4.0, 3.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            for name in &self.cfg.toolbar {
                match parse(name) {
                    None => {}
                    Some(Item::Separator) => {
                        ui.separator();
                    }
                    Some(Item::Drives) => {
                        let r = ui
                            .menu_button(
                                egui::RichText::new(format!(
                                    "{} {}",
                                    ph::HARD_DRIVES,
                                    ph::CARET_DOWN
                                ))
                                .size(size),
                                |ui| go = self.drives_menu(ui),
                            )
                            .response;
                        r.on_hover_text("Drives: Home, / and everything mounted");
                    }
                    Some(Item::Action(a)) => {
                        let (icon, title) = look(a);
                        let tip = match self.keymap.by_action.get(&a) {
                            Some(k) => format!("{title}   ({})", k),
                            None => title.to_string(),
                        };
                        let text = match icon {
                            Some(i) => egui::RichText::new(i).size(size),
                            None => egui::RichText::new(title),
                        };
                        let r = ui
                            .add(egui::Button::new(text).frame_when_inactive(false))
                            .on_hover_text(tip);
                        if r.clicked() {
                            pick = Some(a);
                        }
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(6.0); // for the count
                if self.queue_status(ui, size) {
                    pick = Some(Action::Operations);
                }
            });
        });
        if let Some(d) = go {
            self.go(d, None);
        }
        pick
    }

    /// Is anything going on? Greyed out when not; true when clicked.
    fn queue_status(&self, ui: &mut egui::Ui, size: f32) -> bool {
        let count = |s| self.queue.jobs.iter().filter(|j| j.state == s).count();
        let (running, queued, stopping) = (
            count(JobState::Running),
            count(JobState::Queued),
            self.queue.stopping(),
        );
        let busy = running + queued + stopping;
        let tip = if busy == 0 {
            "No operations are running".to_string()
        } else {
            [
                (running, "running"),
                (queued, "queued"),
                (stopping, "cancelled, waiting for the disk"),
            ]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect::<Vec<_>>()
            .join("\n")
        };
        let text = egui::RichText::new(ph::QUEUE).size(size);
        let text = if busy == 0 {
            text.color(ui.visuals().text_color().gamma_multiply(0.35))
        } else {
            text
        };
        let r = ui
            .add(egui::Button::new(text).frame_when_inactive(false))
            .on_hover_text(tip);
        if busy > 0 {
            badge(ui, r.rect, busy, &self.pal);
        }
        r.clicked()
    }

    /// Home, `/` and the mounted drives with their free space; the one the active panel is on is marked.
    fn drives_menu(&self, ui: &mut egui::Ui) -> Option<PathBuf> {
        let mut go = None;
        let p = &self.panels[self.active];
        let here = p.tabs[p.active].loc.host_dir();
        let cur = wincom_core::drives::containing(&self.drives, here);
        if let Some(h) = dirs::home_dir() {
            if ui
                .button(format!("{}  Home   {}", ph::HOUSE, h.display()))
                .clicked()
            {
                go = Some(h);
            }
            ui.separator();
        }
        for (i, d) in self.drives.iter().enumerate() {
            let free = wincom_core::entry::disk_space(&d.mount)
                .map(|(free, total)| {
                    format!(
                        "   {} free of {}",
                        wincom_core::entry::format_size(free),
                        wincom_core::entry::format_size(total)
                    )
                })
                .unwrap_or_default();
            let mark = if Some(i) == cur { ph::CARET_RIGHT } else { " " };
            let text = format!("{mark} {}  {}{free}", ph::HARD_DRIVE, d.label);
            let r = ui
                .add(egui::Button::new(
                    egui::RichText::new(text).strong_if(Some(i) == cur),
                ))
                .on_hover_text(format!(
                    "{}\n{} ({})",
                    d.mount.display(),
                    d.device,
                    d.fstype
                ));
            if r.clicked() {
                go = Some(d.mount.clone());
            }
        }
        if go.is_some() {
            ui.close();
        }
        go
    }
}

/// A small count in the button's corner (operations going on).
fn badge(ui: &egui::Ui, r: egui::Rect, n: usize, pal: &theme::Pal) {
    let c = egui::pos2(r.right() - 3.0, r.top() + 4.0);
    ui.painter().circle_filled(c, 7.0, pal.cursor_bg);
    ui.painter().text(
        c,
        Align2::CENTER_CENTER,
        n.min(99).to_string(),
        egui::FontId::proportional(10.0),
        pal.cursor_text,
    );
}

trait StrongIf {
    fn strong_if(self, b: bool) -> Self;
}

impl StrongIf for egui::RichText {
    fn strong_if(self, b: bool) -> Self {
        if b {
            self.strong()
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_toolbar_is_valid_and_unknown_names_are_reported() {
        let mut cfg = Config::default();
        assert!(check(&cfg).is_empty());
        for n in &cfg.toolbar {
            if let Some(Item::Action(a)) = parse(n) {
                assert!(look(a).0.is_some(), "{n} has an icon");
            }
        }
        cfg.toolbar = ["pack", "nope", "|", "drives", "also_nope"]
            .map(String::from)
            .to_vec();
        let w = check(&cfg);
        assert_eq!(w.len(), 1);
        assert!(
            w[0].contains("\"toolbar\"") && w[0].contains("\"nope\", \"also_nope\""),
            "{}",
            w[0]
        );
    }
}
