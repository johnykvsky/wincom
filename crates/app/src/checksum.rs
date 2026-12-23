//! Checksum window: create checksums for the selected files, or verify a .md5/.sha1/.sha256/.sha512 file.
use crate::dialogs::{default_button, hold};
use crate::theme::Pal;
use eframe::egui::{self, Align2, Key, RichText};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use wincom_core::checksum::{self as cs, Algo, Job, Outcome};

pub enum Result_ {
    Keep,
    Close,
    Message(String),
}

enum Mode {
    Create { paths: Vec<PathBuf>, algo: Algo },
    Verify(PathBuf),
}

pub struct ChecksumWin {
    dir: PathBuf,
    mode: Mode,
    job: Arc<Job>,
    /// name suggested for the saved checksum file (without extension)
    base: String,
    fresh: bool,
    /// focus the default button as soon as the job is finished
    focus: bool,
    /// the user pressed Save and the file already exists: waiting for a second click (or Enter)
    confirm_overwrite: bool,
}

impl ChecksumWin {
    /// Checksums of `paths` (folders are searched recursively); `dir` is the panel's folder.
    pub fn create(dir: PathBuf, paths: Vec<PathBuf>) -> Option<ChecksumWin> {
        let first = paths.first()?;
        let name = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        let single_file = paths.len() == 1 && !first.is_dir();
        let base =
            name(if single_file { first } else { &dir }).unwrap_or_else(|| "checksums".into());
        let algo = Algo::Sha256;
        let job = cs::spawn_create(dir.clone(), paths.clone(), algo);
        Some(ChecksumWin {
            dir,
            mode: Mode::Create { paths, algo },
            job,
            base,
            fresh: true,
            focus: true,
            confirm_overwrite: false,
        })
    }

    pub fn verify(sumfile: PathBuf) -> ChecksumWin {
        let dir = sumfile
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        let job = cs::spawn_verify(sumfile.clone());
        ChecksumWin {
            dir,
            mode: Mode::Verify(sumfile),
            job,
            base: String::new(),
            fresh: true,
            focus: true,
            confirm_overwrite: false,
        }
    }

    /// True if `name` looks like a checksum file.
    pub fn is_sum_file(name: &str) -> bool {
        name.rsplit_once('.')
            .is_some_and(|(_, e)| Algo::from_ext(e).is_some())
    }

    pub fn running(&self) -> bool {
        !self.job.finished.load(Relaxed)
    }

    pub fn show(&mut self, ctx: &egui::Context, pal: &Pal, enter: bool) -> Result_ {
        let esc = !self.fresh && ctx.input(|i| i.key_pressed(Key::Escape));
        self.fresh = false;
        let mut out = Result_::Keep;
        let finished = !self.running();
        if !finished {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let count = self.job.results.lock().unwrap().len();
        let mut new_algo = None;
        let title = if matches!(self.mode, Mode::Create { .. }) {
            "Create checksums"
        } else {
            "Verify checksums"
        };
        let focus = finished && std::mem::take(&mut self.focus);
        // the default button: a click, or Enter while nothing else has the focus
        let default = |ui: &mut egui::Ui, enabled: bool, text: &str| {
            let idle = ui.memory(|m| m.focused().is_none());
            let r = default_button(ui, enabled, text);
            if focus && enabled && idle {
                r.request_focus();
            }
            r.clicked() || (enabled && enter && idle)
        };
        let shown = egui::Window::new(title)
            .collapsible(false)
            .resizable(true)
            .default_width(760.0)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                match &self.mode {
                    Mode::Create { algo, .. } => {
                        ui.horizontal(|ui| {
                            for a in Algo::ALL {
                                if ui.radio(*algo == a, a.name()).clicked() && *algo != a {
                                    new_algo = Some(a);
                                }
                            }
                        });
                    }
                    Mode::Verify(p) => {
                        ui.label(format!(
                            "Checking files listed in {}",
                            p.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        ));
                    }
                }
                ui.add_space(4.0);
                // only the visible rows are laid out, so tens of thousands of results stay smooth
                let row_h = ui
                    .text_style_height(&egui::TextStyle::Body)
                    .max(ui.text_style_height(&egui::TextStyle::Monospace));
                egui::ScrollArea::both()
                    .max_height(340.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, row_h, count, |ui, range| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        let lines: Vec<cs::Line> = self.job.results.lock().unwrap()[range].to_vec();
                        for l in &lines {
                            ui.horizontal(|ui| match &l.outcome {
                                Outcome::Hash(h) => {
                                    ui.add(
                                        egui::Label::new(RichText::new(h).monospace())
                                            .selectable(true),
                                    );
                                    ui.label(&l.name);
                                }
                                Outcome::Ok => {
                                    ui.label("OK      ");
                                    ui.label(&l.name);
                                }
                                Outcome::Failed => {
                                    ui.label(RichText::new("FAILED  ").color(pal.error));
                                    ui.label(RichText::new(&l.name).color(pal.error));
                                }
                                Outcome::Missing => {
                                    ui.label(RichText::new("MISSING ").color(pal.error));
                                    ui.label(&l.name);
                                }
                                Outcome::Error(e) => {
                                    ui.label(RichText::new("ERROR   ").color(pal.error));
                                    ui.label(format!("{}: {e}", l.name));
                                }
                            });
                        }
                    });
                ui.add_space(4.0);
                if !finished {
                    if self.job.listing.load(Relaxed) {
                        ui.label("Listing files...");
                    } else {
                        ui.add(egui::ProgressBar::new(self.job.fraction()).show_percentage());
                    }
                } else if matches!(self.mode, Mode::Verify(_)) {
                    let (mut ok, mut failed, mut missing, mut unreadable) = (0, 0, 0, 0);
                    for l in self.job.results.lock().unwrap().iter() {
                        match l.outcome {
                            Outcome::Ok => ok += 1,
                            Outcome::Failed => failed += 1,
                            Outcome::Missing => missing += 1,
                            Outcome::Error(_) => unreadable += 1,
                            Outcome::Hash(_) => {}
                        }
                    }
                    let txt = format!(
                        "{ok} OK, {failed} failed, {missing} missing, {unreadable} unreadable"
                    );
                    ui.label(
                        RichText::new(txt)
                            .color(if failed + missing + unreadable == 0 {
                                pal.text
                            } else {
                                pal.error
                            })
                            .strong(),
                    );
                } else if count == 0 {
                    ui.label("No files found.");
                }
                ui.horizontal(|ui| {
                    if let Mode::Create { algo, .. } = &self.mode {
                        let fname = format!("{}.{}", self.base, algo.ext());
                        let label = if self.confirm_overwrite {
                            format!("{fname} exists - overwrite")
                        } else {
                            format!("Save as {fname}")
                        };
                        if default(ui, finished && count > 0, &label) {
                            let target = self.dir.join(&fname);
                            if !self.confirm_overwrite && target.symlink_metadata().is_ok() {
                                self.confirm_overwrite = true;
                            } else {
                                // atomic, and a symlink with this name is replaced, not written through
                                match wincom_core::fsx::write_atomic_here(
                                    &target,
                                    cs::format_sums(&self.job.results.lock().unwrap()).as_bytes(),
                                ) {
                                    Ok(()) => out = Result_::Message(format!("Saved {fname}")),
                                    Err(e) => out = Result_::Message(format!("{fname}: {e}")),
                                }
                            }
                        }
                    }
                    // Close is the default once there is nothing (left) to save; Enter never stops a running job
                    let nothing_to_save = matches!(self.mode, Mode::Verify(_)) || count == 0;
                    let close = if !finished {
                        ui.button("Cancel").clicked()
                    } else if nothing_to_save {
                        default(ui, true, "Close")
                    } else {
                        ui.button("Close").clicked()
                    };
                    if close {
                        out = Result_::Close;
                    }
                });
            });
        hold(ctx, &shown);
        if let Some(a) = new_algo {
            self.focus = true;
            self.job.cancel.store(true, Relaxed);
            if let Mode::Create { paths, algo } = &mut self.mode {
                *algo = a;
                self.job = cs::spawn_create(self.dir.clone(), paths.clone(), a);
            }
            self.confirm_overwrite = false;
        }
        if esc {
            out = Result_::Close;
        }
        if matches!(out, Result_::Close | Result_::Message(_)) {
            self.job.cancel.store(true, Relaxed);
        }
        out
    }
}
