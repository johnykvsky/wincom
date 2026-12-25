//! What each command (key, menu item or button) does.
use super::*;

impl App {
    pub(super) fn action(&mut self, a: Action) {
        let h = self.hidden();
        match a {
            Action::Up => {
                let c = self.tab().cursor as isize;
                self.tab().set_cursor(c - 1)
            }
            Action::Down => {
                let c = self.tab().cursor as isize;
                self.tab().set_cursor(c + 1)
            }
            Action::PageUp => {
                let (c, p) = {
                    let t = self.tab();
                    (t.cursor as isize, t.page_rows as isize)
                };
                self.tab().set_cursor(c - p)
            }
            Action::PageDown => {
                let (c, p) = {
                    let t = self.tab();
                    (t.cursor as isize, t.page_rows as isize)
                };
                self.tab().set_cursor(c + p)
            }
            Action::Home => self.tab().set_cursor(0),
            Action::End => self.tab().set_cursor(isize::MAX / 2),
            Action::Open => self.open_current(),
            Action::OpenArchive => self.open_archive(),
            Action::Pack => self.pack_dialog(),
            Action::ExtractArchive => self.extract_archive_dialog(),
            Action::Parent => {
                if let Some((parent, name)) = self.tab().loc.parent() {
                    self.go_to(parent, Some(name));
                }
            }
            Action::Root => self.go("/".into(), None),
            Action::HistoryBack | Action::HistoryForward => {
                self.quick = None;
                self.tab().history(a == Action::HistoryBack, h);
            }
            Action::OpenInLeft | Action::OpenInRight => {
                let target = usize::from(a == Action::OpenInRight);
                let (loc, select) = self.cursor_folder();
                if target == self.active {
                    if loc != self.tab().loc {
                        self.go_to(loc, select);
                    }
                } else {
                    let t = self.panels[target].tab();
                    if loc != t.loc {
                        t.navigate(loc, select, h);
                    }
                }
            }
            Action::OpenInNewTab | Action::OpenInOtherNewTab => {
                let (loc, select) = self.cursor_folder();
                let pi = if a == Action::OpenInNewTab {
                    self.active
                } else {
                    1 - self.active
                };
                let pn = &mut self.panels[pi];
                let mut t = Tab::new(loc, h, pn.sort());
                if let Some(s) = select {
                    t.reload(h, Some(s));
                }
                pn.tabs.push(t);
                pn.active = pn.tabs.len() - 1;
            }
            Action::ContextMenu => {
                let t = self.tab();
                let (row, pos) = (t.cursor, t.menu_anchor.unwrap_or_default());
                self.open_ctx_menu(self.active, row, pos);
            }
            Action::HomeDir => {
                if let Some(d) = dirs::home_dir() {
                    self.go(d, None)
                }
            }
            Action::ToggleSelect | Action::SelectDown => {
                let down = a == Action::SelectDown || self.cfg.space_moves_down;
                let t = self.tab();
                let c = t.cursor;
                t.toggle_select(c);
                if !t.selected.is_empty()
                    && t.current().is_some_and(|e| t.selected.contains(&e.name))
                {
                    t.start_size(c);
                }
                if down {
                    t.set_cursor(c as isize + 1)
                }
            }
            Action::SelectUp => {
                let t = self.tab();
                let c = t.cursor;
                t.toggle_select(c);
                if t.current().is_some_and(|e| t.selected.contains(&e.name)) {
                    t.start_size(c);
                }
                t.set_cursor(c as isize - 1)
            }
            Action::SelectAll => {
                let t = self.tab();
                t.selected = t
                    .entries
                    .iter()
                    .filter(|e| !e.is_parent)
                    .map(|e| e.name.clone())
                    .collect()
            }
            Action::UnselectAll => self.tab().selected.clear(),
            Action::InvertSelection => {
                let t = self.tab();
                let all: Vec<String> = t
                    .entries
                    .iter()
                    .filter(|e| !e.is_parent)
                    .map(|e| e.name.clone())
                    .collect();
                for n in all {
                    if !t.selected.remove(&n) {
                        t.selected.insert(n);
                    }
                }
            }
            Action::SwitchPanel => {
                self.active = 1 - self.active;
                self.quick = None;
            }
            Action::SwapPanels => self.panels.swap(0, 1),
            Action::TargetEqualsSource => {
                let l = self.loc();
                self.other_tab().navigate(l, None, h)
            }
            Action::Refresh => self.reload_all(),
            Action::ToggleAutostart => {
                let want = !wincom_core::autostart::enabled();
                match std::env::current_exe()
                    .and_then(|exe| wincom_core::autostart::set(want, &exe))
                {
                    Ok(()) => {}
                    Err(e) => self.msg(
                        "Start at login",
                        format!(
                            "Cannot change the autostart entry ({}): {e}",
                            wincom_core::autostart::path().display()
                        ),
                    ),
                }
            }
            Action::ToggleStatusBar => {
                self.cfg.status_bar = !self.cfg.status_bar;
                self.check_saved(Config::set_bool("status_bar", self.cfg.status_bar));
            }
            Action::ToggleHidden => {
                self.cfg.show_hidden = !self.cfg.show_hidden;
                self.reload_all();
                self.check_saved(Config::set_bool("show_hidden", self.cfg.show_hidden));
            }
            Action::NewTab => {
                let l = self.loc();
                let pn = &mut self.panels[self.active];
                pn.tabs.push(Tab::new(l, h, pn.sort()));
                pn.active = pn.tabs.len() - 1
            }
            Action::CloseTab => {
                let pn = &mut self.panels[self.active];
                if pn.tabs.len() > 1 {
                    pn.tabs.remove(pn.active);
                    pn.active = pn.active.min(pn.tabs.len() - 1)
                }
            }
            Action::NextTab => {
                let pn = &mut self.panels[self.active];
                pn.active = (pn.active + 1) % pn.tabs.len()
            }
            Action::PrevTab => {
                let pn = &mut self.panels[self.active];
                pn.active = (pn.active + pn.tabs.len() - 1) % pn.tabs.len()
            }
            Action::SortName => self.sort_by(SortKey::Name),
            Action::SortExt => self.sort_by(SortKey::Ext),
            Action::SortSize => self.sort_by(SortKey::Size),
            Action::SortDate => self.sort_by(SortKey::Date),
            Action::ReverseSort => {
                let t = self.tab();
                t.sort.reverse = !t.sort.reverse;
                t.reload(h, None)
            }
            Action::QuickSearch => self.quick = Some(String::new()),
            Action::SelectMask | Action::UnselectMask => {
                let sel = a == Action::SelectMask;
                self.modal = Some(Modal::Input {
                    title: if sel {
                        "Select files"
                    } else {
                        "Unselect files"
                    }
                    .into(),
                    label: "Mask (e.g. *.jpg;*.png, ? matches one character, | excludes):".into(),
                    text: self.last_mask.clone(),
                    kind: InputKind::SelectMask(sel),
                    first: true,
                });
            }
            Action::CalcSizes => {
                let t = self.tab();
                let want: Vec<usize> = (0..t.entries.len())
                    .filter(|&i| {
                        t.entries[i].is_dir
                            && !t.entries[i].is_parent
                            && (t.selected.is_empty() || t.selected.contains(&t.entries[i].name))
                    })
                    .collect();
                for i in want {
                    t.start_size(i);
                }
            }
            Action::Properties => {
                let paths = if self.tab().current().is_some_and(|e| e.is_parent)
                    && self.tab().selected.is_empty()
                {
                    let Some(c) = self.fs_cwd() else { return };
                    vec![c]
                } else {
                    self.sources()
                };
                if !paths.is_empty() {
                    self.props = props::PropsWin::open(paths);
                }
            }
            Action::Search => {
                let Some(c) = self.fs_cwd() else { return };
                self.search = Some(search::SearchWin::new(&c, h));
            }
            Action::MultiRename => {
                let Some(dir) = self.fs_cwd() else { return };
                let items = self.tab().rename_items();
                if !items.is_empty() {
                    self.rename = Some(multiren::RenameWin::new(dir, items));
                }
            }
            Action::EditPath => {
                let t = self.loc().display();
                self.path_edit = Some((self.active, (t, true)));
            }
            Action::Hotlist => self.modal = Some(Modal::Hotlist(0)),
            Action::Terminal => self.open_terminal(),
            Action::Settings => {
                let path = wincom_core::config::config_dir().join("config.json");
                let editor = self.cfg.editor.clone();
                if let Err(e) = self.run_tool(&editor, &path) {
                    self.msg(
                        "Settings",
                        format!(
                            "Cannot open {} with the editor \"{editor}\": {e}",
                            path.display()
                        ),
                    );
                }
            }
            Action::ReloadSettings => self.reload_settings(),
            Action::SettingsFolder => {
                let dir = wincom_core::config::config_dir();
                self.go(dir, Some("config.json".into()));
            }
            Action::ThemeLight => self.set_theme("light"),
            Action::ThemeDark => self.set_theme("dark"),
            Action::ThemeAuto => self.set_theme(system_theme::AUTO),
            Action::About => self.modal = Some(Modal::About),
            Action::View | Action::ViewExternal | Action::Edit => {
                let tool = if a != Action::Edit {
                    self.cfg.viewer.clone()
                } else {
                    self.cfg.editor.clone()
                };
                if self.tab().current().is_none_or(|e| e.is_dir) {
                    return;
                }
                let Some(path) = self.tab().current_path() else {
                    return self.open_in_archive(match a {
                        Action::View => OpenHow::View,
                        Action::ViewExternal => OpenHow::ViewExternal,
                        _ => OpenHow::Edit,
                    });
                };
                if a == Action::View && self.cfg.internal_viewer {
                    self.open_viewer(path);
                    return;
                }
                if let Err(err) = self.run_tool(&tool, &path) {
                    self.msg("Error", err.to_string());
                }
            }
            Action::Copy if self.tab().loc.archive_file().is_some() => self.extract_dialog(),
            Action::Copy | Action::Move => {
                if self.fs_cwd().is_none() {
                    return;
                }
                let src = self.sources();
                if src.is_empty() {
                    return;
                }
                let Some(dest) = self.other_fs_dir() else {
                    return;
                };
                let dest = dest.display().to_string() + "/";
                let (verb, kind) = if a == Action::Copy {
                    ("Copy", InputKind::Copy(src.clone()))
                } else {
                    ("Move", InputKind::Move(src.clone()))
                };
                let what = if src.len() == 1 {
                    src[0].file_name().unwrap().to_string_lossy().into_owned()
                } else {
                    format!("{} files", src.len())
                };
                self.modal = Some(Modal::Input {
                    title: verb.into(),
                    label: format!("{verb} \"{what}\" to:"),
                    text: dest,
                    kind,
                    first: true,
                });
            }
            Action::ClipCopy | Action::ClipCut => {
                if self.fs_cwd().is_none() {
                    return;
                }
                let src = self.sources();
                if src.is_empty() {
                    return;
                }
                // the paths also go to the system clipboard as text. This is needed for Ctrl+V too: egui reports
                // it only when the system clipboard is not empty
                self.egui_ctx.copy_text(clip_text(&src));
                self.clip = src;
                self.clip_cut = a == Action::ClipCut;
            }
            Action::ClipPaste => {
                let Some(dest) = self.fs_cwd() else { return };
                if self.clip.is_empty() {
                    return self.msg(
                        "Paste",
                        "Nothing to paste: copy or cut some files or folders in wincom first."
                            .into(),
                    );
                }
                if !self.clip_cut {
                    return self.start_op(OpKind::Copy, self.clip.clone(), Some(dest), true);
                }
                // cut and pasted in the same folder: nothing to move, still ready to be pasted elsewhere
                if self.clip.iter().all(|p| p.parent() == Some(dest.as_path())) {
                    return;
                }
                // moved files are no longer where they were: they can be pasted only once
                let src = std::mem::take(&mut self.clip);
                self.start_op(OpKind::Move, src, Some(dest), true);
            }
            Action::CopyHere => {
                let Some(e) = self.tab().current().filter(|e| !e.is_parent).cloned() else {
                    return;
                };
                let Some(p) = self.fs_cwd().map(|c| e.path_in(&c)) else {
                    return;
                };
                let text = e.raw.to_string_lossy().into_owned();
                self.modal = Some(Modal::Input {
                    title: "Copy".into(),
                    label: format!("Copy \"{}\" in this folder as:", e.name),
                    text,
                    kind: InputKind::CopyHere(p),
                    first: true,
                });
            }
            Action::Symlink | Action::Hardlink => {
                if let Some(e) = self.tab().current().filter(|e| !e.is_parent).cloned() {
                    let Some(target) = self.fs_cwd().map(|c| e.path_in(&c)) else {
                        return;
                    };
                    let Some(other) = self.other_fs_dir() else {
                        return;
                    };
                    let hard = a == Action::Hardlink;
                    if hard && e.is_dir {
                        return self.msg(
                            "Hard link",
                            "Hard links to folders are not possible.".into(),
                        );
                    }
                    let dest = other.join(&e.raw);
                    let what = if hard { "hard link" } else { "symbolic link" };
                    self.modal = Some(Modal::Input {
                        title: format!("Create {what}"),
                        label: format!("Create a {what} to \"{}\" at:", e.name),
                        text: dest.display().to_string(),
                        kind: InputKind::Link(target, hard),
                        first: true,
                    });
                }
            }
            Action::Checksum => {
                let Some(dir) = self.fs_cwd() else { return };
                let cur = self.tab().current().cloned();
                // on a checksum file: verify it (unless other files are selected)
                let only_cursor = {
                    let t = self.tab();
                    t.selected.is_empty()
                        || (t.selected.len() == 1
                            && cur.as_ref().is_some_and(|e| t.selected.contains(&e.name)))
                };
                if let (true, Some(e)) = (only_cursor, cur.as_ref()) {
                    if !e.is_dir && !e.is_parent && checksum::ChecksumWin::is_sum_file(&e.name) {
                        let p = e.path_in(&dir);
                        self.checksum = Some(checksum::ChecksumWin::verify(p));
                        return;
                    }
                }
                let srcs = self.sources();
                match checksum::ChecksumWin::create(dir, srcs) {
                    Some(w) => self.checksum = Some(w),
                    None => self.msg("Checksums", "Select some files first.".into()),
                }
            }
            Action::MkDir => {
                if self.fs_cwd().is_none() {
                    return;
                }
                self.modal = Some(Modal::Input {
                    title: "Create directory".into(),
                    label: "New directory name:".into(),
                    text: String::new(),
                    kind: InputKind::MkDir,
                    first: true,
                })
            }
            Action::NewFile => {
                if self.fs_cwd().is_none() {
                    return;
                }
                // like Total Commander: start with the name under the cursor, so editing an existing file is one Enter
                let text = self
                    .tab()
                    .current()
                    .filter(|e| !e.is_dir && !e.is_parent)
                    .map(|e| e.raw.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.modal = Some(Modal::Input {
                    title: "Edit new file".into(),
                    label: "File name (created empty if it does not exist):".into(),
                    text,
                    kind: InputKind::NewFile,
                    first: true,
                })
            }
            Action::Rename if self.tab().current().is_some_and(|e| e.is_parent) => {
                self.action(Action::EditPath)
            }
            Action::Rename => {
                if let Some(e) = self.tab().current().filter(|e| !e.is_parent).cloned() {
                    let Some(p) = self.fs_cwd().map(|c| e.path_in(&c)) else {
                        return;
                    };
                    let text = e.raw.to_string_lossy().into_owned();
                    self.modal = Some(Modal::Input {
                        title: "Rename".into(),
                        label: format!("Rename \"{}\" to:", text),
                        text: text.clone(),
                        kind: InputKind::Rename(p, text),
                        first: true,
                    });
                }
            }
            Action::Delete | Action::DeletePermanent => {
                if self.fs_cwd().is_none() {
                    return;
                }
                let src = self.sources();
                if src.is_empty() {
                    return;
                }
                let permanent = a == Action::DeletePermanent;
                if self.cfg.confirm_delete {
                    let msg = delete_question(&src, permanent);
                    self.modal = Some(Modal::Confirm {
                        title: "Delete".into(),
                        msg,
                        sources: src,
                        permanent,
                    });
                } else {
                    self.start_op(
                        if permanent {
                            OpKind::DeletePermanent
                        } else {
                            OpKind::Trash
                        },
                        src,
                        None,
                        true,
                    );
                }
            }
            Action::Operations => self.ops_window = !self.ops_window,
            Action::Quit => {}
        }
    }

    /// Ctrl+Left / Ctrl+Right / Ctrl+Up: the folder under the cursor, or else (a file, `..`) the current
    /// folder with the cursor on that entry.
    fn cursor_folder(&mut self) -> (Location, Option<String>) {
        let t = self.tab();
        match t.current() {
            Some(e) if e.is_dir && !e.is_parent => (t.loc.child(e), None),
            e => (
                t.loc.clone(),
                e.filter(|e| !e.is_parent).map(|e| e.name.clone()),
            ),
        }
    }

    pub(super) fn open_current(&mut self) {
        let Some(e) = self.tab().current().cloned() else {
            return;
        };
        if e.is_parent {
            self.action(Action::Parent);
        } else if e.is_dir {
            let child = self.tab().loc.child(&e);
            self.go_to(child, None);
        } else {
            let Some(path) = self.tab().current_path() else {
                return self.open_in_archive(OpenHow::Open);
            };
            // an archive by its name opens as a folder - checked by content too (reads this one file only);
            // documents that are ZIP inside (.docx, .odt, ...) go to their application
            if wincom_core::archive::looks_like_archive(&e.name)
                && wincom_core::archive::detect(&path).is_some()
            {
                return self.go_to(Location::archive_root(path), None);
            }
            if let Err(err) = self.run_tool(wincom_core::config::OPEN_CMD, &path) {
                self.msg("Error", err.to_string());
            }
        }
    }

    /// F5 inside an archive: extract the selection (or the entry under the cursor) into the other panel's folder.
    pub(super) fn extract_dialog(&mut self) {
        let Some((a, nodes)) = self.tab().archive_nodes() else {
            return;
        };
        if !wincom_core::archive::has_password(&a.path)
            && nodes.iter().any(|&n| a.index.any_encrypted(n))
        {
            return self.ask_password(&a.path, archive_ui::Retry::Extract, false);
        }
        let Some(dest) = self.other_fs_dir() else {
            return;
        };
        let what = if nodes.len() == 1 {
            a.index.node(nodes[0]).name.clone()
        } else {
            format!("{} items", nodes.len())
        };
        self.modal = Some(Modal::Input {
            title: "Extract".into(),
            label: format!("Extract \"{what}\" to:\n(a folder that does not exist yet is created)"),
            text: dest.display().to_string() + "/",
            kind: InputKind::Extract(a, nodes),
            first: true,
        });
    }

    /// Ctrl+PgDn: the file under the cursor as an archive, whatever its name.
    pub(super) fn open_archive(&mut self) {
        let Some(e) = self.tab().current().filter(|e| !e.is_dir).cloned() else {
            return;
        };
        let Some(path) = self.tab().current_path() else {
            return self.not_in_archive_yet();
        };
        if wincom_core::archive::detect(&path).is_some() {
            self.go_to(Location::archive_root(path), None);
        } else {
            self.msg(
                "Open archive",
                format!(
                    "\"{}\" is not an archive wincom can open (ZIP, 7z, tar).",
                    e.name
                ),
            );
        }
    }

    pub(super) fn sort_by(&mut self, key: SortKey) {
        let h = self.hidden();
        let p = &mut self.panels[self.active];
        let cur = p.sort();
        let sort = if cur.key == key {
            Sort {
                key,
                reverse: !cur.reverse,
            }
        } else {
            Sort {
                key,
                reverse: key == SortKey::Date || key == SortKey::Size,
            }
        };
        p.view.sort = sort.key;
        p.view.reverse = sort.reverse;
        for t in &mut p.tabs {
            t.sort = sort;
            t.start_reload(h, None);
        }
        let deadline = Instant::now() + panel::QUICK_LOAD;
        for t in &mut p.tabs {
            t.wait_load(deadline);
        }
    }

    /// Reads config.json again and applies it: keys, theme, hidden files, viewer / editor / terminal commands.
    pub(super) fn reload_settings(&mut self) {
        let path = wincom_core::config::config_dir().join("config.json");
        // keep the settings in use rather than falling back to defaults because of a typo
        let cfg = match Config::reload_from(&path) {
            Ok(c) => c,
            Err(e) => return self.msg("Settings", format!("{e}\nNothing was changed.")),
        };
        let (keymap, mut warn) = Keymap::new(&cfg.keys);
        warn.extend(toolbar::check(&cfg));
        let name = self.system.resolve(&cfg.theme, &self.egui_ctx);
        let (t, tw) = Theme::load(name);
        let theme_ok = tw.is_none();
        warn.extend(tw);
        let hidden_changed = cfg.show_hidden != self.cfg.show_hidden;
        if theme_ok {
            self.pal = theme::Pal::from(&t.colors);
            self.theme = t;
            self.theme_name = name.into();
            self.theme_dirty = true;
        }
        self.cfg = cfg;
        self.keymap = keymap;
        if hidden_changed {
            self.reload_all();
        }
        warn.push(
            "Settings reloaded. \"tray\" and \"single_instance\" take effect after a restart."
                .into(),
        );
        self.msg("Settings", warn.join("\n\n"));
    }

    pub(super) fn set_theme(&mut self, name: &str) {
        if self.show_theme(name) {
            self.cfg.theme = name.into();
            self.check_saved(Config::set_string("theme", name));
        }
    }

    /// Loads the theme `name` ("auto" = the desktop's) and uses it from the next frame on. False (and a
    /// message) when it cannot be loaded.
    fn show_theme(&mut self, name: &str) -> bool {
        let name = self.system.resolve(name, &self.egui_ctx);
        let (t, w) = Theme::load(name);
        if let Some(w) = w {
            self.msg("Theme", w);
            return false;
        }
        self.pal = theme::Pal::from(&t.colors);
        self.theme = t;
        self.theme_name = name.into();
        self.theme_dirty = true;
        true
    }

    /// With the theme "auto": follows the desktop when it switches between light and dark.
    pub(super) fn follow_desktop_theme(&mut self) {
        if self.cfg.theme != system_theme::AUTO {
            return;
        }
        let name = self.system.resolve(&self.cfg.theme, &self.egui_ctx);
        if name != self.theme_name {
            let name = name.to_string();
            // also when it cannot be loaded: say so once, not on every frame
            self.theme_name = name.clone();
            self.show_theme(&name);
        }
    }

    fn check_saved(&mut self, saved: Result<(), String>) {
        if let Err(e) = saved {
            self.msg(
                "Settings",
                format!("The change is not saved and ends with this session.\n\n{e}"),
            );
        }
    }

    pub(super) fn apply_mask(&mut self, select: bool, mask: &str) {
        let m = Mask::new(mask, false);
        let t = self.tab();
        let names: Vec<String> = t
            .entries
            .iter()
            .filter(|e| !e.is_parent && !e.is_dir && m.matches(&e.name))
            .map(|e| e.name.clone())
            .collect();
        for n in names {
            if select {
                t.selected.insert(n);
            } else {
                t.selected.remove(&n);
            }
        }
    }

    pub(super) fn open_viewer(&mut self, path: PathBuf) {
        self.next_viewer += 1;
        self.viewers
            .push(viewer::ViewerWin::open(self.next_viewer, path));
    }

    /// Opens the folder of `p` in the active panel with the cursor on `p`.
    pub(super) fn reveal(&mut self, p: &Path) {
        let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
            return;
        };
        self.go(
            parent.to_path_buf(),
            Some(name.to_string_lossy().into_owned()),
        );
    }
}

/// The text Ctrl+C / Ctrl+X puts on the system clipboard: one path per line.
pub(super) fn clip_text(src: &[PathBuf]) -> String {
    src.iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The confirmation text for deleting `src`: names the item when there is one, counts them otherwise.
pub(super) fn delete_question(src: &[PathBuf], permanent: bool) -> String {
    let what = match src {
        [one] => format!(
            "\"{}\"",
            one.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| one.display().to_string())
        ),
        _ => format!("{} items", src.len()),
    };
    if permanent {
        format!("Permanently delete {what}? This cannot be undone.")
    } else {
        format!("Move {what} to trash?")
    }
}
