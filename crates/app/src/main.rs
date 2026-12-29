mod actions;
mod archive_ui;
mod checksum;
mod cli;
mod dialogs;
mod dnd;
mod input;
mod ipc;
mod keys;
mod launch;
mod menus;
mod multiren;
mod ops_ui;
mod panel;
mod props;
mod search;
mod system_theme;
#[cfg(test)]
mod tests;
mod theme;
mod toolbar;
mod tray;
mod viewer;

use archive_ui::OpenHow;
use dialogs::{InputKind, Modal};
use eframe::egui::{self, Align2, Event, Key};
use keys::{Action, Keymap};
use menus::CtxMenu;
use panel::{Panel, Tab};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wincom_core::config::{Config, State, Theme, WindowSize};
use wincom_core::entry::{Sort, SortKey};
use wincom_core::location::Location;
use wincom_core::mask::Mask;
use wincom_core::ops::{self, Decision, OpKind, Progress};
use wincom_core::queue::{self, JobState};

struct App {
    cfg: Config,
    theme: Theme,
    /// what [`App::theme`] was loaded from; with the setting "auto", "dark" or "light"
    theme_name: String,
    system: system_theme::System,
    pal: theme::Pal,
    keymap: Keymap,
    panels: [Panel; 2],
    active: usize,
    quick: Option<String>,
    modal: Option<Modal>,
    queue: wincom_core::queue::Queue,
    ops_window: bool,
    /// quit was refused once because operations are running
    quit_warned: bool,
    /// quit confirmed while operations ran: they were cancelled, and the app exits once they have stopped
    /// (and removed their half-written files), or after [`STOP_WAIT`] at the latest
    stopping: Option<Instant>,
    last_poll: Instant,
    theme_dirty: bool,
    /// (panel index, text, select-all-on-first-frame) while a path bar is being edited
    path_edit: Option<(usize, (String, bool))>,
    drives: Vec<wincom_core::drives::Drive>,
    viewers: Vec<viewer::ViewerWin>,
    next_viewer: u64,
    props: Option<props::PropsWin>,
    checksum: Option<checksum::ChecksumWin>,
    search: Option<search::SearchWin>,
    rename: Option<multiren::RenameWin>,
    rename_presets: multiren::Presets,
    pending_chmod: Option<Arc<std::sync::Mutex<Option<Vec<String>>>>>,
    last_mask: String,
    /// files and folders remembered by Ctrl+C / Ctrl+X, for Ctrl+V
    clip: Vec<PathBuf>,
    /// they were cut: pasting moves them
    clip_cut: bool,
    egui_ctx: egui::Context,
    // conflict dialog state
    conflict_key: Option<PathBuf>,
    conflict_all: bool,
    conflict_name: String,
    tray: Option<tray::Tray>,
    /// locked by a worker thread while it changes which folders are watched (slow on a network drive)
    watcher: Option<Arc<std::sync::Mutex<wincom_core::watch::Watcher>>>,
    watch_job: Option<std::sync::mpsc::Receiver<()>>,
    /// the folders last asked to be watched, and when
    watch_asked: Option<(Vec<PathBuf>, Instant)>,
    /// files inside archives being copied out to be viewed / edited / opened, and the copies made so far
    arc_open: archive_ui::Opens,
    /// format and level of the last "Create archive" (this run)
    pack_last: (wincom_core::archive::pack::PackFormat, u32),
    ipc_rx: Option<std::sync::mpsc::Receiver<ipc::Msg>>,
    /// cached status-bar text: (path, mtime, size, text)
    info: Option<(InfoKey, String)>,
    /// that text being put together on a worker thread
    info_job: Option<(InfoKey, std::sync::mpsc::Receiver<String>)>,
    /// the session as last written to disk, and when that was last looked at
    saved: (State, Instant),
    save_job: Option<std::thread::JoinHandle<()>>,
    /// left panel's share of the width
    split: f32,
    ctx_menu: Option<CtxMenu>,
    dnd: dnd::Dnd,
    desktop_apps: Option<Vec<wincom_core::openwith::App>>,
    last_watch_reload: Instant,
    /// the user really wants to exit (as opposed to pressing the window's close button)
    quitting: bool,
    window_hidden: bool,
    /// a dialog was already open when the window was hidden: it does not bring the window back
    hidden_with_question: bool,
    /// not everywhere: see [`tray::use_x11`]
    can_hide: bool,
    /// size of the window, for the next start
    window: WindowSize,
    state_file: PathBuf,
    /// start minimized to the tray: hide on the first frame (eframe shows the window after it)
    start_hidden: bool,
}

/// What the status-bar text depends on: path, mtime, size.
type InfoKey = (PathBuf, Option<std::time::SystemTime>, u64);

/// How long the UI waits for the disk when it needs an answer to go on. A network drive that stopped answering
/// would block for minutes; past this the place is taken for a folder, and its listing loads in the background
/// (which also finds out if it is a file or an archive after all).
const DISK_WAIT: Duration = Duration::from_millis(500);

/// How often the session (tabs, panels) is saved if it changed, so that a crash or logout does not lose it.
const SAVE_EVERY: Duration = Duration::from_secs(3);

/// What a path given by the user turned out to be.
enum Found {
    Place(Location),
    /// a file: its folder and its name
    File(PathBuf, Option<String>),
    Missing,
}

fn find(p: &Path) -> Found {
    let q = p.to_path_buf();
    wincom_core::fsx::within(DISK_WAIT, move || {
        let p = std::fs::canonicalize(&q).unwrap_or(q);
        if p.is_dir() {
            Found::Place(p.into())
        } else if p.exists() {
            Found::File(
                p.parent().map(Path::to_path_buf).unwrap_or_default(),
                p.file_name().map(|n| n.to_string_lossy().into_owned()),
            )
        } else {
            // a folder inside an archive: /data/backup.zip/docs
            Location::from_path(&p).map_or(Found::Missing, Found::Place)
        }
    })
    .unwrap_or_else(|| Found::Place(p.to_path_buf().into()))
}

/// [`restore`] for all saved tabs at once.
fn restore_all(paths: &[String]) -> Vec<Location> {
    let jobs: Vec<_> = paths
        .iter()
        .map(|p| {
            let (tx, rx) = std::sync::mpsc::channel();
            let p = PathBuf::from(p);
            let q = p.clone();
            std::thread::spawn(move || tx.send(restore(&q)));
            (p, rx)
        })
        .collect();
    let deadline = Instant::now() + DISK_WAIT;
    jobs.into_iter()
        .filter_map(|(p, rx)| {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| Some(p.into()))
        })
        .collect()
}

/// How long a quit waits for cancelled operations to stop (e.g. a slow drive finishing a write) before
/// exiting anyway; anything left half-written is cleaned up by the next copy into that folder.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// A saved tab: its folder, or the folder inside an archive; when the archive is gone, the folder that held it.
fn restore(p: &Path) -> Option<Location> {
    Location::from_path(p).or_else(|| {
        let existing = p.ancestors().find(|a| a.exists())?;
        if !existing.is_file() {
            return None; // a folder that is gone: the tab is dropped, as before
        }
        Some(Location::Dir(existing.parent()?.to_path_buf()))
    })
}

fn expand(s: &str, base: &Path) -> PathBuf {
    expand_exact(s.trim(), base)
}

/// Like [`expand`] but keeps leading / trailing spaces (they can be part of a file name).
fn expand_exact(s: &str, base: &Path) -> PathBuf {
    let p = if s == "~" {
        dirs::home_dir().unwrap_or_default()
    } else if let Some(r) = s.strip_prefix("~/") {
        dirs::home_dir().unwrap_or_default().join(r)
    } else {
        PathBuf::from(s)
    };
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

/// Status-bar text of a file or folder on disk: name, type, permissions, owner, size and date.
fn file_info(e: &wincom_core::entry::Entry, path: &Path) -> String {
    let kind = wincom_core::filetype::describe(path);
    let mut parts = vec![
        e.name.clone(),
        kind,
        format!("{} ({:04o})", e.attr_string(), e.mode & 0o7777),
    ];
    if let Ok(pr) = wincom_core::props::stat(path) {
        parts.push(format!("{}:{}", pr.owner, pr.group));
        if !e.is_dir {
            parts.push(if e.size < 1024 {
                format!("{} bytes", e.size)
            } else {
                format!(
                    "{} ({} bytes)",
                    wincom_core::entry::format_size(e.size),
                    wincom_core::entry::format_size_full(e.size)
                )
            });
        }
        if let Some(mt) = pr.mtime {
            parts.push(
                chrono::DateTime::<chrono::Local>::from(mt)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string(),
            );
        }
    }
    parts.join("   |   ")
}

/// What is known before the window opens.
struct Start {
    cfg: Config,
    state: State,
    state_file: PathBuf,
    /// problems with these files
    warn: Vec<String>,
    /// what later starts of wincom send
    ipc_rx: Option<std::sync::mpsc::Receiver<ipc::Msg>>,
    can_hide: bool,
    reqs: Vec<cli::Req>,
    /// start in the tray
    hidden: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, start: Start) -> App {
        let Start {
            cfg,
            state: st,
            state_file,
            mut warn,
            ipc_rx,
            can_hide,
            reqs,
            hidden,
        } = start;
        // temporary copies left by a wincom that did not exit normally
        std::thread::spawn(wincom_core::archive::temp::clean_stale);
        let system = system_theme::System::default();
        let theme_name = system.resolve(&cfg.theme, &cc.egui_ctx).to_string();
        let (theme, tw) = Theme::load(&theme_name);
        warn.extend(tw);
        let (keymap, kw) = Keymap::new(&cfg.keys);
        let bw = toolbar::check(&cfg);
        let home = dirs::home_dir().unwrap_or_else(|| "/".into());
        let mk = |paths: &Vec<String>, act: usize, view: &wincom_core::config::PanelView| {
            let sort = Sort {
                key: view.sort,
                reverse: view.reverse,
            };
            let mut tabs: Vec<Tab> = restore_all(paths)
                .into_iter()
                .map(|l| Tab::restored(l, cfg.show_hidden, sort))
                .collect();
            if tabs.is_empty() {
                tabs.push(Tab::new(home.clone().into(), cfg.show_hidden, sort));
            }
            let active = act.min(tabs.len() - 1);
            Panel {
                tabs,
                active,
                view: view.clone(),
                rect: egui::Rect::NOTHING,
            }
        };
        theme::apply(&cc.egui_ctx, &theme);
        // egui's built-in Ctrl+Q would close the window; all shortcuts come from our own key map
        cc.egui_ctx.options_mut(|o| o.quit_shortcuts.clear());
        let mut app = App {
            pal: theme::Pal::from(&theme.colors),
            panels: [
                mk(&st.left, st.left_active, &st.views[0]),
                mk(&st.right, st.right_active, &st.views[1]),
            ],
            split: if (0.2..=0.8).contains(&st.split) {
                st.split
            } else {
                0.5
            },
            active: st.active_panel.min(1),
            cfg,
            theme,
            theme_name,
            system,
            keymap,
            quick: None,
            modal: None,
            queue: Default::default(),
            ops_window: false,
            quit_warned: false,
            stopping: None,
            last_poll: Instant::now(),
            theme_dirty: false,
            path_edit: None,
            drives: wincom_core::drives::list(),
            viewers: vec![],
            next_viewer: 0,
            props: None,
            checksum: None,
            search: None,
            rename: None,
            pending_chmod: None,
            last_mask: "*".into(),
            clip: vec![],
            clip_cut: false,
            egui_ctx: cc.egui_ctx.clone(),
            conflict_key: None,
            conflict_all: false,
            conflict_name: String::new(),
            ctx_menu: None,
            dnd: dnd::Dnd::new(cc),
            desktop_apps: None,
            ipc_rx,
            info: None,
            info_job: None,
            saved: (st.clone(), Instant::now()),
            save_job: None,
            watcher: None,
            watch_job: None,
            watch_asked: None,
            arc_open: Default::default(),
            pack_last: (wincom_core::archive::pack::PackFormat::Zip, 6),
            last_watch_reload: Instant::now(),
            tray: None,
            quitting: false,
            window_hidden: false,
            hidden_with_question: false,
            can_hide,
            window: st.window,
            rename_presets: st.rename_presets,
            state_file,
            start_hidden: false,
        };
        {
            let c = cc.egui_ctx.clone();
            app.watcher = wincom_core::watch::Watcher::new(move || c.request_repaint())
                .map(|w| Arc::new(std::sync::Mutex::new(w)));
        }
        if app.cfg.tray {
            app.tray = tray::start(cc.egui_ctx.clone());
        }
        for r in &reqs {
            app.open_req(r);
        }
        if hidden {
            // the window was created invisible; without a tray there would be no way to get it back
            app.start_hidden = app.can_hide_in_tray();
        }
        warn.extend(kw);
        warn.extend(bw);
        if !warn.is_empty() {
            app.modal = Some(Modal::Message {
                title: "Configuration".into(),
                msg: warn.join("\n"),
            });
        }
        app
    }

    fn state(&self) -> State {
        let paths = |p: &Panel| p.tabs.iter().map(|t| t.loc.display()).collect::<Vec<_>>();
        State {
            left: paths(&self.panels[0]),
            right: paths(&self.panels[1]),
            left_active: self.panels[0].active,
            right_active: self.panels[1].active,
            active_panel: self.active,
            views: [self.panels[0].view.clone(), self.panels[1].view.clone()],
            split: self.split,
            window: self.window,
            rename_presets: self.rename_presets.clone(),
        }
    }

    fn save_state(&mut self) {
        // an older save still running must not finish after this one
        if let Some(j) = self.save_job.take() {
            let _ = j.join();
        }
        self.state().save_to(&self.state_file);
    }

    /// Saves the session now and then while it changes (on a worker thread: flushing a busy disk takes long).
    fn autosave(&mut self) {
        if self.saved.1.elapsed() < SAVE_EVERY
            || self.save_job.as_ref().is_some_and(|j| !j.is_finished())
        {
            return;
        }
        self.saved.1 = Instant::now();
        let st = self.state();
        if st != self.saved.0 {
            self.saved.0 = st.clone();
            let file = self.state_file.clone();
            self.save_job = Some(std::thread::spawn(move || st.save_to(&file)));
        }
    }

    fn tab(&mut self) -> &mut Tab {
        self.panels[self.active].tab()
    }
    fn other_tab(&mut self) -> &mut Tab {
        self.panels[1 - self.active].tab()
    }
    fn hidden(&self) -> bool {
        self.cfg.show_hidden
    }
    /// Where the active tab is.
    fn loc(&mut self) -> Location {
        self.tab().loc.clone()
    }
    /// The nearest real folder of the active tab (working directory, base of typed relative paths).
    fn host_dir(&mut self) -> PathBuf {
        self.tab().loc.host_dir().to_path_buf()
    }
    /// The active tab's folder on disk, for commands that change files there. Where the tab is not a
    /// folder on disk this tells the user and returns `None`.
    fn fs_cwd(&mut self) -> Option<PathBuf> {
        let p = self.tab().loc.fs_dir().map(Path::to_path_buf);
        if p.is_none() {
            self.not_here();
        }
        p
    }
    /// The other panel's folder on disk (copy / move / link target), like [`App::fs_cwd`].
    fn other_fs_dir(&mut self) -> Option<PathBuf> {
        let p = self.other_tab().loc.fs_dir().map(Path::to_path_buf);
        if p.is_none() {
            self.msg(
                "Not available here",
                "The other panel shows an archive, and archives are read-only.\nOpen a folder there first."
                    .into(),
            );
        }
        p
    }
    fn not_here(&mut self) {
        let msg = if self.tab().loc.archive_file().is_some() {
            "Archives are read-only: this command does not work inside one.\nCopy files out with F5."
        } else {
            "This command works only in a folder on disk."
        };
        self.msg("Not available here", msg.into());
    }
    /// An archive inside an archive cannot be opened as a folder yet.
    fn not_in_archive_yet(&mut self) {
        self.msg(
            "Not available here",
            "Opening an archive that is inside another archive is not supported yet.\nExtract it with F5 first."
                .into(),
        );
    }

    fn msg(&mut self, title: &str, msg: String) {
        self.modal = Some(Modal::Message {
            title: title.into(),
            msg,
        });
    }

    fn reload_all(&mut self) {
        let h = self.hidden();
        for p in &mut self.panels {
            for t in &mut p.tabs {
                t.start_reload(h, None);
            }
        }
        // one shared wait, not one per tab
        let deadline = Instant::now() + panel::QUICK_LOAD;
        for p in &mut self.panels {
            for t in &mut p.tabs {
                t.wait_load(deadline);
            }
        }
    }

    /// Selected files, or the one under the cursor.
    fn sources(&mut self) -> Vec<PathBuf> {
        self.tab().sources()
    }

    /// Opens the folder `path` in the active tab (nothing happens if it is not a folder).
    fn go(&mut self, path: PathBuf, select: Option<String>) {
        let p = path.clone();
        if wincom_core::fsx::within(DISK_WAIT, move || p.is_dir()).unwrap_or(true) {
            self.go_to(path.into(), select);
        }
    }

    /// Opens `loc` in the active tab, with the cursor on `select`.
    fn go_to(&mut self, loc: Location, select: Option<String>) {
        if !panel::exists(&loc) {
            return;
        }
        self.quick = None;
        let h = self.hidden();
        self.tab().navigate(loc, select, h);
    }

    /// Navigates to a typed path; a file path opens its folder with the cursor on the file.
    fn commit_path(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let p = expand(text, &self.host_dir());
        match find(&p) {
            Found::Place(l) => self.go_to(l, None),
            Found::File(dir, name) => self.go(dir, name),
            Found::Missing => self.msg(
                "Error",
                format!("{}: no such file or directory", p.display()),
            ),
        }
    }

    fn open_req(&mut self, r: &cli::Req) {
        let (dir, select): (Location, _) = match find(&r.path) {
            Found::Place(l) => (l, None),
            Found::File(dir, name) => (dir.into(), name),
            Found::Missing => {
                return self.msg(
                    "Error",
                    format!("{}: no such file or directory", r.path.display()),
                )
            }
        };
        let idx = match r.target {
            cli::Target::Active => self.active,
            cli::Target::Left => 0,
            cli::Target::Right => 1,
        };
        let h = self.hidden();
        let panel = &mut self.panels[idx];
        match panel.tabs.iter().position(|t| t.loc == dir) {
            Some(i) => {
                panel.active = i;
                if let Some(n) = select {
                    panel.tabs[i].reload(h, Some(n));
                }
            }
            None => {
                let mut t = Tab::new(dir, h, panel.sort());
                if let Some(n) = select {
                    t.reload(h, Some(n));
                }
                panel.tabs.push(t);
                panel.active = panel.tabs.len() - 1;
            }
        }
        self.active = idx;
        self.quick = None;
    }

    /// Requests from later launches of wincom.
    fn poll_ipc(&mut self, ctx: &egui::Context) {
        let mut any = false;
        while let Some(m) = self.ipc_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            any = true;
            if let ipc::Msg::Open(r) = m {
                self.open_req(&r);
            }
        }
        if any {
            self.show_window(ctx);
        }
    }

    /// Type, permissions, owner, size and date of the file under the cursor.
    fn status_text(&mut self) -> String {
        let t = self.tab();
        let Some(e) = t.current().cloned() else {
            return String::new();
        };
        if e.is_parent {
            return "Parent directory".into();
        }
        let Some(path) = t.loc.entry_path(&e) else {
            // inside an archive: what the archive says
            let mut parts = vec![e.name.clone()];
            if !e.is_dir {
                parts.push(format!(
                    "{} ({} bytes)",
                    wincom_core::entry::format_size(e.size),
                    wincom_core::entry::format_size_full(e.size)
                ));
            }
            if let Some(mt) = e.mtime {
                parts.push(
                    chrono::DateTime::<chrono::Local>::from(mt)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string(),
                );
            }
            if let Some(f) = t.loc.archive_file() {
                parts.push(format!("in {}", f.display()));
            }
            return parts.join("   |   ");
        };
        let key: InfoKey = (path, e.mtime, e.size);
        if let Some((_, rx)) = &self.info_job {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok(text) => {
                    let (k, _) = self.info_job.take().unwrap();
                    self.info = Some((k, text));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    let (k, _) = self.info_job.take().unwrap();
                    self.info = Some((k, e.name.clone()));
                }
            }
        }
        if let Some((k, text)) = &self.info {
            if *k == key {
                return text.clone();
            }
        }
        if e.unknown {
            return format!(
                "{}   |   details cannot be read (no permission to look inside this folder?)",
                e.name
            );
        }
        // reads the file's start: on a worker thread, as a network drive may take long or never answer
        let brief = format!("{}   |   {}", e.name, e.attr_string());
        let same_folder = |k: &InfoKey| k.0.parent() == key.0.parent();
        if self.info_job.as_ref().is_some_and(|(k, _)| same_folder(k)) {
            return brief; // one at a time per folder
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let path = key.0.clone();
        std::thread::spawn(move || tx.send(file_info(&e, &path)));
        // nearly always there at once: no flicker
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(text) => {
                self.info_job = None;
                self.info = Some((key, text.clone()));
                text
            }
            Err(_) => {
                self.info_job = Some((key, rx));
                brief
            }
        }
    }

    /// F10 and the Exit buttons, which are easy to hit by accident: asks first. While operations run, `quit`
    /// has its own warning, and one question is enough.
    fn ask_quit(&mut self, ctx: &egui::Context) {
        if self.cfg.confirm_quit && !self.queue.active() && self.stopping.is_none() {
            self.modal = Some(Modal::Quit);
        } else {
            self.quit(ctx);
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        if self.stopping.is_some() {
            return; // already on the way out
        }
        if self.queue.active() && !self.quit_warned {
            self.quit_warned = true;
            self.msg(
                    "Operations running",
                    "Copy/move/delete operations are still running. Quit again to cancel them and exit.\n\
                     Files already finished are kept; the one being written is removed."
                        .into(),
                );
            self.show_window(ctx); // it may be hidden or minimized
            return;
        }
        // also for cancelled ones that still wait for the disk
        if self.queue.running() || self.queue.active() {
            self.queue.cancel_all();
            self.stopping = Some(Instant::now());
            self.msg("Quitting", "Stopping the running operations...".into());
            return;
        }
        self.finish_quit(ctx);
    }

    /// Exits as soon as cancelled operations have stopped.
    fn poll_stopping(&mut self, ctx: &egui::Context) {
        let Some(t) = self.stopping else { return };
        if !self.queue.running() || t.elapsed() > STOP_WAIT {
            self.finish_quit(ctx);
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn finish_quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        self.save_state();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.window_hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.window_hidden = true;
        self.hidden_with_question = self.has_question();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    /// Without the icon there would be no way back to a hidden window.
    fn can_hide_in_tray(&self) -> bool {
        self.can_hide && self.tray.as_ref().is_some_and(|t| t.online.load(Relaxed))
    }

    /// A dialog is open, or an operation waits for an answer.
    fn has_question(&self) -> bool {
        self.modal.is_some() || self.queue.jobs.iter().any(|j| j.waiting_for_user())
    }

    /// Brings the hidden window back when the tray icon is gone, or when something new has to be answered.
    fn check_hidden(&mut self, ctx: &egui::Context) {
        if !self.window_hidden || self.quitting {
            return;
        }
        let question = self.has_question();
        if !self.can_hide_in_tray() || (question && !self.hidden_with_question) {
            self.show_window(ctx);
        }
        self.hidden_with_question &= question;
    }

    /// Notes the size of the window, for the next start.
    fn remember_window(&mut self, ctx: &egui::Context) {
        let (maximized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            (v.maximized.unwrap_or(false), v.fullscreen.unwrap_or(false))
        });
        self.window.maximized = maximized;
        // the size to go back to is the one from before
        if !maximized && !fullscreen {
            let size = ctx.viewport_rect().size() * ctx.zoom_factor();
            (self.window.width, self.window.height) = (size.x, size.y);
        }
    }

    fn poll_chmod(&mut self) {
        let Some(slot) = self.pending_chmod.clone() else {
            return;
        };
        let Some(errs) = slot.lock().unwrap().take() else {
            return;
        };
        self.pending_chmod = None;
        self.reload_all();
        if !errs.is_empty() {
            self.msg(
                "Permissions",
                errs.into_iter().take(15).collect::<Vec<_>>().join("\n"),
            );
        }
    }

    fn show_tool_windows(&mut self, ctx: &egui::Context, enter: bool) {
        let size = self.theme.font.size;
        if let Some(mut w) = self.props.take() {
            match w.show(ctx, enter) {
                props::Outcome::None => self.props = Some(w),
                props::Outcome::Close => {}
                props::Outcome::Apply {
                    paths,
                    on,
                    off,
                    recursive,
                } => {
                    if on != 0 || off != 0 {
                        let slot = Arc::new(std::sync::Mutex::new(None));
                        let s2 = slot.clone();
                        std::thread::spawn(move || {
                            let r = wincom_core::props::chmod_all(&paths, on, off, recursive);
                            *s2.lock().unwrap() = Some(r);
                        });
                        self.pending_chmod = Some(slot);
                    }
                }
            }
        }
        if let Some(mut w) = self.checksum.take() {
            match w.show(ctx, &self.pal, enter) {
                checksum::Result_::Keep => self.checksum = Some(w),
                checksum::Result_::Close => {}
                checksum::Result_::Message(m) => {
                    self.reload_all();
                    self.msg("Checksums", m);
                }
            }
        }
        if let Some(mut w) = self.search.take() {
            match w.show(ctx, size, enter) {
                search::Outcome::None => self.search = Some(w),
                search::Outcome::Close => {}
                search::Outcome::GoTo(p) => self.reveal(&p),
                search::Outcome::View(p) => {
                    self.search = Some(w);
                    if p.is_file() {
                        self.open_viewer(p);
                    }
                }
            }
        }
        if let Some(mut w) = self.rename.take() {
            match w.show(ctx, size, enter, &mut self.rename_presets) {
                multiren::Outcome::Edit(list) => {
                    let editor = self.cfg.editor.clone();
                    if let Err(e) = self.run_tool(&editor, &list) {
                        w.edit_failed(format!("Cannot start the editor \"{editor}\": {e}"));
                    }
                    self.rename = Some(w);
                }
                multiren::Outcome::None => self.rename = Some(w),
                multiren::Outcome::Close => {}
                multiren::Outcome::Apply(pairs) => {
                    let errs = wincom_core::rename::apply(&w.dir, &pairs);
                    let h = self.hidden();
                    let news: Vec<String> = pairs
                        .iter()
                        .filter(|(o, n)| o != n)
                        .map(|(_, n)| n.to_string_lossy().into_owned())
                        .collect();
                    let t = self.tab();
                    if t.loc.fs_dir() == Some(w.dir.as_path()) {
                        t.selected.clear();
                        t.reload(h, news.first().cloned());
                        if news.len() > 1 {
                            for n in news {
                                if t.entries.iter().any(|e| e.name == n) {
                                    t.selected.insert(n);
                                }
                            }
                        }
                    }
                    self.reload_all();
                    if !errs.is_empty() {
                        self.msg(
                            "Rename",
                            errs.into_iter().take(15).collect::<Vec<_>>().join("\n"),
                        );
                    }
                }
            }
        }
    }

    fn poll_changes(&mut self) {
        if self.last_poll.elapsed() < Duration::from_millis(1000) {
            return;
        }
        self.last_poll = Instant::now();
        // archives no tab shows any more leave the cache (performance rule 3)
        wincom_core::archive::trim();
        let drives = wincom_core::drives::list();
        if drives != self.drives {
            self.drives = drives;
        }
        // while the watcher is stuck on a dead network drive, it reports nothing for the other panel either
        let inotify = self.watcher.is_some() && self.watch_job.is_none();
        for p in &mut self.panels {
            let t = p.tab();
            // without inotify, and for places it cannot watch (not a folder on disk), compare mtimes
            if inotify && t.loc.fs_dir().is_some() {
                continue;
            }
            t.check_changed();
        }
    }

    /// While a folder loads, looks again soon whether it is ready.
    fn wake_for_loads(&self, ctx: &egui::Context) {
        let mut tabs = self.panels.iter().flat_map(|p| &p.tabs);
        if tabs.any(|t| t.loading.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    /// Finished background loads, and live updates from inotify (throttled to one reload per 200 ms).
    fn poll_fs(&mut self, ctx: &egui::Context) {
        let h = self.cfg.show_hidden;
        for p in &mut self.panels {
            for t in &mut p.tabs {
                t.poll_load(h);
                t.poll_check(h);
            }
        }
        if let Some(rx) = &self.watch_job {
            if matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                return;
            }
            self.watch_job = None;
            // a tab that was not watched meanwhile (tab switch) may be stale
            for p in &mut self.panels {
                p.tab().check_changed();
            }
        }
        let Some(watcher) = self.watcher.clone() else {
            return;
        };
        let paths: Vec<PathBuf> = self
            .panels
            .iter()
            .filter_map(|p| p.tabs[p.active].loc.fs_dir().map(Path::to_path_buf))
            .collect();
        let w = watcher.lock().unwrap_or_else(|e| e.into_inner());
        // a folder that cannot be watched (it is gone) is tried again every second
        let asked =
            |(p, t): &(Vec<PathBuf>, Instant)| *p == paths && t.elapsed() < Duration::from_secs(1);
        if w.watched() != paths.iter().cloned().collect()
            && !self.watch_asked.as_ref().is_some_and(asked)
        {
            drop(w);
            self.watch_asked = Some((paths.clone(), Instant::now()));
            let (tx, rx) = std::sync::mpsc::channel();
            let c = ctx.clone();
            std::thread::spawn(move || {
                let mut w = watcher.lock().unwrap_or_else(|e| e.into_inner());
                w.set_paths(&paths);
                drop(w);
                let _ = tx.send(());
                c.request_repaint();
            });
            self.watch_job = Some(rx);
            return;
        }
        if !w.has_dirty() {
            return;
        }
        let wait = Duration::from_millis(200);
        if self.last_watch_reload.elapsed() < wait {
            ctx.request_repaint_after(wait - self.last_watch_reload.elapsed());
            return;
        }
        self.last_watch_reload = Instant::now();
        let dirty = w.take_dirty();
        drop(w);
        for p in &mut self.panels {
            for t in &mut p.tabs {
                if t.loc.fs_dir().is_some_and(|d| dirty.contains(d)) {
                    t.refresh(h);
                }
            }
        }
    }
}

impl eframe::App for App {
    /// Everything that goes on without the user looking: runs before each `ui`, and alone (without `ui`) while the
    /// window is hidden or minimised. The tray icon, later launches and the queue must work then too.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_queue();
        self.poll_archive_opens();
        self.poll_listing_passwords();
        if !self.queue.active() {
            self.quit_warned = false; // the next quit with new operations running asks again
        }
        self.poll_stopping(ctx);
        self.poll_chmod();
        self.poll_fs(ctx);
        if self.start_hidden {
            self.start_hidden = false;
            self.hide_window(ctx);
        }
        self.poll_ipc(ctx);
        if self.modal.is_none() {
            self.poll_changes();
        }
        // system tray: commands from the icon, and the close button minimizes to the tray
        while let Some(c) = self.tray.as_ref().and_then(|t| t.rx.try_recv().ok()) {
            match c {
                tray::Cmd::Quit => self.quit(ctx),
                tray::Cmd::Show => self.show_window(ctx),
                tray::Cmd::Toggle => {
                    let focused = ctx.input(|i| i.viewport().focused.unwrap_or(false));
                    if self.window_hidden || !focused || !self.can_hide_in_tray() {
                        self.show_window(ctx)
                    } else {
                        self.hide_window(ctx)
                    }
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            if self.can_hide_in_tray() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hide_window(ctx);
            } else if self.queue.active() || self.queue.running() || self.stopping.is_some() {
                // without a tray the close button quits: same rules as F10, never cut a copy off mid-file
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.quit(ctx);
            }
        }
        self.check_hidden(ctx);
        self.follow_desktop_theme();
        let busy = self
            .panels
            .iter()
            .any(|p| p.tabs.iter().any(|t| t.sizes_busy()));
        let ops_busy = self.queue.active();
        ctx.request_repaint_after(Duration::from_millis(if busy || ops_busy {
            100
        } else {
            1000
        }));
        self.wake_for_loads(ctx);
        self.autosave();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.remember_window(&ctx);
        if self.theme_dirty {
            theme::apply(&ctx, &self.theme);
            self.theme_dirty = false;
        }
        // All keyboard handling is ours. egui's own focus navigation (Tab/arrows) would otherwise focus hidden
        // widgets (menu buttons, column headers) and make Enter "click" them.
        let conflict_open = self.queue.jobs.iter().any(|j| j.waiting_for_user());
        let tool_open = self.checksum.is_some()
            || self.props.is_some()
            || self.search.is_some()
            || self.rename.is_some();
        let editing = conflict_open || self.path_edit.is_some() || tool_open;
        // One press of Enter answers one dialog: the one that was open when it was pressed. A dialog that this
        // very press opens (or uncovers) must not take it too, and holding the key down answers nothing more.
        let enter = ctx.input_mut(|i| {
            i.events.retain(|e| {
                !matches!(
                    e,
                    Event::Key {
                        key: Key::Enter,
                        repeat: true,
                        ..
                    }
                )
            });
            i.key_pressed(Key::Enter)
        });
        let modal_open = self.modal.is_some();
        let modal_enter = enter && modal_open;
        let tool_enter = enter && !modal_open && tool_open;
        let conflict_keys = conflict_open && !modal_open && !tool_open && self.path_edit.is_none();
        if self.modal.is_none() && !editing {
            ctx.memory_mut(|m| m.stop_text_input());
        }
        if self.modal.is_none() && !editing {
            self.handle_input(&ctx);
        }

        let mut menu_pick = None;
        egui::Panel::top("menu").show(ui, |ui| {
            menu_pick = self.menu_bar(ui);
        });
        if !self.cfg.toolbar.is_empty() {
            egui::Panel::top("toolbar").show(ui, |ui| {
                if let Some(a) = self.toolbar(ui) {
                    menu_pick = Some(a);
                }
            });
        }
        if let Some(a) = menu_pick {
            if a == Action::Quit {
                self.ask_quit(&ctx);
            } else {
                self.action(a);
            }
        }

        let mut btn_pick = None;
        egui::Panel::bottom("buttons").show(ui, |ui| {
            let n = self.cfg.buttons.len().max(1) as f32;
            let w = (ui.available_width() - ui.spacing().item_spacing.x * (n - 1.0)) / n;
            ui.horizontal(|ui| {
                for b in &self.cfg.buttons {
                    if ui
                        .add_sized([w, 32.0], egui::Button::new(&b.label))
                        .clicked()
                    {
                        btn_pick = keys::parse_action(&b.action);
                    }
                }
            });
        });
        if let Some(a) = btn_pick {
            if a == Action::Quit {
                self.ask_quit(&ctx);
            } else {
                self.action(a);
            }
        }

        if self.cfg.status_bar {
            let text = self.status_text();
            if self.info_job.is_some() {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            egui::Panel::bottom("info").show(ui, |ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(text).color(self.pal.header_text))
                        .truncate(),
                );
            });
        }
        self.ops_strip(ui);

        let quick = self.quick.clone().map(|q| {
            let miss = self.quick_miss();
            (q, miss)
        });
        let mut events = [panel::PanelEvent::default(), panel::PanelEvent::default()];
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 6)))
            .show(ui, |ui| {
                let size = self.theme.font.size;
                let row_h = if self.theme.row_height > 0.0 {
                    self.theme.row_height
                } else {
                    (size * 1.8).round()
                };
                ui.spacing_mut().item_spacing.x = 8.0;
                // two panels with a draggable splitter between them (double-click resets to 50/50)
                let gap = 8.0;
                let total = ui.available_rect_before_wrap();
                let usable = (total.width() - gap).max(100.0);
                let lw = (usable * self.split).round();
                let left = egui::Rect::from_min_size(total.min, egui::vec2(lw, total.height()));
                let right = egui::Rect::from_min_max(
                    egui::pos2(total.min.x + lw + gap, total.min.y),
                    total.max,
                );
                let handle = egui::Rect::from_min_max(
                    egui::pos2(left.right(), total.top()),
                    egui::pos2(right.left(), total.bottom()),
                );
                let hr = ui.interact(
                    handle,
                    ui.make_persistent_id("splitter"),
                    egui::Sense::click_and_drag(),
                );
                if hr.hovered() || hr.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if hr.dragged() {
                    self.split = ((lw + hr.drag_delta().x) / usable).clamp(0.15, 0.85);
                }
                if hr.double_clicked() {
                    self.split = 0.5;
                }
                for (i, rect) in [left, right].into_iter().enumerate() {
                    self.panels[i].rect = rect;
                    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    events[i] = panel::draw(
                        &mut cui,
                        &mut self.panels[i],
                        &self.pal,
                        self.active == i,
                        i,
                        size,
                        row_h,
                        self.path_edit
                            .as_mut()
                            .filter(|p| p.0 == i)
                            .map(|p| &mut p.1),
                        if self.active == i {
                            quick.as_ref().map(|(q, m)| (q.as_str(), *m))
                        } else {
                            None
                        },
                    );
                }
            });
        for (i, e) in events.into_iter().enumerate() {
            if e.activate {
                self.active = i;
                self.quick = None;
            }
            if let Some(row) = e.drag {
                if !modal_open && !editing {
                    self.start_drag(i, row);
                }
            }
            if let Some((row, pos)) = e.context {
                self.open_ctx_menu(i, row, pos);
            }
            if let Some(t) = e.tab_click {
                self.panels[i].active = t;
                self.active = i;
            }
            if let Some(k) = e.sort {
                self.sort_by(k);
            }
            if e.open {
                self.open_current();
            }
            if let Some(d) = e.drive_click {
                self.active = i;
                self.go(d, None);
            }
            if e.goto_other {
                self.active = i;
                let l = self.panels[1 - i].tab().loc.clone();
                self.go_to(l, None);
            }
            if e.path_cancel {
                self.path_edit = None;
            }
            if e.path_commit {
                if let Some((_, (text, _))) = self.path_edit.take() {
                    self.active = i;
                    self.commit_path(&text);
                }
            }
        }
        self.drag_and_drop(&ctx, modal_open || conflict_open || tool_open);
        self.show_context_menu(&ctx);
        // the topmost dialog comes last: see `hold`
        self.show_ops_window(&ctx);
        self.show_tool_windows(&ctx, tool_enter);
        self.show_pending_conflict(&ctx, conflict_keys);
        self.show_modal(&ctx, modal_enter);
        let (pal, size) = (&self.pal, self.theme.font.size);
        self.viewers.retain_mut(|v| !v.show(&ctx, pal, size));
        // keys and clicks above may have opened a folder, after `logic` chose when to wake up
        self.wake_for_loads(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_state();
        self.arc_open.temp.cleanup();
        if self.ipc_rx.is_some() {
            ipc::stop();
        }
    }
}

fn main() -> eframe::Result {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let (reqs, hidden) = match cli::parse(std::env::args_os().skip(1), &cwd) {
        cli::Parsed::Version => {
            println!("wincom {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        cli::Parsed::Help => {
            println!("{}", cli::USAGE);
            return Ok(());
        }
        cli::Parsed::Error(e) => {
            eprintln!("wincom: {e}");
            std::process::exit(2);
        }
        cli::Parsed::Run { reqs, hidden } => (reqs, hidden),
    };
    let (cfg, problem) = Config::load();
    // a second launch hands its folders to the running window and exits; autostart while already running has
    // nothing to do
    let ctx = Arc::new(std::sync::OnceLock::new());
    let mut ipc_rx = None;
    if cfg.single_instance {
        match ipc::start(&ipc::folder(), &reqs, hidden) {
            ipc::Start::HandedOver => return Ok(()),
            ipc::Start::First(i) => ipc_rx = Some(i.listen(ctx.clone())),
            ipc::Start::Alone => {}
        }
    }
    let state_file = State::path();
    let (state, state_problem) = State::load_from(&state_file);
    let mut opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([state.window.width, state.window.height])
            .with_maximized(state.window.maximized)
            .with_min_inner_size([900.0, 500.0])
            .with_title(concat!("wincom ", env!("CARGO_PKG_VERSION")))
            .with_app_id("wincom")
            .with_icon(egui::IconData {
                rgba: tray::icon_rgba(64),
                width: 64,
                height: 64,
            }),
        ..Default::default()
    };
    let start = Start {
        can_hide: cfg.tray && tray::use_x11(&mut opts),
        warn: problem.into_iter().chain(state_problem).collect(),
        cfg,
        state,
        state_file,
        ipc_rx,
        reqs,
        hidden,
    };
    eframe::run_native(
        "wincom",
        opts,
        Box::new(move |cc| {
            let _ = ctx.set(cc.egui_ctx.clone());
            Ok(Box::new(App::new(cc, start)))
        }),
    )
}
