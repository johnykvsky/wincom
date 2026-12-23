//! Multi-rename tool (Ctrl+M).
use eframe::egui::{self, Align2, Key};
use std::ffi::OsString;
use std::path::PathBuf;
use wincom_core::rename::{self, CaseMode, Item, Opts};

pub enum Outcome {
    None,
    Close,
    Apply(Vec<(OsString, String)>),
}

/// New names and their problems for one set of options. Checking looks at the disk, so it is cached.
struct Preview {
    opts: Opts,
    olds: Vec<String>,
    news: Vec<String>,
    problems: Vec<Option<String>>,
}

impl Preview {
    fn new(dir: &std::path::Path, items: &[Item], raws: &[OsString], opts: &Opts) -> Preview {
        let olds: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        let news: Vec<String> = items
            .iter()
            .enumerate()
            .map(|(k, it)| rename::new_name(it, k, opts))
            .collect();
        let problems = rename::check(dir, raws, &news);
        Preview {
            opts: opts.clone(),
            olds,
            news,
            problems,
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
    /// the names exactly as on disk (`items[i].name` is only displayable)
    raws: Vec<OsString>,
    opts: Opts,
    preview: Preview,
    fresh: bool,
}

impl RenameWin {
    pub fn new(dir: PathBuf, items: Vec<(Item, OsString)>) -> RenameWin {
        let (items, raws): (Vec<Item>, Vec<OsString>) = items.into_iter().unzip();
        let opts = Opts::default();
        let preview = Preview::new(&dir, &items, &raws, &opts);
        RenameWin {
            dir,
            items,
            raws,
            opts,
            preview,
            fresh: true,
        }
    }

    /// The renames to apply: `(name on disk, new name)`, after checking the disk again (files may have
    /// appeared since the preview was made). `None` while any new name has a problem.
    pub(crate) fn final_pairs(&mut self) -> Option<Vec<(OsString, String)>> {
        self.preview = Preview::new(&self.dir, &self.items, &self.raws, &self.opts);
        (self.preview.bad() == 0).then(|| {
            self.raws
                .iter()
                .cloned()
                .zip(self.preview.news.iter().cloned())
                .collect()
        })
    }

    #[cfg(test)]
    #[cfg_attr(target_os = "macos", allow(dead_code))] // used by a Linux-only (non-UTF-8 name) test
    pub(crate) fn set_name_mask(&mut self, m: &str) {
        self.opts.name_mask = m.into();
    }

    pub fn show(&mut self, ctx: &egui::Context, size: f32, enter: bool) -> Outcome {
        let mut out = Outcome::None;
        let esc = !self.fresh && ctx.input(|i| i.key_pressed(Key::Escape));
        let first = std::mem::take(&mut self.fresh);
        if self.preview.opts != self.opts {
            self.preview = Preview::new(&self.dir, &self.items, &self.raws, &self.opts);
        }
        let (changes, bad) = (self.preview.changes(), self.preview.bad());
        let mut apply = false;
        let focused = ctx.memory(|m| m.focused());
        let shown = egui::Window::new("Multi-Rename Tool").collapsible(false).default_size([820.0, 600.0]).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            egui::Grid::new("rform").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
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
            });
            ui.label(egui::RichText::new("Tags: [N] name  [N2-5] chars 2 to 5  [N3,2] 2 chars from 3  [E] extension  [C] counter  [Y][M][D][h][m][s] modified date/time").small());
            ui.separator();
            let row_h = (size * 1.6).round();
            let h = (ui.available_height() - 44.0).max(120.0);
            let Preview { olds, news, problems, .. } = &self.preview;
            egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(h).show_rows(ui, row_h, olds.len(), |ui, range| {
                egui::Grid::new("rprev").num_columns(3).spacing([16.0, 2.0]).min_row_height(row_h).show(ui, |ui| {
                    for i in range {
                        ui.label(&olds[i]);
                        ui.label("→");
                        let changed = olds[i] != news[i];
                        let mut t = egui::RichText::new(&news[i]);
                        if problems[i].is_some() { t = t.color(ui.visuals().error_fg_color); } else if changed { t = t.strong(); }
                        ui.label(t);
                        if let Some(p) = &problems[i] { ui.colored_label(ui.visuals().error_fg_color, p); }
                        ui.end_row();
                    }
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                if crate::dialogs::default_pressed(ui, bad == 0 && changes > 0, format!("Rename {changes} file(s)"), enter) {
                    apply = true;
                }
                if ui.button("Cancel").clicked() { out = Outcome::Close; }
                if bad > 0 { ui.colored_label(ui.visuals().error_fg_color, format!("{bad} name(s) have problems")); }
            });
        });
        crate::dialogs::hold(ctx, &shown);
        // Enter in a field while there is nothing (valid) to rename: go on typing there
        if let (true, false, Some(id)) = (enter, apply, focused) {
            ctx.memory_mut(|m| m.request_focus(id));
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
