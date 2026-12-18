//! macOS tray icon: a menu-bar item (NSStatusItem) via the `tray-icon` crate.
//! Clicking it opens the menu (Show wincom / Quit); the window is still hidden/shown by the app.
use super::Cmd;
use eframe::egui;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

pub struct Tray {
    pub rx: mpsc::Receiver<Cmd>,
    pub online: Arc<AtomicBool>,
    _icon: TrayIcon,
}

/// Adds the menu-bar icon; `None` when it cannot be created.
pub fn start(ctx: egui::Context) -> Option<Tray> {
    let (tx, rx) = mpsc::channel();
    let online = Arc::new(AtomicBool::new(true));
    let show = MenuItem::new("Show wincom", true, None);
    let quit = MenuItem::new("Quit wincom", true, None);
    let sep = PredefinedMenuItem::separator();
    let menu = Menu::new();
    menu.append(&show).ok()?;
    menu.append(&sep).ok()?;
    menu.append(&quit).ok()?;

    let (show_id, quit_id) = (show.id().clone(), quit.id().clone());
    let tx2 = tx.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let cmd = if event.id == show_id {
            Some(Cmd::Show)
        } else if event.id == quit_id {
            Some(Cmd::Quit)
        } else {
            None
        };
        if let Some(c) = cmd {
            let _ = tx2.send(c);
            ctx.request_repaint();
        }
    })));

    let icon = Icon::from_rgba(
        template_rgba(TEMPLATE_PX),
        TEMPLATE_PX as u32,
        TEMPLATE_PX as u32,
    )
    .ok()?;
    let t = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("wincom")
        .with_icon_templated(icon)
        .with_menu_on_left_click(true)
        .build()
        .ok()?;
    Some(Tray {
        rx,
        online,
        _icon: t,
    })
}

/// Menu-bar icon size in pixels: 18 pt at 2x.
const TEMPLATE_PX: usize = 36;

/// Menu-bar icon: the two panels as a black-on-transparent template image. macOS tints template images
/// itself (dark on a light menu bar, light on a dark one, highlighted while the menu is open), as with
/// the system's own icons; the colored app icon would look out of place there.
fn template_rgba(n: usize) -> Vec<u8> {
    let mut px = vec![0u8; n * n * 4];
    let f = n as f32;
    let (m, gap, line) = (f * 0.1, f * 0.05, (f * 0.07).max(1.5));
    let (top, bottom) = (f * 0.18, f * 0.82);
    let header = top + (bottom - top) * 0.22;
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            if fy < top || fy > bottom {
                continue;
            }
            let panels = [(m, f / 2.0 - gap / 2.0), (f / 2.0 + gap / 2.0, f - m)];
            let on = panels.iter().any(|&(l, r)| {
                fx >= l
                    && fx <= r
                    && (fy <= header // filled title bar
                        || fx < l + line
                        || fx > r - line
                        || fy > bottom - line)
            });
            if on {
                let i = (y * n + x) * 4;
                px[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    px
}
