//! Modal dialogs, including the "file already exists" question.
use super::*;

pub(super) enum InputKind {
    Copy(Vec<PathBuf>),
    /// copy one file or folder into its own folder under another name
    CopyHere(PathBuf),
    Move(Vec<PathBuf>),
    /// entries (index nodes) of an archive shown in the active tab
    Extract(Arc<wincom_core::archive::Archive>, Vec<usize>),
    /// "Extract archive": the whole archive file
    ExtractFile(PathBuf),
    /// the password of an archive, and what to do once it is known
    Password(PathBuf, archive_ui::Retry),
    MkDir,
    NewFile,
    /// the file, and the text the dialog started with (its name, possibly not exactly displayable)
    Rename(PathBuf, String),
    SelectMask(bool),
    Link(PathBuf, bool),
}

impl InputKind {
    /// copy / move / extract: can also go to the queue
    fn is_transfer(&self) -> bool {
        matches!(
            self,
            InputKind::Copy(_)
                | InputKind::CopyHere(_)
                | InputKind::Move(_)
                | InputKind::Extract(..)
                | InputKind::ExtractFile(_)
        )
    }
}

pub(super) enum Modal {
    Input {
        title: String,
        label: String,
        text: String,
        kind: InputKind,
        first: bool,
    },
    Confirm {
        title: String,
        msg: String,
        sources: Vec<PathBuf>,
        permanent: bool,
    },
    Message {
        title: String,
        msg: String,
    },
    /// the selected entry
    Hotlist(usize),
    About,
    /// "Create archive" (Alt+F5)
    Pack(Box<archive_ui::PackDialog>),
}

impl App {
    pub(super) fn show_modal(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        let enter = ctx.input(|i| i.key_pressed(Key::Enter));
        let mut keep = true;
        let win = |t: &str| {
            egui::Window::new(t.to_string())
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        };
        match &mut modal {
            Modal::Input {
                title,
                label,
                text,
                kind,
                first,
            } => {
                let mut ok = false;
                let mut queued = kind.is_transfer() && ctx.input(|i| i.key_pressed(Key::F2));
                if queued {
                    ok = true;
                }
                // wide enough for the whole text (long names, paths), within the window. The width is
                // pinned (min = max): egui windows remember their size and only ever grow, so after a long
                // name the next short one would get a wide window around a narrow field.
                let style = ctx.global_style();
                let font = egui::TextStyle::Body.resolve(&style);
                let text_w = ctx.fonts_mut(|f| {
                    f.layout_no_wrap(text.clone(), font, egui::Color32::WHITE)
                        .size()
                        .x
                });
                let max_w = (ctx.content_rect().width() * 0.9 - 40.0).max(460.0);
                let width = (text_w + 24.0).clamp(460.0, max_w);
                let outer = width + egui::Frame::window(&style).total_margin().sum().x;
                let window = win(title).min_width(outer).max_width(outer);
                window.show(ctx, |ui| {
                    ui.set_width(width);
                    ui.label(label.as_str());
                    let out = egui::TextEdit::singleline(text)
                        .desired_width(width)
                        .password(matches!(kind, InputKind::Password(..)))
                        .show(ui);
                    if *first {
                        out.response.request_focus();
                        let end = if matches!(kind, InputKind::Rename(..) | InputKind::CopyHere(_))
                        {
                            text.rfind('.').filter(|&i| i > 0).unwrap_or(text.len())
                        } else {
                            text.len()
                        };
                        let mut st = out.state.clone();
                        let cc = |i: usize| egui::text::CCursor::new(text[..i].chars().count());
                        st.cursor
                            .set_char_range(Some(egui::text::CCursorRange::two(cc(0), cc(end))));
                        st.store(ctx, out.response.id);
                        *first = false;
                    }
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            ok = true;
                        }
                        if kind.is_transfer() && ui.button("Add to queue (F2)").clicked() {
                            ok = true;
                            queued = true;
                        }
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                    });
                    if enter && out.response.lost_focus() {
                        ok = true;
                    }
                });
                if esc {
                    keep = false;
                }
                if ok {
                    keep = false; // the modal is dropped, so its kind and text can be moved out
                    let kind = std::mem::replace(kind, InputKind::MkDir);
                    self.finish_input(kind, std::mem::take(text), queued);
                }
            }
            Modal::Confirm {
                title,
                msg,
                sources,
                permanent,
            } => {
                let answer = ask_delete(ctx, title, msg);
                keep = answer == Confirm::Open;
                if matches!(answer, Confirm::Yes | Confirm::Queue) {
                    let k = if *permanent {
                        OpKind::DeletePermanent
                    } else {
                        OpKind::Trash
                    };
                    self.start_op(k, std::mem::take(sources), None, answer == Confirm::Yes);
                }
            }
            Modal::Pack(d) => keep = self.show_pack(ctx, d, enter, esc),
            Modal::Message { title, msg } => {
                win(title).show(ctx, |ui| {
                    ui.label(msg.as_str());
                    if ui.button("OK").clicked() || enter {
                        keep = false;
                    }
                });
                if esc {
                    keep = false;
                }
            }
            Modal::About => {
                win("About").show(ctx, |ui| {
                    ui.heading(format!("wincom {}", env!("CARGO_PKG_VERSION")));
                    ui.label("A fast, simple two-panel file manager.\nInspired by Total Commander and Double Commander.");
                    if ui.button("OK").clicked() || enter { keep = false; }
                });
                if esc {
                    keep = false;
                }
            }
            Modal::Hotlist(sel) => {
                let n = self.cfg.hotlist.len();
                let (up, down, home, end) = ctx.input(|i| {
                    (
                        i.key_pressed(Key::ArrowUp),
                        i.key_pressed(Key::ArrowDown),
                        i.key_pressed(Key::Home),
                        i.key_pressed(Key::End),
                    )
                });
                if n > 0 {
                    if up {
                        *sel = (*sel + n - 1) % n;
                    }
                    if down {
                        *sel = (*sel + 1) % n;
                    }
                    if home {
                        *sel = 0;
                    }
                    if end {
                        *sel = n - 1;
                    }
                    *sel = (*sel).min(n - 1);
                }
                let mut go: Option<PathBuf> = None;
                win("Hotlist").show(ctx, |ui| {
                    ui.set_min_width(320.0);
                    for (i, h) in self.cfg.hotlist.iter().enumerate() {
                        let r = ui.add_sized(
                            [ui.available_width(), 0.0],
                            egui::Button::selectable(i == *sel, h.as_str()),
                        );
                        if r.clicked() {
                            go = Some(expand(h, Path::new("/")));
                        }
                    }
                });
                if enter && n > 0 {
                    go = Some(expand(&self.cfg.hotlist[*sel], Path::new("/")));
                }
                if esc {
                    keep = false;
                }
                if let Some(p) = go {
                    keep = false;
                    self.go(p, None);
                }
            }
        }
        if keep && self.modal.is_none() {
            self.modal = Some(modal);
        }
    }

    pub(super) fn finish_input(&mut self, kind: InputKind, text: String, queued: bool) {
        let h = self.hidden();
        if text.trim().is_empty() {
            return;
        }
        // a typed relative target is relative to the other panel
        let other = self.other_tab().loc.host_dir().to_path_buf();
        match kind {
            InputKind::Copy(src) => {
                let d = expand(&text, &other);
                self.start_op(OpKind::Copy, src, Some(d), !queued);
            }
            InputKind::CopyHere(src) => {
                // a relative name is relative to the file's own folder, not the other panel
                let Some(dir) = src.parent() else { return };
                let d = expand(&text, dir);
                if d == src {
                    return self.msg("Copy", "Give the copy a different name.".into());
                }
                self.start_op(OpKind::Copy, vec![src], Some(d), !queued);
            }
            InputKind::Move(src) => {
                let d = expand(&text, &other);
                self.start_op(OpKind::Move, src, Some(d), !queued);
            }
            InputKind::Password(file, retry) => {
                wincom_core::archive::set_password(&file, text);
                self.retry(retry);
            }
            InputKind::ExtractFile(file) => {
                let d = expand(&text, &other);
                self.queue.add_extract_file(file, d, !queued);
                self.queue.tick();
            }
            InputKind::Extract(a, nodes) => {
                let d = expand(&text, &other);
                self.queue.add_extract(a, nodes, d, !queued);
                self.queue.tick();
            }
            InputKind::Link(target, hard) => {
                let mut link = expand(&text, &other);
                if link.is_dir() {
                    if let Some(n) = target.file_name() {
                        link = link.join(n);
                    }
                }
                match wincom_core::links::create(&target, &link, hard) {
                    Ok(()) => {
                        self.reload_all();
                    }
                    Err(e) => self.msg("Error", format!("{}: {e}", link.display())),
                }
            }
            InputKind::SelectMask(sel) => {
                self.last_mask = text.clone();
                self.apply_mask(sel, &text);
            }
            InputKind::MkDir => {
                let Some(cwd) = self.fs_cwd() else { return };
                let p = cwd.join(text.trim());
                if wincom_core::fsx::exists(&p) {
                    return self.msg("Error", format!("{} already exists", p.display()));
                }
                match std::fs::create_dir_all(&p) {
                    Ok(()) => {
                        let first = text.trim().split('/').next().unwrap_or("").to_string();
                        self.tab().reload(h, Some(first));
                    }
                    Err(e) => self.msg("Error", e.to_string()),
                }
            }
            InputKind::NewFile => {
                let Some(cwd) = self.fs_cwd() else { return };
                let p = cwd.join(text.trim());
                if p.is_dir() {
                    return self.msg("Error", format!("{} is a folder", p.display()));
                }
                // an existing file is just opened; a new one is created empty first, so any editor can open it
                if !wincom_core::fsx::exists(&p) {
                    if let Err(e) = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&p)
                    {
                        return self.msg("Error", format!("{}: {e}", p.display()));
                    }
                }
                let name = (p.parent() == Some(cwd.as_path()))
                    .then(|| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .flatten();
                self.reload_all();
                if name.is_some() {
                    self.tab().reload(h, name);
                }
                let editor = self.cfg.editor.clone();
                if let Err(e) = self.run_tool(&editor, &p) {
                    self.msg("Error", e.to_string());
                }
            }
            InputKind::Rename(from, original) => {
                let Some(cwd) = self.fs_cwd() else { return };
                let Some(to) = rename_target(&text, &original, &cwd) else {
                    return;
                };
                match wincom_core::rename::rename_one(&from, &to) {
                    Ok(()) => {
                        let n = to.file_name().map(|n| n.to_string_lossy().into_owned());
                        self.reload_all();
                        if let Some(n) = n {
                            self.tab().reload(h, Some(n));
                        }
                    }
                    Err(e) => self.msg("Error", e),
                }
            }
        }
    }

    pub(super) fn show_conflict(
        &mut self,
        ctx: &egui::Context,
        p: &Arc<Progress>,
        c: &ops::Conflict,
        esc: bool,
    ) {
        if self.conflict_key.as_ref() != Some(&c.dst) {
            self.conflict_key = Some(c.dst.clone());
            self.conflict_name = c.suggested.clone();
            self.conflict_all = false;
        }
        let fmt = |t: Option<std::time::SystemTime>| {
            t.map(|t| {
                chrono::DateTime::<chrono::Local>::from(t)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| "-".into())
        };
        let (newer_src, newer_dst) = match (c.src_mtime, c.dst_mtime) {
            (Some(a), Some(b)) => (a > b, b > a),
            _ => (false, false),
        };
        let all = self.conflict_all;
        let mut decision: Option<Decision> = None;
        let title = if c.is_dir {
            "Folder already exists"
        } else {
            "File already exists"
        };
        let name_problem = wincom_core::fsx::invalid_name(&self.conflict_name);
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(520.0);
                ui.label(egui::RichText::new(c.dst.display().to_string()).strong());
                ui.add_space(4.0);
                if c.is_dir {
                    ui.label(format!(
                        "Put the contents of \"{}\" into the existing folder?\nFiles that exist in both are asked about one by one.",
                        c.src.display()
                    ));
                } else {
                    egui::Grid::new("cf")
                        .num_columns(3)
                        .spacing([16.0, 4.0])
                        .show(ui, |ui| {
                            ui.label("");
                            ui.label("Size");
                            ui.label("Modified");
                            ui.end_row();
                            ui.label("Existing:");
                            ui.label(wincom_core::entry::format_size(c.dst_size) + " B");
                            ui.label(format!(
                                "{}{}",
                                fmt(c.dst_mtime),
                                if newer_dst { "   (newer)" } else { "" }
                            ));
                            ui.end_row();
                            ui.label("New:");
                            ui.label(wincom_core::entry::format_size(c.src_size) + " B");
                            ui.label(format!(
                                "{}{}",
                                fmt(c.src_mtime),
                                if newer_src { "   (newer)" } else { "" }
                            ));
                            ui.end_row();
                        });
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(if c.is_dir { "Merge into it" } else { "Overwrite" })
                        .clicked()
                    {
                        decision = Some(Decision::Overwrite);
                    }
                    if ui.button("Skip").clicked() {
                        decision = Some(Decision::Skip);
                    }
                    if !c.is_dir && ui.button("Overwrite if newer").clicked() {
                        decision = Some(Decision::Newer);
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(name_problem.is_none(), egui::Button::new("Rename to:"))
                        .clicked()
                    {
                        decision = Some(Decision::Rename(self.conflict_name.clone()));
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.conflict_name).desired_width(300.0),
                    );
                });
                if let Some(problem) = name_problem.map(str::to_string).or(c.problem.clone()) {
                    ui.colored_label(ui.visuals().error_fg_color, problem);
                }
                ui.horizontal(|ui| {
                    ui.checkbox(
                        &mut self.conflict_all,
                        if c.is_dir {
                            "Apply to all folders"
                        } else {
                            "Apply to all files"
                        },
                    );
                    ui.add_space(20.0);
                    if ui.button("Cancel operation").clicked() {
                        p.cancel.store(true, Relaxed);
                    }
                });
            });
        let _ = all;
        if esc {
            p.cancel.store(true, Relaxed);
        }
        if let Some(d) = decision {
            p.resolve(d, self.conflict_all);
            self.conflict_key = None;
        }
    }

    /// The conflict question of the first operation that is waiting for an answer.
    pub(super) fn show_pending_conflict(&mut self, ctx: &egui::Context) {
        let pending = self.queue.jobs.iter().find_map(|j| {
            j.progress.clone().and_then(|p| {
                let c = p.conflict.lock().unwrap().clone();
                c.map(|c| (p, c))
            })
        });
        if let Some((p, c)) = pending {
            // with another dialog open, Esc belongs to that one: it must not also cancel the operation
            let esc = self.modal.is_none() && ctx.input(|i| i.key_pressed(Key::Escape));
            self.show_conflict(ctx, &p, &c, esc);
        }
    }
}

/// The state of the delete question.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Confirm {
    Open,
    Yes,
    No,
    Queue,
}

/// Draws the delete question. Enter means Yes, unless Tab went to another button: then it presses that one.
pub(super) fn ask_delete(ctx: &egui::Context, title: &str, msg: &str) -> Confirm {
    let key = |k| ctx.input(|i| i.key_pressed(k));
    let (mut yes, mut no, mut queue) = (false, key(Key::Escape), key(Key::F2));
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label(msg);
            ui.horizontal(|ui| {
                let y = ui.button("Yes");
                let n = ui.button("No");
                let q = ui.button("Add to queue (F2)");
                yes = y.clicked() || (key(Key::Enter) && !n.has_focus() && !q.has_focus());
                no |= n.clicked();
                queue |= q.clicked();
            });
        });
    // when in doubt, nothing is deleted
    match (no, queue, yes) {
        (true, ..) => Confirm::No,
        (_, true, _) => Confirm::Queue,
        (_, _, true) => Confirm::Yes,
        _ => Confirm::Open,
    }
}

/// Where F2 renames to. `None` = nothing to do (the text is unchanged, which also keeps names that are not
/// valid UTF-8 intact). A plain name is taken exactly as typed - spaces included; a path (with `/` or `~`)
/// moves the file.
pub(super) fn rename_target(text: &str, original: &str, cwd: &Path) -> Option<PathBuf> {
    if text == original || text.trim().is_empty() {
        return None;
    }
    Some(if text.contains('/') || text.starts_with('~') {
        expand_exact(text, cwd)
    } else {
        cwd.join(text)
    })
}
