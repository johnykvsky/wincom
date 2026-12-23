use crate::keys;
use crate::theme::Pal;
use eframe::egui::{
    self, Align2, Color32, Event, FontId, Key, Rect, Sense, Vec2, ViewportBuilder, ViewportCommand,
    ViewportId,
};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use wincom_core::entry::format_size;
use wincom_core::viewer::{Doc, Encoding, Scan};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Text,
    Hex,
}

#[derive(Clone, Copy, PartialEq)]
enum Bar {
    None,
    Find,
    Goto,
}

#[derive(Clone, Copy, PartialEq)]
enum GotoKind {
    Line,
    Offset,
    Percent,
}

/// What a background scan found.
enum Found {
    /// a search: the match, and whether it was found only after wrapping around
    Match {
        hit: Option<u64>,
        wrapped: bool,
        len: u64,
        chars: usize,
    },
    /// "go to line": the line's offset, `None` past the last line
    Line(Option<u64>),
}

/// A search or "go to line" running on its own thread, so that huge files don't freeze the window.
struct Task {
    scan: Arc<Scan>,
    rx: mpsc::Receiver<Found>,
    size: u64,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.scan.cancel.store(true, Relaxed);
    }
}

/// `41 0A ff` -> bytes; `None` if the text is not a sequence of hex byte pairs.
fn hex_bytes(t: &str) -> Option<Vec<u8>> {
    let digits: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty()
        || !digits.len().is_multiple_of(2)
        || !digits.chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
        .collect()
}

pub struct ViewerWin {
    id: u64,
    path: PathBuf,
    doc: Result<Doc, String>,
    mode: Mode,
    wrap: bool,
    top: u64,
    hex_top: u64,
    hscroll: usize,
    acc: f32,
    cols: usize,
    rows: usize,
    last_end: u64,
    bar: Bar,
    find_text: String,
    match_case: bool,
    /// current match: (byte offset, length in bytes, length in characters)
    found: Option<(u64, u64, usize)>,
    goto_text: String,
    goto_kind: GotoKind,
    /// message shown in the bar ("Not found", "Search wrapped", ...)
    note: String,
    follow: bool,
    last_refresh: Instant,
    /// the text field of the open bar had keyboard focus in the previous frame
    bar_focus: bool,
    focus_bar: bool,
    task: Option<Task>,
    /// mouse selection as byte offsets (anchor, cursor); in hex mode both ends are bytes included
    sel: Option<(u64, u64)>,
    /// in hex mode, the selection was made in the hex column (copied as hex), not the ASCII one
    sel_hex: bool,
    /// in hex mode, the press became a drag (a plain click selects nothing)
    sel_moved: bool,
    /// the primary button went down on the text and is still held
    selecting: bool,
    /// text rows drawn in the last frame: (start, start of the next row of the same line)
    vis_rows: Vec<(u64, Option<u64>)>,
}

const SB_W: f32 = 14.0;
/// most bytes put on the clipboard by one copy
const MAX_COPY: u64 = 64 << 20;

impl ViewerWin {
    pub fn open(id: u64, path: PathBuf) -> ViewerWin {
        let doc = Doc::open(&path).map_err(|e| e.to_string());
        let mode = if doc.as_ref().is_ok_and(|d| d.binary) {
            Mode::Hex
        } else {
            Mode::Text
        };
        let top = doc.as_ref().map(|d| d.bom).unwrap_or(0);
        ViewerWin {
            id,
            path,
            doc,
            mode,
            wrap: false,
            top,
            hex_top: 0,
            hscroll: 0,
            acc: 0.0,
            cols: 80,
            rows: 30,
            last_end: 0,
            bar: Bar::None,
            find_text: String::new(),
            match_case: false,
            found: None,
            goto_text: String::new(),
            goto_kind: GotoKind::Line,
            note: String::new(),
            follow: false,
            last_refresh: Instant::now(),
            bar_focus: false,
            focus_bar: false,
            task: None,
            sel: None,
            sel_hex: false,
            sel_moved: false,
            selecting: false,
            vis_rows: Vec::new(),
        }
    }

    /// The selected byte range [start, end), if anything is selected.
    fn sel_range(&self) -> Option<(u64, u64)> {
        let (a, c) = self.sel?;
        let (s, e) = (a.min(c), a.max(c));
        if self.mode == Mode::Hex {
            (a != c || self.sel_moved).then_some((s, e + 1))
        } else {
            (s < e).then_some((s, e))
        }
    }

    fn select_all(&mut self) {
        let Ok(d) = &self.doc else { return };
        if d.size == 0 {
            return;
        }
        self.sel = Some(if self.mode == Mode::Hex {
            (0, d.size - 1)
        } else {
            (d.bom, d.size)
        });
        self.sel_hex = true;
        self.sel_moved = true;
    }

    /// Puts the selection on the clipboard: decoded text, or in the hex column `41 0A ...`.
    fn copy_selection(&mut self, ctx: &egui::Context) {
        let (Ok(d), Some((s, e))) = (&self.doc, self.sel_range()) else {
            return;
        };
        let text = if self.mode == Mode::Hex {
            let b = d.read_at(s, (e - s).min(MAX_COPY / 3) as usize);
            if self.sel_hex {
                b.iter()
                    .map(|v| format!("{v:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                b.iter()
                    .map(|&c| {
                        if (0x20..0x7f).contains(&c) {
                            c as char
                        } else {
                            '.'
                        }
                    })
                    .collect()
            }
        } else {
            d.text_range(s, e, MAX_COPY)
        };
        let cap = if self.mode == Mode::Hex {
            MAX_COPY / 3
        } else {
            MAX_COPY
        };
        self.note = if e - s > cap {
            format!("Copied only the first {}", format_size(cap))
        } else {
            String::new()
        };
        ctx.copy_text(text);
    }

    fn scroll_rows(&mut self, n: isize) {
        if n < 0 {
            self.follow = false;
        }
        let Ok(d) = &self.doc else { return };
        match self.mode {
            Mode::Hex => {
                let max = d.size.saturating_sub(1) & !15;
                self.hex_top = (self.hex_top as i64 + n as i64 * 16).clamp(0, max as i64) as u64;
            }
            Mode::Text => {
                for _ in 0..n.unsigned_abs() {
                    self.top = if n > 0 {
                        d.advance(self.top, self.cols, self.wrap)
                    } else {
                        d.retreat(self.top, self.cols, self.wrap)
                    };
                }
            }
        }
    }

    fn goto_fraction(&mut self, f: f64) {
        self.follow = false;
        let Ok(d) = &self.doc else { return };
        let pos = ((d.size as f64 * f.clamp(0.0, 1.0)) as u64).min(d.size.saturating_sub(1));
        match self.mode {
            Mode::Hex => self.hex_top = pos & !15,
            Mode::Text => {
                let u = d.unit();
                self.top = d.line_start_of((pos / u * u).max(d.bom) + 1).max(d.bom);
            }
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if m == self.mode {
            return;
        }
        self.sel = None;
        if let Ok(d) = &self.doc {
            match m {
                Mode::Hex => self.hex_top = self.top & !15,
                Mode::Text => {
                    self.top = if self.hex_top <= d.bom {
                        d.bom
                    } else {
                        d.line_start_of(self.hex_top + 1)
                    }
                }
            }
        }
        self.mode = m;
    }

    fn end(&mut self) {
        let Ok(d) = &self.doc else { return };
        match self.mode {
            Mode::Hex => {
                self.hex_top = (d.size.saturating_sub(1) & !15)
                    .saturating_sub(16 * (self.rows as u64).saturating_sub(1))
            }
            Mode::Text => {
                self.top = d.size;
                for _ in 0..self.rows {
                    self.top = d.retreat(self.top, self.cols, self.wrap);
                }
            }
        }
    }

    fn home(&mut self) {
        self.follow = false;
        self.hex_top = 0;
        self.top = self.doc.as_ref().map(|d| d.bom).unwrap_or(0);
    }

    /// Puts byte offset `pos` a few rows below the top of the view.
    fn reveal(&mut self, pos: u64) {
        self.follow = false;
        let Ok(d) = &self.doc else { return };
        match self.mode {
            Mode::Hex => self.hex_top = (pos & !15).saturating_sub(16 * 3),
            Mode::Text => {
                let ls = d.line_start_of((pos + 1).min(d.size)).max(d.bom);
                let lay = d.layout_line(ls, self.cols, self.wrap, 0);
                self.top = lay
                    .rows
                    .iter()
                    .rposition(|r| r.start <= pos)
                    .map(|i| lay.rows[i].start)
                    .unwrap_or(ls);
                for _ in 0..3 {
                    self.top = d.retreat(self.top, self.cols, self.wrap);
                }
            }
        }
    }

    /// The bytes to search for, and whether case may be ignored (never for bytes typed as hex).
    fn needle(&self) -> Option<(Vec<u8>, bool)> {
        let d = self.doc.as_ref().ok()?;
        let ci = !self.match_case;
        if self.mode == Mode::Hex {
            return Some(match hex_bytes(&self.find_text) {
                Some(b) => (b, false),
                None => (self.find_text.as_bytes().to_vec(), ci),
            });
        }
        d.encode_needle(&self.find_text).map(|b| (b, ci))
    }

    /// Runs `work` on a thread. Quick results are applied at once, slow ones by `poll_task`.
    fn start_task(&mut self, work: impl FnOnce(Doc, &Scan) -> Found + Send + 'static) {
        self.task = None; // cancels the previous one
        let Ok(d) = &self.doc else { return };
        let (doc, size) = match d.try_clone() {
            Ok(c) => (c, d.size),
            Err(e) => {
                self.note = e.to_string();
                return;
            }
        };
        let scan = Arc::new(Scan::default());
        let (tx, rx) = mpsc::channel();
        let s2 = scan.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(doc, &s2));
        });
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(f) => self.finish(f),
            Err(_) => self.task = Some(Task { scan, rx, size }),
        }
    }

    fn poll_task(&mut self, ctx: &egui::Context) {
        let Some(t) = &self.task else { return };
        match t.rx.try_recv() {
            Ok(f) => {
                self.task = None;
                self.finish(f);
            }
            Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(50)),
            Err(mpsc::TryRecvError::Disconnected) => self.task = None,
        }
    }

    fn finish(&mut self, f: Found) {
        match f {
            Found::Match {
                hit: Some(p),
                wrapped,
                len,
                chars,
            } => {
                self.note = if wrapped {
                    "Search wrapped".into()
                } else {
                    String::new()
                };
                self.found = Some((p, len, chars));
                self.reveal(p);
            }
            Found::Match { hit: None, .. } => {
                self.found = None;
                self.note = "Not found".into();
            }
            Found::Line(line) => {
                let Ok(d) = &self.doc else { return };
                self.note.clear();
                let pos = line.unwrap_or_else(|| d.size.saturating_sub(1));
                self.jump(pos);
                if line.is_none() {
                    self.note = "Past the last line - jumped to the end".into();
                } else {
                    self.bar = Bar::None;
                    self.bar_focus = false;
                }
            }
        }
    }

    /// Finds the next/previous match, starting from the current one (or the top of the view).
    fn find(&mut self, forward: bool) {
        self.note.clear();
        if self.find_text.is_empty() {
            return;
        }
        let Some((needle, ci)) = self.needle() else {
            self.note = "Text cannot be represented in this encoding".into();
            return;
        };
        let Ok(d) = &self.doc else { return };
        let view_top = if self.mode == Mode::Hex {
            self.hex_top
        } else {
            self.top
        };
        let from = match (self.found, forward) {
            (Some((p, _, _)), true) => p + d.unit(),
            (Some((p, _, _)), false) => p,
            (None, true) => view_top,
            (None, false) => (self.last_end).max(view_top),
        };
        let chars = if self.mode == Mode::Hex {
            needle.len()
        } else {
            self.find_text.chars().count()
        };
        self.start_task(move |d, scan| {
            let mut hit = d.find(&needle, from, forward, ci, scan);
            let mut wrapped = false;
            if hit.is_none() {
                // wrap around
                hit = if forward {
                    d.find(&needle, 0, true, ci, scan)
                } else {
                    d.find(&needle, d.size, false, ci, scan)
                };
                wrapped = hit.is_some();
            }
            Found::Match {
                hit,
                wrapped,
                len: needle.len() as u64,
                chars,
            }
        });
    }

    /// Scrolls so that the line containing byte offset `pos` is at the top.
    fn jump(&mut self, pos: u64) {
        let Ok(d) = &self.doc else { return };
        self.found = None;
        self.follow = false;
        match self.mode {
            Mode::Hex => self.hex_top = pos & !15,
            Mode::Text => self.top = d.line_start_of((pos + 1).min(d.size)).max(d.bom),
        }
    }

    fn goto(&mut self) {
        self.note.clear();
        let t = self.goto_text.trim().trim_end_matches('%').trim();
        let num = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            u64::from_str_radix(h, 16).ok()
        } else {
            t.parse::<u64>().ok()
        };
        let Some(n) = num else {
            self.note = "Enter a number (0x... for hex)".into();
            return;
        };
        let Ok(d) = &self.doc else { return };
        let pos = match self.goto_kind {
            GotoKind::Line => {
                return self.start_task(move |d, scan| Found::Line(d.offset_of_line(n, scan)))
            }
            GotoKind::Offset => n.min(d.size.saturating_sub(1)),
            GotoKind::Percent => (d.size as f64 * (n.min(100) as f64 / 100.0)) as u64,
        };
        self.task = None;
        self.jump(pos);
        self.bar = Bar::None;
    }

    fn set_encoding(&mut self, enc: Encoding) {
        self.task = None;
        let Ok(d) = &mut self.doc else { return };
        d.set_encoding(enc);
        d.binary = false;
        self.sel = None;
        self.top = d.line_start_of((self.top + 1).min(d.size)).max(d.bom);
        self.hscroll = 0;
        self.found = None;
        self.mode = Mode::Text;
    }

    fn cycle_encoding(&mut self) {
        let Ok(d) = &self.doc else { return };
        let i = Encoding::ALL.iter().position(|e| *e == d.enc).unwrap_or(0);
        self.set_encoding(Encoding::ALL[(i + 1) % Encoding::ALL.len()]);
    }

    fn open_bar(&mut self, b: Bar) {
        self.bar = b;
        self.focus_bar = true;
        self.note.clear();
        if b == Bar::Goto {
            self.goto_kind = if self.mode == Mode::Hex {
                GotoKind::Offset
            } else {
                GotoKind::Line
            };
            self.goto_text.clear();
        }
    }

    /// Tail -f: re-read the size and stay at the end while the file grows.
    fn follow_tick(&mut self, ctx: &egui::Context) {
        if !self.follow {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        if self.last_refresh.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.last_refresh = Instant::now();
        let Ok(d) = &mut self.doc else { return };
        let old = d.size;
        if d.refresh() {
            if d.size < old {
                self.top = d.bom;
                self.hex_top = 0;
                self.found = None;
                self.sel = None;
            } // truncated / rotated
            self.end();
        }
    }

    /// Shows the viewer window; returns true when it was closed.
    pub fn show(&mut self, ctx: &egui::Context, pal: &Pal, size: f32) -> bool {
        let mut closed = false;
        let title = format!(
            "{} - Viewer",
            self.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        let builder = ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([960.0, 720.0])
            .with_app_id("wincom");
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of(("viewer", self.id)),
            builder,
            |ui, _| {
                let ctx = ui.ctx().clone();
                if self.bar == Bar::None {
                    ctx.memory_mut(|m| m.stop_text_input());
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    closed = true;
                }
                self.follow_tick(&ctx);
                self.poll_task(&ctx);
                self.input(&ctx, &mut closed);
                if closed {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }

                egui::Panel::top("vmenu").show(ui, |ui| {
                    egui::MenuBar::new().ui(ui, |ui| {
                        ui.menu_button("File", |ui| {
                            if ui.button("Close   Esc").clicked() {
                                closed = true;
                                ui.close();
                            }
                        });
                        ui.menu_button("View", |ui| {
                            if ui
                                .selectable_label(self.mode == Mode::Text, "Show as text   1")
                                .clicked()
                            {
                                self.set_mode(Mode::Text);
                                ui.close();
                            }
                            if ui
                                .selectable_label(self.mode == Mode::Hex, "Show as hex   3")
                                .clicked()
                            {
                                self.set_mode(Mode::Hex);
                                ui.close();
                            }
                            ui.separator();
                            if ui.checkbox(&mut self.wrap, "Word wrap   4").clicked() {
                                self.hscroll = 0;
                                ui.close();
                            }
                            if ui
                                .checkbox(&mut self.follow, "Follow (tail -f)   F")
                                .clicked()
                            {
                                if self.follow {
                                    self.end();
                                }
                                ui.close();
                            }
                        });
                        ui.menu_button("Search", |ui| {
                            if ui
                                .button(format!(
                                    "Find...   {} / F3 / F7",
                                    keys::display_combo("Ctrl+F")
                                ))
                                .clicked()
                            {
                                self.open_bar(Bar::Find);
                                ui.close();
                            }
                            if ui.button("Find next   Enter / F3").clicked() {
                                self.find(true);
                                ui.close();
                            }
                            if ui
                                .button(format!(
                                    "Find previous   {} / {}",
                                    keys::display_combo("Shift+Enter"),
                                    keys::display_combo("Shift+F3")
                                ))
                                .clicked()
                            {
                                self.find(false);
                                ui.close();
                            }
                            ui.separator();
                            if ui
                                .button(format!("Go to...   {}", keys::display_combo("Ctrl+G")))
                                .clicked()
                            {
                                self.open_bar(Bar::Goto);
                                ui.close();
                            }
                        });
                        let cur = self.doc.as_ref().map(|d| d.enc).unwrap_or(Encoding::Utf8);
                        let mut pick = None;
                        ui.menu_button("Encoding", |ui| {
                            for e in Encoding::ALL {
                                if ui.selectable_label(cur == e, e.label()).clicked() {
                                    pick = Some(e);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            ui.label("E = next encoding");
                        });
                        if let Some(e) = pick {
                            self.set_encoding(e);
                        }
                    });
                });
                egui::Panel::bottom("vstatus").show(ui, |ui| {
                    ui.horizontal(|ui| match &self.doc {
                        Ok(d) => {
                            let pos = if self.mode == Mode::Hex {
                                self.hex_top
                            } else {
                                self.top
                            };
                            let pct = if d.size == 0 {
                                100
                            } else {
                                ((self.last_end.max(pos) as f64 / d.size as f64) * 100.0).min(100.0)
                                    as u32
                            };
                            let enc = if d.binary {
                                "binary".to_string()
                            } else {
                                d.enc.label().to_string()
                            };
                            ui.label(
                                format!(
                                    "{enc}   |   {}   |   {pct}%   |   {}{}",
                                    format_size(d.size).replace(".0", ""),
                                    if self.mode == Mode::Hex {
                                        "Hex"
                                    } else {
                                        "Text"
                                    },
                                    if self.wrap && self.mode == Mode::Text {
                                        ", wrap"
                                    } else {
                                        ""
                                    }
                                ) + if self.follow { "   |   following" } else { "" },
                            );
                        }
                        Err(_) => {
                            ui.label("-");
                        }
                    });
                });
                if let Some(t) = &self.task {
                    // a rough figure: a search that wraps around reads parts of the file twice
                    let frac = (t.scan.done.load(Relaxed) as f32 / t.size.max(1) as f32).min(1.0);
                    let mut cancel = false;
                    egui::Panel::bottom("vtask").show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(260.0)
                                    .text("Searching..."),
                            );
                            cancel = ui.button("Cancel (Esc)").clicked();
                        });
                    });
                    if cancel {
                        self.task = None;
                    }
                }
                if self.bar != Bar::None {
                    egui::Panel::bottom("vbar").show(ui, |ui| self.bar_ui(ui));
                }
                egui::CentralPanel::default().show(ui, |ui| self.draw(ui, pal, size));
            },
        );
        closed
    }

    fn bar_ui(&mut self, ui: &mut egui::Ui) {
        let mut act: Option<bool> = None; // Some(forward) = search
        let mut go = false;
        let mut close = false;
        let focus = std::mem::take(&mut self.focus_bar);
        ui.horizontal(|ui| {
            match self.bar {
                Bar::Find => {
                    ui.label(if self.mode == Mode::Hex {
                        "Find (hex bytes or text):"
                    } else {
                        "Find:"
                    });
                    let r = ui
                        .add(egui::TextEdit::singleline(&mut self.find_text).desired_width(280.0));
                    if focus {
                        r.request_focus();
                    }
                    self.bar_focus = r.has_focus();
                    if r.changed() {
                        self.found = None;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        act = Some(!ui.input(|i| i.modifiers.shift));
                        r.request_focus();
                    }
                    if ui.button("Prev").clicked() {
                        act = Some(false);
                    }
                    if ui.button("Next").clicked() {
                        act = Some(true);
                    }
                    ui.checkbox(&mut self.match_case, "Match case");
                }
                Bar::Goto => {
                    ui.label("Go to:");
                    ui.radio_value(&mut self.goto_kind, GotoKind::Line, "line");
                    ui.radio_value(&mut self.goto_kind, GotoKind::Offset, "offset");
                    ui.radio_value(&mut self.goto_kind, GotoKind::Percent, "%");
                    let r = ui
                        .add(egui::TextEdit::singleline(&mut self.goto_text).desired_width(140.0));
                    if focus {
                        r.request_focus();
                    }
                    self.bar_focus = r.has_focus();
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        go = true;
                    }
                    if ui.button("Go").clicked() {
                        go = true;
                    }
                }
                Bar::None => {}
            }
            if !self.note.is_empty() {
                ui.label(egui::RichText::new(&self.note).weak());
            }
            if ui.button("Close").clicked() {
                close = true;
            }
        });
        if let Some(f) = act {
            self.find(f);
        }
        if go {
            self.goto();
        }
        if close {
            self.bar = Bar::None;
            self.bar_focus = false;
        }
    }

    fn input(&mut self, ctx: &egui::Context, closed: &mut bool) {
        let (events, scroll) = ctx.input(|i| (i.events.clone(), i.smooth_scroll_delta));
        let page = self.rows.saturating_sub(1).max(1) as isize;
        for ev in events {
            if ev == Event::Copy && !self.bar_focus {
                self.copy_selection(ctx);
                continue;
            }
            let Event::Key {
                key,
                pressed: true,
                modifiers: m,
                ..
            } = ev
            else {
                continue;
            };
            if m.command && key == Key::F || key == Key::F7 {
                self.open_bar(Bar::Find);
                continue;
            }
            // F3 opens the find bar; once there is text in it, it goes to the next match
            if key == Key::F3 {
                if self.bar == Bar::Find && !self.find_text.is_empty() {
                    self.find(!m.shift);
                } else {
                    self.open_bar(Bar::Find);
                }
                continue;
            }
            if m.command && key == Key::G {
                self.open_bar(Bar::Goto);
                continue;
            }
            if key == Key::Escape && self.task.is_some() {
                self.task = None;
                continue;
            }
            if key == Key::Escape && self.bar != Bar::None {
                self.bar = Bar::None;
                self.bar_focus = false;
                continue;
            }
            if self.bar_focus {
                continue;
            } // typing in the find / go-to field
            match key {
                Key::A if m.command => self.select_all(),
                Key::Enter if self.bar == Bar::Find || self.found.is_some() => self.find(!m.shift),
                Key::F => {
                    self.follow = {
                        let f = !self.follow;
                        if f {
                            self.end();
                        }
                        f
                    }
                }
                Key::E => self.cycle_encoding(),
                Key::Escape | Key::Q | Key::F10 => *closed = true,
                Key::Num1 => self.set_mode(Mode::Text),
                Key::Num3 => self.set_mode(Mode::Hex),
                Key::Num4 => {
                    self.wrap = !self.wrap;
                    self.hscroll = 0;
                }
                Key::ArrowUp => self.scroll_rows(-1),
                Key::ArrowDown => self.scroll_rows(1),
                Key::PageUp | Key::Backspace => self.scroll_rows(-page),
                Key::PageDown | Key::Space => self.scroll_rows(page),
                Key::Home => {
                    if m.command || self.wrap || self.mode == Mode::Hex || self.hscroll == 0 {
                        self.home()
                    } else {
                        self.hscroll = 0
                    }
                }
                Key::End => self.end(),
                Key::ArrowLeft => {
                    self.hscroll = self.hscroll.saturating_sub(if m.command { 20 } else { 4 })
                }
                Key::ArrowRight if !self.wrap && self.mode == Mode::Text => {
                    self.hscroll += if m.command { 20 } else { 4 }
                }
                _ => {}
            }
        }
        // mouse wheel: 3 rows per ~notch; shift+wheel scrolls horizontally
        if scroll.y != 0.0 {
            self.acc += scroll.y;
            let step = 18.0;
            let n = (self.acc / step).trunc();
            if n != 0.0 {
                self.acc -= n * step;
                self.scroll_rows(-n as isize);
            }
        }
        if scroll.x != 0.0 && !self.wrap && self.mode == Mode::Text {
            self.hscroll = (self.hscroll as i64 - (scroll.x / 6.0) as i64).max(0) as usize;
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui, pal: &Pal, size: f32) {
        let doc = match &self.doc {
            Ok(d) => d,
            Err(e) => {
                ui.colored_label(pal.error, format!("Cannot open file: {e}"));
                return;
            }
        };
        let font = FontId::monospace(size);
        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 0.0, pal.list_bg);
        let cw = ui
            .painter()
            .layout_no_wrap("0".into(), font.clone(), Color32::WHITE)
            .size()
            .x;
        let rh = (size * 1.5).round();
        let (pad, text_w) = (10.0, rect.width() - SB_W - 20.0);
        self.cols = ((text_w / cw) as usize).max(1);
        self.rows = ((rect.height() / rh) as usize).max(1);
        let track_left = rect.right() - SB_W;

        // mouse selection (hit-tested against the rows drawn in the previous frame)
        let (pressed, down, shift, ptr) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.modifiers.shift,
                i.pointer.interact_pos(),
            )
        });
        let mut autoscroll = 0isize;
        if pressed && resp.hovered() {
            if let Some(pt) = ptr.filter(|p| p.x < track_left - 4.0) {
                let extend = shift && self.sel.is_some();
                if !extend {
                    self.sel_hex = (pt.x - rect.left() - pad) / cw < 59.5;
                }
                let o = self.hit(doc, pt, rect, cw, rh);
                self.sel = match self.sel {
                    Some((a, _)) if extend => Some((a, o)),
                    _ => Some((o, o)),
                };
                self.sel_moved = extend;
                self.selecting = true;
            }
        } else if self.selecting {
            match ptr.filter(|_| down) {
                Some(pt) => {
                    let o = self.hit(doc, pt, rect, cw, rh);
                    if let Some((a, c)) = &mut self.sel {
                        *c = o;
                        self.sel_moved |= *a != o;
                    }
                    if pt.y < rect.top() {
                        autoscroll = -1;
                    } else if pt.y > rect.bottom() {
                        autoscroll = 1;
                    }
                }
                None => self.selecting = false,
            }
        }
        let sel = self.sel_range();
        let sel_bg = ui.visuals().selection.bg_fill;
        let mut drawn = Vec::new();
        let mut y = rect.top() + 2.0;

        if self.mode == Mode::Hex {
            let mut off = self.hex_top;
            for _ in 0..self.rows {
                let b = doc.read_at(off, 16);
                if b.is_empty() {
                    break;
                }
                let mut hex = String::new();
                for i in 0..16 {
                    if i == 8 {
                        hex.push(' ');
                    }
                    match b.get(i) {
                        Some(v) => hex += &format!("{v:02X} "),
                        None => hex += "   ",
                    }
                }
                let asc: String = b
                    .iter()
                    .map(|&c| {
                        if (0x20..0x7f).contains(&c) {
                            c as char
                        } else {
                            '.'
                        }
                    })
                    .collect();
                for i in 0..b.len() {
                    let o = off + i as u64;
                    let in_found = self.found.is_some_and(|(fs, fl, _)| o >= fs && o < fs + fl);
                    let in_sel = sel.is_some_and(|(s, e)| o >= s && o < e);
                    if !in_found && !in_sel {
                        continue;
                    }
                    // a selected byte is joined to the next selected one in the hex column
                    let joined =
                        in_sel && i != 7 && i + 1 < b.len() && sel.is_some_and(|(_, e)| o + 1 < e);
                    let hex_w = if joined { 3.0 } else { 2.0 };
                    for (col, w) in [(10 + i * 3 + usize::from(i >= 8), hex_w), (60 + i, 1.0f32)] {
                        p.rect_filled(
                            Rect::from_min_size(
                                egui::pos2(rect.left() + pad + col as f32 * cw, y),
                                Vec2::new(w * cw, rh),
                            ),
                            if in_found { 2.0 } else { 0.0 },
                            if in_found {
                                pal.cursor_bg.gamma_multiply(0.85)
                            } else {
                                sel_bg
                            },
                        );
                    }
                }
                p.text(
                    egui::pos2(rect.left() + pad, y),
                    Align2::LEFT_TOP,
                    format!("{off:08X}  {hex} {asc}"),
                    font.clone(),
                    pal.text,
                );
                off += 16;
                y += rh;
            }
            self.last_end = off;
        } else if doc.size > 0 {
            if self.top >= doc.size {
                self.top = doc.bom;
            }
            let ls = doc.line_start_of(self.top);
            let mut lay = doc.layout_line(ls, self.cols, self.wrap, self.hscroll);
            let mut idx = lay
                .rows
                .iter()
                .rposition(|r| r.start <= self.top)
                .unwrap_or(0);
            self.top = lay.rows[idx].start;
            let mut shown = 0;
            'lines: loop {
                for (ri, r) in lay.rows.iter().enumerate().skip(idx) {
                    let next_in_line = lay.rows.get(ri + 1).map(|n| n.start);
                    drawn.push((r.start, next_in_line));
                    if let Some((s, e)) = sel {
                        let row_end = next_in_line.unwrap_or(lay.next);
                        if s < row_end.max(r.start + 1) && e > r.start {
                            let content_end =
                                next_in_line.unwrap_or_else(|| doc.line_end(r.start).0);
                            let hs = if self.wrap { 0 } else { self.hscroll as i64 };
                            let col = |o: u64| {
                                doc.column_at(r.start, o.clamp(r.start, content_end)) as i64 - hs
                            };
                            let c0 = col(s);
                            // a selected line break shows as one more cell
                            let c1 = col(e) + i64::from(next_in_line.is_none() && e > content_end);
                            let lim = self.cols as i64 + 1;
                            let (a, b) = (c0.clamp(0, lim) as f32, c1.clamp(0, lim) as f32);
                            if b > a {
                                p.rect_filled(
                                    Rect::from_min_size(
                                        egui::pos2(rect.left() + pad + a * cw, y),
                                        Vec2::new((b - a) * cw, rh),
                                    ),
                                    0.0,
                                    sel_bg,
                                );
                            }
                        }
                    }
                    if let Some((fs, _, nch)) = self.found {
                        let row_end = lay.rows.get(ri + 1).map(|n| n.start).unwrap_or(lay.next);
                        if fs >= r.start && fs < row_end {
                            let c0 = doc.column_at(r.start, fs) as i64
                                - if self.wrap { 0 } else { self.hscroll as i64 };
                            let c1 = c0 + nch as i64;
                            let (a, b) = (c0.max(0) as f32, c1.max(0) as f32);
                            if b > a {
                                p.rect_filled(
                                    Rect::from_min_size(
                                        egui::pos2(rect.left() + pad + a * cw, y),
                                        Vec2::new((b - a) * cw, rh),
                                    ),
                                    2.0,
                                    pal.cursor_bg.gamma_multiply(0.85),
                                );
                            }
                        }
                    }
                    p.text(
                        egui::pos2(rect.left() + pad, y),
                        Align2::LEFT_TOP,
                        &r.text,
                        font.clone(),
                        pal.text,
                    );
                    y += rh;
                    shown += 1;
                    if shown >= self.rows {
                        break 'lines;
                    }
                }
                self.last_end = lay.next;
                if lay.next >= doc.size {
                    break;
                }
                lay = doc.layout_line(lay.next, self.cols, self.wrap, self.hscroll);
                idx = 0;
            }
            self.last_end = if shown >= self.rows {
                lay.next
            } else {
                doc.size
            };
        }

        // scrollbar
        let track = Rect::from_min_max(
            egui::pos2(rect.right() - SB_W, rect.top()),
            rect.right_bottom(),
        );
        p.rect_filled(track, 0.0, pal.header_bg);
        let sz = doc.size.max(1) as f64;
        let pos = if self.mode == Mode::Hex {
            self.hex_top
        } else {
            self.top
        } as f64;
        let vis = (((self.last_end as f64 - pos) / sz).clamp(0.0, 1.0) as f32).max(0.02);
        let th = (vis * track.height()).max(24.0).min(track.height());
        let ty = track.top() + (pos / sz) as f32 * (track.height() - th);
        let thumb = Rect::from_min_size(
            egui::pos2(track.left() + 2.0, ty),
            Vec2::new(SB_W - 4.0, th),
        );
        p.rect_filled(thumb, 3.0, pal.path_inactive_bg);
        self.vis_rows = drawn;

        let (mut want_copy, mut want_all) = (false, false);
        resp.context_menu(|ui| {
            if ui
                .add_enabled(
                    sel.is_some(),
                    egui::Button::new("Copy to clipboard")
                        .shortcut_text(keys::display_combo("Ctrl+C")),
                )
                .clicked()
            {
                want_copy = true;
                ui.close();
            }
            if ui
                .add(egui::Button::new("Select all").shortcut_text(keys::display_combo("Ctrl+A")))
                .clicked()
            {
                want_all = true;
                ui.close();
            }
        });
        if !self.selecting && (resp.dragged() || resp.clicked()) {
            if let Some(pt) = resp.interact_pointer_pos() {
                if pt.x >= track.left() - 4.0 {
                    self.goto_fraction(
                        ((pt.y - track.top() - th / 2.0) / (track.height() - th).max(1.0)) as f64,
                    );
                }
            }
        }
        if autoscroll != 0 {
            self.scroll_rows(autoscroll);
            ui.ctx().request_repaint();
        }
        if want_all {
            self.select_all();
        }
        if want_copy {
            self.copy_selection(ui.ctx());
        }
    }

    /// The byte offset under `pt`: in text mode the character boundary nearest to it, in hex mode the
    /// byte in the column the selection started in. Points outside the text are clamped to it.
    fn hit(&self, doc: &Doc, pt: egui::Pos2, rect: Rect, cw: f32, rh: f32) -> u64 {
        let row = ((pt.y - rect.top() - 2.0) / rh).floor();
        let x = (pt.x - rect.left() - 10.0) / cw;
        if self.mode == Mode::Hex {
            let row = row.clamp(0.0, self.rows.saturating_sub(1) as f32) as u64;
            let col = x.floor() as i64;
            let i = if self.sel_hex {
                let rel = col - 10;
                (if rel >= 24 { rel - 1 } else { rel }).div_euclid(3)
            } else {
                col - 60
            };
            let o = self.hex_top + row * 16 + i.clamp(0, 15) as u64;
            return o.min(doc.size.saturating_sub(1));
        }
        let Some(last) = self.vis_rows.len().checked_sub(1) else {
            return doc.bom;
        };
        let hs = if self.wrap { 0 } else { self.hscroll };
        let (r, col) = if row < 0.0 {
            (0, 0)
        } else if row as usize > last {
            (last, usize::MAX)
        } else {
            (row as usize, x.round().max(0.0) as usize + hs)
        };
        let (start, next) = self.vis_rows[r];
        let end = next.unwrap_or_else(|| doc.line_end(start).0);
        doc.offset_at_column(start, end, col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_hex_bytes_match_exactly() {
        let p = std::env::temp_dir().join(format!("wincom_hex_{}", std::process::id()));
        std::fs::write(&p, "a A").unwrap();
        let mut v = ViewerWin::open(1, p.clone());
        v.mode = Mode::Hex;
        v.find_text = "41".into(); // 'A'
        assert_eq!(
            v.needle(),
            Some((vec![0x41], false)),
            "case is never ignored for hex bytes"
        );
        v.find_text = "xyz".into(); // not hex: searched as text
        assert_eq!(v.needle(), Some((b"xyz".to_vec(), true)));
        std::fs::remove_file(p).unwrap();
    }
}
