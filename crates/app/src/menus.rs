//! The menu bar and the right-click menu.
use super::*;

/// Right-click menu for the file under the cursor.
pub(super) struct CtxMenu {
    pub(super) pos: egui::Pos2,
    pub(super) path: PathBuf,
    pub(super) is_dir: bool,
    /// "Open with" list, loaded when the user expands it
    pub(super) apps: Option<Vec<wincom_core::openwith::App>>,
    pub(super) fresh: bool,
    /// the list being put together on a worker thread: all applications, and the ones for this file
    pub(super) apps_job: Option<std::sync::mpsc::Receiver<AppLists>>,
}

type AppLists = (
    Vec<wincom_core::openwith::App>,
    Vec<wincom_core::openwith::App>,
);

impl App {
    pub(super) fn menu_bar(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut pick = None;
        let show_hidden = self.cfg.show_hidden;
        let km = &self.keymap.by_action;
        let item = |ui: &mut egui::Ui, pick: &mut Option<Action>, label: &str, a: Action| {
            let mut b = egui::Button::new(label);
            if let Some(k) = km.get(&a) {
                b = b.shortcut_text(k);
            }
            if ui.add(b).clicked() {
                *pick = Some(a);
                ui.close();
            }
        };
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                item(ui, &mut pick, "View", Action::View);
                item(
                    ui,
                    &mut pick,
                    "View with external viewer",
                    Action::ViewExternal,
                );
                item(ui, &mut pick, "Edit", Action::Edit);
                item(ui, &mut pick, "New file...", Action::NewFile);
                item(ui, &mut pick, "Copy...", Action::Copy);
                item(ui, &mut pick, "Copy here as...", Action::CopyHere);
                item(ui, &mut pick, "Copy to clipboard", Action::ClipCopy);
                item(ui, &mut pick, "Cut to clipboard", Action::ClipCut);
                item(ui, &mut pick, "Paste", Action::ClipPaste);
                item(ui, &mut pick, "Move...", Action::Move);
                item(ui, &mut pick, "Rename...", Action::Rename);
                item(ui, &mut pick, "Multi-rename...", Action::MultiRename);
                item(ui, &mut pick, "New directory...", Action::MkDir);
                item(ui, &mut pick, "Delete (trash)", Action::Delete);
                item(ui, &mut pick, "Delete permanently", Action::DeletePermanent);
                ui.separator();
                item(ui, &mut pick, "Properties...", Action::Properties);
                ui.separator();
                item(ui, &mut pick, "Exit", Action::Quit);
            });
            ui.menu_button("Mark", |ui| {
                item(ui, &mut pick, "Select by mask...   +", Action::SelectMask);
                item(
                    ui,
                    &mut pick,
                    "Unselect by mask...   -",
                    Action::UnselectMask,
                );
                ui.separator();
                item(ui, &mut pick, "Select all", Action::SelectAll);
                item(ui, &mut pick, "Unselect all", Action::UnselectAll);
                item(
                    ui,
                    &mut pick,
                    "Invert selection   *",
                    Action::InvertSelection,
                );
            });
            ui.menu_button("Commands", |ui| {
                item(ui, &mut pick, "Find files...", Action::Search);
                item(ui, &mut pick, "Open as archive", Action::OpenArchive);
                item(ui, &mut pick, "Create archive...", Action::Pack);
                item(ui, &mut pick, "Extract archive...", Action::ExtractArchive);
                item(ui, &mut pick, "Calculate folder sizes", Action::CalcSizes);
                item(ui, &mut pick, "Operations queue...", Action::Operations);
                item(ui, &mut pick, "Checksums...", Action::Checksum);
                item(ui, &mut pick, "Create symbolic link...", Action::Symlink);
                item(ui, &mut pick, "Create hard link...", Action::Hardlink);
                ui.separator();
                item(ui, &mut pick, "Quick search", Action::QuickSearch);
                item(ui, &mut pick, "Swap panels", Action::SwapPanels);
                item(ui, &mut pick, "Target = source", Action::TargetEqualsSource);
            });
            ui.menu_button("Show", |ui| {
                let mut hidden = show_hidden;
                if ui.checkbox(&mut hidden, "Hidden files").clicked() {
                    pick = Some(Action::ToggleHidden);
                    ui.close();
                }
                let mut sb = self.cfg.status_bar;
                if ui.checkbox(&mut sb, "Status bar").clicked() {
                    pick = Some(Action::ToggleStatusBar);
                    ui.close();
                }
                let mut login = wincom_core::autostart::enabled();
                if ui
                    .checkbox(&mut login, "Start at login (in tray)")
                    .clicked()
                {
                    pick = Some(Action::ToggleAutostart);
                    ui.close();
                }
                item(ui, &mut pick, "Refresh", Action::Refresh);
                ui.separator();
                item(ui, &mut pick, "Sort by name", Action::SortName);
                item(ui, &mut pick, "Sort by extension", Action::SortExt);
                item(ui, &mut pick, "Sort by size", Action::SortSize);
                item(ui, &mut pick, "Sort by date", Action::SortDate);
                item(ui, &mut pick, "Reverse order", Action::ReverseSort);
                ui.separator();
                item(ui, &mut pick, "Dark theme", Action::ThemeDark);
                item(ui, &mut pick, "Light theme", Action::ThemeLight);
                item(ui, &mut pick, "Theme of the desktop", Action::ThemeAuto);
            });
            ui.menu_button("Go", |ui| {
                item(ui, &mut pick, "Back", Action::HistoryBack);
                item(ui, &mut pick, "Forward", Action::HistoryForward);
                item(ui, &mut pick, "Parent directory", Action::Parent);
                item(ui, &mut pick, "Home", Action::HomeDir);
                item(ui, &mut pick, "Root", Action::Root);
                item(ui, &mut pick, "Hotlist...", Action::Hotlist);
                ui.separator();
                item(ui, &mut pick, "New tab", Action::NewTab);
                item(
                    ui,
                    &mut pick,
                    "Open folder in new tab",
                    Action::OpenInNewTab,
                );
                item(
                    ui,
                    &mut pick,
                    "Open folder in new tab, other panel",
                    Action::OpenInOtherNewTab,
                );
                item(ui, &mut pick, "Close tab", Action::CloseTab);
                ui.separator();
                item(
                    ui,
                    &mut pick,
                    "Open folder in left panel",
                    Action::OpenInLeft,
                );
                item(
                    ui,
                    &mut pick,
                    "Open folder in right panel",
                    Action::OpenInRight,
                );
            });
            ui.menu_button("Tools", |ui| {
                item(ui, &mut pick, "Open terminal here", Action::Terminal);
            });
            ui.menu_button("Settings", |ui| {
                item(
                    ui,
                    &mut pick,
                    "Edit settings (config.toml)...",
                    Action::Settings,
                );
                item(ui, &mut pick, "Reload settings", Action::ReloadSettings);
                item(
                    ui,
                    &mut pick,
                    "Open settings folder",
                    Action::SettingsFolder,
                );
            });
            ui.menu_button("Help", |ui| {
                item(ui, &mut pick, "About", Action::About);
            });
        });
        pick
    }

    /// Opens the right-click menu of entry `row` of panel `panel` at `pos`; nothing for `..` or entries
    /// that are not on disk (the menu's commands work on a file on disk).
    pub(super) fn open_ctx_menu(&mut self, panel: usize, row: usize, pos: egui::Pos2) {
        let t = self.panels[panel].tab();
        self.ctx_menu = t
            .entries
            .get(row)
            .filter(|x| !x.is_parent)
            .and_then(|x| Some((t.loc.entry_path(x)?, x.is_dir)))
            .map(|(path, is_dir)| CtxMenu {
                pos,
                path,
                is_dir,
                apps: None,
                fresh: true,
                apps_job: None,
            });
    }

    pub(super) fn show_context_menu(&mut self, ctx: &egui::Context) {
        let Some(mut m) = self.ctx_menu.take() else {
            return;
        };
        let mut pick: Option<Action> = None;
        let mut launch: Option<wincom_core::openwith::App> = None;
        let mut close = false;
        let mut copy_path = false;
        let km = self.keymap.by_action.clone();
        let mut expand_apps = false;
        if let Some(rx) = &m.apps_job {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok((all, apps)) => {
                    self.desktop_apps = Some(all);
                    m.apps = Some(apps);
                    m.apps_job = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    m.apps = Some(vec![]);
                    m.apps_job = None;
                }
            }
        }
        let area = egui::Area::new(egui::Id::NULL.with("ctx_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(m.pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(190.0);
                    ui.spacing_mut().button_padding = egui::vec2(8.0, 3.0);
                    let mut item = |ui: &mut egui::Ui, label: &str, a: Action| {
                        let mut b = egui::Button::new(label).frame_when_inactive(false);
                        if let Some(k) = km.get(&a) {
                            b = b.shortcut_text(k);
                        }
                        if ui.add_sized([ui.available_width(), 0.0], b).clicked() {
                            pick = Some(a);
                        }
                    };
                    item(ui, "Open", Action::Open);
                    if !m.is_dir {
                        let label = if m.apps.is_some() || m.apps_job.is_some() {
                            "Open with  ▾"
                        } else {
                            "Open with  ▸"
                        };
                        if ui
                            .add_sized(
                                [ui.available_width(), 0.0],
                                egui::Button::new(label)
                                    .frame_when_inactive(false)
                                    .shortcut_text(" "),
                            )
                            .clicked()
                        {
                            if m.apps.is_some() || m.apps_job.is_some() {
                                m.apps = None;
                                m.apps_job = None;
                            } else {
                                expand_apps = true;
                            }
                        }
                        if m.apps_job.is_some() {
                            ui.indent("apps", |ui| ui.weak("(looking for applications...)"));
                        }
                        if let Some(apps) = &m.apps {
                            ui.indent("apps", |ui| {
                                if apps.is_empty() {
                                    ui.weak("(no applications found)");
                                }
                                for a in apps {
                                    if ui
                                        .add(egui::Button::new(&a.name).frame_when_inactive(false))
                                        .clicked()
                                    {
                                        launch = Some(a.clone());
                                    }
                                }
                            });
                        }
                        item(ui, "View", Action::View);
                        item(ui, "Edit", Action::Edit);
                    }
                    ui.separator();
                    item(ui, "Copy...", Action::Copy);
                    item(ui, "Copy here as...", Action::CopyHere);
                    item(ui, "Copy to clipboard", Action::ClipCopy);
                    item(ui, "Cut to clipboard", Action::ClipCut);
                    item(ui, "Paste", Action::ClipPaste);
                    item(ui, "Move...", Action::Move);
                    item(ui, "Rename", Action::Rename);
                    item(ui, "Delete", Action::Delete);
                    ui.separator();
                    item(ui, "New folder", Action::MkDir);
                    item(ui, "New file", Action::NewFile);
                    if ui
                        .add_sized(
                            [ui.available_width(), 0.0],
                            egui::Button::new("Copy path")
                                .frame_when_inactive(false)
                                .shortcut_text(" "),
                        )
                        .clicked()
                    {
                        copy_path = true;
                    }
                    item(ui, "Checksums...", Action::Checksum);
                    item(ui, "Properties", Action::Properties);
                });
            });
        if expand_apps {
            use wincom_core::openwith as ow;
            // reads every .desktop file and runs `xdg-mime` twice: not on the UI thread
            let (known, path, c) = (self.desktop_apps.clone(), m.path.clone(), ctx.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let all = known.unwrap_or_else(ow::all_apps);
                let mime = ow::mime_of(&path);
                let def = mime.as_deref().and_then(ow::default_app_id);
                let apps = mime
                    .map(|mm| {
                        let lineage = ow::mime_lineage(&mm);
                        ow::apps_for(&all, &lineage, def.as_deref(), &ow::associations())
                    })
                    .unwrap_or_default();
                let _ = tx.send((all, apps));
                c.request_repaint();
            });
            m.apps_job = Some(rx);
        }
        // click outside the menu closes it (the first frame is skipped: it still holds the opening click)
        let outside = ctx.input(|i| i.pointer.any_pressed())
            && !m.fresh
            && ctx
                .pointer_interact_pos()
                .is_some_and(|p| !area.response.rect.contains(p));
        if outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }
        m.fresh = false;
        if copy_path {
            ctx.copy_text(m.path.display().to_string());
            close = true;
        }
        if let Some(a) = pick {
            close = true;
            self.action(a);
        }
        if let Some(a) = launch {
            close = true;
            let p = m.path.clone();
            self.launch_app(&a, &p);
        }
        if !close {
            self.ctx_menu = Some(m);
        }
    }
}
