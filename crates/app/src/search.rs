//! Find files dialog (Alt+F7).
use eframe::egui::{self, Align2, Key, Sense, Vec2};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use wincom_core::search::{self, Params, State};

pub enum Outcome {
    None,
    Close,
    GoTo(PathBuf),
    View(PathBuf),
}

pub struct SearchWin {
    root: String,
    mask: String,
    text: String,
    case: bool,
    recursive: bool,
    hidden: bool,
    min: String,
    max: String,
    state: Option<Arc<State>>,
    sel: usize,
    error: Option<String>,
    scroll: bool,
    fresh: bool,
}

impl SearchWin {
    pub fn new(root: &Path, hidden: bool) -> SearchWin {
        SearchWin {
            root: root.display().to_string(),
            mask: "*".into(),
            text: String::new(),
            case: false,
            recursive: true,
            hidden,
            min: String::new(),
            max: String::new(),
            state: None,
            sel: 0,
            error: None,
            scroll: false,
            fresh: true,
        }
    }

    fn start(&mut self) {
        self.stop();
        let root = PathBuf::from(self.root.trim());
        if !root.is_dir() {
            self.error = Some(format!("{}: not a directory", root.display()));
            return;
        }
        let (min, max) = (search::parse_size(&self.min), search::parse_size(&self.max));
        if (!self.min.trim().is_empty() && min.is_none())
            || (!self.max.trim().is_empty() && max.is_none())
        {
            self.error = Some("Size must look like 100, 10K, 1.5M or 2G".into());
            return;
        }
        self.error = None;
        self.sel = 0;
        self.state = Some(search::spawn(Params {
            root,
            mask: self.mask.clone(),
            text: self.text.clone(),
            case_sensitive: self.case,
            recursive: self.recursive,
            hidden: self.hidden,
            min_size: min,
            max_size: max,
        }));
    }
    fn stop(&mut self) {
        if let Some(s) = &self.state {
            s.cancel.store(true, Relaxed);
        }
    }
    fn running(&self) -> bool {
        self.state.as_ref().is_some_and(|s| !s.done.load(Relaxed))
    }

    pub fn show(&mut self, ctx: &egui::Context, size: f32) -> Outcome {
        let mut out = Outcome::None;
        let (esc, enter, up, down, f3) = if self.fresh {
            (false, false, false, false, false)
        } else {
            ctx.input(|i| {
                (
                    i.key_pressed(Key::Escape),
                    i.key_pressed(Key::Enter),
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::F3),
                )
            })
        };
        self.fresh = false;
        let n = self
            .state
            .as_ref()
            .map(|s| s.results.lock().unwrap().len())
            .unwrap_or(0);
        let typing = ctx.memory(|m| m.focused().is_some());
        egui::Window::new("Find files")
            .collapsible(false)
            .default_size([780.0, 560.0])
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let mut go = false;
                egui::Grid::new("sform")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Search in:");
                        go |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.root)
                                    .desired_width(f32::INFINITY),
                            )
                            .lost_focus()
                            && enter;
                        ui.end_row();
                        ui.label("File mask:");
                        go |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.mask)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("*.rs;*.toml | target*"),
                            )
                            .lost_focus()
                            && enter;
                        ui.end_row();
                        ui.label("Text inside:");
                        go |= ui
                            .add(
                                egui::TextEdit::singleline(&mut self.text)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("optional"),
                            )
                            .lost_focus()
                            && enter;
                        ui.end_row();
                        ui.label("Size:");
                        ui.horizontal(|ui| {
                            ui.label("from");
                            ui.add(egui::TextEdit::singleline(&mut self.min).desired_width(70.0));
                            ui.label("to");
                            ui.add(egui::TextEdit::singleline(&mut self.max).desired_width(70.0));
                            ui.label("(e.g. 10K, 1.5M)");
                        });
                        ui.end_row();
                    });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.recursive, "Subfolders");
                    ui.checkbox(&mut self.hidden, "Hidden files");
                    ui.checkbox(&mut self.case, "Match case (text)");
                });
                ui.horizontal(|ui| {
                    if self.running() {
                        if ui.button("Stop").clicked() {
                            self.stop();
                        }
                    } else if ui.button("Start search").clicked() {
                        go = true;
                    }
                    if ui
                        .add_enabled(n > 0, egui::Button::new("Go to file"))
                        .clicked()
                    {
                        out = self.pick(false);
                    }
                    if ui
                        .add_enabled(n > 0, egui::Button::new("View (F3)"))
                        .clicked()
                    {
                        out = self.pick(true);
                    }
                    if ui.button("Close").clicked() {
                        out = Outcome::Close;
                    }
                });
                if go && !self.running() {
                    self.start();
                }
                if let Some(e) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                if let Some(s) = &self.state {
                    let cur = s.current.lock().unwrap().clone();
                    let st = if s.done.load(Relaxed) {
                        if s.cancel.load(Relaxed) {
                            "Stopped".to_string()
                        } else {
                            "Done".to_string()
                        }
                    } else {
                        format!("Searching {cur}")
                    };
                    ui.label(format!(
                        "{n} found, {} scanned — {st}",
                        s.scanned.load(Relaxed)
                    ));
                    if !s.done.load(Relaxed) {
                        ctx.request_repaint_after(std::time::Duration::from_millis(80));
                    }
                }
                ui.separator();
                // results
                let row_h = (size * 1.6).round();
                let h = ui.available_height().max(150.0);
                let root = PathBuf::from(self.root.trim());
                let mut sa = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(h);
                if self.scroll {
                    sa = sa.vertical_scroll_offset((self.sel as f32 * row_h - h / 2.0).max(0.0));
                    self.scroll = false;
                }
                sa.show_rows(ui, row_h, n, |ui, range| {
                    let Some(s) = &self.state else { return };
                    let rows: Vec<PathBuf> = s.results.lock().unwrap()[range.clone()].to_vec();
                    for (k, p) in rows.iter().enumerate() {
                        let i = range.start + k;
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), row_h),
                            Sense::click(),
                        );
                        if i == self.sel {
                            ui.painter()
                                .rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                        }
                        let rel = p.strip_prefix(&root).unwrap_or(p).display().to_string();
                        ui.painter_at(rect).text(
                            rect.left_center() + Vec2::new(8.0, 0.0),
                            Align2::LEFT_CENTER,
                            rel,
                            egui::FontId::proportional(size),
                            ui.visuals().text_color(),
                        );
                        if resp.clicked() {
                            self.sel = i;
                        }
                        if resp.double_clicked() {
                            self.sel = i;
                            out = self.pick(false);
                        }
                    }
                });
            });
        if !typing && n > 0 {
            if down {
                self.sel = (self.sel + 1).min(n - 1);
                self.scroll = true;
            }
            if up {
                self.sel = self.sel.saturating_sub(1);
                self.scroll = true;
            }
            if enter {
                out = self.pick(false);
            }
            if f3 {
                out = self.pick(true);
            }
        }
        if esc {
            if self.running() {
                self.stop();
            } else {
                out = Outcome::Close;
            }
        }
        if matches!(out, Outcome::Close | Outcome::GoTo(_)) {
            self.stop();
        }
        out
    }

    fn pick(&self, view: bool) -> Outcome {
        let Some(s) = &self.state else {
            return Outcome::None;
        };
        match s.results.lock().unwrap().get(self.sel).cloned() {
            Some(p) => {
                if view {
                    Outcome::View(p)
                } else {
                    Outcome::GoTo(p)
                }
            }
            None => Outcome::None,
        }
    }
}
