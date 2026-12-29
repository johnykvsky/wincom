//! Multi-rename tool (Ctrl+M).
use eframe::egui::{self, Align2, Key};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;
use wincom_core::archive::temp::{self, Scratch};
use wincom_core::rename::{self, CaseMode, Item, Namer, Opts};

/// Saved options, by name.
pub type Presets = BTreeMap<String, Opts>;

pub enum Outcome {
    None,
    Close,
    /// open this list of names in the text editor
    Edit(PathBuf),
    Apply(Vec<(OsString, OsString)>),
}

/// New names and their problems for one set of options. Checking looks at the disk, so it is cached.
struct Preview {
    opts: Opts,
    olds: Vec<OsString>,
    news: Vec<OsString>,
    problems: Vec<Option<String>>,
    /// why there are no new names: a wrong regular expression or list
    error: Option<String>,
}

/// The names while they are changed in a text editor. The list is read again whenever it is saved.
struct Edited {
    dir: Scratch,
    text: String,
}

impl Edited {
    fn new(names: &[OsString]) -> Result<Edited, String> {
        let text = rename::write_list(names)?;
        let e = Edited {
            dir: temp::scratch(text.len() as u64).map_err(|e| e.to_string())?,
            text,
        };
        std::fs::write(e.file(), &e.text).map_err(|e| e.to_string())?;
        Ok(e)
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("names.txt")
    }

    /// Reads the list; true if it changed. (While an editor replaces the file, it may be missing for a moment.)
    fn refresh(&mut self) -> bool {
        match std::fs::read(self.file()) {
            Ok(b) => {
                let text = String::from_utf8_lossy(&b).into_owned();
                let changed = text != self.text;
                self.text = text;
                changed
            }
            Err(_) => false,
        }
    }
}

impl Preview {
    fn new(
        dir: &std::path::Path,
        items: &[Item],
        raws: &[OsString],
        opts: &Opts,
        edited: Option<&Edited>,
    ) -> Preview {
        let news = match edited {
            Some(e) => rename::read_list(&e.text, items),
            None => Namer::new(opts).map(|namer| {
                let names = items.iter().enumerate();
                names.map(|(k, it)| namer.name(it, k)).collect()
            }),
        };
        let (news, error) = match news {
            Ok(n) => (n, None),
            Err(e) => (raws.to_vec(), Some(e)),
        };
        let problems = rename::check(dir, raws, &news);
        Preview {
            opts: opts.clone(),
            olds: raws.to_vec(),
            news,
            problems,
            error,
        }
    }
    fn changes(&self) -> usize {
        self.olds
            .iter()
            .zip(&self.news)
            .filter(|(o, n)| o != n)
            .count()
    }
    fn bad(&self) -> usize {
        self.problems.iter().filter(|p| p.is_some()).count()
    }
}

pub struct RenameWin {
    /// the folder the items are in; the panels may have moved elsewhere while the window is open
    pub dir: PathBuf,
    items: Vec<Item>,
    /// the names exactly as on disk
    raws: Vec<OsString>,
    opts: Opts,
    preview: Preview,
    edited: Option<Edited>,
    preset: String,
    note: String,
    fresh: bool,
}

impl RenameWin {
    pub fn new(dir: PathBuf, items: Vec<(Item, OsString)>) -> RenameWin {
        let (items, raws): (Vec<Item>, Vec<OsString>) = items.into_iter().unzip();
        let opts = Opts::default();
        let preview = Preview::new(&dir, &items, &raws, &opts, None);
        RenameWin {
            dir,
            items,
            raws,
            opts,
            preview,
            edited: None,
            preset: String::new(),
            note: String::new(),
            fresh: true,
        }
    }

    /// The renames to apply: `(name on disk, new name)`, after checking the disk again (files may have
    /// appeared since the preview was made). `None` while any new name has a problem.
    pub(crate) fn final_pairs(&mut self) -> Option<Vec<(OsString, OsString)>> {
        if let Some(e) = &mut self.edited {
            e.refresh();
        }
        self.update();
        (self.preview.bad() == 0 && self.preview.error.is_none()).then(|| {
            self.raws
                .iter()
                .cloned()
                .zip(self.preview.news.iter().cloned())
                .collect()
        })
    }

    fn update(&mut self) {
        self.preview = Preview::new(
            &self.dir,
            &self.items,
            &self.raws,
            &self.opts,
            self.edited.as_ref(),
        );
    }

    /// Writes the new names to a list for the text editor.
    fn start_edit(&mut self) -> Outcome {
        self.update(); // the options may have changed in this frame
        match Edited::new(&self.preview.news) {
            Ok(e) => {
                let file = e.file();
                self.edited = Some(e);
                self.update();
                Outcome::Edit(file)
            }
            Err(e) => {
                self.note = format!("Cannot edit the names as text: {e}");
                Outcome::None
            }
        }
    }

    pub fn edit_failed(&mut self, why: String) {
        self.edited = None;
        self.note = why;
        self.update();
    }

    fn preset_row(&mut self, ui: &mut egui::Ui, presets: &mut Presets) {
        ui.label("Preset:");
        ui.horizontal(|ui| {
            let mut load = None;
            egui::ComboBox::from_id_salt("rpreset")
                .selected_text(if presets.is_empty() {
                    "none saved"
                } else {
                    "Load..."
                })
                .show_ui(ui, |ui| {
                    for (name, o) in presets.iter() {
                        if ui.selectable_label(*o == self.opts, name).clicked() {
                            load = Some((name.clone(), o.clone()));
                        }
                    }
                });
            if let Some((name, o)) = load {
                (self.preset, self.opts) = (name, o);
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.preset)
                    .hint_text("name to save as")
                    .desired_width(180.0),
            );
            let name = self.preset.trim().to_string();
            let known = presets.get(&name);
            let same = known == Some(&self.opts);
            let save = if known.is_some() { "Replace" } else { "Save" };
            let save = ui.add_enabled(!name.is_empty() && !same, egui::Button::new(save));
            let delete = ui.add_enabled(known.is_some(), egui::Button::new("Delete"));
            if save.clicked() {
                presets.insert(name, self.opts.clone());
            } else if delete.clicked() {
                presets.remove(&name);
            }
        });
        ui.end_row();
    }

    #[cfg(test)]
    pub(crate) fn set_name_mask(&mut self, m: &str) {
        self.opts.name_mask = m.into();
    }

    #[cfg(test)]
    pub(crate) fn edit(&mut self) -> PathBuf {
        match self.start_edit() {
            Outcome::Edit(p) => p,
            _ => panic!("{}", self.note),
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        size: f32,
        enter: bool,
        presets: &mut Presets,
    ) -> Outcome {
        let mut out = Outcome::None;
        let esc = !self.fresh && ctx.input(|i| i.key_pressed(Key::Escape));
        let first = std::mem::take(&mut self.fresh);
        if let Some(e) = &mut self.edited {
            ctx.request_repaint_after(Duration::from_millis(500));
            if e.refresh() {
                self.update();
            }
        }
        if self.preview.opts != self.opts {
            self.note.clear();
            self.update();
        }
        let (changes, bad) = (self.preview.changes(), self.preview.bad());
        let (mut apply, mut edit, mut stop_edit) = (false, false, false);
        let focused = ctx.memory(|m| m.focused());
        let shown = egui::Window::new("Multi-Rename Tool").collapsible(false).default_size([820.0, 600.0]).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            // names from the text editor are final
            let form = self.edited.is_none();
            ui.add_enabled_ui(form, |ui| egui::Grid::new("rform").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                self.preset_row(ui, presets);
                ui.label("Name:");
                let name = ui.add(egui::TextEdit::singleline(&mut self.opts.name_mask).desired_width(f32::INFINITY));
                if first { name.request_focus(); }
                ui.end_row();
                ui.label("Extension:"); ui.add(egui::TextEdit::singleline(&mut self.opts.ext_mask).desired_width(f32::INFINITY)); ui.end_row();
                ui.label("Find:");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.opts.find).desired_width(220.0));
                    ui.label("Replace with:"); ui.add(egui::TextEdit::singleline(&mut self.opts.replace).desired_width(220.0));
                    ui.checkbox(&mut self.opts.find_case_sensitive, "Match case");
                    ui.checkbox(&mut self.opts.regex, "Regex").on_hover_text("Find is a regular expression; $1 in the replacement is its first group");
                });
                ui.end_row();
                ui.label("Case:");
                egui::ComboBox::from_id_salt("rcase").selected_text(CaseMode::ALL.iter().find(|c| c.0 == self.opts.case).map(|c| c.1).unwrap_or("")).show_ui(ui, |ui| {
                    for (m, n) in CaseMode::ALL { ui.selectable_value(&mut self.opts.case, m, n); }
                });
                ui.end_row();
                ui.label("Counter [C]:");
                ui.horizontal(|ui| {
                    ui.label("start"); ui.add(egui::DragValue::new(&mut self.opts.counter_start).range(0..=999_999_999));
                    ui.label("step"); ui.add(egui::DragValue::new(&mut self.opts.counter_step).range(0..=1_000_000));
                    ui.label("digits"); ui.add(egui::DragValue::new(&mut self.opts.counter_digits).range(1..=10));
                });
                ui.end_row();
            }));
            ui.label(egui::RichText::new("Tags: [N] name  [N2-5] chars 2 to 5  [N3,2] 2 chars from 3  [N-5-] last 5  [E] extension  [C] counter  [Y][M][D][h][m][s] modified date/time").small());
            ui.separator();
            let row_h = (size * 1.6).round();
            let h = (ui.available_height() - 44.0).max(120.0);
            let Preview { olds, news, problems, error, .. } = &self.preview;
            egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(h).show_rows(ui, row_h, olds.len(), |ui, range| {
                egui::Grid::new("rprev").num_columns(3).spacing([16.0, 2.0]).min_row_height(row_h).show(ui, |ui| {
                    for i in range {
                        ui.label(olds[i].to_string_lossy());
                        ui.label("→");
                        let changed = olds[i] != news[i];
                        let mut t = egui::RichText::new(news[i].to_string_lossy());
                        if problems[i].is_some() { t = t.color(ui.visuals().error_fg_color); } else if changed { t = t.strong(); }
                        ui.label(t);
                        if let Some(p) = &problems[i] { ui.colored_label(ui.visuals().error_fg_color, p); }
                        ui.end_row();
                    }
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                if crate::dialogs::default_pressed(ui, bad == 0 && error.is_none() && changes > 0, format!("Rename {changes} file(s)"), enter) {
                    apply = true;
                }
                if ui.button("Cancel").clicked() { out = Outcome::Close; }
                if self.edited.is_none() {
                    let b = ui.add_enabled(error.is_none(), egui::Button::new("Edit names..."));
                    edit = b.on_hover_text("Change the new names in your text editor").clicked();
                } else {
                    stop_edit = ui.button("Back to the masks").clicked();
                    ui.label("Save the list in your editor to see the names here.");
                }
                if let Some(e) = error { ui.colored_label(ui.visuals().error_fg_color, e); }
                if !self.note.is_empty() { ui.colored_label(ui.visuals().error_fg_color, &self.note); }
                if bad > 0 { ui.colored_label(ui.visuals().error_fg_color, format!("{bad} name(s) have problems")); }
            });
        });
        crate::dialogs::hold(ctx, &shown);
        // Enter in a field while there is nothing (valid) to rename: go on typing there
        if let (true, false, Some(id)) = (enter, apply, focused) {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        if edit {
            self.note.clear();
            out = self.start_edit();
        }
        if stop_edit {
            self.edited = None;
            self.update();
        }
        if apply {
            if let Some(pairs) = self.final_pairs() {
                out = Outcome::Apply(pairs);
            }
        }
        if esc {
            out = Outcome::Close;
        }
        out
    }
}
