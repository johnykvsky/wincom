//! System tray icon: Linux uses StatusNotifierItem over D-Bus (`ksni`), macOS uses the menu bar
//! (NSStatusItem via `tray-icon`). Both expose the same `Tray`/`Cmd` API.
#[cfg_attr(target_os = "macos", allow(dead_code))] // `Toggle` (left click on the icon) is Linux-only: macOS opens the menu
pub enum Cmd {
    Toggle,
    Show,
    Quit,
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{start, Tray};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::start;

#[cfg(target_os = "macos")]
pub use macos::Tray;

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
