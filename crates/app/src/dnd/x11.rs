//! XDND (<https://www.freedesktop.org/wiki/Specifications/XDND/>) next to winit, on connections of our own.
//!
//! Drops: the main window names a helper window of ours as its `XdndProxy`, so other applications send their drag
//! messages there instead of to winit.
//!
//! Drags: while the button is down the X server sends all pointer events to winit's connection and nobody else can
//! grab the pointer, so a thread polls the pointer and talks to the window under it.
use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::VecDeque;
use std::sync::Arc;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const VERSION: u32 = 5;
/// How often a drag looks where the pointer is.
const POLL: Duration = Duration::from_millis(10);
/// How long another application may take to say whether it accepts the drop.
const STATUS_WAIT: Duration = Duration::from_secs(1);
/// A window that refuses is asked again this often, also when the pointer rests: many (Nemo, for one) first fetch
/// the list of files and refuse until they have it.
const ASK_AGAIN: Duration = Duration::from_millis(50);
/// How long after the button is released a refusal may still change.
const REFUSED_WAIT: Duration = Duration::from_millis(400);
/// How long another application may take to send, or to fetch, the list of files after the drop.
const DATA_WAIT: Duration = Duration::from_secs(5);
const FINISH_WAIT: Duration = Duration::from_secs(60);

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware, XdndProxy, XdndSelection, XdndTypeList,
        XdndEnter, XdndPosition, XdndStatus, XdndLeave, XdndDrop, XdndFinished,
        XdndActionCopy, XdndActionMove,
        TARGETS, INCR,
        WINCOM_DND,
        UriList: b"text/uri-list",
        TextUtf8: b"text/plain;charset=utf-8",
        Text: b"text/plain",
    }
}

/// A connection with a helper window that is never shown.
struct X {
    c: RustConnection,
    root: Window,
    win: Window,
    a: Atoms,
}

impl X {
    fn new() -> Res<X> {
        let (c, screen) = x11rb::connect(None)?;
        let root = c.setup().roots[screen].root;
        let a = Atoms::new(&c)?.reply()?;
        let win = c.generate_id()?;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .event_mask(EventMask::PROPERTY_CHANGE);
        c.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &aux,
        )?
        .check()?;
        Ok(X { c, root, win, a })
    }

    fn send(&self, to: Window, about: Window, kind: Atom, data: [u32; 5]) -> Res<()> {
        let ev = ClientMessageEvent::new(32, about, kind, data);
        self.c.send_event(false, to, EventMask::NO_EVENT, ev)?;
        self.c.flush()?;
        Ok(())
    }

    /// The first value of a 32-bit property.
    fn prop32(&self, w: Window, prop: Atom) -> Option<u32> {
        let r = self
            .c
            .get_property(false, w, prop, AtomEnum::ANY, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        let v = r.value32()?.next();
        v
    }

    /// Root window coordinates to coordinates in `w`.
    fn translate(&self, w: Window, x: i16, y: i16) -> Option<Pos2> {
        let r = self.c.translate_coordinates(self.root, w, x, y).ok()?;
        let r = r.reply().ok()?;
        Some(egui::pos2(r.dst_x.into(), r.dst_y.into()))
    }

    /// The key that is Escape on this keyboard.
    fn escape_key(&self) -> Option<Keycode> {
        const ESCAPE: Keysym = 0xff1b;
        let s = self.c.setup();
        let n = s.max_keycode - s.min_keycode + 1;
        let r = self.c.get_keyboard_mapping(s.min_keycode, n).ok()?;
        let r = r.reply().ok()?;
        let i = r.keysyms.iter().position(|&k| k == ESCAPE)?;
        Some(s.min_keycode + (i / usize::from(r.keysyms_per_keycode)) as u8)
    }

    /// Is the key held down, whichever window has the keyboard?
    fn key_down(&self, key: Keycode) -> Res<bool> {
        let k = self.c.query_keymap()?.reply()?.keys;
        Ok(k[usize::from(key / 8)] & (1 << (key % 8)) != 0)
    }

    fn pointer(&self) -> Res<QueryPointerReply> {
        Ok(self.c.query_pointer(self.root)?.reply()?)
    }

    /// The next event that `want` picks, within `wait`; the others go to `rest`.
    fn wait_event<T>(
        &self,
        wait: Duration,
        rest: &mut VecDeque<XEvent>,
        want: impl Fn(&XEvent) -> Option<T>,
    ) -> Res<Option<T>> {
        let end = Instant::now() + wait;
        loop {
            match self.c.poll_for_event()? {
                Some(ev) => match want(&ev) {
                    Some(t) => return Ok(Some(t)),
                    None => rest.push_back(ev),
                },
                None if Instant::now() > end => return Ok(None),
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }
}

fn modifiers(m: KeyButMask) -> Option<OpKind> {
    how(
        m.contains(KeyButMask::CONTROL),
        m.contains(KeyButMask::SHIFT),
    )
}

pub struct Native {
    main: Window,
    shared: Arc<Shared>,
}

impl Native {
    /// `None` when the window is not an X11 window (Wayland).
    pub fn new(cc: &eframe::CreationContext<'_>, shared: Arc<Shared>) -> Option<Native> {
        let main = match cc.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(h) => h.window as Window,
            RawWindowHandle::Xcb(h) => h.window.get(),
            _ => return None,
        };
        let s = shared.clone();
        std::thread::spawn(move || {
            // without it winit still takes drops, see `App::winit_drops`
            if let Err(e) = receive(main, &s) {
                eprintln!("wincom: drag and drop: {e}");
            }
        });
        Some(Native { main, shared })
    }

    pub fn start(&self, paths: &[PathBuf]) -> Option<Arc<Running>> {
        let running = Arc::new(Running::default());
        let (r, s, main, paths) = (
            running.clone(),
            self.shared.clone(),
            self.main,
            paths.to_vec(),
        );
        std::thread::spawn(move || {
            if let Err(e) = Drag::run(main, paths, &s, &r) {
                eprintln!("wincom: drag and drop: {e}");
            }
            s.set_hover(None);
            r.done.store(true, Relaxed);
            s.ctx.request_repaint();
        });
        Some(running)
    }

    /// Where the pointer is in the window.
    pub fn pointer(&self) -> Option<Pos2> {
        let x = X::new().ok()?;
        let p = x.pointer().ok()?;
        x.translate(self.main, p.root_x, p.root_y)
    }

    pub fn take_released(&self) -> bool {
        false
    }
}

// ---- drops from other applications ----

/// A drag from another application that is over the window.
struct Incoming {
    source: Window,
    files: bool,
    /// the pointer, in root window coordinates
    at: (i16, i16),
}

fn receive(main: Window, shared: &Shared) -> Res<()> {
    let x = X::new()?;
    let a = &x.a;
    for (w, prop, kind, v) in [
        (x.win, a.XdndProxy, AtomEnum::WINDOW, x.win),
        (x.win, a.XdndAware, AtomEnum::ATOM, VERSION),
        (main, a.XdndProxy, AtomEnum::WINDOW, x.win),
    ] {
        x.c.change_property32(PropMode::REPLACE, w, prop, kind, &[v])?
            .check()?;
    }
    let mut queue = VecDeque::new();
    let mut cur: Option<Incoming> = None;
    loop {
        let ev = match queue.pop_front() {
            Some(e) => e,
            None => x.c.wait_for_event()?,
        };
        let m = match ev {
            XEvent::ClientMessage(m) if m.format == 32 => m,
            XEvent::DestroyNotify(d) if cur.as_ref().is_some_and(|c| c.source == d.window) => {
                cur = None;
                shared.set_hover(None);
                continue;
            }
            _ => continue,
        };
        let d = m.data.as_data32();
        if m.type_ == a.XdndEnter {
            let files = if d[1] & 1 == 0 {
                d[2..].contains(&a.UriList)
            } else {
                let r =
                    x.c.get_property(false, d[0], a.XdndTypeList, AtomEnum::ATOM, 0, 1024)?;
                r.reply()
                    .ok()
                    .is_some_and(|r| r.value32().is_some_and(|mut v| v.any(|t| t == a.UriList)))
            };
            // to notice when the application goes away in the middle of the drag
            let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
            x.c.change_window_attributes(d[0], &aux)?;
            cur = Some(Incoming {
                source: d[0],
                files,
                at: (0, 0),
            });
            continue;
        }
        let Some(c) = cur.as_mut().filter(|c| c.source == d[0]) else {
            continue;
        };
        let accept = c.files && !shared.blocked.load(Relaxed);
        if m.type_ == a.XdndPosition {
            c.at = ((d[2] >> 16) as i16, d[2] as i16);
            // Always "copy": a move is done here, the source must not delete anything itself.
            // Bit 1: keep telling us the position, for the highlight.
            let action = if accept { a.XdndActionCopy } else { 0 };
            let reply = [main, 2 | u32::from(accept), 0, 0, action];
            x.send(c.source, c.source, a.XdndStatus, reply)?;
            shared.set_hover(accept.then(|| x.translate(main, c.at.0, c.at.1)).flatten());
        } else if m.type_ == a.XdndLeave {
            cur = None;
            shared.set_hover(None);
        } else if m.type_ == a.XdndDrop {
            let c = cur.take().unwrap();
            let how = modifiers(x.pointer()?.mask);
            let data = if accept {
                fetch(&x, d[2], &mut queue)?
            } else {
                None
            };
            let ok = data.is_some();
            let action = if ok { a.XdndActionCopy } else { 0 };
            let reply = [main, u32::from(ok), action, 0, 0];
            x.send(c.source, c.source, a.XdndFinished, reply)?;
            shared.set_hover(None);
            if let (Some(data), Some(pos)) = (data, x.translate(main, c.at.0, c.at.1)) {
                let host = std::fs::read("/proc/sys/kernel/hostname").unwrap_or_default();
                shared.deliver(Dropped {
                    paths: uri::decode(&data, host.trim_ascii()),
                    pos,
                    how,
                });
            }
        }
    }
}

/// Asks the source of the drag for the list of files.
fn fetch(x: &X, time: Timestamp, queue: &mut VecDeque<XEvent>) -> Res<Option<Vec<u8>>> {
    let a = &x.a;
    let prop = a.WINCOM_DND;
    x.c.delete_property(x.win, prop)?;
    x.c.convert_selection(x.win, a.XdndSelection, a.UriList, prop, time)?;
    x.c.flush()?;
    let got = x.wait_event(DATA_WAIT, queue, |e| match e {
        XEvent::SelectionNotify(n) if n.selection == a.XdndSelection => Some(n.property),
        _ => None,
    })?;
    if got != Some(prop) {
        return Ok(None);
    }
    let read = || -> Res<GetPropertyReply> {
        let r =
            x.c.get_property(true, x.win, prop, AtomEnum::ANY, 0, u32::MAX / 4)?;
        Ok(r.reply()?)
    };
    let first = read()?;
    if first.type_ != a.INCR {
        return Ok(Some(first.value));
    }
    // a long list comes in pieces; an empty one ends it
    let mut all = vec![];
    loop {
        let next = x.wait_event(DATA_WAIT, queue, |e| match e {
            XEvent::PropertyNotify(n) if n.atom == prop && n.state == Property::NEW_VALUE => {
                Some(())
            }
            _ => None,
        })?;
        if next.is_none() {
            return Ok(None);
        }
        let part = read()?.value;
        if part.is_empty() {
            return Ok(Some(all));
        }
        all.extend(part);
    }
}

// ---- drags to other applications ----

/// What is under the pointer.
enum Under {
    Us,
    Nothing,
    Window {
        win: Window,
        to: Window,
        version: u32,
    },
}

/// The window the files are over now.
struct Over {
    win: Window,
    /// where its messages go: the window or its proxy
    to: Window,
    /// a position was sent and not answered yet
    pending: bool,
    accepts: bool,
    /// position and action last sent, and when
    sent: Option<(u32, Atom, Instant)>,
}

impl Over {
    /// Was this the last thing the window was told?
    fn told(&self, at: u32, action: Atom) -> bool {
        self.sent.is_some_and(|s| (s.0, s.1) == (at, action))
    }
}

struct Drag {
    x: X,
    main: Window,
    uris: String,
    text: String,
    /// X server time when the drag started
    time: (Timestamp, Instant),
    over: Option<Over>,
    finished: bool,
}

impl Drag {
    fn run(main: Window, paths: Vec<PathBuf>, shared: &Shared, state: &Running) -> Res<()> {
        let x = X::new()?;
        // changing a property is how to learn the server's time
        x.c.change_property8(
            PropMode::APPEND,
            x.win,
            x.a.WINCOM_DND,
            AtomEnum::STRING,
            &[],
        )?;
        x.c.flush()?;
        let time = x
            .wait_event(STATUS_WAIT, &mut VecDeque::new(), |e| match e {
                XEvent::PropertyNotify(n) => Some(n.time),
                _ => None,
            })?
            .ok_or("no answer from the X server")?;
        x.c.set_selection_owner(x.win, x.a.XdndSelection, time)?
            .check()?;
        let mut d = Drag {
            x,
            main,
            uris: uri::encode(&paths),
            text: actions::clip_text(&paths),
            time: (time, Instant::now()),
            over: None,
            finished: false,
        };
        let mut last = None;
        let esc = d.x.escape_key();
        loop {
            d.pump()?;
            let esc = match esc {
                Some(k) => d.x.key_down(k)?,
                None => false,
            };
            if esc || state.cancel.load(Relaxed) {
                return d.leave();
            }
            let p = d.x.pointer()?;
            let up = !p.mask.contains(KeyButMask::BUTTON1);
            let here = (p.root_x, p.root_y, p.mask);
            if up || last != Some(here) {
                last = Some(here);
                let under = d.under(p.root_x, p.root_y);
                if let Under::Us = under {
                    d.leave()?;
                    let pos = d.x.translate(main, p.root_x, p.root_y);
                    if let (Some(pos), true) = (pos, up) {
                        shared.deliver(Dropped {
                            paths,
                            pos,
                            how: modifiers(p.mask),
                        });
                        return Ok(());
                    }
                    shared.set_hover(pos);
                } else {
                    shared.set_hover(None);
                    d.enter(under)?;
                }
            }
            // copy unless Shift is held, so that nothing is moved away by accident
            let action = if modifiers(p.mask) == Some(OpKind::Move) {
                d.x.a.XdndActionMove
            } else {
                d.x.a.XdndActionCopy
            };
            let at = (u32::from(p.root_x as u16) << 16) | u32::from(p.root_y as u16);
            d.position(at, action)?;
            if up {
                return d.release(at, action);
            }
            std::thread::sleep(POLL);
        }
    }

    fn now(&self) -> Timestamp {
        self.time
            .0
            .wrapping_add(self.time.1.elapsed().as_millis() as u32)
    }

    /// Answers other applications.
    fn pump(&mut self) -> Res<()> {
        while let Some(ev) = self.x.c.poll_for_event()? {
            match ev {
                XEvent::SelectionRequest(r) => self.serve(&r)?,
                XEvent::ClientMessage(m) if m.format == 32 => {
                    let d = m.data.as_data32();
                    let Some(o) = self.over.as_mut().filter(|o| o.win == d[0]) else {
                        continue;
                    };
                    if m.type_ == self.x.a.XdndStatus {
                        o.pending = false;
                        o.accepts = d[1] & 1 != 0;
                    } else if m.type_ == self.x.a.XdndFinished {
                        self.finished = true;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Hands over the list of files.
    fn serve(&self, r: &SelectionRequestEvent) -> Res<()> {
        let (c, a) = (&self.x.c, &self.x.a);
        let prop = if r.property == 0 {
            r.target
        } else {
            r.property
        };
        let (w, mode) = (r.requestor, PropMode::REPLACE);
        let data = if r.target == a.UriList {
            Some(&self.uris)
        } else if r.target == a.TextUtf8 || r.target == a.Text {
            Some(&self.text)
        } else {
            None
        };
        let mut ok = false;
        if r.target == a.TARGETS {
            let all = [a.TARGETS, a.UriList, a.TextUtf8, a.Text];
            c.change_property32(mode, w, prop, AtomEnum::ATOM, &all)?;
            ok = true;
        } else if let Some(s) = data {
            // more than a request can hold (16 MiB of names) is refused
            if s.len() + 64 < c.maximum_request_bytes() {
                c.change_property8(mode, w, prop, r.target, s.as_bytes())?;
                ok = true;
            }
        }
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: w,
            selection: r.selection,
            target: r.target,
            property: if ok { prop } else { 0 },
        };
        c.send_event(false, w, EventMask::NO_EVENT, answer)?;
        c.flush()?;
        Ok(())
    }

    /// Does `w` take drops? Gives the window to send the messages to, and the protocol version.
    fn aware(&self, w: Window) -> Option<(Window, u32)> {
        let a = &self.x.a;
        let to = self
            .x
            .prop32(w, a.XdndProxy)
            .filter(|&p| self.x.prop32(p, a.XdndProxy) == Some(p))
            .unwrap_or(w);
        Some((to, self.x.prop32(to, a.XdndAware)?.min(VERSION)))
    }

    /// Goes down from the root window to the first window that takes drops.
    fn under(&self, x: i16, y: i16) -> Under {
        let mut w = self.x.root;
        loop {
            let child = self
                .x
                .c
                .translate_coordinates(self.x.root, w, x, y)
                .ok()
                .and_then(|r| r.reply().ok())
                .map_or(0, |r| r.child);
            if child == 0 {
                break;
            }
            if child == self.main {
                return Under::Us;
            }
            if let Some((to, version)) = self.aware(child) {
                return Under::Window {
                    win: child,
                    to,
                    version,
                };
            }
            w = child;
        }
        // some desktops take drops through the root window
        match self.aware(self.x.root) {
            Some((to, version)) if to != self.x.root => Under::Window {
                win: self.x.root,
                to,
                version,
            },
            _ => Under::Nothing,
        }
    }

    fn enter(&mut self, under: Under) -> Res<()> {
        let Under::Window { win, to, version } = under else {
            return self.leave();
        };
        if self.over.as_ref().is_some_and(|o| o.win == win) {
            return Ok(());
        }
        self.leave()?;
        let a = &self.x.a;
        let data = [self.x.win, version << 24, a.UriList, a.TextUtf8, a.Text];
        self.x.send(to, win, a.XdndEnter, data)?;
        self.over = Some(Over {
            win,
            to,
            pending: false,
            accepts: false,
            sent: None,
        });
        Ok(())
    }

    fn leave(&mut self) -> Res<()> {
        if let Some(o) = self.over.take() {
            let data = [self.x.win, 0, 0, 0, 0];
            self.x.send(o.to, o.win, self.x.a.XdndLeave, data)?;
        }
        Ok(())
    }

    /// Tells the window under the pointer where the pointer is, once it has answered the last time.
    fn position(&mut self, at: u32, action: Atom) -> Res<()> {
        let time = self.now();
        let Some(o) = &mut self.over else {
            return Ok(());
        };
        let again = !o.accepts && o.sent.is_some_and(|s| s.2.elapsed() > ASK_AGAIN);
        if !o.pending && (again || !o.told(at, action)) {
            o.sent = Some((at, action, Instant::now()));
            o.pending = true;
            let data = [self.x.win, 0, at, time, action];
            self.x.send(o.to, o.win, self.x.a.XdndPosition, data)?;
        }
        Ok(())
    }

    /// The button was released over another window (or over nothing).
    fn release(&mut self, at: u32, action: Atom) -> Res<()> {
        // the window's last word must be about this very place
        let start = Instant::now();
        while self.over.as_ref().is_some_and(|o| {
            o.pending || !o.told(at, action) || (!o.accepts && start.elapsed() < REFUSED_WAIT)
        }) {
            if start.elapsed() > STATUS_WAIT {
                return self.leave();
            }
            std::thread::sleep(Duration::from_millis(2));
            self.pump()?;
            self.position(at, action)?;
        }
        let Some(o) = self.over.as_ref().filter(|o| o.accepts) else {
            return self.leave();
        };
        let data = [self.x.win, 0, self.now(), 0, 0];
        self.x.send(o.to, o.win, self.x.a.XdndDrop, data)?;
        let end = Instant::now() + FINISH_WAIT;
        while !self.finished && Instant::now() < end {
            std::thread::sleep(POLL);
            self.pump()?;
        }
        Ok(())
    }
}
