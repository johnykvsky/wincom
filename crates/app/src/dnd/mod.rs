//! Drag and drop of files: between the panels, out to other applications and in from them.
//!
//! winit cannot start a drag, and what it reports about files dropped on the window lacks the position (and on X11
//! it replaces links by what they point to). So on X11 [`x11`] speaks the XDND protocol itself, both ways. On macOS
//! AppKit runs the drag ([`macos`]) and winit reports the drops. On Wayland only drags inside the window work.
use super::*;
use eframe::egui::{Pos2, Rect};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Mutex;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "x11.rs"]
mod native;
#[cfg(target_os = "linux")]
mod uri;

/// Files dropped on the window.
pub struct Dropped {
    pub paths: Vec<PathBuf>,
    /// in the window, in physical pixels
    pub pos: Pos2,
    /// chosen with Ctrl (copy) or Shift (move); otherwise the user is asked
    pub how: Option<OpKind>,
}

/// What the native side and the UI tell each other.
struct Shared {
    ctx: egui::Context,
    tx: Sender<Dropped>,
    /// where files being dragged are over the window, in physical pixels
    hover: Mutex<Option<Pos2>>,
    /// a dialog is open: nothing can be dropped now
    blocked: AtomicBool,
}

impl Shared {
    fn set_hover(&self, pos: Option<Pos2>) {
        let mut h = self.hover.lock().unwrap_or_else(|e| e.into_inner());
        if *h != pos {
            *h = pos;
            self.ctx.request_repaint();
        }
    }

    fn deliver(&self, d: Dropped) {
        self.set_hover(None);
        let _ = self.tx.send(d);
        self.ctx.request_repaint();
    }
}

/// State of a drag that the native side runs.
#[derive(Default)]
struct Running {
    cancel: AtomicBool,
    done: AtomicBool,
}

/// A drag that started in one of the panels.
struct Own {
    paths: Vec<PathBuf>,
    /// `None`: no native drags here, the UI follows the pointer itself
    running: Option<Arc<Running>>,
}

pub struct Dnd {
    shared: Arc<Shared>,
    rx: Receiver<Dropped>,
    native: Option<native::Native>,
    own: Option<Own>,
    /// the "Copy here / Move here" menu
    ask: Option<Ask>,
}

struct Ask {
    pos: Pos2,
    paths: Vec<PathBuf>,
    dest: PathBuf,
    fresh: bool,
}

/// Where a drop at some point would go.
struct Target {
    /// what to highlight: the folder's row, or the panel
    rect: Rect,
    /// `None`: the panel shows an archive
    dir: Option<PathBuf>,
}

/// The dropped files that are not in `dest` yet; nothing at all when a folder is dropped on or into itself.
pub(super) fn to_transfer(paths: &[PathBuf], dest: &Path) -> Vec<PathBuf> {
    if paths.iter().any(|p| dest.starts_with(p)) {
        return vec![];
    }
    paths
        .iter()
        .filter(|p| p.parent() != Some(dest))
        .cloned()
        .collect()
}

fn how(ctrl: bool, shift: bool) -> Option<OpKind> {
    match (ctrl, shift) {
        (true, false) => Some(OpKind::Copy),
        (false, true) => Some(OpKind::Move),
        _ => None,
    }
}

fn label(paths: &[PathBuf]) -> String {
    match paths {
        [p] => p
            .file_name()
            .unwrap_or(p.as_os_str())
            .to_string_lossy()
            .into_owned(),
        _ => format!("{} items", paths.len()),
    }
}

impl Dnd {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Dnd {
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            ctx: cc.egui_ctx.clone(),
            tx,
            hover: Mutex::new(None),
            blocked: AtomicBool::new(false),
        });
        Dnd {
            native: native::Native::new(cc, shared.clone()),
            shared,
            rx,
            own: None,
            ask: None,
        }
    }

    /// macOS ends a drag without telling winit that the button was released: do it here.
    pub fn fix_input(&self, raw: &mut egui::RawInput) {
        if self.native.as_ref().is_some_and(|n| n.take_released()) {
            raw.events.push(Event::PointerButton {
                pos: Pos2::ZERO,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            });
            raw.events.push(Event::PointerGone);
        }
    }
}

impl App {
    /// Starts dragging entry `row` of panel `panel`: the whole selection if the entry is part of it.
    pub(super) fn start_drag(&mut self, panel: usize, row: usize) {
        let paths = self.panels[panel].tab().drag_sources(row);
        if paths.is_empty() {
            return;
        }
        self.quick = None;
        self.ctx_menu = None;
        self.dnd.ask = None;
        let running = self.dnd.native.as_ref().and_then(|n| n.start(&paths));
        self.dnd.own = Some(Own { paths, running });
    }

    fn drop_target(&mut self, pos: Pos2) -> Option<Target> {
        let p = self.panels.iter_mut().find(|p| p.rect.contains(pos))?;
        let rect = p.rect;
        let t = p.tab();
        if let Some((e, row)) = t.entry_at(pos) {
            if e.is_dir {
                let dir = if e.is_parent {
                    t.loc.fs_dir().and_then(Path::parent).map(Path::to_path_buf)
                } else {
                    t.loc.entry_path(e)
                };
                if dir.is_some() {
                    return Some(Target { rect: row, dir });
                }
            }
        }
        Some(Target {
            rect,
            dir: t.loc.fs_dir().map(Path::to_path_buf),
        })
    }

    /// Follows a drag, handles drops. Runs after the panels were drawn; `blocked`: a dialog is open.
    pub(super) fn drag_and_drop(&mut self, ctx: &egui::Context, blocked: bool) {
        self.dnd.shared.blocked.store(blocked, Relaxed);
        let scale = ctx.pixels_per_point();
        self.follow_own_drag(ctx, scale);
        self.winit_drops(ctx);
        while let Ok(d) = self.dnd.rx.try_recv() {
            if !blocked {
                self.dropped(ctx, d, scale);
            }
        }
        let hover = *self
            .dnd
            .shared
            .hover
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let (Some(px), false) = (hover, blocked) {
            self.show_hover(ctx, (px.to_vec2() / scale).to_pos2());
        }
        self.show_drop_menu(ctx);
    }

    fn follow_own_drag(&mut self, ctx: &egui::Context, scale: f32) {
        let Some(own) = &self.dnd.own else { return };
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        if let Some(r) = &own.running {
            if esc {
                r.cancel.store(true, Relaxed);
            }
            if r.done.load(Relaxed) {
                self.dnd.own = None;
            }
            return;
        }
        let (pos, down, m) = ctx.input(|i| {
            (
                i.pointer.latest_pos(),
                i.pointer.primary_down(),
                i.modifiers,
            )
        });
        let px = pos.map(|p| (p.to_vec2() * scale).to_pos2());
        if down && !esc {
            return self.dnd.shared.set_hover(px);
        }
        self.dnd.shared.set_hover(None);
        let paths = self.dnd.own.take().unwrap().paths;
        if let (Some(pos), false) = (px, esc) {
            self.dnd.shared.deliver(Dropped {
                paths,
                pos,
                how: how(m.command, m.shift),
            });
        }
    }

    /// Files dropped the way winit reports them: always on macOS, on X11 only from an application that does not
    /// know about XDND proxies.
    fn winit_drops(&mut self, ctx: &egui::Context) {
        let Some(n) = &self.dnd.native else { return };
        let (hovering, paths) = ctx.input(|i| {
            let d = &i.raw.dropped_files;
            (
                !i.raw.hovered_files.is_empty(),
                d.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>(),
            )
        });
        if !paths.is_empty() {
            if let Some(pos) = n.pointer() {
                self.dnd.shared.deliver(Dropped {
                    paths,
                    pos,
                    how: None,
                });
            }
        } else if cfg!(target_os = "macos") {
            self.dnd
                .shared
                .set_hover(if hovering { n.pointer() } else { None });
            if hovering {
                // winit does not report the pointer moving meanwhile
                ctx.request_repaint_after(Duration::from_millis(30));
            }
        }
    }

    fn dropped(&mut self, ctx: &egui::Context, d: Dropped, scale: f32) {
        let pos = (d.pos.to_vec2() / scale).to_pos2();
        let Some(t) = self.drop_target(pos) else {
            return;
        };
        if d.paths.is_empty() {
            return self.msg(
                "Drop",
                "Only files and folders on disk can be dropped here.".into(),
            );
        }
        let Some(dest) = t.dir else {
            return self.msg(
                "Not available here",
                "This panel shows an archive, and archives are read-only.\nOpen a folder there first."
                    .into(),
            );
        };
        let paths = to_transfer(&d.paths, &dest);
        if paths.is_empty() {
            return;
        }
        if let Some(kind) = d.how {
            return self.start_op(kind, paths, Some(dest), true);
        }
        self.ctx_menu = None;
        self.dnd.ask = Some(Ask {
            pos,
            paths,
            dest,
            fresh: true,
        });
        // the files may come from another application, which still has the keyboard
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Highlights where the files would go, and shows what is being dragged next to the pointer.
    fn show_hover(&mut self, ctx: &egui::Context, pos: Pos2) {
        let Some(t) = self.drop_target(pos) else {
            return;
        };
        let own = self.dnd.own.as_ref();
        let useful = t
            .dir
            .as_ref()
            .is_some_and(|d| own.is_none_or(|o| !to_transfer(&o.paths, d).is_empty()));
        let p = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::NULL.with("dnd_hover"),
        ));
        if useful {
            p.rect_stroke(
                t.rect,
                2.0,
                egui::Stroke::new(2.0, self.pal.path_active_bg),
                egui::StrokeKind::Inside,
            );
        }
        // on macOS the system draws the dragged files
        let Some(own) = own.filter(|_| !cfg!(target_os = "macos")) else {
            return;
        };
        let font = egui::FontId::proportional(self.theme.font.size);
        let text = p.layout_no_wrap(label(&own.paths), font, self.pal.cursor_text);
        let at = pos + egui::vec2(16.0, 12.0);
        let bg = Rect::from_min_size(at, text.size()).expand(4.0);
        p.rect_filled(bg, 3.0, self.pal.cursor_bg);
        p.galley(at, text, self.pal.cursor_text);
    }

    fn show_drop_menu(&mut self, ctx: &egui::Context) {
        let Some(mut a) = self.dnd.ask.take() else {
            return;
        };
        let mut pick = None;
        let mut close = false;
        let area = egui::Area::new(egui::Id::NULL.with("drop_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(a.pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(190.0);
                    ui.set_max_width(420.0);
                    ui.spacing_mut().button_padding = egui::vec2(8.0, 3.0);
                    let what = format!("{} -> {}", label(&a.paths), a.dest.display());
                    ui.add(egui::Label::new(egui::RichText::new(what).weak()).truncate());
                    ui.separator();
                    let mut item = |label: &str, key: &str| {
                        // macOS does not tell which keys were held at the drop
                        let key = if cfg!(target_os = "macos") && key != "Esc" {
                            " "
                        } else {
                            key
                        };
                        let b = egui::Button::new(label).frame(false).shortcut_text(key);
                        ui.add_sized([ui.available_width(), 0.0], b).clicked()
                    };
                    if item("Copy here", "Ctrl+drag") {
                        pick = Some(OpKind::Copy);
                    }
                    if item("Move here", "Shift+drag") {
                        pick = Some(OpKind::Move);
                    }
                    close = item("Cancel", "Esc");
                });
            });
        let outside = !a.fresh
            && ctx.input(|i| i.pointer.any_pressed())
            && ctx
                .pointer_interact_pos()
                .is_some_and(|p| !area.response.rect.contains(p));
        a.fresh = false;
        if let Some(kind) = pick {
            self.start_op(kind, a.paths, Some(a.dest), true);
        } else if !close && !outside && !ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.dnd.ask = Some(a);
        }
    }
}
