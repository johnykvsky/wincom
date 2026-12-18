use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle};
use std::sync::Arc;
use wincom_core::config::{Colors, Theme};

pub fn hex(s: &str) -> Color32 {
    let s = s.trim_start_matches('#');
    let v = |i: usize| u8::from_str_radix(s.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
    if s.len() >= 8 {
        Color32::from_rgba_unmultiplied(v(0), v(2), v(4), v(6))
    } else {
        Color32::from_rgb(v(0), v(2), v(4))
    }
}

/// Resolved colors used when painting panels.
pub struct Pal {
    pub list_bg: Color32,
    pub text: Color32,
    pub cursor_bg: Color32,
    pub cursor_text: Color32,
    pub inactive_cursor_bg: Color32,
    pub inactive_cursor_text: Color32,
    pub mark: Color32,
    pub inactive_mark: Color32,
    pub grid: Color32,
    pub header_bg: Color32,
    pub header_text: Color32,
    pub path_active_bg: Color32,
    pub path_active_text: Color32,
    pub path_inactive_bg: Color32,
    pub path_inactive_text: Color32,
    pub error: Color32,
    pub row_alt: Color32,
    pub border: Color32,
    pub folder: Color32,
}
impl Pal {
    pub fn from(c: &Colors) -> Pal {
        Pal {
            list_bg: hex(&c.list_bg),
            text: hex(&c.text),
            cursor_bg: hex(&c.cursor_bg),
            cursor_text: hex(&c.cursor_text),
            inactive_cursor_bg: hex(&c.inactive_cursor_bg),
            inactive_cursor_text: hex(&c.inactive_cursor_text),
            mark: hex(&c.mark),
            inactive_mark: hex(&c.inactive_mark),
            grid: hex(&c.grid_line),
            header_bg: hex(&c.header_bg),
            header_text: hex(&c.header_text),
            path_active_bg: hex(&c.path_active_bg),
            path_active_text: hex(&c.path_active_text),
            path_inactive_bg: hex(&c.path_inactive_bg),
            path_inactive_text: hex(&c.path_inactive_text),
            error: hex(&c.error),
            row_alt: hex(&c.row_alt_bg),
            border: hex(&c.border),
            folder: hex(&c.folder_icon),
        }
    }
}

/// Font file bytes and the face index inside it (collections such as `.ttc` hold several faces).
#[cfg(target_os = "linux")]
fn font_file(family: &str) -> Option<(Vec<u8>, u32)> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", family])
        .output()
        .ok()?;
    std::fs::read(String::from_utf8_lossy(&out.stdout).trim())
        .ok()
        .map(|b| (b, 0))
}

/// macOS has no fontconfig: resolve the family with fontdb (CoreText-style system font database).
#[cfg(target_os = "macos")]
fn font_file(family: &str) -> Option<(Vec<u8>, u32)> {
    use std::sync::OnceLock;
    static DB: OnceLock<fontdb::Database> = OnceLock::new();
    let db = DB.get_or_init(|| {
        let mut d = fontdb::Database::new();
        d.load_system_fonts();
        d
    });
    let id = db.query(&fontdb::Query {
        families: &[fontdb::Family::Name(family)],
        weight: fontdb::Weight::NORMAL,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    })?;
    // many macOS system fonts are `.ttc` collections: keep the index of the face that matched
    db.with_face_data(id, |data, index| (data.to_vec(), index))
}

pub fn apply(ctx: &egui::Context, t: &Theme) {
    let c = &t.colors;
    let mut fonts = FontDefinitions::default();
    for (fam, name, key) in [
        (&t.font.ui, "ui", FontFamily::Proportional),
        (&t.font.mono, "mono", FontFamily::Monospace),
    ] {
        if let Some((bytes, index)) = font_file(fam) {
            let data = FontData {
                index,
                ..FontData::from_owned(bytes)
            };
            fonts.font_data.insert(name.into(), Arc::new(data));
            fonts.families.get_mut(&key).unwrap().insert(0, name.into());
        }
    }
    // toolbar icons (a fallback font: icons can also sit in ordinary text)
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);

    let mut v = if t.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let (win, text, btn, hov) = (
        hex(&c.window_bg),
        hex(&c.text),
        hex(&c.button_bg),
        hex(&c.button_hover_bg),
    );
    v.panel_fill = win;
    v.window_fill = win;
    v.extreme_bg_color = hex(&c.list_bg);
    v.override_text_color = Some(text);
    v.selection.bg_fill = hex(&c.cursor_bg);
    v.selection.stroke.color = hex(&c.cursor_text);
    v.widgets.noninteractive.bg_fill = win;
    v.widgets.inactive.bg_fill = btn;
    v.widgets.inactive.weak_bg_fill = btn;
    v.widgets.hovered.bg_fill = hov;
    v.widgets.hovered.weak_bg_fill = hov;
    v.widgets.active.bg_fill = hov;
    v.widgets.active.weak_bg_fill = hov;
    v.widgets.noninteractive.bg_stroke.color = hex(&c.grid_line);
    ctx.set_visuals(v);

    let s = t.font.size;
    ctx.global_style_mut(|st| {
        st.spacing.item_spacing = egui::vec2(8.0, 6.0);
        st.spacing.button_padding = egui::vec2(10.0, 5.0);
        st.spacing.interact_size.y = 26.0;
        st.spacing.menu_margin = egui::Margin::symmetric(6, 6);
        st.text_styles
            .insert(TextStyle::Body, FontId::proportional(s));
        st.text_styles
            .insert(TextStyle::Button, FontId::proportional(s));
        st.text_styles
            .insert(TextStyle::Small, FontId::proportional(s - 2.0));
        st.text_styles
            .insert(TextStyle::Heading, FontId::proportional(s + 5.0));
        st.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(s));
    });
}
