use crate::theme::Pal;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use wincom_core::config::PanelView;
use wincom_core::entry::{self, Entry, Sort, SortKey};
use wincom_core::location::{Listing, Location};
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
    pub loc: Location,
    pub entries: Vec<Entry>,
    pub cursor: usize,
    pub selected: Selection,
    /// cached for the status line; `None` = recompute
    totals: Option<Totals>,
    pub sort: Sort,
    pub mtime: Option<SystemTime>,
    pub error: Option<String>,
    /// the listing failed for want of a (right) password; `password_asked` once the user was asked about it
    pub password: Option<wincom_core::archive::PasswordProblem>,
    pub password_asked: bool,
    pub space: Option<(u64, u64)>,
    pub want_scroll: bool,
    pub offset: f32,
    pub view_h: f32,
    row_h: f32,
    /// where the rows are in the window, set while drawing
    pub list_rect: Rect,
    pub page_rows: usize,
    /// background folder-size calculations, by entry name
    pub size_jobs: HashMap<String, Arc<SizeJob>>,
    /// directory load running on a worker thread (big folders)
    pub loading: Option<Loading>,
    /// opened from the saved session: a path that is an archive means the inside of it
    saved: bool,
    /// a look at the folder's time stamp, running on a worker thread
    mtime_check: Option<Receiver<(Location, Option<SystemTime>)>>,
    /// the folder changed while it was loading: load it once more afterwards
    stale: bool,
    /// the archive this tab shows (kept while it shows it: the archive cache never drops it meanwhile)
    pub archive: Option<Arc<wincom_core::archive::Archive>>,
    /// folders visited before / after (Ctrl+Shift+E / Ctrl+Shift+W), with the entry the cursor was on
    back: Vec<Visited>,
    forward: Vec<Visited>,
    /// the folder being loaded is a new one: where its list was scrolled to when last seen, if known
    place: Option<Option<f32>>,
    /// where a menu opened from the keyboard (Shift+F10) appears: below the cursor row, set while drawing
    pub menu_anchor: Option<egui::Pos2>,
}

/// A folder as the history remembers it.
struct Visited {
    loc: Location,
    /// the entry the cursor was on
    name: String,
    /// how far the list was scrolled
    offset: f32,
}

/// How many folders back / forward a tab remembers.
const HISTORY_MAX: usize = 100;

/// How long the UI waits for a folder before showing "Loading...".
pub const QUICK_LOAD: Duration = Duration::from_millis(30);

pub struct Loading {
    rx: Receiver<Loaded>,
    /// the name to put the cursor on
    keep: Option<String>,
    /// where the cursor was when the load started: once the user has moved it, `keep` no longer counts
    from: Option<String>,
}

/// How long the UI waits to learn whether a place exists before it goes there anyway.
const EXISTS_WAIT: Duration = Duration::from_millis(500);

/// Does `loc` exist? Yes when the disk does not say in time (a network drive that stopped answering): its
/// listing then loads in the background and shows the error, instead of the window freezing here.
pub fn exists(loc: &Location) -> bool {
    let l = loc.clone();
    wincom_core::fsx::within(EXISTS_WAIT, move || l.exists()).unwrap_or(true)
}

pub struct Loaded {
    loc: Location,
    /// `loc` was not a folder after all: what was listed in its place, and the name to put the cursor on
    instead: Option<(Location, Option<String>)>,
    res: Result<Listing, (String, Option<wincom_core::archive::PasswordProblem>)>,
    mtime: Option<SystemTime>,
    space: Option<(u64, u64)>,
}

impl Tab {
    pub fn new(loc: Location, show_hidden: bool, sort: Sort) -> Tab {
        Tab::open(loc, show_hidden, sort, false)
    }

    /// A tab of the saved session.
    pub fn restored(loc: Location, show_hidden: bool, sort: Sort) -> Tab {
        Tab::open(loc, show_hidden, sort, true)
    }

    fn open(loc: Location, show_hidden: bool, sort: Sort, saved: bool) -> Tab {
        let mut t = Tab {
            loc,
            entries: vec![],
            cursor: 0,
            selected: Selection::default(),
            totals: None,
            sort,
            mtime: None,
            error: None,
            password: None,
            password_asked: false,
            space: None,
            want_scroll: true,
            offset: 0.0,
            view_h: 400.0,
            row_h: 20.0,
            list_rect: Rect::NOTHING,
            page_rows: 20,
            size_jobs: HashMap::new(),
            loading: None,
            saved,
            mtime_check: None,
            stale: false,
            archive: None,
            back: vec![],
            forward: vec![],
            place: None,
            menu_anchor: None,
        };
        t.reload(show_hidden, None);
        t
    }
    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    /// What an operation works on: the selected entries, or else the one under the cursor (never `..`),
    /// as exact on-disk paths. Entries without a path of their own are left out.
    pub fn sources(&self) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            self.current()
                .filter(|e| !e.is_parent)
                .and_then(|e| self.loc.entry_path(e))
                .map(|p| vec![p])
                .unwrap_or_default()
        } else {
            self.entries
                .iter()
                .filter(|e| !e.is_parent && self.selected.contains(&e.name))
                .filter_map(|e| self.loc.entry_path(e))
                .collect()
        }
    }

    /// What dragging entry `row` with the mouse takes along: the selection if the entry is part of it, else only
    /// the entry (never `..`).
    pub fn drag_sources(&self, row: usize) -> Vec<PathBuf> {
        match self.entries.get(row) {
            Some(e) if self.selected.contains(&e.name) => self.sources(),
            Some(e) if !e.is_parent => self.loc.entry_path(e).into_iter().collect(),
            _ => vec![],
        }
    }

    /// The entry drawn at `pos` in the window, and its row.
    pub fn entry_at(&self, pos: egui::Pos2) -> Option<(&Entry, Rect)> {
        let r = self.list_rect;
        if !r.contains(pos) {
            return None;
        }
        let i = ((pos.y - r.top() + self.offset) / self.row_h) as usize;
        let top = r.top() + i as f32 * self.row_h - self.offset;
        let row = Rect::from_min_size(egui::pos2(r.left(), top), Vec2::new(r.width(), self.row_h));
        Some((self.entries.get(i)?, row.intersect(r)))
    }

    /// Inside an archive: the archive and the index nodes of the selection (or of the entry under the cursor).
    /// `None` outside archives, before the archive is loaded, or when nothing is chosen.
    pub fn archive_nodes(&self) -> Option<(Arc<wincom_core::archive::Archive>, Vec<usize>)> {
        self.archive_nodes_of(!self.selected.is_empty())
    }

    /// Inside an archive: the archive and the index node of the entry under the cursor (not `..`).
    pub fn archive_current(&self) -> Option<(Arc<wincom_core::archive::Archive>, usize)> {
        self.archive_nodes_of(false).map(|(a, n)| (a, n[0]))
    }

    fn archive_nodes_of(
        &self,
        selection: bool,
    ) -> Option<(Arc<wincom_core::archive::Archive>, Vec<usize>)> {
        let Location::Archive { inner, .. } = &self.loc else {
            return None;
        };
        let a = self.archive.clone()?;
        let ix = &a.index;
        let dir = ix.lookup(inner)?;
        // shown names are unique within a folder
        let by_name: HashMap<&str, usize> = ix
            .children(dir)
            .iter()
            .map(|&k| (ix.node(k).name.as_str(), k))
            .collect();
        let node = |e: &Entry| by_name.get(e.name.as_str()).copied();
        let nodes: Vec<usize> = if !selection {
            self.current()
                .filter(|e| !e.is_parent)
                .and_then(node)
                .into_iter()
                .collect()
        } else {
            self.entries
                .iter()
                .filter(|e| !e.is_parent && self.selected.contains(&e.name))
                .filter_map(node)
                .collect()
        };
        (!nodes.is_empty()).then_some((a, nodes))
    }

    /// On-disk path of the entry under the cursor (not `..`).
    pub fn current_path(&self) -> Option<PathBuf> {
        self.current()
            .filter(|e| !e.is_parent)
            .and_then(|e| self.loc.entry_path(e))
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
                    wincom_core::rename::Item::new(&e.raw, e.is_dir, e.mtime),
                    e.raw.clone(),
                )
            })
            .collect()
    }

    /// Re-reads the directory. `keep` = name to put the cursor on (default: where the cursor is by then).
    /// Runs on a worker thread; small folders still finish within ~30 ms and are applied immediately,
    /// big ones show "Loading..." and are applied by `poll_load` when ready.
    pub fn reload(&mut self, show_hidden: bool, keep: Option<String>) {
        self.start_reload(show_hidden, keep);
        self.wait_load(Instant::now() + QUICK_LOAD);
    }

    /// Starts the load without waiting for it.
    pub fn start_reload(&mut self, show_hidden: bool, keep: Option<String>) {
        self.stale = false;
        let from = self.current().map(|e| e.name.clone());
        // a load that is replaced hands on the name it was to put the cursor on
        let keep = keep.or_else(|| {
            let old = self.loading.take()?;
            old.keep.filter(|_| old.from == from)
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let (loc, sort, saved) = (self.loc.clone(), self.sort, self.saved);
        std::thread::spawn(move || {
            let mut listed = loc.list(show_hidden);
            let mut instead = None;
            if matches!(&listed, Err(e) if e.kind() == std::io::ErrorKind::NotADirectory) {
                instead = loc.instead(saved);
                if let Some((l, _)) = &instead {
                    listed = l.list(show_hidden);
                }
            }
            let at = instead.as_ref().map_or(&loc, |(l, _)| l);
            let res = listed
                .map(|mut l| {
                    entry::sort_entries(&mut l.entries, sort);
                    l
                })
                .map_err(|e| (e.to_string(), wincom_core::archive::PasswordProblem::of(&e)));
            let mtime = at.mtime();
            let space = at.space();
            let _ = tx.send(Loaded {
                loc,
                instead,
                res,
                mtime,
                space,
            });
        });
        self.loading = Some(Loading { rx, keep, from }); // replaces (and so abandons) any older load
    }

    /// Pretends that a load is running, for as long as the result is kept.
    #[cfg(test)]
    pub fn fake_load(&mut self) -> std::sync::mpsc::Sender<Loaded> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.loading = Some(Loading {
            rx,
            keep: None,
            from: None,
        });
        tx
    }

    /// Waits until `deadline` for a running load, so that quick ones show up without a "Loading..." flash.
    pub fn wait_load(&mut self, deadline: Instant) {
        let Some(j) = &self.loading else { return };
        let left = deadline.saturating_duration_since(Instant::now());
        if let Ok(l) = j.rx.recv_timeout(left) {
            let j = self.loading.take().unwrap();
            self.apply(l, j.keep, j.from);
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
        let Some(j) = &self.loading else {
            return false;
        };
        match j.rx.try_recv() {
            Ok(l) => {
                let j = self.loading.take().unwrap();
                self.apply(l, j.keep, j.from);
                if self.stale {
                    self.reload(show_hidden, None);
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(_) => {
                self.loading = None;
                self.error = Some("internal error while reading this folder".into());
                false
            }
        }
    }

    /// Looks, on a worker thread, whether the folder changed since it was listed; [`Tab::poll_check`] reloads it.
    pub fn check_changed(&mut self) {
        if self.loading.is_some() || self.mtime_check.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let loc = self.loc.clone();
        std::thread::spawn(move || {
            let m = loc.mtime();
            let _ = tx.send((loc, m));
        });
        self.mtime_check = Some(rx);
    }

    pub fn poll_check(&mut self, show_hidden: bool) {
        use std::sync::mpsc::TryRecvError;
        let Some(rx) = &self.mtime_check else { return };
        let got = rx.try_recv();
        if !matches!(got, Err(TryRecvError::Empty)) {
            self.mtime_check = None;
        }
        if let Ok((loc, m)) = got {
            if loc == self.loc && m != self.mtime && self.loading.is_none() {
                self.reload(show_hidden, None);
            }
        }
    }

    /// Is the cursor's row in view (at least partly)?
    fn cursor_in_view(&self) -> bool {
        let top = self.cursor as f32 * self.row_h;
        top + self.row_h > self.offset && top < self.offset + self.view_h
    }

    /// Shows a finished load. The cursor goes to `keep`, unless the user has moved it away from `from` since;
    /// else it stays on its entry. The list scrolls to it only then, or if it was in view: a refresh does not
    /// undo scrolling with the mouse.
    fn apply(&mut self, l: Loaded, keep: Option<String>, from: Option<String>) {
        if l.loc != self.loc {
            return;
        }
        let here = self.current().map(|e| e.name.clone());
        let mut keep = keep.filter(|_| here == from);
        if let Some((loc, select)) = l.instead {
            self.loc = loc;
            keep = select.or(keep);
        }
        self.want_scroll |= keep.is_some() || self.cursor_in_view();
        let keep = keep.or(here);
        match l.res {
            Ok(v) => {
                self.entries = v.entries;
                self.archive = v.archive;
                self.error = None;
                self.password = None;
            }
            Err((e, pw)) => {
                self.entries.clear();
                self.archive = None;
                self.error = Some(e);
                self.password = pw;
                self.password_asked = false;
            }
        }
        if self.loc.parent().is_some() {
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
        if let Some(place) = self.place.take() {
            self.offset = place.unwrap_or_else(|| self.centred());
        }
    }

    /// The scroll offset for a folder not seen before: the top, or the cursor's row in the middle if it is
    /// further down.
    fn centred(&self) -> f32 {
        let top = self.cursor as f32 * self.row_h;
        if top + self.row_h <= self.view_h {
            return 0.0;
        }
        let max = (self.entries.len() as f32 * self.row_h - self.view_h).max(0.0);
        (top - (self.view_h - self.row_h) / 2.0).clamp(0.0, max)
    }

    pub fn navigate(&mut self, loc: Location, select: Option<String>, show_hidden: bool) {
        // a folder seen before (".." mostly) shows up as it was left
        let place = if loc == self.loc {
            Some(self.offset)
        } else {
            let seen = self.back.iter().rev().find(|v| v.loc == loc);
            seen.map(|v| v.offset)
        };
        if loc != self.loc {
            let here = self.here();
            self.back.push(here);
            if self.back.len() > HISTORY_MAX {
                self.back.remove(0);
            }
            self.forward.clear();
        }
        self.show(loc, select, place, show_hidden);
    }

    /// The folder as it is shown now, for the history.
    fn here(&self) -> Visited {
        Visited {
            loc: self.loc.clone(),
            name: self.current().map(|e| e.name.clone()).unwrap_or_default(),
            offset: self.offset,
        }
    }

    /// Goes one step back (`back = true`) or forward in the folder history, skipping folders that are gone.
    /// Returns false when there is nowhere to go.
    pub fn history(&mut self, back: bool, show_hidden: bool) -> bool {
        loop {
            let from = if back {
                &mut self.back
            } else {
                &mut self.forward
            };
            let Some(Visited { loc, name, offset }) = from.pop() else {
                return false;
            };
            if !exists(&loc) {
                continue;
            }
            let here = self.here();
            if back {
                self.forward.push(here);
            } else {
                self.back.push(here);
            }
            self.show(loc, Some(name), Some(offset), show_hidden);
            return true;
        }
    }

    /// Shows `loc` without touching the history, scrolled to `place` if known. The cursor's row is always
    /// brought into view.
    fn show(
        &mut self,
        loc: Location,
        select: Option<String>,
        place: Option<f32>,
        show_hidden: bool,
    ) {
        for j in self.size_jobs.values() {
            j.cancel.store(true, Relaxed);
        }
        self.size_jobs.clear();
        self.mtime_check = None;
        self.loading = None;
        self.saved = false;
        self.loc = loc;
        self.selected.clear();
        self.cursor = 0;
        self.entries.clear();
        self.totals = None;
        if self.loc.parent().is_some() {
            self.entries.insert(0, Entry::parent_entry());
        }
        self.error = None;
        self.offset = 0.0;
        self.place = Some(place); // used once the entries are there
        self.reload(show_hidden, Some(select.unwrap_or_default()));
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
        let Some(e) = self.entries.get(i).filter(|e| e.is_dir && !e.is_parent) else {
            return;
        };
        if let Some(p) = self.loc.entry_path(e) {
            if let Some(old) = self.size_jobs.get(&e.name) {
                old.cancel.store(true, Relaxed);
            }
            let job = sizes::spawn(vec![p]);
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
        self.loc.title()
    }
}

pub struct Panel {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub view: PanelView,
    /// where the panel is in the window, set while drawing
    pub rect: Rect,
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
    /// a row is being dragged away: its index
    pub drag: Option<usize>,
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

/// What every part of a panel is drawn with.
struct DrawCtx<'a> {
    pal: &'a Pal,
    font: FontId,
    /// which panel (0 = left), for widget ids
    idx: usize,
    active: bool,
    row_h: f32,
    width: f32,
}

impl DrawCtx<'_> {
    fn text_width(&self, ui: &egui::Ui, s: &str) -> f32 {
        ui.painter()
            .layout_no_wrap(s.to_string(), self.font.clone(), Color32::WHITE)
            .size()
            .x
    }

    /// A full-width strip of the panel's header background.
    fn strip(&self, ui: &mut egui::Ui, h: f32, sense: Sense) -> (Rect, egui::Response) {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(self.width, h), sense);
        ui.painter().rect_filled(rect, 0.0, self.pal.header_bg);
        (rect, resp)
    }

    /// A small rounded button inside a strip (drive buttons, quick jumps).
    fn bar_button(
        &self,
        ui: &egui::Ui,
        r: Rect,
        id: egui::Id,
        label: &str,
        current: bool,
        hint: Option<String>,
    ) -> bool {
        let mut resp = ui.interact(r, id, Sense::click());
        if let Some(h) = hint {
            resp = resp.on_hover_text(h);
        }
        let fill = if current {
            self.pal.cursor_bg
        } else if resp.hovered() {
            self.pal.hover()
        } else {
            self.pal.path_inactive_bg
        };
        ui.painter().rect_filled(r, 3.0, fill);
        let col = if current {
            self.pal.cursor_text
        } else {
            self.pal.text
        };
        ui.painter_at(r).text(
            r.center(),
            Align2::CENTER_CENTER,
            label,
            self.font.clone(),
            col,
        );
        resp.clicked()
    }
}

/// Horizontal layout of the columns Name | Ext | Size | Date | Attr.
struct Columns {
    /// left edge of each column, plus the right edge of the last one
    xs: [f32; 6],
    visible: [bool; 5],
    last_visible: usize,
}

/// Inner padding of a column.
const PAD: f32 = 12.0;

#[allow(clippy::too_many_arguments)]
pub fn draw(
    ui: &mut egui::Ui,
    panel: &mut Panel,
    pal: &Pal,
    active: bool,
    idx: usize,
    size: f32,
    row_h: f32,
    path_edit: Option<&mut (String, bool)>,
    quick: Option<(&str, bool)>,
) -> PanelEvent {
    let mut ev = PanelEvent::default();
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let c = DrawCtx {
                pal,
                font: FontId::proportional(size),
                idx,
                active,
                row_h,
                width: ui.available_width(),
            };
            let loc = panel.tabs[panel.active].loc.clone();
            space_bar(ui, &c, panel.tabs[panel.active].space, &mut ev);
            if panel.tabs.len() > 1 {
                tab_bar(ui, &c, panel, &mut ev);
            }
            path_bar(ui, &c, &loc.display(), path_edit, &mut ev);
            let cols = columns(ui, &c, &panel.view);
            let tab = &mut panel.tabs[panel.active];
            header(ui, &c, &cols, &mut panel.view, tab.sort, &mut ev);
            list(ui, &c, &cols, tab, panel.view.size_full, &mut ev);
            status_line(ui, &c, tab, quick, &mut ev);
        });
    ev
}

/// Free space (like the drive line in Total Commander), and quick jumps at the right end like Double
/// Commander: root, home, the other panel's folder.
fn space_bar(ui: &mut egui::Ui, c: &DrawCtx, space: Option<(u64, u64)>, ev: &mut PanelEvent) {
    let (rect, resp) = c.strip(ui, c.row_h, Sense::click());
    let space = match space {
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
        c.font.clone(),
        c.pal.header_text,
    );
    // the arrow points at this panel: the folder comes over from the other side
    let (other, other_hint) = if c.idx == 0 {
        ("<", "Show the right panel's folder here")
    } else {
        (">", "Show the left panel's folder here")
    };
    let buttons: [(&str, &str, u8); 3] = [
        ("/", "Go to the root folder", 0),
        ("~", "Go to the home folder", 1),
        (other, other_hint, 2),
    ];
    let bw = (c.row_h * 1.15).round();
    let mut x = rect.right() - 4.0 - bw * 3.0 - 2.0 * 3.0;
    for (label, hint, what) in buttons {
        let r = Rect::from_min_size(
            egui::pos2(x, rect.top() + 3.0),
            Vec2::new(bw, c.row_h - 6.0),
        );
        if c.bar_button(
            ui,
            r,
            ui.make_persistent_id(("jump", c.idx, what)),
            label,
            false,
            Some(hint.into()),
        ) {
            ev.activate = true;
            match what {
                0 => ev.drive_click = Some(PathBuf::from("/")),
                1 => ev.drive_click = dirs::home_dir(),
                _ => ev.goto_other = true,
            }
        }
        x += bw + 2.0;
    }
    if resp.clicked() {
        ev.activate = true;
    }
}

/// The tab strip (shown only with more than one tab).
fn tab_bar(ui: &mut egui::Ui, c: &DrawCtx, panel: &Panel, ev: &mut PanelEvent) {
    let pal = c.pal;
    let th = (c.row_h * 0.95).round();
    let (trect, tresp) = c.strip(ui, th, Sense::click());
    if tresp.clicked() {
        ev.activate = true;
    }
    let mut x = trect.left() + 4.0;
    for (i, t) in panel.tabs.iter().enumerate() {
        let sel = i == panel.active;
        let col = if sel { pal.text } else { pal.header_text };
        let title = t.title();
        let w = (c.text_width(ui, &title) + 28.0).min(220.0);
        let r = Rect::from_min_size(egui::pos2(x, trect.top() + 3.0), Vec2::new(w, th - 3.0));
        let resp = ui.interact(r, ui.make_persistent_id(("tab", c.idx, i)), Sense::click());
        let fill = if sel {
            pal.list_bg
        } else if resp.hovered() {
            pal.hover()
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
            c.font.clone(),
            col,
        );
        if resp.clicked() {
            ev.tab_click = Some(i);
        }
        x += w + 2.0;
    }
}

/// The current folder, or the in-place path editor (F2 on "..", Ctrl+L).
fn path_bar(
    ui: &mut egui::Ui,
    c: &DrawCtx,
    path: &str,
    path_edit: Option<&mut (String, bool)>,
    ev: &mut PanelEvent,
) {
    let pal = c.pal;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(c.width, c.row_h), Sense::click());
    let (bg, fg) = if c.active {
        (pal.path_active_bg, pal.path_active_text)
    } else {
        (pal.path_inactive_bg, pal.path_inactive_text)
    };
    ui.painter().rect_filled(rect, 0.0, bg);
    let Some((text, first)) = path_edit else {
        ui.painter_at(rect).text(
            rect.left_center() + Vec2::new(10.0, 0.0),
            Align2::LEFT_CENTER,
            path,
            c.font.clone(),
            fg,
        );
        if resp.clicked() {
            ev.activate = true;
        }
        return;
    };
    ui.painter().rect_filled(rect, 0.0, pal.list_bg);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(4.0, 2.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let out = egui::TextEdit::singleline(text)
        .font(c.font.clone())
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
}

/// Column widths and visibility are per panel (drag the header borders, right-click the header to choose
/// columns). Name fills the remaining space unless it was resized; the last visible column stretches.
fn columns(ui: &egui::Ui, c: &DrawCtx, view: &PanelView) -> Columns {
    let cw = c.text_width(ui, "0");
    let width = c.width;
    let defaults = [
        0.0,
        cw * 5.0 + PAD * 2.0,
        cw * if view.size_full { 14.0 } else { 8.0 } + PAD * 2.0,
        cw * 16.0 + PAD * 2.0,
        cw * 10.0 + PAD * 2.0,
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
    let last_visible = (0..5).rev().find(|&i| visible[i]).unwrap_or(0);
    if xs[5] < width {
        // give the slack to the last visible column
        for x in xs.iter_mut().skip(last_visible + 1) {
            *x = width;
        }
    }
    Columns {
        xs,
        visible,
        last_visible,
    }
}

/// Column titles (click = sort, right click = choose columns) with drag handles between them.
fn header(
    ui: &mut egui::Ui,
    c: &DrawCtx,
    cols: &Columns,
    view: &mut PanelView,
    sort: Sort,
    ev: &mut PanelEvent,
) {
    let (pal, xs) = (c.pal, &cols.xs);
    let hh = c.row_h * 0.9;
    let (hrect, _) = c.strip(ui, hh, Sense::hover());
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
    for (i, (t, key)) in titles.iter().enumerate() {
        if xs[i + 1] <= xs[i] {
            continue;
        }
        let r = Rect::from_min_max(
            hrect.min + Vec2::new(xs[i], 0.0),
            hrect.min + Vec2::new(xs[i + 1], hh),
        );
        let resp = ui.interact(r, ui.make_persistent_id(("hdr", c.idx, i)), Sense::click());
        let mut label = t.to_string();
        if *key == Some(sort.key) {
            label += if sort.reverse { " ↑" } else { " ↓" };
        }
        let (al, x) = if i == 2 {
            (Align2::RIGHT_CENTER, r.right() - PAD)
        } else {
            (Align2::LEFT_CENTER, r.left() + PAD)
        };
        let col = if resp.hovered() {
            pal.text
        } else {
            pal.header_text
        };
        ui.painter_at(r)
            .text(egui::pos2(x, r.center().y), al, label, c.font.clone(), col);
        if resp.clicked() {
            ev.activate = true;
            ev.sort = *key;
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
        if !cols.visible[i] || i == cols.last_visible {
            continue;
        }
        let x = hrect.left() + xs[i + 1];
        let hr = Rect::from_min_max(
            egui::pos2(x - 4.0, hrect.top()),
            egui::pos2(x + 4.0, hrect.bottom()),
        );
        let resp = ui.interact(
            hr,
            ui.make_persistent_id(("hdr_resize", c.idx, i)),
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
}

/// The text of each column for one row.
fn row_cells(tab: &Tab, e: &Entry, full: bool) -> [(String, bool); 5] {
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
        _ if e.unknown => "?".to_string(),
        _ => fmt_size(e.size, full),
    };
    let date = if e.is_parent {
        String::new()
    } else {
        fmt_date(e.mtime)
    };
    [
        (name, false),
        (ext.to_string(), false),
        (size_s, true),
        (date, false),
        (e.attr_string(), false),
    ]
}

/// The file list: rows, scrolling, clicks.
fn list(
    ui: &mut egui::Ui,
    c: &DrawCtx,
    cols: &Columns,
    tab: &mut Tab,
    full: bool,
    ev: &mut PanelEvent,
) {
    let (pal, row_h, xs) = (c.pal, c.row_h, &cols.xs);
    let list_h = (ui.available_height() - row_h).max(row_h * 3.0);
    let n = tab.entries.len();
    // egui's fade at the edges would veil the cursor's row when it is the first or last one in view
    ui.spacing_mut().scroll.fade.strength = 0.0;
    // egui springs back to the end of the list drawn before: after a shorter folder this one would scroll up
    ui.spacing_mut().scroll.kinetic.rubber_band = false;
    let mut sa = egui::ScrollArea::vertical()
        .id_salt(("list", c.idx))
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
    let mut drag = None;
    // the top of the list, unless the cursor row is drawn (it then sets its own place)
    tab.menu_anchor = Some(ui.cursor().left_top() + Vec2::new(row_h * 2.0, row_h));
    let out = egui::Frame::new().fill(pal.list_bg).show(ui, |ui| {
        ui.set_min_height(list_h);
        // the empty space below the rows; registered first, so that the rows are on top of it
        let area = Rect::from_min_size(ui.cursor().min, Vec2::new(c.width, list_h));
        let id = ui.make_persistent_id(("list_bg", c.idx));
        let empty = ui.interact(area, id, Sense::click());
        if empty.clicked() || empty.secondary_clicked() {
            ev.activate = true;
        }
        sa.show_rows(ui, row_h, n, |ui, range| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for i in range {
                let e = &tab.entries[i];
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), row_h),
                    Sense::click_and_drag(),
                );
                let mut fg = pal.text;
                if i == tab.cursor {
                    tab.menu_anchor = Some(rect.left_bottom() + Vec2::new(row_h * 2.0, 0.0));
                    let (cb, ct) = if c.active {
                        (pal.cursor_bg, pal.cursor_text)
                    } else {
                        (pal.inactive_cursor_bg, pal.inactive_cursor_text)
                    };
                    ui.painter().rect_filled(rect, 0.0, cb);
                    fg = ct;
                } else if i % 2 == 1 {
                    ui.painter().rect_filled(rect, 0.0, pal.row_alt);
                }
                if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, 0.0, crate::theme::row_hover(pal.text));
                }
                if tab.selected.contains(&e.name) {
                    fg = if c.active {
                        pal.mark
                    } else {
                        pal.inactive_mark
                    };
                }
                let p = ui.painter_at(rect);
                let icon = row_h * 0.58;
                draw_icon(
                    &p,
                    egui::pos2(rect.left() + PAD + icon * 0.5, rect.center().y),
                    icon,
                    e,
                    pal,
                    fg,
                );
                for (col, (s, right)) in row_cells(tab, e, full).iter().enumerate() {
                    let r = Rect::from_min_max(
                        egui::pos2(rect.left() + xs[col], rect.top()),
                        egui::pos2(rect.left() + xs[col + 1], rect.bottom()),
                    );
                    if r.width() <= 0.0 {
                        continue;
                    }
                    let pc = p.with_clip_rect(r);
                    if *right {
                        pc.text(
                            egui::pos2(r.right() - PAD, r.center().y),
                            Align2::RIGHT_CENTER,
                            s,
                            c.font.clone(),
                            fg,
                        );
                    } else {
                        let lx = if col == 0 {
                            r.left() + PAD + icon + 8.0
                        } else {
                            r.left() + PAD
                        };
                        pc.text(
                            egui::pos2(lx, r.center().y),
                            Align2::LEFT_CENTER,
                            s,
                            c.font.clone(),
                            fg,
                        );
                    }
                    if col > 0 {
                        p.line_segment(
                            [r.left_top(), r.left_bottom()],
                            egui::Stroke::new(1.0, pal.grid.gamma_multiply(0.5)),
                        );
                    }
                }
                if resp.clicked() {
                    if resp.ctx.input(|i| i.modifiers.command) {
                        ctrl_click = Some(i)
                    } else {
                        clicked = Some(i)
                    }
                }
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    drag = Some(i);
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
    tab.row_h = row_h;
    tab.list_rect = so.inner_rect;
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
    if let Some(i) = drag {
        tab.cursor = i;
        ev.activate = true;
        ev.drag = Some(i);
    }
    if let Some(i) = dbl {
        tab.cursor = i;
        ev.activate = true;
        ev.open = true;
    }
}

/// Totals, a load error, or the quick-search prompt.
fn status_line(
    ui: &mut egui::Ui,
    c: &DrawCtx,
    tab: &mut Tab,
    quick: Option<(&str, bool)>,
    ev: &mut PanelEvent,
) {
    let pal = c.pal;
    let (frect, fresp) = c.strip(ui, c.row_h, Sense::click());
    if fresp.clicked() {
        ev.activate = true;
    }
    let (line, col) = if let Some((q, miss)) = quick {
        let bg = if miss {
            pal.error.gamma_multiply(0.5)
        } else {
            pal.cursor_bg
        };
        ui.painter().rect_filled(frect, 0.0, bg);
        (
            format!("Quick search: {q}▏      (Esc cancel   ↑↓ next match   Enter open)"),
            pal.cursor_text,
        )
    } else if tab.loading.is_some() {
        ("Loading...".to_string(), pal.header_text)
    } else if let Some(err) = &tab.error {
        (err.clone(), pal.error)
    } else {
        let t = tab.totals();
        (
            format!(
                "{} / {} in {} / {} file(s), {} / {} dir(s)",
                entry::format_size(t.sel_size),
                entry::format_size(t.size),
                t.sel_files,
                t.files,
                t.sel_dirs,
                t.dirs
            ),
            pal.header_text,
        )
    };
    ui.painter_at(frect).text(
        frect.left_center() + Vec2::new(10.0, 0.0),
        Align2::LEFT_CENTER,
        line,
        c.font.clone(),
        col,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn totals_follow_selection_and_reloads() {
        let d = std::env::temp_dir().join(format!("wincom_totals_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a"), "12345").unwrap();
        let mut t = Tab::new(d.clone().into(), false, Sort::default());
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
    fn a_finished_load_leaves_the_cursor_where_the_user_moved_it() {
        let d = std::env::temp_dir().join(format!("wincom_cursor_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..100 {
            std::fs::write(d.join(format!("f{i:03}")), "").unwrap();
        }
        let done = |t: &mut Tab| {
            while t.loading.is_some() {
                t.poll_load(false);
            }
        };
        let mut t = Tab::new(d.clone().into(), false, Sort::default());
        done(&mut t);
        let name = |t: &Tab| t.current().unwrap().name.clone();
        let find = |t: &Tab, n: &str| t.entries.iter().position(|e| e.name == n).unwrap() as isize;
        // the user moves while a refresh runs
        t.set_cursor(find(&t, "f010"));
        t.start_reload(false, None);
        t.set_cursor(find(&t, "f015"));
        done(&mut t);
        assert_eq!(name(&t), "f015");
        // a name to go to counts, also when a second load replaces the first ...
        t.start_reload(false, Some("f050".into()));
        t.start_reload(false, None);
        done(&mut t);
        assert_eq!(name(&t), "f050");
        // ... but not once the user has moved
        t.start_reload(false, Some("f050".into()));
        t.set_cursor(find(&t, "f020"));
        done(&mut t);
        assert_eq!(name(&t), "f020");
        // scrolled away with the mouse: a refresh does not scroll back
        (t.view_h, t.row_h, t.offset) = (200.0, 20.0, 1500.0);
        t.want_scroll = false;
        t.reload(false, None);
        done(&mut t);
        assert!(!t.want_scroll);
        t.offset = 300.0;
        t.reload(false, None);
        done(&mut t);
        assert!(t.want_scroll);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What happens when the disk was too slow to say that a path is not a folder.
    #[test]
    fn a_file_or_archive_taken_for_a_folder_is_opened_properly() {
        let d = std::env::temp_dir().join(format!("wincom_instead_{}", std::process::id()));
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::write(d.join("docs/a"), "x").unwrap();
        std::fs::write(d.join("b"), "x").unwrap();
        let zip = d.join("z.zip");
        let p = Arc::new(wincom_core::ops::Progress::new(
            wincom_core::ops::Policy::Ask,
        ));
        let opts = wincom_core::archive::pack::PackOptions {
            format: wincom_core::archive::pack::PackFormat::Zip,
            level: 1,
            password: None,
            encrypt_names: false,
        };
        wincom_core::archive::pack::spawn(vec![d.join("docs")], zip.clone(), opts, p.clone());
        while !p.finished.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let done = |mut t: Tab| {
            while t.loading.is_some() {
                t.poll_load(false);
            }
            assert_eq!(t.error, None);
            (t.loc.clone(), t.current().unwrap().name.clone())
        };
        let open = |p: PathBuf| done(Tab::new(Location::Dir(p), false, Sort::default()));
        let restored = |p: PathBuf| done(Tab::restored(Location::Dir(p), false, Sort::default()));
        let dir = || Location::Dir(d.clone());
        assert_eq!(open(d.join("b")), (dir(), "b".into()));
        assert_eq!(open(zip.clone()), (dir(), "z.zip".into()));
        assert_eq!(restored(zip.clone()).0, Location::archive_root(zip.clone()));
        let inside = Location::from_path(&zip.join("docs")).unwrap();
        assert_eq!(open(zip.join("docs")).0, inside);
        assert_eq!(restored(zip.join("docs")).0, inside);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn changes_during_a_load_do_not_restart_it() {
        let d = std::env::temp_dir().join(format!("wincom_panel_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut t = Tab::new(d.clone().into(), false, Sort::default());
        while t.loading.is_some() {
            t.poll_load(false);
        }
        // pretend a slow load is running
        let tx = t.fake_load();
        std::fs::write(d.join("new"), "x").unwrap();
        t.refresh(false);
        t.refresh(false);
        // the running load still gets through (it was started before the file appeared) ...
        tx.send(Loaded {
            loc: d.clone().into(),
            instead: None,
            res: Ok(Listing {
                entries: vec![],
                archive: None,
            }),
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
