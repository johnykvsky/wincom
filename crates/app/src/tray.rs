//! System tray icon (StatusNotifierItem over D-Bus; works on KDE, Cinnamon/XApp, XFCE, GNOME with AppIndicator).
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};

pub enum Cmd {
    Toggle,
    Show,
    Quit,
}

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

/// App icon (two panels on a blue tile) as RGBA, used for the tray and the window.
pub fn icon_rgba(n: usize) -> Vec<u8> {
    let mut px = vec![0u8; n * n * 4];
    let f = n as f32;
    let (r, m, gap) = (f * 0.16, f * 0.15, f * 0.04);
    let put = |px: &mut Vec<u8>, x: usize, y: usize, c: [u8; 4]| {
        let i = (y * n + x) * 4;
        px[i..i + 4].copy_from_slice(&c);
    };
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // rounded tile
            let (dx, dy) = (
                (fx - f / 2.0).abs() - (f / 2.0 - r),
                (fy - f / 2.0).abs() - (f / 2.0 - r),
            );
            if dx.max(0.0).hypot(dy.max(0.0)) > r {
                continue;
            }
            put(&mut px, x, y, [0x2f, 0x5f, 0x87, 255]);
            let (top, bottom) = (m, f - m);
            let in_left = fx >= m && fx <= f / 2.0 - gap && fy >= top && fy <= bottom;
            let in_right = fx >= f / 2.0 + gap && fx <= f - m && fy >= top && fy <= bottom;
            if in_left || in_right {
                let rel = (fy - top) / (bottom - top);
                let c = if rel < 0.16 {
                    [0x6f, 0xb0, 0xe0, 255]
                } else if (((rel - 0.16) * 9.0) as usize).is_multiple_of(2) && rel > 0.22 {
                    [0xd8, 0xdc, 0xe0, 255]
                } else {
                    [0x23, 0x26, 0x29, 255]
                };
                put(&mut px, x, y, c);
            }
        }
    }
    px
}
