//! Modal dialogs, including the "file already exists" question.
use super::*;
use wincom_core::ops::OnFailure;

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
    /// "Exit wincom?" (F10)
    Quit,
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
    /// `enter`: Enter was pressed while this dialog was already open.
    pub(super) fn show_modal(&mut self, ctx: &egui::Context, enter: bool) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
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
                let shown = window.show(ctx, |ui| {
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
                        ok |= default_pressed(ui, true, "OK", enter);
                        if kind.is_transfer() && ui.button("Add to queue (F2)").clicked() {
                            ok = true;
                            queued = true;
                        }
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                    });
                });
                hold(ctx, &shown);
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
                let answer = ask(ctx, title, msg, enter, true);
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
            Modal::Quit => {
                let answer = ask(ctx, "Exit", "Exit wincom?", enter, false);
                keep = answer == Confirm::Open;
                if answer == Confirm::Yes {
                    self.quit(ctx);
                }
            }
            Modal::Pack(d) => keep = self.show_pack(ctx, d, enter, esc),
            Modal::Message { title, msg } => {
                let shown = win(title).show(ctx, |ui| {
                    ui.label(msg.as_str());
                    if message_ok(ui, enter) {
                        keep = false;
                    }
                });
                hold(ctx, &shown);
                if esc {
                    keep = false;
                }
            }
            Modal::About => {
                let shown = win("About").show(ctx, |ui| {
                    ui.heading(format!("wincom {}", env!("CARGO_PKG_VERSION")));
                    ui.label("A fast, simple two-panel file manager.\nInspired by Total Commander and Double Commander.");
                    if message_ok(ui, enter) { keep = false; }
                });
                hold(ctx, &shown);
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
                let shown = win("Hotlist").show(ctx, |ui| {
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
                hold(ctx, &shown);
                // Enter on an entry reached with Tab has already picked that one
                if enter && n > 0 && go.is_none() {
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
        // the suggested folder left as it was: that very folder, even if its name cannot be shown exactly
        let target = |text: &str| {
            if text == folder_text(&other) {
                other.clone()
            } else {
                expand(text, &other)
            }
        };
        match kind {
            InputKind::Copy(src) => {
                let d = target(&text);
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
                let d = target(&text);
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
                let d = target(&text);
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
        keys: bool,
    ) {
        let first = self.conflict_key.as_ref() != Some(&c.dst);
        if first {
            self.conflict_key = Some(c.dst.clone());
            self.conflict_name = c.suggested.clone();
            self.conflict_all = false;
        }
        let (decision, cancel) = ask_conflict(
            ctx,
            c,
            &mut self.conflict_name,
            &mut self.conflict_all,
            first,
            keys,
            self.modal.is_none(),
        );
        if cancel {
            p.cancel.store(true, Relaxed);
        }
        if let Some(d) = decision {
            p.resolve(d, self.conflict_all);
            self.conflict_key = None;
        }
    }

    /// The question of the first operation that is waiting for an answer.
    /// `keys`: no other dialog is open, so Enter and Esc belong to this one.
    pub(super) fn show_pending_conflict(&mut self, ctx: &egui::Context, keys: bool) {
        let mut waiting = self.queue.jobs.iter().filter(|j| j.waiting_for_user());
        let Some((p, title)) =
            waiting.find_map(|j| Some((j.progress.clone()?, Self::job_title(j))))
        else {
            return;
        };
        let no_space = *p.no_space.lock().unwrap();
        if let Some(n) = no_space {
            match ask_no_space(ctx, &title, &n, keys, self.modal.is_none()) {
                Confirm::Yes => p.continue_anyway(),
                Confirm::No => p.cancel.store(true, Relaxed),
                _ => {}
            }
            return;
        }
        let failure = p.failure.lock().unwrap().clone();
        if let Some(f) = failure {
            let (answer, cancel) = ask_failure(ctx, &title, &f, keys, self.modal.is_none());
            if cancel {
                p.cancel.store(true, Relaxed);
            } else if let Some(a) = answer {
                p.answer_failure(a);
            }
            return;
        }
        let bad_names = p.bad_names.lock().unwrap().clone();
        if let Some(names) = bad_names {
            match ask_bad_names(ctx, &title, &names, keys, self.modal.is_none()) {
                Confirm::Yes => p.continue_anyway(),
                Confirm::No => p.cancel.store(true, Relaxed),
                _ => {}
            }
            return;
        }
        let trash_failed = p.trash_failed.lock().unwrap().clone();
        if let Some(items) = trash_failed {
            match ask_trash_failed(ctx, &items, keys, self.modal.is_none()) {
                Confirm::Yes => p.answer_trash(true),
                Confirm::No => p.answer_trash(false),
                _ => {}
            }
            return;
        }
        let conflict = p.conflict.lock().unwrap().clone();
        if let Some(c) = conflict {
            self.show_conflict(ctx, &p, &c, keys);
        }
    }
}

/// The state of a yes/no question.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Confirm {
    Open,
    Yes,
    No,
    Queue,
}

/// Draws a yes/no question; `can_queue` adds "Add to queue". Enter means Yes, unless Tab went to another
/// button: then it presses that one.
pub(super) fn ask(
    ctx: &egui::Context,
    title: &str,
    msg: &str,
    enter: bool,
    can_queue: bool,
) -> Confirm {
    let key = |k| ctx.input(|i| i.key_pressed(k));
    let (mut yes, mut no, mut queue) = (false, key(Key::Escape), can_queue && key(Key::F2));
    let shown = egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let first = just_opened(ui);
            ui.label(msg);
            ui.horizontal(|ui| {
                yes = default_focused(ui, "Yes", enter, first);
                let n = ui.button("No");
                no |= n.clicked();
                if can_queue {
                    queue |= ui.button("Add to queue (F2)").clicked();
                }
            });
        });
    hold(ctx, &shown);
    // when in doubt, nothing is done
    match (no, queue, yes) {
        (true, ..) => Confirm::No,
        (_, true, _) => Confirm::Queue,
        (_, _, true) => Confirm::Yes,
        _ => Confirm::Open,
    }
}

/// Not enough space for the operation `what`: go on?
pub(super) fn ask_no_space(
    ctx: &egui::Context,
    what: &str,
    n: &ops::NoSpace,
    keys: bool,
    enabled: bool,
) -> Confirm {
    let text = format!(
        "{n}.\nSparse files may need less than this. If the disk does fill up, files already finished are kept."
    );
    let buttons = ["Cancel operation", "Continue anyway"];
    ask_careful(
        ctx,
        "Not enough free space",
        what,
        &text,
        buttons,
        keys,
        enabled,
    )
}

/// The trash did not take `items`: delete them for good?
pub(super) fn ask_trash_failed(
    ctx: &egui::Context,
    items: &[ops::TrashFailure],
    keys: bool,
    enabled: bool,
) -> Confirm {
    let line = |i: &ops::TrashFailure| format!("{}\n    {}", i.path.display(), i.error);
    let mut text = short_list(items.iter().map(line));
    text += "\nDelete permanently instead? This cannot be undone.";
    let what = match items.len() {
        1 => "This could not be moved to the trash:".into(),
        n => format!("These {n} items could not be moved to the trash:"),
    };
    let buttons = ["Keep", "Delete permanently"];
    ask_careful(
        ctx,
        "Trash does not work here",
        &what,
        &text,
        buttons,
        keys,
        enabled,
    )
}

/// Up to ten lines, and how many more there are.
fn short_list(lines: impl ExactSizeIterator<Item = String>) -> String {
    const SHOWN: usize = 10;
    let more = lines.len().saturating_sub(SHOWN);
    let mut text: String = lines.take(SHOWN).map(|l| l + "\n").collect();
    if more > 0 {
        text += &format!("... and {more} more\n");
    }
    text
}

/// The destination cannot store `names`: go on with the rest?
pub(super) fn ask_bad_names(
    ctx: &egui::Context,
    what: &str,
    names: &[PathBuf],
    keys: bool,
    enabled: bool,
) -> Confirm {
    let text = format!(
        "{}.\nThese would be left out, folders with everything in them:\n\n{}",
        wincom_core::fsx::DOS_NAME_PROBLEM,
        short_list(names.iter().map(|n| n.display().to_string()))
    );
    let buttons = ["Cancel operation", "Continue without them"];
    ask_careful(
        ctx,
        "Names this drive cannot store",
        what,
        &text,
        buttons,
        keys,
        enabled,
    )
}

/// Something failed: the answer, and whether to cancel the whole operation. Enter skips, which loses nothing.
pub(super) fn ask_failure(
    ctx: &egui::Context,
    what: &str,
    f: &ops::Failure,
    keys: bool,
    enabled: bool,
) -> (Option<OnFailure>, bool) {
    let key = |k| keys && ctx.input(|i| i.key_pressed(k));
    let (enter, mut cancel, mut answer) = (key(Key::Enter), key(Key::Escape), None);
    let shown = egui::Window::new("Something went wrong")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            if !enabled {
                ui.disable();
            }
            let first = just_opened(ui);
            ui.label(egui::RichText::new(what).strong());
            ui.label(format!("{}\n{}", f.path.display(), f.error));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Retry").clicked() {
                    answer = Some(OnFailure::Retry);
                }
                if default_focused(ui, "Skip", enter, first && keys) {
                    answer = Some(OnFailure::Skip);
                }
                if ui
                    .button("Skip all")
                    .on_hover_text("Leave out everything that fails, without asking again")
                    .clicked()
                {
                    answer = Some(OnFailure::SkipAll);
                }
                ui.add_space(20.0);
                cancel |= ui.button("Cancel operation").clicked();
            });
        });
    if keys {
        hold(ctx, &shown);
    } else if let (true, Some(w)) = (enabled, &shown) {
        ctx.move_to_top(w.response.layer_id);
    }
    (answer, cancel)
}

/// A question where Enter and Esc mean the harmless answer, the first of the two `buttons`.
fn ask_careful(
    ctx: &egui::Context,
    title: &str,
    what: &str,
    text: &str,
    buttons: [&str; 2],
    keys: bool,
    enabled: bool,
) -> Confirm {
    let key = |k| keys && ctx.input(|i| i.key_pressed(k));
    let (enter, mut no, mut yes) = (key(Key::Enter), key(Key::Escape), false);
    let shown = egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            if !enabled {
                ui.disable();
            }
            let first = just_opened(ui);
            ui.label(egui::RichText::new(what).strong());
            ui.label(text);
            ui.horizontal(|ui| {
                no |= default_focused(ui, buttons[0], enter, first && keys);
                yes = ui.button(buttons[1]).clicked();
            });
        });
    if keys {
        hold(ctx, &shown);
    } else if let (true, Some(w)) = (enabled, &shown) {
        ctx.move_to_top(w.response.layer_id);
    }
    match (no, yes) {
        (true, _) => Confirm::No,
        (_, true) => Confirm::Yes,
        _ => Confirm::Open,
    }
}

/// A folder as the copy, move and extract dialogs suggest it.
pub(super) fn folder_text(dir: &Path) -> String {
    dir.display().to_string() + "/"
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

fn nothing_focused(ui: &egui::Ui) -> bool {
    ui.memory(|m| m.focused().is_none()) && !egui::Popup::is_any_open(ui.ctx())
}

/// The button Enter stands for, drawn with an outline so that it shows.
pub(super) fn default_button(
    ui: &mut egui::Ui,
    enabled: bool,
    text: impl Into<String>,
) -> egui::Response {
    let outline = egui::Stroke::new(2.0, ui.visuals().selection.bg_fill);
    ui.add_enabled(enabled, egui::Button::new(text.into()).stroke(outline))
}

/// Draws a dialog's default button; true if it was clicked, or Enter was pressed. A text field gives up the
/// focus on Enter, so this works from fields drawn before the button; when Tab went to another button or a
/// checkbox, Enter belongs to that one.
pub(super) fn default_pressed(
    ui: &mut egui::Ui,
    enabled: bool,
    text: impl Into<String>,
    enter: bool,
) -> bool {
    default_button(ui, enabled, text).clicked() || (enabled && enter && nothing_focused(ui))
}

/// Like `default_pressed`; `focus` puts the keyboard focus on the button, so that Tab goes on from there.
pub(super) fn default_focused(ui: &mut egui::Ui, text: &str, enter: bool, focus: bool) -> bool {
    let r = default_button(ui, true, text);
    let pressed = r.clicked() || (enter && !focus && nothing_focused(ui));
    if focus {
        r.request_focus();
    }
    pressed
}

/// The only button of a message: Enter always presses it.
fn message_ok(ui: &mut egui::Ui, enter: bool) -> bool {
    let first = just_opened(ui);
    default_focused(ui, "OK", enter, first) || enter
}

/// True in the first frame this window is shown (again).
fn just_opened(ui: &egui::Ui) -> bool {
    let now = ui.ctx().cumulative_pass_nr();
    let id = ui.scope_id().with("last_shown");
    let last = ui.data_mut(|d| {
        let last = d.get_temp::<u64>(id);
        d.insert_temp(id, now);
        last
    });
    last.is_none_or(|l| now > l + 1)
}

/// Makes the dialog just drawn the topmost one, and modal: Tab stays inside it, and clicks beside it do nothing
/// (an invisible backdrop below it takes them). With several dialogs open, the one drawn last wins.
pub(super) fn hold<R>(ctx: &egui::Context, shown: &Option<egui::InnerResponse<R>>) {
    let Some(shown) = shown else { return };
    let rect = ctx.content_rect();
    let backdrop = egui::Area::new(egui::Id::unique("dialog_backdrop"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            ui.allocate_response(rect.size(), egui::Sense::click_and_drag());
        });
    let layer = shown.response.layer_id;
    let below = backdrop.response.layer_id;
    ctx.move_to_top(below);
    ctx.move_to_top(layer);
    // `move_to_top` keeps the order of the two. The backdrop is new after the first dialog, so it would stay above
    // it and take its clicks; once is enough to put that right.
    let covered = ctx.memory(|m| {
        let place = |id| m.layer_ids().position(|l| l == id);
        place(layer) < place(below)
    });
    if covered {
        ctx.set_sublayer(below, layer);
        ctx.request_repaint();
    }
    ctx.memory_mut(|m| m.set_modal_layer(layer));
}

/// Draws the "already exists" question: the answer, and whether to cancel the whole operation.
/// `first`: this question was not shown before. `keys`: Enter and Esc are meant for it.
pub(super) fn ask_conflict(
    ctx: &egui::Context,
    c: &ops::Conflict,
    name: &mut String,
    all: &mut bool,
    first: bool,
    keys: bool,
    enabled: bool,
) -> (Option<Decision>, bool) {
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
    let mut decision: Option<Decision> = None;
    let title = if c.is_dir {
        "Folder already exists"
    } else {
        "File already exists"
    };
    let name_problem = wincom_core::fsx::invalid_name(name);
    let key = |k| keys && ctx.input(|i| i.key_pressed(k));
    let (enter, mut cancel) = (key(Key::Enter), key(Key::Escape));
    let shown = egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if !enabled {
                    ui.disable();
                }
                ui.set_min_width(520.0);
                ui.label(egui::RichText::new(c.dst.display().to_string()).strong());
                ui.add_space(4.0);
                if c.is_dir {
                    ui.label(format!(
                        "Put the contents of \"{}\" into the existing folder?\nFiles that exist in both are asked about one by one.",
                        c.src.display()
                    ));
                    if let Some(to) = &c.link_to {
                        ui.label(format!(
                            "The existing folder is a symbolic link to \"{}\": the files go there.",
                            to.display()
                        ));
                    }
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
                    // Enter must not lose data: it merges folders, but skips files
                    let (yes, skip) = if c.is_dir {
                        (default_button(ui, true, "Merge into it"), ui.button("Skip"))
                    } else {
                        (ui.button("Overwrite"), default_button(ui, true, "Skip"))
                    };
                    let default = if c.is_dir { &yes } else { &skip };
                    let enter = enter && nothing_focused(ui);
                    // focused, so that Tab goes on to the other buttons
                    if first && keys && c.problem.is_none() && nothing_focused(ui) {
                        default.request_focus();
                    }
                    if yes.clicked() || (enter && c.is_dir) {
                        decision = Some(Decision::Overwrite);
                    }
                    if skip.clicked() || (enter && !c.is_dir) {
                        decision = Some(Decision::Skip);
                    }
                });
                if !c.is_dir {
                    ui.horizontal(|ui| {
                        ui.label("Overwrite if the new file is:");
                        for (text, d) in [
                            ("Newer", Decision::Newer),
                            ("Larger", Decision::Larger),
                            ("Smaller", Decision::Smaller),
                        ] {
                            if ui.button(text).clicked() {
                                decision = Some(d);
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    let button =
                        ui.add_enabled(name_problem.is_none(), egui::Button::new("Rename to:"));
                    let field = ui.add(egui::TextEdit::singleline(name).desired_width(300.0));
                    // the name typed before was refused: go on typing
                    if first && keys && c.problem.is_some() {
                        field.request_focus();
                    }
                    // Enter in the field renames; the name may have changed in this very frame
                    if button.clicked() || (enter && field.lost_focus()) {
                        if wincom_core::fsx::invalid_name(name).is_none() {
                            decision = Some(Decision::Rename(name.clone()));
                        } else {
                            field.request_focus();
                        }
                    }
                });
                if let Some(problem) = name_problem.map(str::to_string).or(c.problem.clone()) {
                    ui.colored_label(ui.visuals().error_fg_color, problem);
                }
                ui.horizontal(|ui| {
                    ui.checkbox(
                        all,
                        if c.is_dir {
                            "Apply to all folders"
                        } else {
                            "Apply to all files"
                        },
                    );
                    ui.add_space(20.0);
                    if ui.button("Cancel operation").clicked() {
                        cancel = true;
                    }
                });
            });
    if keys {
        hold(ctx, &shown);
    } else if let (true, Some(w)) = (enabled, &shown) {
        // over a tool window: that one keeps the keyboard, but the question can be seen and clicked
        ctx.move_to_top(w.response.layer_id);
    }
    (decision, cancel)
}
