//! Linux system tray icon (StatusNotifierItem over D-Bus; works on KDE, Cinnamon/XApp, XFCE, GNOME with AppIndicator).
use super::{icon_rgba, Cmd};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};

pub struct Tray {
    pub rx: mpsc::Receiver<Cmd>,
    /// false when the desktop's tray host has gone away (then closing the window must really close it)
    pub online: Arc<AtomicBool>,
    _handle: ksni::blocking::Handle<Inner>,
}

struct Inner {
    tx: mpsc::Sender<Cmd>,
    ctx: egui::Context,
    online: Arc<AtomicBool>,
}

impl Inner {
    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        self.ctx.request_repaint();
    }
}

impl ksni::Tray for Inner {
    fn id(&self) -> String {
        "wincom".into()
    }
    fn title(&self) -> String {
        "wincom".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let mut data = icon_rgba(64);
        for px in data.as_chunks_mut::<4>().0 {
            px.rotate_right(1);
        } // RGBA -> ARGB
        vec![ksni::Icon {
            width: 64,
            height: 64,
            data,
        }]
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Cmd::Toggle);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: "Show wincom".into(),
                activate: Box::new(|t: &mut Self| t.send(Cmd::Show)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|t: &mut Self| t.send(Cmd::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
    fn watcher_online(&self) {
        self.online.store(true, Relaxed);
    }
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.online.store(false, Relaxed);
        true
    }
}

/// Starts the tray icon; `None` when the desktop has no StatusNotifier host.
pub fn start(ctx: egui::Context) -> Option<Tray> {
    use ksni::blocking::TrayMethods;
    let (tx, rx) = mpsc::channel();
    let online = Arc::new(AtomicBool::new(true));
    match (Inner {
        tx,
        ctx,
        online: online.clone(),
    })
    .spawn()
    {
        Ok(handle) => Some(Tray {
            rx,
            online,
            _handle: handle,
        }),
        Err(e) => {
            eprintln!("wincom: no system tray available ({e}); the close button will exit");
            None
        }
    }
}
