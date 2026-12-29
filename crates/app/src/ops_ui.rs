//! Copy / move / delete: starting them, the progress strip and the queue window.
use super::*;

impl App {
    /// Adds an operation: `immediate` runs it right now (in parallel), otherwise it waits its turn in the queue.
    pub(super) fn start_op(
        &mut self,
        kind: OpKind,
        src: Vec<PathBuf>,
        dest: Option<PathBuf>,
        immediate: bool,
    ) {
        self.queue.add(kind, src, dest, immediate);
        self.queue.tick();
    }

    /// Unselects these files and folders in every tab that shows their folder.
    fn unselect(&mut self, paths: &[PathBuf]) {
        for t in self.panels.iter_mut().flat_map(|p| p.tabs.iter_mut()) {
            let names: Vec<String> = t
                .entries
                .iter()
                .filter(|e| t.selected.contains(&e.name))
                .filter(|e| t.loc.entry_path(e).is_some_and(|p| paths.contains(&p)))
                .map(|e| e.name.clone())
                .collect();
            for n in &names {
                t.selected.remove(n);
            }
        }
    }

    pub(super) fn poll_queue(&mut self) {
        let finished = self.queue.tick();
        // a password that turned out wrong is forgotten: the next try asks again
        for j in self
            .queue
            .jobs
            .iter()
            .filter(|j| j.state == JobState::Failed)
        {
            if let Some((a, _)) = &j.extract {
                if j.errors
                    .iter()
                    .any(|e| e.contains(wincom_core::archive::WRONG_PASSWORD))
                {
                    wincom_core::archive::forget_password(&a.path);
                }
            }
        }
        if self.cfg.clear_selection_after_copy {
            for f in finished
                .iter()
                .filter(|f| f.kind == OpKind::Copy && !f.failed)
            {
                self.unselect(&f.sources);
            }
        }
        if !finished.is_empty() {
            self.reload_all();
        }
        // "Extract archive" stopped for want of a (right) password: ask for it and run it again
        if self.modal.is_none() {
            use wincom_core::archive::{PASSWORD_REQUIRED, WRONG_PASSWORD};
            let retry = self.queue.jobs.iter().find_map(|j| {
                let whole = j.kind == OpKind::Extract && j.extract.is_none();
                let wrong = j.errors.iter().any(|e| e.contains(WRONG_PASSWORD));
                let missing = j.errors.iter().any(|e| e.contains(PASSWORD_REQUIRED));
                if !(whole && j.state == JobState::Failed && (wrong || missing)) {
                    return None;
                }
                Some((j.id, j.sources[0].clone(), j.dest.clone()?, wrong))
            });
            if let Some((id, file, dest, wrong)) = retry {
                self.queue.remove(id);
                if wrong {
                    wincom_core::archive::forget_password(&file);
                }
                // whatever was extracted before the wrong password showed is kept; the retry asks about it
                self.ask_password(
                    &file,
                    archive_ui::Retry::ExtractFile(file.clone(), dest),
                    wrong,
                );
            }
        }
        // report problems once (when no other dialog is open), then forget those jobs
        if self.modal.is_none() && self.queue.jobs.iter().any(|j| j.state == JobState::Failed) {
            let mut s = String::new();
            for j in self
                .queue
                .jobs
                .iter()
                .filter(|j| j.state == JobState::Failed)
            {
                if j.skipped > 0 {
                    s += &format!("{} existing item(s) skipped.\n", j.skipped);
                }
                for e in j.errors.iter().take(15) {
                    s += e;
                    s += "\n";
                }
                if j.errors.len() > 15 {
                    s += &format!("... and {} more errors\n", j.errors.len() - 15);
                }
            }
            self.queue.clear_failed();
            self.msg("Operation finished with problems", s);
        }
    }

    pub(super) fn job_title(j: &queue::Job) -> String {
        let what = if j.sources.len() == 1 {
            j.sources[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            format!("{} items", j.sources.len())
        };
        let to = j
            .dest
            .as_ref()
            .map(|d| format!(" -> {}", d.display()))
            .unwrap_or_default();
        let verb = match j.kind {
            OpKind::Copy => "Copy",
            OpKind::Move => "Move",
            OpKind::Trash => "Trash",
            OpKind::DeletePermanent => "Delete",
            OpKind::Extract => "Extract",
            OpKind::Pack => "Pack",
        };
        format!("{verb} {what}{to}")
    }

    pub(super) fn rate_text(j: &queue::Job) -> String {
        let mut s = String::new();
        if j.cancelling() {
            return "cancelling...".into();
        }
        if j.paused() {
            return "paused".into();
        }
        if j.waiting_for_user() {
            return "waiting for your answer".into();
        }
        if j.stalled() {
            return "waiting for the disk".into();
        }
        if j.rate >= 1.0 {
            s += &format!("{}/s", wincom_core::entry::format_size(j.rate as u64));
        }
        if let Some(e) = j.eta_secs() {
            let (h, m, sec) = (e / 3600, e % 3600 / 60, e % 60);
            s += &if h > 0 {
                format!("   {h}:{m:02}:{sec:02} left")
            } else {
                format!("   {m}:{sec:02} left")
            };
        }
        s
    }

    /// One-line progress of the running operation(s) above the command line; click "Queue" for the full list.
    pub(super) fn ops_strip(&mut self, ui: &mut egui::Ui) {
        if self.queue.jobs.is_empty() {
            return;
        }
        let front = self
            .queue
            .jobs
            .iter()
            .position(|j| j.state == JobState::Running)
            .unwrap_or(0);
        let j = &self.queue.jobs[front];
        let (id, title, frac, rate, running, paused) = (
            j.id,
            Self::job_title(j),
            j.fraction(),
            Self::rate_text(j),
            j.state == JobState::Running,
            j.paused(),
        );
        let more = self.queue.jobs.len() - 1;
        let held = self.queue.hold;
        let mut toggle = false;
        let mut cancel = false;
        let mut open = false;
        egui::Panel::bottom("ops").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(if running {
                        title
                    } else {
                        format!("Queued: {title}")
                    })
                    .strong(),
                );
                if running {
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(220.0)
                            .show_percentage(),
                    );
                }
                ui.label(rate);
                if running && ui.button(if paused { "Resume" } else { "Pause" }).clicked() {
                    toggle = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                if more > 0 {
                    ui.label(format!("+{more} more"));
                }
                if held {
                    ui.label("(queue on hold)");
                }
                if ui.button("Queue...").clicked() {
                    open = true;
                }
            });
        });
        if toggle {
            self.queue.toggle_pause(id);
        }
        if cancel {
            self.queue.cancel(id);
        }
        if open {
            self.ops_window = !self.ops_window;
        }
    }

    pub(super) fn show_ops_window(&mut self, ctx: &egui::Context) {
        if !self.ops_window {
            return;
        }
        enum Act {
            Pause(u64),
            Cancel(u64),
            Start(u64),
            Move(u64, isize),
        }
        let mut acts: Vec<Act> = vec![];
        let (mut hold_toggle, mut close) = (false, false);
        let err = self.pal.error;
        egui::Window::new("Operations")
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .show(ctx, |ui| {
                if self.queue.jobs.is_empty() {
                    ui.label("Nothing is running.");
                }
                let stopping = self.queue.stopping();
                if stopping > 0 {
                    ui.label(format!(
                        "{stopping} cancelled operation(s) still wait for a slow disk. Do not unplug it yet."
                    ));
                }
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (i, j) in self.queue.jobs.iter().enumerate() {
                            let n = self.queue.jobs.len();
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let state = match j.state {
                                    JobState::Running => "",
                                    JobState::Queued => "Queued: ",
                                    JobState::Failed => "Failed: ",
                                    JobState::Done => "",
                                };
                                ui.label(
                                    egui::RichText::new(format!("{state}{}", Self::job_title(j)))
                                        .strong(),
                                );
                                match j.state {
                                    JobState::Running => {
                                        ui.add(
                                            egui::ProgressBar::new(j.fraction()).show_percentage(),
                                        );
                                        ui.label(Self::rate_text(j));
                                        ui.label(egui::RichText::new(j.current()).weak());
                                    }
                                    JobState::Failed => {
                                        for e in j.errors.iter().take(5) {
                                            ui.label(egui::RichText::new(e).color(err));
                                        }
                                    }
                                    _ => {}
                                }
                                ui.horizontal(|ui| {
                                    if j.state == JobState::Running
                                        && ui
                                            .button(if j.paused() { "Resume" } else { "Pause" })
                                            .clicked()
                                    {
                                        acts.push(Act::Pause(j.id));
                                    }
                                    if j.state == JobState::Queued
                                        && ui.button("Start now").clicked()
                                    {
                                        acts.push(Act::Start(j.id));
                                    }
                                    if i > 0 && ui.button("Up").clicked() {
                                        acts.push(Act::Move(j.id, -1));
                                    }
                                    if i + 1 < n && ui.button("Down").clicked() {
                                        acts.push(Act::Move(j.id, 1));
                                    }
                                    if ui
                                        .button(if j.state == JobState::Failed {
                                            "Dismiss"
                                        } else {
                                            "Cancel"
                                        })
                                        .clicked()
                                    {
                                        acts.push(Act::Cancel(j.id));
                                    }
                                });
                            });
                        }
                    });
                ui.horizontal(|ui| {
                    if ui
                        .button(if self.queue.hold {
                            "Release queue"
                        } else {
                            "Hold queue"
                        })
                        .on_hover_text("While on hold, queued operations do not start")
                        .clicked()
                    {
                        hold_toggle = true;
                    }
                    // Enter: see `on_key`
                    if dialogs::default_button(ui, true, "Close").clicked() {
                        close = true;
                    }
                });
            });
        for a in acts {
            match a {
                Act::Pause(id) => self.queue.toggle_pause(id),
                Act::Cancel(id) => self.queue.cancel(id),
                Act::Start(id) => self.queue.start_now(id),
                Act::Move(id, d) => self.queue.move_by(id, d),
            }
        }
        if hold_toggle {
            self.queue.hold = !self.queue.hold;
        }
        if close {
            self.ops_window = false;
        }
    }
}
