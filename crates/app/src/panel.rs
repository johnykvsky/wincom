use crate::theme::Pal;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use wincom_core::config::PanelView;
use wincom_core::drives::{self, Drive};
use wincom_core::entry::{self, Entry, Sort, SortKey};
use wincom_core::sizes::{self, SizeJob};

/// The marked names. Remembers that it was touched, so that totals are only recomputed then.
#[derive(Default)]
pub struct Selection {
    names: HashSet<String>,
    changed: bool,
}

impl std::ops::Deref for Selection {
    type Target = HashSet<String>;
    fn deref(&self) -> &HashSet<String> {
        &self.names
    }
}
impl std::ops::DerefMut for Selection {
    fn deref_mut(&mut self) -> &mut HashSet<String> {
        self.changed = true;
        &mut self.names
    }
}
impl FromIterator<String> for Selection {
    fn from_iter<I: IntoIterator<Item = String>>(it: I) -> Selection {
        Selection {
            names: it.into_iter().collect(),
            changed: true,
        }
    }
}

/// Counts and sizes shown under a panel: all entries, and the selected ones.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Totals {
    files: usize,
    dirs: usize,
    size: u64,
    sel_files: usize,
    sel_dirs: usize,
    sel_size: u64,
}

pub struct Tab {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub cursor: usize,
    pub selected: Selection,
    /// cached for the status line; `None` = recompute
    totals: Option<Totals>,
    pub sort: Sort,
    pub mtime: Option<SystemTime>,
    pub error: Option<String>,
    pub space: Option<(u64, u64)>,
    pub want_scroll: bool,
    pub offset: f32,
    pub view_h: f32,
    pub page_rows: usize,
    /// background folder-size calculations, by entry name
    pub size_jobs: HashMap<String, Arc<SizeJob>>,
    /// directory load running on a worker thread (big folders): receiver + the name to put the cursor on
    pub loading: Option<(std::sync::mpsc::Receiver<Loaded>, Option<String>)>,
    /// the folder changed while it was loading: load it once more afterwards
    stale: bool,
}

/// How long the UI waits for a folder before showing "Loading...".
pub const QUICK_LOAD: Duration = Duration::from_millis(30);

pub struct Loaded {
    path: PathBuf,
    res: Result<Vec<Entry>, String>,
    mtime: Option<SystemTime>,
    space: Option<(u64, u64)>,
}

impl Tab {
    pub fn new(path: PathBuf, show_hidden: bool, sort: Sort) -> Tab {
        let mut t = Tab {
            path,
            entries: vec![],
            cursor: 0,
            selected: Selection::default(),
            totals: None,
            sort,
            mtime: None,
            error: None,
            space: None,
            want_scroll: true,
            offset: 0.0,
            view_h: 400.0,
            page_rows: 20,
            size_jobs: HashMap::new(),
            loading: None,
            stale: false,
        };
        t.reload(show_hidden, None);
        t
    }
    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    /// What an operation works on: the selected entries, or else the one under the cursor (never `..`),
    /// as exact on-disk paths.
    pub fn sources(&self) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            self.current()
                .filter(|e| !e.is_parent)
                .map(|e| vec![e.path_in(&self.path)])
                .unwrap_or_default()
        } else {
            self.entries
                .iter()
                .filter(|e| !e.is_parent && self.selected.contains(&e.name))
                .map(|e| e.path_in(&self.path))
                .collect()
        }
    }

    /// The entries a multi-rename works on (selection, or the cursor entry), with their exact on-disk names.
    /// Templates see the real name, not a display name made unique with a suffix.
    pub fn rename_items(&self) -> Vec<(wincom_core::rename::Item, std::ffi::OsString)> {
        let cur = self.current().map(|c| c.name.as_str());
        self.entries
            .iter()
            .filter(|e| {
                !e.is_parent
                    && (self.selected.contains(&e.name)
                        || (self.selected.is_empty() && Some(e.name.as_str()) == cur))
            })
            .map(|e| {
                (
                    wincom_core::rename::Item {
                        name: e.raw.to_string_lossy().into_owned(),
                        is_dir: e.is_dir,
                        mtime: e.mtime,
                    },
                    e.raw.clone(),
                )
            })
            .collect()
    }

    /// Re-reads the directory. `keep` = name to put the cursor on (default: the current one).
    /// Runs on a worker thread; small folders still finish within ~30 ms and are applied immediately,
    /// big ones show "Loading..." and are applied by `poll_load` when ready.
    pub fn reload(&mut self, show_hidden: bool, keep: Option<String>) {
        self.start_reload(show_hidden, keep);
        self.wait_load(Instant::now() + QUICK_LOAD);
    }

    /// Starts the load without waiting for it.
    pub fn start_reload(&mut self, show_hidden: bool, keep: Option<String>) {
        self.stale = false;
        let keep = keep.or_else(|| self.current().map(|e| e.name.clone()));
        let (tx, rx) = std::sync::mpsc::channel();
        let (path, sort) = (self.path.clone(), self.sort);
        std::thread::spawn(move || {
            let res = entry::read_dir(&path, show_hidden)
                .map(|mut v| {
                    entry::sort_entries(&mut v, sort);
                    v
                })
                .map_err(|e| e.to_string());
            let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            let space = entry::disk_space(&path);
            let _ = tx.send(Loaded {
                path,
                res,
                mtime,
                space,
            });
        });
        self.loading = Some((rx, keep)); // replaces (and so abandons) any older load
    }

    /// Waits until `deadline` for a running load, so that quick ones show up without a "Loading..." flash.
    pub fn wait_load(&mut self, deadline: Instant) {
        let Some((rx, _)) = &self.loading else { return };
        if let Ok(l) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            let (_, keep) = self.loading.take().unwrap();
            self.apply(l, keep);
        }
    }

    /// Reload because the folder changed on disk. A load already running is left to finish: restarting it on
    /// every change would mean a big, busy folder never gets shown.
    pub fn refresh(&mut self, show_hidden: bool) {
        if self.loading.is_some() {
            self.stale = true;
        } else {
            self.reload(show_hidden, None);
        }
    }

    /// Applies a finished background load. Returns true when something was applied.
    pub fn poll_load(&mut self, show_hidden: bool) -> bool {
        let Some((rx, _)) = &self.loading else {
            return false;
        };
        match rx.try_recv() {
            Ok(l) => {
                let (_, keep) = self.loading.take().unwrap();
                self.apply(l, keep);
                if self.stale {
                    self.reload(show_hidden, None);
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(_) => {
                self.loading = None;
                false
            }
        }
    }

    fn apply(&mut self, l: Loaded, keep: Option<String>) {
        if l.path != self.path {
            return;
        }
        match l.res {
            Ok(v) => {
                self.entries = v;
                self.error = None;
            }
            Err(e) => {
                self.entries.clear();
                self.error = Some(e);
            }
        }
        if self.path.parent().is_some() {
            self.entries.insert(0, Entry::parent_entry());
        }
        self.totals = None;
        self.mtime = l.mtime;
        self.space = l.space;
        let names: HashSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
        self.selected.retain(|n| names.contains(n.as_str()));
        self.size_jobs.retain(|n, j| {
            let keep = names.contains(n.as_str());
            if !keep {
                j.cancel.store(true, Relaxed);
            }
            keep
        });
        self.cursor = keep
            .and_then(|k| self.entries.iter().position(|e| e.name == k))
            .unwrap_or(self.cursor.min(self.entries.len().saturating_sub(1)));
        self.want_scroll = true;
    }

    pub fn navigate(&mut self, path: PathBuf, select: Option<String>, show_hidden: bool) {
        for j in self.size_jobs.values() {
            j.cancel.store(true, Relaxed);
        }
        self.size_jobs.clear();
        self.path = path;
        self.selected.clear();
        self.cursor = 0;
        self.entries.clear();
        self.totals = None;
        if self.path.parent().is_some() {
            self.entries.insert(0, Entry::parent_entry());
        }
        self.error = None;
        self.reload(show_hidden, Some(select.unwrap_or_default()));
        self.offset = 0.0;
    }

    pub fn set_cursor(&mut self, i: isize) {
        if self.entries.is_empty() {
            return;
        }
        self.cursor = i.clamp(0, self.entries.len() as isize - 1) as usize;
        self.want_scroll = true;
    }

    /// Starts (or restarts) the background size calculation of the folder at index `i`.
    pub fn start_size(&mut self, i: usize) {
        if let Some(e) = self.entries.get(i).filter(|e| e.is_dir && !e.is_parent) {
            if let Some(old) = self.size_jobs.get(&e.name) {
                old.cancel.store(true, Relaxed);
            }
            let job = sizes::spawn(vec![e.path_in(&self.path)]);
            self.size_jobs.insert(e.name.clone(), job);
            self.totals = None;
        }
    }

    /// Totals for the status line; walks the entries only when something changed.
    pub fn totals(&mut self) -> Totals {
        if let (Some(t), false) = (self.totals, self.selected.changed) {
            return t;
        }
        // while folder sizes are still growing the result must not be kept
        let settled = !self.sizes_busy();
        let mut t = Totals::default();
        for e in self.entries.iter().filter(|e| !e.is_parent) {
            let sel = self.selected.contains(&e.name);
            if e.is_dir {
                t.dirs += 1;
                if sel {
                    t.sel_dirs += 1;
                    if let Some(j) = self.size_jobs.get(&e.name) {
                        t.sel_size += j.bytes.load(Relaxed);
                    }
                }
            } else {
                t.files += 1;
                t.size += e.size;
                if sel {
                    t.sel_files += 1;
                    t.sel_size += e.size;
                }
            }
        }
        self.selected.changed = false;
        self.totals = settled.then_some(t);
        t
    }

    pub fn sizes_busy(&self) -> bool {
        self.size_jobs.values().any(|j| !j.done.load(Relaxed))
    }

    pub fn toggle_select(&mut self, i: usize) {
        if let Some(e) = self.entries.get(i) {
            if e.is_parent {
                return;
            }
            if !self.selected.remove(&e.name) {
                self.selected.insert(e.name.clone());
            }
        }
    }

    pub fn title(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into())
    }
}

pub struct Panel {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub view: PanelView,
}
impl Panel {
    pub fn sort(&self) -> Sort {
        Sort {
            key: self.view.sort,
            reverse: self.view.reverse,
        }
    }
    pub fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
}

#[derive(Default)]
pub struct PanelEvent {
    pub activate: bool,
    pub open: bool,
    pub sort: Option<SortKey>,
    pub tab_click: Option<usize>,
    pub drive_click: Option<std::path::PathBuf>,
    /// the `<` / `>` button: open the other panel's folder here
    pub goto_other: bool,
    pub path_commit: bool,
    pub path_cancel: bool,
    /// right click on a row: its index and the screen position
    pub context: Option<(usize, egui::Pos2)>,
}

fn fmt_size(n: u64, full: bool) -> String {
    if full {
        entry::format_size_full(n)
    } else {
        entry::format_size(n)
    }
}

fn fmt_date(t: Option<SystemTime>) -> String {
    t.map(|t| {
        chrono::DateTime::<chrono::Local>::from(t)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
    .unwrap_or_default()
}

/// Icon color by file type (images, archives, documents, code, ...).
fn file_color(ext: &str) -> Color32 {
    match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "svg" | "webp" | "ico" | "tif" | "tiff" => {
            Color32::from_rgb(0x3f, 0xb6, 0xa8)
        }
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "iso" | "deb" | "rpm" => {
            Color32::from_rgb(0xe0, 0x8a, 0x3c)
        }
        "pdf" => Color32::from_rgb(0xd9, 0x53, 0x4f),
        "mp3" | "flac" | "ogg" | "wav" | "mp4" | "mkv" | "avi" | "webm" | "mov" | "m4a" => {
            Color32::from_rgb(0xa7, 0x7b, 0xd6)
        }
        "rs" | "py" | "c" | "h" | "cpp" | "hpp" | "js" | "ts" | "go" | "java" | "sh" | "json"
        | "toml" | "yml" | "yaml" | "html" | "css" | "xml" | "lua" | "pas" => {
            Color32::from_rgb(0x5b, 0x9b, 0xd5)
        }
        "txt" | "md" | "log" | "csv" | "doc" | "docx" | "odt" | "rtf" => {
            Color32::from_rgb(0xa8, 0xb3, 0xc0)
        }
        _ => Color32::from_rgb(0x9a, 0xa5, 0xb1),
    }
}

fn draw_icon(p: &egui::Painter, c: egui::Pos2, s: f32, e: &Entry, pal: &Pal, fg: Color32) {
    use egui::{pos2, Stroke};
    if e.is_parent {
        let (x, y0, y1) = (c.x, c.y - s * 0.38, c.y + s * 0.38);
        let st = Stroke::new(1.8, fg);
        p.line_segment([pos2(x, y0), pos2(x, y1)], st);
        p.line_segment([pos2(x - s * 0.3, y0 + s * 0.3), pos2(x, y0)], st);
        p.line_segment([pos2(x + s * 0.3, y0 + s * 0.3), pos2(x, y0)], st);
    } else if e.is_dir {
        let (w, h) = (s, s * 0.78);
        let tl = pos2(c.x - w / 2.0, c.y - h / 2.0);
        p.rect_filled(
            Rect::from_min_size(tl, Vec2::new(w * 0.45, h * 0.3)),
            1.5,
            pal.folder.gamma_multiply(0.85),
        );
        p.rect_filled(
            Rect::from_min_size(tl + Vec2::new(0.0, h * 0.2), Vec2::new(w, h * 0.8)),
            2.0,
            pal.folder,
        );
    } else {
        let (w, h) = (s * 0.72, s);
        let tl = pos2(c.x - w / 2.0, c.y - h / 2.0);
        let col = file_color(e.ext());
        p.rect_filled(Rect::from_min_size(tl, Vec2::new(w, h)), 2.0, col);
        let line = Stroke::new(1.0, Color32::from_white_alpha(150));
        for k in 0..3 {
            let y = tl.y + h * (0.38 + 0.18 * k as f32);
            p.line_segment([pos2(tl.x + w * 0.2, y), pos2(tl.x + w * 0.8, y)], line);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw(
    ui: &mut egui::Ui,
    panel: &mut Panel,
    pal: &Pal,
    active: bool,
    idx: usize,
    size: f32,
    row_h: f32,
    drives: &[Drive],
    path_edit: Option<&mut (String, bool)>,
    quick: Option<(&str, bool)>,
) -> PanelEvent {
    let mut ev = PanelEvent::default();
    let font = FontId::proportional(size);
    let cw = ui
        .painter()
        .layout_no_wrap("0".into(), font.clone(), Color32::WHITE)
        .size()
        .x;
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let width = ui.available_width();
            let active_tab = panel.active;

            // drive bar: Home + mounted drives; click to open in this panel
            {
                let (bar, _) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::hover());
                ui.painter().rect_filled(bar, 0.0, pal.header_bg);
                let cur = drives::containing(drives, &panel.tabs[active_tab].path);
                let mut entries: Vec<(String, Option<PathBuf>, Option<usize>)> = vec![];
                if let Some(h) = dirs::home_dir() {
                    entries.push(("Home".into(), Some(h), None));
                }
                for (i, d) in drives.iter().enumerate() {
                    entries.push((d.label.clone(), Some(d.mount.clone()), Some(i)));
                }
                let mut x = bar.left() + 6.0;
                for (k, (label, target, di)) in entries.iter().enumerate() {
                    let is_cur = di.is_some() && *di == cur;
                    let w = ui
                        .painter()
                        .layout_no_wrap(label.clone(), font.clone(), Color32::WHITE)
                        .size()
                        .x
                        + 24.0;
                    if x + w > bar.right() - 4.0 {
                        break;
                    }
                    let r = Rect::from_min_size(
                        egui::pos2(x, bar.top() + 3.0),
                        Vec2::new(w, row_h - 6.0),
                    );
                    let mut resp =
                        ui.interact(r, ui.make_persistent_id(("drive", idx, k)), Sense::click());
                    if let Some(i) = di {
                        let d = &drives[*i];
                        resp = resp.on_hover_text(format!(
                            "{}\n{} ({})",
                            d.mount.display(),
                            d.device,
                            d.fstype
                        ));
                    }
                    let fill = if is_cur {
                        pal.cursor_bg
                    } else if resp.hovered() {
                        pal.row_alt
                    } else {
                        pal.path_inactive_bg
                    };
                    ui.painter().rect_filled(r, 3.0, fill);
                    let col = if is_cur { pal.cursor_text } else { pal.text };
                    ui.painter_at(r).text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        label,
                        font.clone(),
                        col,
                    );
                    if resp.clicked() {
                        ev.drive_click = target.clone();
                        ev.activate = true;
                    }
                    x += w + 4.0;
                }
            }

            // free space (like the drive line in Total Commander)
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
            ui.painter().rect_filled(rect, 0.0, pal.header_bg);
            let space = match panel.tabs[active_tab].space {
                Some((f, t)) => format!(
                    "{} of {} free",
                    entry::format_size(f),
                    entry::format_size(t)
                ),
                None => String::new(),
            };
            ui.painter_at(rect).text(
                rect.left_center() + Vec2::new(10.0, 0.0),
                Align2::LEFT_CENTER,
                space,
                font.clone(),
                pal.header_text,
            );
            // quick jumps at the right end, like Double Commander: root, home, the other panel's folder
            {
                // the arrow points at this panel: the folder comes over from the other side
                let other = if idx == 0 { "<" } else { ">" };
                let buttons: [(&str, &str, u8); 3] = [
                    ("/", "Go to the root folder", 0),
                    ("~", "Go to the home folder", 1),
                    (
                        other,
                        if idx == 0 {
                            "Show the right panel's folder here"
                        } else {
                            "Show the left panel's folder here"
                        },
                        2,
                    ),
                ];
                let bw = (row_h * 1.15).round();
                let mut x = rect.right() - 4.0 - bw * 3.0 - 2.0 * 3.0;
                for (label, hint, what) in buttons {
                    let r = Rect::from_min_size(
                        egui::pos2(x, rect.top() + 3.0),
                        Vec2::new(bw, row_h - 6.0),
                    );
                    let b = ui
                        .interact(
                            r,
                            ui.make_persistent_id(("jump", idx, what)),
                            Sense::click(),
                        )
                        .on_hover_text(hint);
                    let fill = if b.hovered() {
                        pal.row_alt
                    } else {
                        pal.path_inactive_bg
                    };
                    ui.painter().rect_filled(r, 3.0, fill);
                    ui.painter_at(r).text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        label,
                        font.clone(),
                        pal.text,
                    );
                    if b.clicked() {
                        ev.activate = true;
                        match what {
                            0 => ev.drive_click = Some(PathBuf::from("/")),
                            1 => ev.drive_click = dirs::home_dir(),
                            _ => ev.goto_other = true,
                        }
                    }
                    x += bw + 2.0;
                }
            }
            if resp.clicked() {
                ev.activate = true;
            }

            // tabs
            if panel.tabs.len() > 1 {
                let th = (row_h * 0.95).round();
                let (trect, _) = ui.allocate_exact_size(Vec2::new(width, th), Sense::hover());
                ui.painter().rect_filled(trect, 0.0, pal.header_bg);
                let mut x = trect.left() + 4.0;
                for (i, t) in panel.tabs.iter().enumerate() {
                    let sel = i == panel.active;
                    let col = if sel { pal.text } else { pal.header_text };
                    let title = t.title();
                    let w = (ui
                        .painter()
                        .layout_no_wrap(title.clone(), font.clone(), col)
                        .size()
                        .x
                        + 28.0)
                        .min(220.0);
                    let r = Rect::from_min_size(
                        egui::pos2(x, trect.top() + 3.0),
                        Vec2::new(w, th - 3.0),
                    );
                    let resp =
                        ui.interact(r, ui.make_persistent_id(("tab", idx, i)), Sense::click());
                    let fill = if sel {
                        pal.list_bg
                    } else if resp.hovered() {
                        pal.row_alt
                    } else {
                        pal.path_inactive_bg
                    };
                    ui.painter().rect_filled(
                        r,
                        egui::CornerRadius {
                            nw: 4,
                            ne: 4,
                            sw: 0,
                            se: 0,
                        },
                        fill,
                    );
                    if sel {
                        ui.painter().rect_filled(
                            Rect::from_min_size(r.min, Vec2::new(w, 2.0)),
                            0.0,
                            pal.path_active_bg,
                        );
                    }
                    ui.painter_at(r).text(
                        egui::pos2(r.left() + 14.0, r.center().y + 1.0),
                        Align2::LEFT_CENTER,
                        title,
                        font.clone(),
                        col,
                    );
                    if resp.clicked() {
                        ev.tab_click = Some(i);
                    }
                    x += w + 2.0;
                }
            }
            let tab = &mut panel.tabs[active_tab];

            // path bar
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
            let (bg, fg) = if active {
                (pal.path_active_bg, pal.path_active_text)
            } else {
                (pal.path_inactive_bg, pal.path_inactive_text)
            };
            ui.painter().rect_filled(rect, 0.0, bg);
            if let Some((text, first)) = path_edit {
                // in-place path editing (F2 on "..", Ctrl+L)
                ui.painter().rect_filled(rect, 0.0, pal.list_bg);
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect.shrink2(Vec2::new(4.0, 2.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                let out = egui::TextEdit::singleline(text)
                    .font(font.clone())
                    .frame(egui::Frame::NONE)
                    .desired_width(f32::INFINITY)
                    .show(&mut child);
                if *first {
                    out.response.request_focus();
                    let mut st = out.state.clone();
                    let n = text.chars().count();
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(n),
                    )));
                    st.store(ui.ctx(), out.response.id);
                    *first = false;
                } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    ev.path_cancel = true;
                } else if out.response.lost_focus() {
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        ev.path_commit = true
                    } else {
                        ev.path_cancel = true
                    }
                }
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    egui::Stroke::new(1.0, pal.path_active_bg),
                    egui::StrokeKind::Inside,
                );
            } else {
                ui.painter_at(rect).text(
                    rect.left_center() + Vec2::new(10.0, 0.0),
                    Align2::LEFT_CENTER,
                    tab.path.display().to_string(),
                    font.clone(),
                    fg,
                );
                if resp.clicked() {
                    ev.activate = true;
                }
            }

            // columns: Name | Ext | Size | Date | Attr. Widths and visibility are per panel (drag the header borders, right-click
            // the header to choose columns). Name fills the remaining space unless it was resized; the last visible column stretches.
            let pad = 12.0;
            let view = &mut panel.view;
            let full = view.size_full;
            let defaults = [
                0.0,
                cw * 5.0 + pad * 2.0,
                cw * if full { 14.0 } else { 8.0 } + pad * 2.0,
                cw * 16.0 + pad * 2.0,
                cw * 10.0 + pad * 2.0,
            ];
            let visible = [true, view.show[0], view.show[1], view.show[2], view.show[3]];
            let mut w = [0.0f32; 5];
            for i in 1..5 {
                if visible[i] {
                    w[i] = if view.widths[i] > 0.0 {
                        view.widths[i]
                    } else {
                        defaults[i]
                    };
                }
            }
            w[0] = if view.widths[0] > 0.0 {
                view.widths[0]
            } else {
                (width - w.iter().sum::<f32>()).max(60.0)
            };
            let mut xs = [0.0f32; 6];
            for i in 0..5 {
                xs[i + 1] = xs[i] + w[i];
            }
            if xs[5] < width {
                // give the slack to the last visible column
                let last = (0..5).rev().find(|&i| visible[i]).unwrap_or(0);
                for x in xs.iter_mut().skip(last + 1) {
                    *x = width;
                }
            }

            // header
            let hh = row_h * 0.9;
            let (hrect, _) = ui.allocate_exact_size(Vec2::new(width, hh), Sense::hover());
            ui.painter().rect_filled(hrect, 0.0, pal.header_bg);
            ui.painter().line_segment(
                [hrect.left_bottom(), hrect.right_bottom()],
                egui::Stroke::new(1.0, pal.grid),
            );
            let titles = [
                ("Name", Some(SortKey::Name)),
                ("Ext", Some(SortKey::Ext)),
                ("Size", Some(SortKey::Size)),
                ("Date", Some(SortKey::Date)),
                ("Attr", None),
            ];
            let last_visible = (0..5).rev().find(|&i| visible[i]).unwrap_or(0);
            for (i, (t, key)) in titles.iter().enumerate() {
                if xs[i + 1] <= xs[i] {
                    continue;
                }
                let r = Rect::from_min_max(
                    hrect.min + Vec2::new(xs[i], 0.0),
                    hrect.min + Vec2::new(xs[i + 1], hh),
                );
                let resp = ui.interact(r, ui.make_persistent_id(("hdr", idx, i)), Sense::click());
                let mut label = t.to_string();
                if let Some(k) = key {
                    if *k == tab.sort.key {
                        label += if tab.sort.reverse { " ↑" } else { " ↓" };
                    }
                }
                let (al, x) = if i == 2 {
                    (Align2::RIGHT_CENTER, r.right() - pad)
                } else {
                    (Align2::LEFT_CENTER, r.left() + pad)
                };
                let col = if resp.hovered() {
                    pal.text
                } else {
                    pal.header_text
                };
                ui.painter_at(r)
                    .text(egui::pos2(x, r.center().y), al, label, font.clone(), col);
                if resp.clicked() {
                    if let Some(k) = key {
                        ev.sort = Some(*k);
                        ev.activate = true;
                    }
                }
                resp.context_menu(|ui| {
                    ui.label("Columns");
                    for (k, name) in ["Ext", "Size", "Date", "Attr"].iter().enumerate() {
                        ui.checkbox(&mut view.show[k], *name);
                    }
                    ui.separator();
                    ui.checkbox(&mut view.size_full, "Exact size (bytes)");
                    if ui.button("Reset column widths").clicked() {
                        view.widths = [0.0; 5];
                        ui.close();
                    }
                });
            }
            // drag handles on the borders between columns
            for i in 0..5 {
                if !visible[i] || i == last_visible {
                    continue;
                }
                let x = hrect.left() + xs[i + 1];
                let hr = Rect::from_min_max(
                    egui::pos2(x - 4.0, hrect.top()),
                    egui::pos2(x + 4.0, hrect.bottom()),
                );
                let resp = ui.interact(
                    hr,
                    ui.make_persistent_id(("hdr_resize", idx, i)),
                    Sense::click_and_drag(),
                );
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if resp.dragged() {
                    view.widths[i] = (xs[i + 1] - xs[i] + resp.drag_delta().x).max(30.0);
                }
                if resp.double_clicked() {
                    view.widths[i] = 0.0;
                }
                if x < hrect.right() {
                    ui.painter().line_segment(
                        [
                            egui::pos2(x, hrect.top() + 3.0),
                            egui::pos2(x, hrect.bottom() - 3.0),
                        ],
                        egui::Stroke::new(
                            1.0,
                            pal.grid
                                .gamma_multiply(if resp.hovered() { 2.0 } else { 0.6 }),
                        ),
                    );
                }
            }

            // list
            let list_h = (ui.available_height() - row_h).max(row_h * 3.0);
            let n = tab.entries.len();
            let mut sa = egui::ScrollArea::vertical()
                .id_salt(("list", idx))
                .auto_shrink([false, false])
                .max_height(list_h);
            if tab.want_scroll {
                let top = tab.cursor as f32 * row_h;
                let mut off = tab.offset;
                if top < off {
                    off = top
                } else if top + row_h > off + tab.view_h {
                    off = top + row_h - tab.view_h
                }
                sa = sa.vertical_scroll_offset(off.max(0.0));
                tab.want_scroll = false;
            }
            let (mut clicked, mut dbl, mut ctrl_click) = (None, None, None);
            let mut context: Option<(usize, egui::Pos2)> = None;
            let out = egui::Frame::new().fill(pal.list_bg).show(ui, |ui| {
                ui.set_min_height(list_h);
                sa.show_rows(ui, row_h, n, |ui, range| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    for i in range {
                        let e = &tab.entries[i];
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), row_h),
                            Sense::click(),
                        );
                        let is_cursor = i == tab.cursor;
                        let marked = tab.selected.contains(&e.name);
                        let (mut fg, mark) = if active {
                            (pal.text, pal.mark)
                        } else {
                            (pal.text, pal.inactive_mark)
                        };
                        if is_cursor {
                            let (cb, ct) = if active {
                                (pal.cursor_bg, pal.cursor_text)
                            } else {
                                (pal.inactive_cursor_bg, pal.inactive_cursor_text)
                            };
                            ui.painter().rect_filled(rect, 0.0, cb);
                            fg = ct;
                        } else if i % 2 == 1 {
                            ui.painter().rect_filled(rect, 0.0, pal.row_alt);
                        }
                        if marked {
                            fg = mark;
                        }
                        let p = ui.painter_at(rect);
                        let cell = |c: usize| {
                            Rect::from_min_max(
                                egui::pos2(rect.left() + xs[c], rect.top()),
                                egui::pos2(rect.left() + xs[c + 1], rect.bottom()),
                            )
                        };
                        let icon = row_h * 0.58;
                        draw_icon(
                            &p,
                            egui::pos2(rect.left() + pad + icon * 0.5, rect.center().y),
                            icon,
                            e,
                            pal,
                            fg,
                        );
                        let (stem, ext) = if e.is_dir {
                            (e.name.as_str(), "")
                        } else {
                            (e.stem(), e.ext())
                        };
                        let mut name = if e.is_dir {
                            format!("[{stem}]")
                        } else {
                            stem.to_string()
                        };
                        if e.is_link {
                            name.push_str(" →");
                        }
                        let size_s = match (e.is_dir, tab.size_jobs.get(&e.name)) {
                            (true, Some(j)) => format!(
                                "{}{}",
                                fmt_size(j.bytes.load(Relaxed), full),
                                if j.done.load(Relaxed) { "" } else { "…" }
                            ),
                            (true, None) => "<DIR>".to_string(),
                            _ => fmt_size(e.size, full),
                        };
                        let date = if e.is_parent {
                            String::new()
                        } else {
                            fmt_date(e.mtime)
                        };
                        let cols: [(String, bool); 5] = [
                            (name, false),
                            (ext.to_string(), false),
                            (size_s, true),
                            (date, false),
                            (e.attr_string(), false),
                        ];
                        for (c, (s, right)) in cols.iter().enumerate() {
                            let r = cell(c);
                            if r.width() <= 0.0 {
                                continue;
                            }
                            let pc = p.with_clip_rect(r);
                            let lx = if c == 0 {
                                r.left() + pad + icon + 8.0
                            } else {
                                r.left() + pad
                            };
                            if *right {
                                pc.text(
                                    egui::pos2(r.right() - pad, r.center().y),
                                    Align2::RIGHT_CENTER,
                                    s,
                                    font.clone(),
                                    fg,
                                );
                            } else {
                                pc.text(
                                    egui::pos2(lx, r.center().y),
                                    Align2::LEFT_CENTER,
                                    s,
                                    font.clone(),
                                    fg,
                                );
                            }
                            if c > 0 {
                                p.line_segment(
                                    [r.left_top(), r.left_bottom()],
                                    egui::Stroke::new(1.0, pal.grid.gamma_multiply(0.5)),
                                );
                            }
                        }
                        if resp.clicked() {
                            if resp.ctx.input(|i| i.modifiers.ctrl) {
                                ctrl_click = Some(i)
                            } else {
                                clicked = Some(i)
                            }
                        }
                        if resp.double_clicked() {
                            dbl = Some(i);
                        }
                        if resp.secondary_clicked() {
                            context = resp.interact_pointer_pos().map(|p| (i, p));
                        }
                    }
                })
            });
            let so = out.inner;
            tab.offset = so.state.clamped_offset().y;
            tab.view_h = so.inner_rect.height();
            tab.page_rows = ((tab.view_h / row_h) as usize).max(1);
            if let Some(i) = clicked {
                tab.cursor = i;
                ev.activate = true;
            }
            if let Some(i) = ctrl_click {
                tab.cursor = i;
                tab.toggle_select(i);
                ev.activate = true;
            }
            if let Some((i, pos)) = context {
                // like Total Commander: the clicked row gets the cursor; an existing selection is kept
                tab.cursor = i;
                ev.activate = true;
                ev.context = Some((i, pos));
            }
            if let Some(i) = dbl {
                tab.cursor = i;
                ev.activate = true;
                ev.open = true;
            }

            // status line
            let (frect, fresp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
            if fresp.clicked() {
                ev.activate = true;
            }
            ui.painter().rect_filled(frect, 0.0, pal.header_bg);
            let t = tab.totals();
            let line = if tab.loading.is_some() {
                "Loading...".to_string()
            } else if let Some(err) = &tab.error {
                err.clone()
            } else {
                format!(
                    "{} / {} in {} / {} file(s), {} / {} dir(s)",
                    entry::format_size(t.sel_size),
                    entry::format_size(t.size),
                    t.sel_files,
                    t.files,
                    t.sel_dirs,
                    t.dirs
                )
            };
            let c = if tab.error.is_some() {
                pal.error
            } else {
                pal.header_text
            };
            let (line, c) = match quick {
                Some((q, miss)) => {
                    ui.painter().rect_filled(
                        frect,
                        0.0,
                        if miss {
                            pal.error.gamma_multiply(0.5)
                        } else {
                            pal.cursor_bg
                        },
                    );
                    (
                        format!(
                            "Quick search: {q}▏      (Esc cancel   ↑↓ next match   Enter open)"
                        ),
                        pal.cursor_text,
                    )
                }
                None => (line, c),
            };
            ui.painter_at(frect).text(
                frect.left_center() + Vec2::new(10.0, 0.0),
                Align2::LEFT_CENTER,
                line,
                font,
                c,
            );
        });
    ev
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn totals_follow_selection_and_reloads() {
        let d = std::env::temp_dir().join(format!("wincom_totals_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "12345").unwrap();
        let mut t = Tab::new(d.clone(), false, Sort::default());
        while t.loading.is_some() {
            t.poll_load(false);
        }
        assert_eq!(
            t.totals(),
            Totals {
                files: 1,
                size: 5,
                ..Default::default()
            }
        );
        t.selected.insert("a".into());
        assert_eq!(t.totals().sel_size, 5);
        t.selected = std::iter::empty().collect(); // replaced as a whole, as "select all" does
        assert_eq!(t.totals().sel_files, 0);
        std::fs::write(d.join("b"), "1").unwrap();
        t.reload(false, None);
        while t.loading.is_some() {
            t.poll_load(false);
        }
        assert_eq!((t.totals().files, t.totals().size), (2, 6));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn changes_during_a_load_do_not_restart_it() {
        let d = std::env::temp_dir().join(format!("wincom_panel_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut t = Tab::new(d.clone(), false, Sort::default());
        while t.loading.is_some() {
            t.poll_load(false);
        }
        // pretend a slow load is running
        let (tx, rx) = std::sync::mpsc::channel();
        t.loading = Some((rx, None));
        std::fs::write(d.join("new"), "x").unwrap();
        t.refresh(false);
        t.refresh(false);
        // the running load still gets through (it was started before the file appeared) ...
        tx.send(Loaded {
            path: d.clone(),
            res: Ok(vec![]),
            mtime: None,
            space: None,
        })
        .expect("load was abandoned");
        assert!(t.poll_load(false));
        // ... and is followed by one more, which sees the change
        while t.loading.is_some() {
            t.poll_load(false);
        }
        assert!(t.entries.iter().any(|e| e.name == "new"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
