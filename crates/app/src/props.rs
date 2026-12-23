//! Properties dialog (Alt+Enter): info and chmod for one or many files.
use eframe::egui::{self, Align2, Key};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use wincom_core::entry::format_size;
use wincom_core::props::{self, Props};
use wincom_core::sizes::{self, SizeJob};

pub enum Outcome {
    None,
    Close,
    Apply {
        paths: Vec<PathBuf>,
        on: u32,
        off: u32,
        recursive: bool,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum Bit {
    On,
    Off,
    Mixed,
}

pub struct PropsWin {
    paths: Vec<PathBuf>,
    infos: Vec<Props>,
    job: Option<Arc<SizeJob>>,
    /// bits set in every / in at least one item
    and: u32,
    or: u32,
    /// bits the user explicitly set / cleared
    set: u32,
    clear: u32,
    octal: String,
    recursive: bool,
    any_dir: bool,
    /// true until the first frame has been shown (the key that opened the dialog must not also close it)
    fresh: bool,
}

const ROWS: [(&str, u32); 3] = [("Read", 4), ("Write", 2), ("Execute", 1)];
const COLS: [(&str, u32); 3] = [("Owner", 6), ("Group", 3), ("Others", 0)];
const SPECIAL: [(&str, u32); 3] = [("Set UID", 0o4000), ("Set GID", 0o2000), ("Sticky", 0o1000)];

impl PropsWin {
    pub fn open(paths: Vec<PathBuf>) -> Option<PropsWin> {
        let infos: Vec<Props> = paths.iter().filter_map(|p| props::stat(p).ok()).collect();
        if infos.is_empty() {
            return None;
        }
        let and = infos.iter().fold(0o7777, |a, i| a & i.mode);
        let or = infos.iter().fold(0, |a, i| a | i.mode);
        let any_dir = infos.iter().any(|i| i.is_dir);
        let job = infos
            .iter()
            .any(|i| i.is_dir)
            .then(|| sizes::spawn(paths.clone()));
        let mut w = PropsWin {
            paths,
            infos,
            job,
            and,
            or,
            set: 0,
            clear: 0,
            octal: String::new(),
            recursive: false,
            any_dir,
            fresh: true,
        };
        w.sync_octal();
        Some(w)
    }

    fn state(&self, bit: u32) -> Bit {
        if self.set & bit != 0 {
            Bit::On
        } else if self.clear & bit != 0 {
            Bit::Off
        } else if self.and & bit == bit {
            Bit::On
        } else if self.or & bit != 0 {
            Bit::Mixed
        } else {
            Bit::Off
        }
    }
    fn sync_octal(&mut self) {
        let all: u32 = (0..12).map(|i| 1u32 << i).sum();
        let mixed = (0..12)
            .map(|i| 1u32 << i)
            .any(|b| b & all != 0 && self.state(b) == Bit::Mixed);
        self.octal = if mixed {
            String::new()
        } else {
            let v: u32 = (0..12)
                .map(|i| 1u32 << i)
                .filter(|&b| self.state(b) == Bit::On)
                .sum();
            format!("{v:04o}")
        };
    }
    fn toggle(&mut self, bit: u32) {
        if self.state(bit) == Bit::On {
            self.set &= !bit;
            self.clear |= bit;
        } else {
            self.clear &= !bit;
            self.set |= bit;
        }
        self.sync_octal();
    }

    fn checkbox(&mut self, ui: &mut egui::Ui, bit: u32) {
        let st = self.state(bit);
        let mut v = st == Bit::On;
        if ui
            .add(egui::Checkbox::new(&mut v, "").indeterminate(st == Bit::Mixed))
            .clicked()
        {
            self.toggle(bit);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, enter: bool) -> Outcome {
        let mut out = Outcome::None;
        let esc = !self.fresh && ctx.input(|i| i.key_pressed(Key::Escape));
        let first = std::mem::take(&mut self.fresh);
        let title = if self.infos.len() == 1 {
            format!(
                "Properties - {}",
                self.infos[0]
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "/".into())
            )
        } else {
            format!("Properties - {} items", self.infos.len())
        };
        let shown = egui::Window::new(title).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_min_width(440.0);
            let fmt = |t: Option<std::time::SystemTime>| t.map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_else(|| "-".into());
            egui::Grid::new("pinfo").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                if self.infos.len() == 1 {
                    let i = &self.infos[0];
                    ui.label("Location:"); ui.label(i.path.parent().map(|p| p.display().to_string()).unwrap_or_default()); ui.end_row();
                    ui.label("Type:");
                    ui.label(match (&i.link_target, i.is_dir) { (Some(t), _) => format!("Symbolic link → {t}"), (None, true) => "Directory".into(), _ => "File".into() }); ui.end_row();
                    ui.label("Owner:"); ui.label(format!("{} : {}", i.owner, i.group)); ui.end_row();
                    ui.label("Links:"); ui.label(i.nlink.to_string()); ui.end_row();
                    ui.label("Modified:"); ui.label(fmt(i.mtime)); ui.end_row();
                    ui.label("Accessed:"); ui.label(fmt(i.atime)); ui.end_row();
                    ui.label("Changed:"); ui.label(fmt(i.ctime)); ui.end_row();
                }
                ui.label("Size:");
                match &self.job {
                    Some(j) => {
                        let (b, f, d, done) = (j.bytes.load(Relaxed), j.files.load(Relaxed), j.dirs.load(Relaxed), j.done.load(Relaxed));
                        ui.label(format!("{} ({} bytes) in {} file(s), {} folder(s){}", format_size(b), b, f, d.saturating_sub(self.infos.iter().filter(|i| i.is_dir).count() as u64), if done { "" } else { "  …calculating" }));
                        if !done { ctx.request_repaint_after(std::time::Duration::from_millis(100)); }
                    }
                    None => { let t: u64 = self.infos.iter().map(|i| i.size).sum(); ui.label(format!("{} ({} bytes)", format_size(t), t)); }
                }
                ui.end_row();
            });
            ui.separator();
            ui.label(egui::RichText::new("Permissions").strong());
            egui::Grid::new("pperm").num_columns(4).spacing([22.0, 6.0]).show(ui, |ui| {
                ui.label("");
                for (c, _) in COLS { ui.label(c); }
                ui.end_row();
                for (rn, rb) in ROWS {
                    ui.label(rn);
                    for (_, shift) in COLS { self.checkbox(ui, rb << shift); }
                    ui.end_row();
                }
            });
            ui.horizontal(|ui| { for (n, b) in SPECIAL { ui.label(n); self.checkbox(ui, b); ui.add_space(10.0); } });
            ui.horizontal(|ui| {
                ui.label("Octal:");
                let r = ui.add(egui::TextEdit::singleline(&mut self.octal).desired_width(60.0).hint_text("mixed"));
                if r.changed() {
                    if let Ok(v) = u32::from_str_radix(self.octal.trim(), 8) {
                        if v <= 0o7777 { self.set = v; self.clear = !v & 0o7777; }
                    }
                }
            });
            if self.any_dir { ui.checkbox(&mut self.recursive, "Apply to folder contents (recursive)").on_hover_text("Folders that stay readable also stay enterable: 644 gives files 644 and folders 755"); }
            ui.separator();
            ui.horizontal(|ui| {
                if crate::dialogs::default_focused(ui, "OK", enter, first) {
                    out = Outcome::Apply { paths: self.paths.clone(), on: self.set, off: self.clear, recursive: self.recursive };
                }
                if ui.button("Cancel").clicked() || esc { out = Outcome::Close; }
            });
        });
        crate::dialogs::hold(ctx, &shown);
        if let Some(j) = &self.job {
            if matches!(out, Outcome::Close | Outcome::Apply { .. }) {
                j.cancel.store(true, Relaxed);
            }
        }
        out
    }
}
