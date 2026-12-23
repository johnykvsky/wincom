//! Viewing, editing and opening files inside archives (F3 / F4 / Enter): the file is extracted to a private
//! temporary folder by a normal queue job (progress, cancel), then handed to the viewer / editor / application.
//! Copies are read-only - changes are never saved back into the archive - and removed on exit.
use super::*;
use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use wincom_core::archive::{temp::Temp, Kind, Stamp};

/// What a password prompt continues with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Retry {
    /// "Extract archive": the archive file, and the folder it goes to
    ExtractFile(PathBuf, PathBuf),
    /// F5 in an archive
    Extract,
    /// F3 / F4 / Enter on a file in an archive
    Open(OpenHow),
    /// listing an archive whose file list is encrypted
    Reload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenHow {
    View,
    /// the external `viewer`, whatever `internal_viewer` says
    ViewExternal,
    Edit,
    Open,
}

struct Pending {
    job: u64,
    file: PathBuf,
    key: CopyKey,
    how: OpenHow,
}

/// A file of one version of one archive.
type CopyKey = (PathBuf, Stamp, usize);

#[derive(Default)]
pub(super) struct Opens {
    pub temp: Temp,
    pending: Vec<Pending>,
    /// copies already made: opened again without extracting again
    copies: HashMap<CopyKey, PathBuf>,
    /// the "changes are not saved back" note was shown (once per run)
    edit_note: bool,
}

impl App {
    /// F3 / F4 / Enter on a file inside an archive.
    pub(super) fn open_in_archive(&mut self, how: OpenHow) {
        let Some((a, mut node)) = self.tab().archive_current() else {
            return;
        };
        let n = a.index.node(node);
        match &n.kind {
            Kind::Dir => return,
            Kind::Symlink(t) => {
                let to = t
                    .as_ref()
                    .map(|t| format!(" to \"{}\"", String::from_utf8_lossy(t)))
                    .unwrap_or_default();
                return self.msg(
                    "Symbolic link",
                    format!("\"{}\" is a symbolic link{to} inside the archive.", n.name),
                );
            }
            // a hard link has the data of the entry it links to
            Kind::HardLink(Some(t)) => node = *t,
            Kind::HardLink(None) | Kind::File => {}
        }
        let n = a.index.node(node);
        if n.encrypted && !wincom_core::archive::has_password(&a.path) {
            return self.ask_password(&a.path, Retry::Open(how), false);
        }
        let key: CopyKey = (a.path.clone(), a.stamp, node);
        if let Some(f) = self.arc_open.copies.get(&key).cloned() {
            if std::fs::metadata(&f).is_ok_and(|m| m.len() == n.size) {
                return self.hand_over(&f, how);
            }
            self.arc_open.copies.remove(&key);
        }
        let slot = match self.arc_open.temp.slot(n.size) {
            Ok(s) => s,
            Err(e) => return self.msg("Error", format!("No folder for a temporary copy: {e}")),
        };
        let file = slot.join(std::ffi::OsStr::from_bytes(n.raw()));
        let job = self.queue.add_extract(a, vec![node], slot, true);
        self.arc_open.pending.push(Pending {
            job,
            file,
            key,
            how,
        });
    }

    /// Asks for the password of the archive `file`, then does `retry`.
    pub(super) fn ask_password(&mut self, file: &Path, retry: Retry, wrong: bool) {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let label = if wrong {
            format!("Wrong password for \"{name}\". Try again:")
        } else {
            format!("\"{name}\" is password-protected. Password:")
        };
        self.modal = Some(Modal::Input {
            title: "Password".into(),
            label,
            text: String::new(),
            kind: InputKind::Password(file.to_path_buf(), retry),
            first: true,
        });
    }

    pub(super) fn retry(&mut self, r: Retry) {
        match r {
            Retry::Extract => self.extract_dialog(),
            Retry::Open(how) => self.open_in_archive(how),
            Retry::Reload => self.reload_all(),
            Retry::ExtractFile(file, dest) => {
                self.queue.add_extract_file(file, dest, true);
                self.queue.tick();
            }
        }
    }

    /// A tab showing an archive whose file list needs a (right) password: ask once per failed listing.
    pub(super) fn poll_listing_passwords(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let t = self.tab();
        let (Some(problem), false, Some(file)) = (
            t.password,
            t.password_asked,
            t.loc.archive_file().map(Path::to_path_buf),
        ) else {
            return;
        };
        self.tab().password_asked = true;
        let wrong = problem == wincom_core::archive::PasswordProblem::Wrong;
        if wrong {
            wincom_core::archive::forget_password(&file);
        }
        self.ask_password(&file, Retry::Reload, wrong);
    }

    /// Hands copies whose extraction has finished to their program. A failed or cancelled extraction is
    /// dropped here; its problems are reported by the queue like any operation's.
    pub(super) fn poll_archive_opens(&mut self) {
        if self.arc_open.pending.is_empty() {
            return;
        }
        let jobs = &self.queue.jobs;
        let (done, wait): (Vec<_>, Vec<_>) = self.arc_open.pending.drain(..).partition(|p| {
            jobs.iter()
                .find(|j| j.id == p.job)
                .is_none_or(|j| j.state == JobState::Failed)
        });
        self.arc_open.pending = wait;
        for p in done {
            let ok = self.queue.jobs.iter().all(|j| j.id != p.job);
            if ok && std::fs::symlink_metadata(&p.file).is_ok_and(|m| m.is_file()) {
                // read-only: an application that saves warns instead of losing the change on exit
                let _ = std::fs::set_permissions(&p.file, std::fs::Permissions::from_mode(0o444));
                self.arc_open.copies.insert(p.key, p.file.clone());
                self.hand_over(&p.file, p.how);
            }
        }
    }

    fn hand_over(&mut self, f: &Path, how: OpenHow) {
        let res = match how {
            OpenHow::View if self.cfg.internal_viewer => {
                self.open_viewer(f.to_path_buf());
                Ok(())
            }
            OpenHow::View | OpenHow::ViewExternal => {
                let tool = self.cfg.viewer.clone();
                self.run_tool(&tool, f)
            }
            OpenHow::Edit => {
                let tool = self.cfg.editor.clone();
                let r = self.run_tool(&tool, f);
                if r.is_ok() && !self.arc_open.edit_note {
                    self.arc_open.edit_note = true;
                    self.msg(
                        "Read-only copy",
                        "The file was opened from a temporary copy of the archive's entry.\n\
                         Changes are not saved back into the archive, and the copy is removed when \
                         wincom exits.\nTo keep changes, save the file somewhere else."
                            .into(),
                    );
                }
                r
            }
            OpenHow::Open => self.run_tool(wincom_core::config::OPEN_CMD, f),
        };
        if let Err(e) = res {
            self.msg("Error", e.to_string());
        }
    }
}

/// `backup.tar.gz` -> `backup`: the folder an archive is extracted into by default.
fn archive_stem(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".tbz", ".txz", ".tzst",
        ".tar", ".zip", ".7z", ".rar",
    ]
    .iter()
    .find(|e| lower.ends_with(*e) && lower.len() > e.len())
    .map(|e| &name[..name.len() - e.len()])
    .or_else(|| name.rsplit_once('.').map(|x| x.0).filter(|s| !s.is_empty()))
    .unwrap_or(name)
}

impl App {
    /// "Extract archive": inside an archive, like F5; on an archive file, the whole archive into a folder of
    /// its own (named after it) in the other panel's folder.
    pub(super) fn extract_archive_dialog(&mut self) {
        if self.tab().loc.archive_file().is_some() {
            return self.extract_dialog();
        }
        let Some(e) = self.tab().current().filter(|e| !e.is_dir).cloned() else {
            return self.msg(
                "Extract archive",
                "Put the cursor on an archive file (ZIP, 7z, tar, RAR) first.".into(),
            );
        };
        let Some(path) = self.tab().current_path() else {
            return;
        };
        // the magic bytes of this one file only
        if wincom_core::archive::detect(&path).is_none() {
            return self.msg(
                "Extract archive",
                format!(
                    "\"{}\" is not an archive wincom can open (ZIP, 7z, tar, RAR).",
                    e.name
                ),
            );
        }
        let Some(dir) = self.other_fs_dir() else {
            return;
        };
        let target = dir.join(archive_stem(&e.name));
        self.modal = Some(Modal::Input {
            title: "Extract archive".into(),
            label: format!(
                "Extract \"{}\" to:\n(a folder that does not exist yet is created)",
                e.name
            ),
            text: target.display().to_string() + "/",
            kind: InputKind::ExtractFile(path),
            first: true,
        });
    }
}

/// The "Create archive" dialog (Alt+F5).
pub(super) struct PackDialog {
    sources: Vec<PathBuf>,
    /// what is packed, for the label
    what: String,
    /// the archive's full path
    path: String,
    format: wincom_core::archive::pack::PackFormat,
    level: u32,
    password: String,
    repeat: String,
    encrypt_names: bool,
    first: bool,
    /// the repeated password was wrong: focus its field
    first_repeat: bool,
    error: Option<String>,
}

impl App {
    /// Alt+F5: pack the selection (or the entry under the cursor) into a new archive, by default in the
    /// other panel's folder.
    pub(super) fn pack_dialog(&mut self) {
        let Some(cwd) = self.fs_cwd() else {
            return;
        };
        let sources = self.sources();
        if sources.is_empty() {
            return;
        }
        let (format, level) = self.pack_last;
        // `report.pdf` -> `report.zip`; a folder keeps its name; several items take the folder's name
        let base = match &sources[..] {
            [one] => {
                let p = Path::new(one);
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                match (p.is_dir(), p.file_stem()) {
                    (false, Some(stem)) => stem.to_string_lossy().into_owned(),
                    _ => name.unwrap_or_else(|| "archive".into()),
                }
            }
            _ => cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archive".into()),
        };
        let what = match &sources[..] {
            [one] => one
                .file_name()
                .map(|n| format!("\"{}\"", n.to_string_lossy()))
                .unwrap_or_default(),
            many => format!("{} items", many.len()),
        };
        let dir = self
            .other_tab()
            .loc
            .fs_dir()
            .map(Path::to_path_buf)
            .unwrap_or(cwd);
        let path = dir.join(format.with_extension(&base)).display().to_string();
        self.modal = Some(Modal::Pack(Box::new(PackDialog {
            sources,
            what,
            path,
            format,
            level,
            password: String::new(),
            repeat: String::new(),
            encrypt_names: true,
            first: true,
            first_repeat: false,
            error: None,
        })));
    }

    /// Draws the dialog; false once it is closed.
    pub(super) fn show_pack(
        &mut self,
        ctx: &egui::Context,
        d: &mut PackDialog,
        enter: bool,
        esc: bool,
    ) -> bool {
        use wincom_core::archive::pack::PackFormat;
        let (mut ok, mut queued, mut cancel) = (false, ctx.input(|i| i.key_pressed(Key::F2)), esc);
        ok |= queued;
        let shown = egui::Window::new("Create archive")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("Pack {} into:", d.what));
                let out = egui::TextEdit::singleline(&mut d.path)
                    .desired_width(460.0)
                    .show(ui);
                if d.first {
                    out.response.request_focus();
                    d.first = false;
                }
                ui.horizontal(|ui| {
                    ui.label("Format:");
                    for f in PackFormat::ALL {
                        if ui.radio_value(&mut d.format, f, f.label()).changed() {
                            // the name follows the format
                            let p = Path::new(&d.path);
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                            if let (Some(dir), Some(name)) = (p.parent(), name) {
                                d.path = dir.join(f.with_extension(&name)).display().to_string();
                            }
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Compression:");
                    ui.add(egui::Slider::new(&mut d.level, 1..=9));
                    ui.weak("1 fastest - 9 smallest");
                });
                if d.format.encrypts() {
                    ui.separator();
                    ui.label("Password (optional, AES-256):");
                    ui.add(
                        egui::TextEdit::singleline(&mut d.password)
                            .password(true)
                            .desired_width(300.0),
                    );
                    if !d.password.is_empty() {
                        ui.label("Repeat the password:");
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut d.repeat)
                                .password(true)
                                .desired_width(300.0),
                        );
                        if std::mem::take(&mut d.first_repeat) {
                            r.request_focus();
                        }
                    }
                    if d.format == PackFormat::SevenZ && !d.password.is_empty() {
                        ui.checkbox(&mut d.encrypt_names, "Encrypt file names too");
                    }
                    if d.format == PackFormat::Zip && !d.password.is_empty() {
                        ui.weak("ZIP keeps file names visible; use 7z to hide them.");
                    }
                }
                if let Some(e) = &d.error {
                    ui.colored_label(egui::Color32::from_rgb(0xe0, 0x60, 0x60), e);
                }
                ui.horizontal(|ui| {
                    ok |= dialogs::default_pressed(ui, true, "OK", enter);
                    if ui.button("Add to queue (F2)").clicked() {
                        ok = true;
                        queued = true;
                    }
                    cancel |= ui.button("Cancel").clicked();
                });
            });
        dialogs::hold(ctx, &shown);
        if cancel {
            return false;
        }
        if !ok {
            return true;
        }
        match self.start_pack(d, !queued) {
            Ok(()) => false,
            Err(e) => {
                d.error = Some(e);
                // back to the field to correct
                d.first_repeat = !d.path.trim().is_empty()
                    && d.format.encrypts()
                    && !d.password.is_empty()
                    && d.password != d.repeat;
                d.first = !d.first_repeat;
                ctx.request_repaint();
                true
            }
        }
    }

    fn start_pack(&mut self, d: &mut PackDialog, immediate: bool) -> Result<(), String> {
        use wincom_core::archive::pack::PackOptions;
        if d.path.trim().is_empty() {
            return Err("Type the archive's name.".into());
        }
        let encrypted = d.format.encrypts() && !d.password.is_empty();
        if encrypted && d.password != d.repeat {
            return Err("The passwords are not the same.".into());
        }
        let base = self.other_tab().loc.host_dir().to_path_buf();
        let dest = expand(d.path.trim(), &base);
        if dest.is_dir() {
            return Err(format!(
                "{} is a folder: add the archive's name.",
                dest.display()
            ));
        }
        if !dest.parent().is_some_and(Path::is_dir) {
            return Err(format!(
                "The folder {} does not exist.",
                dest.parent().unwrap_or(Path::new("/")).display()
            ));
        }
        if d.sources.contains(&dest) {
            return Err("The archive cannot replace a file it packs.".into());
        }
        self.pack_last = (d.format, d.level);
        let opts = PackOptions {
            format: d.format,
            level: d.level,
            password: encrypted.then(|| d.password.clone()),
            encrypt_names: encrypted && d.encrypt_names,
        };
        self.queue
            .add_pack(std::mem::take(&mut d.sources), dest, opts, immediate);
        self.queue.tick();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn archive_folder_names() {
        for (name, stem) in [
            ("backup.tar.gz", "backup"),
            ("Photos 2024.ZIP", "Photos 2024"),
            ("x.tar", "x"),
            ("a.b.7z", "a.b"),
            ("odd.cbz", "odd"),
            (".zip", ".zip"),
            ("noext", "noext"),
        ] {
            assert_eq!(super::archive_stem(name), stem, "{name}");
        }
    }
}
