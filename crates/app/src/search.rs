//! Find files dialog (Alt+F7).
use crate::dialogs::{default_button, default_pressed, hold};
use crate::theme;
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

/// The fields that get the focus: the mask at first, then the one to correct.
#[derive(PartialEq)]
enum Field {
    Root,
    Mask,
    Min,
    Max,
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
    /// focus this field in the next frame
    focus: Option<Field>,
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
            focus: Some(Field::Mask),
        }
    }

    fn start(&mut self) {
        self.stop();
        let root = PathBuf::from(self.root.trim());
        if !root.is_dir() {
            self.error = Some(format!("{}: not a directory", root.display()));
            self.focus = Some(Field::Root);
            return;
        }
        let (min, max) = (search::parse_size(&self.min), search::parse_size(&self.max));
        if (!self.min.trim().is_empty() && min.is_none())
            || (!self.max.trim().is_empty() && max.is_none())
        {
            self.error = Some("Size must look like 100, 10K, 1.5M or 2G".into());
            let bad_min = !self.min.trim().is_empty() && min.is_none();
            self.focus = Some(if bad_min { Field::Min } else { Field::Max });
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
    pub fn running(&self) -> bool {
        self.state.as_ref().is_some_and(|s| !s.done.load(Relaxed))
    }

    pub fn show(&mut self, ctx: &egui::Context, size: f32, enter: bool) -> Outcome {
        let mut out = Outcome::None;
        let (esc, up, down, f3) = if self.fresh {
            (false, false, false, false)
        } else {
            ctx.input(|i| {
                (
                    i.key_pressed(Key::Escape),
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::F3),
                )
            })
        };
        self.fresh = false;
        let focus = self.focus.take();
        let n = self
            .state
            .as_ref()
            .map(|s| s.results.lock().unwrap().len())
            .unwrap_or(0);
        let typing = ctx.memory(|m| m.focused().is_some());
        let shown = egui::Window::new("Find files")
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
                        let root = ui.add(
                            egui::TextEdit::singleline(&mut self.root).desired_width(f32::INFINITY),
                        );
                        if focus == Some(Field::Root) {
                            root.request_focus();
                        }
                        go |= root.lost_focus() && enter;
                        ui.end_row();
                        ui.label("File mask:");
                        let mask = egui::TextEdit::singleline(&mut self.mask)
                            .desired_width(f32::INFINITY)
                            .hint_text("*.rs;*.toml | target*")
                            .show(ui);
                        if focus == Some(Field::Mask) {
                            // ready to type a mask over the selected "*"
                            mask.response.request_focus();
                            let all = egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(self.mask.chars().count()),
                            );
                            let mut st = mask.state.clone();
                            st.cursor.set_char_range(Some(all));
                            st.store(ctx, mask.response.id);
                        }
                        go |= mask.response.lost_focus() && enter;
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
                            let min = egui::TextEdit::singleline(&mut self.min).desired_width(70.0);
                            let r = ui.add(min);
                            if focus == Some(Field::Min) {
                                r.request_focus();
                            }
                            go |= r.lost_focus() && enter;
                            ui.label("to");
                            let max = egui::TextEdit::singleline(&mut self.max).desired_width(70.0);
                            let r = ui.add(max);
                            if focus == Some(Field::Max) {
                                r.request_focus();
                            }
                            go |= r.lost_focus() && enter;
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
                    } else if n == 0 {
                        go |= default_pressed(ui, true, "Start search", enter);
                    } else {
                        go |= ui.button("Start search").clicked();
                    }
                    // with results, Enter outside the fields goes to the selected one (handled below)
                    let goto = if n > 0 {
                        default_button(ui, true, "Go to file")
                    } else {
                        ui.add_enabled(false, egui::Button::new("Go to file"))
                    };
                    if goto.clicked() {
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
                    ctx.request_repaint();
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
                        if resp.hovered() {
                            let tint = theme::row_hover(ui.visuals().text_color());
                            ui.painter().rect_filled(rect, 2.0, tint);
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
        hold(ctx, &shown);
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
