//! Linux system tray icon (works on KDE, Cinnamon/XApp, XFCE, GNOME with AppIndicator).
use super::tray_icon::{Entry, Event, Look, Picture, TrayIcon};
use super::{icon_rgba, Cmd};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// How long the first question may hold up the window: only then is it known whether it can start in the tray.
const FIRST_ANSWER: Duration = Duration::from_secs(1);

/// The icon, which is removed on drop.
pub struct Tray {
    pub rx: mpsc::Receiver<Cmd>,
    /// false while nothing on the desktop shows the icon (then closing the window must really close it)
    pub online: Arc<AtomicBool>,
    _icon: Option<TrayIcon>,
}

fn look() -> Look {
    Look {
        id: "wincom",
        title: "wincom".into(),
        detail: String::new(),
        pictures: vec![Picture::from_rgba(64, icon_rgba(64))],
        menu: vec![
            Entry::item("show", "Show wincom"),
            Entry::separator(),
            Entry::item("quit", "Quit").icon("application-exit"),
        ],
    }
}

fn tell(event: Event, online: &AtomicBool, tx: &mpsc::Sender<Cmd>) {
    let cmd = match event {
        Event::Online(shown) => return online.store(shown, Relaxed),
        Event::Click => Cmd::Toggle,
        Event::Menu("show") => Cmd::Show,
        Event::Menu("quit") => Cmd::Quit,
        _ => return,
    };
    let _ = tx.send(cmd);
}

/// Starts the tray icon. A desktop without a tray may still get one later.
pub fn start(ctx: egui::Context) -> Option<Tray> {
    let (tx, rx) = mpsc::channel();
    let (answered, first) = mpsc::channel();
    let online = Arc::new(AtomicBool::new(false));
    let shown = online.clone();
    let (icon, run) = TrayIcon::new(look(), move |event| {
        tell(event, &shown, &tx);
        let _ = answered.send(());
        ctx.request_repaint(); // also brings a hidden window back when the tray is gone
    });
    std::thread::spawn(move || {
        if let Err(e) = zbus::block_on(run) {
            eprintln!("wincom: cannot use the system tray: {e}");
        }
    });
    let _ = first.recv_timeout(FIRST_ANSWER);
    if !online.load(Relaxed) {
        eprintln!("wincom: no system tray available; without one the close button will exit");
    }
    Some(Tray {
        rx,
        online,
        _icon: Some(icon),
    })
}

/// Makes sure that the window can hide in the tray, if possible: Wayland has no way to hide a window, so there
/// the app runs through XWayland. False when the window can only be closed.
pub fn use_x11(options: &mut eframe::NativeOptions) -> bool {
    use winit::platform::x11::EventLoopBuilderExtX11;
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if !set("WAYLAND_DISPLAY") && !set("WAYLAND_SOCKET") {
        return true;
    }
    if !set("DISPLAY") {
        return false;
    }
    options.event_loop_builder = Some(Box::new(|b| {
        b.with_x11();
    }));
    true
}

/// A tray without an icon, and what sends its commands.
#[cfg(test)]
pub fn fake() -> (Tray, mpsc::Sender<Cmd>) {
    let (tx, rx) = mpsc::channel();
    let tray = Tray {
        rx,
        online: Arc::new(AtomicBool::new(true)),
        _icon: None,
    };
    (tray, tx)
}
