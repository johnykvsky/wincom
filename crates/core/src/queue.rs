//! Operations queue: copy/move/delete jobs that run one after another (queued) or right away (immediate),
//! with pause, cancel, reordering and speed / time-left estimates.
use crate::archive::Archive;
use crate::ops::{self, OpKind, Progress};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A cancelled job that has not stopped by then waits for a slow disk, which nothing can interrupt. It is let go: it
/// only removes its unfinished file when the disk answers.
const CANCEL_WAIT: Duration = Duration::from_secs(1);
/// Without anything written for so long, a speed or time left would be made up.
const STALLED: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Done,
    /// finished with errors or skipped items
    Failed,
}

pub struct Job {
    pub id: u64,
    pub kind: OpKind,
    /// what the job works on; for an extraction the entries' shown paths (`/data/b.zip/docs`)
    pub sources: Vec<PathBuf>,
    pub dest: Option<PathBuf>,
    /// for [`OpKind::Extract`]: the archive and the entries (index nodes) to extract
    pub extract: Option<(Arc<Archive>, Vec<usize>)>,
    /// for [`OpKind::Pack`]: how to pack (`dest` is the archive file)
    pub pack: Option<crate::archive::pack::PackOptions>,
    /// runs in parallel with everything else instead of waiting its turn
    pub immediate: bool,
    pub state: JobState,
    pub progress: Option<Arc<Progress>>,
    /// problems of a finished job
    pub errors: Vec<String>,
    pub skipped: u64,
    /// smoothed throughput in bytes per second (0 until measured)
    pub rate: f64,
    sample: Option<(Instant, u64)>,
    /// when something was last written (or the job had a reason not to)
    last_write: Option<Instant>,
    cancelled: Option<Instant>,
}

impl Job {
    fn stop(&mut self) {
        if let Some(p) = &self.progress {
            p.cancel.store(true, Relaxed);
        }
        self.cancelled.get_or_insert_with(Instant::now);
    }
    pub fn fraction(&self) -> f32 {
        self.progress.as_ref().map(|p| p.fraction()).unwrap_or(0.0)
    }
    pub fn paused(&self) -> bool {
        self.progress
            .as_ref()
            .is_some_and(|p| p.paused.load(Relaxed))
    }
    pub fn current(&self) -> String {
        self.progress
            .as_ref()
            .map(|p| p.current.lock().unwrap().clone())
            .unwrap_or_default()
    }
    pub fn cancelling(&self) -> bool {
        self.cancelled.is_some()
    }
    /// A copy or move that waits for the disk: nothing was written for a while.
    pub fn stalled(&self) -> bool {
        matches!(self.kind, OpKind::Copy | OpKind::Move)
            && self
                .progress
                .as_ref()
                .is_some_and(|p| p.bytes_total.load(Relaxed) > 0)
            && self.last_write.is_some_and(|t| t.elapsed() >= STALLED)
    }
    /// Seconds left, once a throughput has been measured.
    pub fn eta_secs(&self) -> Option<u64> {
        let p = self.progress.as_ref()?;
        let left = p
            .bytes_total
            .load(Relaxed)
            .saturating_sub(p.bytes_done.load(Relaxed));
        if self.rate < 1.0 || left == 0 {
            return None;
        }
        Some((left as f64 / self.rate).ceil() as u64)
    }
    pub fn waiting_for_user(&self) -> bool {
        self.progress.as_ref().is_some_and(|p| p.waiting_for_user())
    }
}

/// Reported once when a job finishes.
pub struct Finished {
    pub id: u64,
    pub kind: OpKind,
    pub failed: bool,
    /// what the job worked on (see [`Job::sources`])
    pub sources: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    /// when set, queued jobs are not started (running ones continue)
    pub hold: bool,
    next_id: u64,
    /// cancelled jobs that were let go while they waited for the disk
    stopping: Vec<Arc<Progress>>,
}

impl Queue {
    /// Adds a job. Immediate jobs start now; queued ones wait for their turn.
    pub fn add(
        &mut self,
        kind: OpKind,
        sources: Vec<PathBuf>,
        dest: Option<PathBuf>,
        immediate: bool,
    ) -> u64 {
        self.push(kind, sources, dest, None, immediate)
    }

    /// Adds an extraction of `nodes` of `a` into the folder `dest` (created when missing).
    pub fn add_extract(
        &mut self,
        a: Arc<Archive>,
        nodes: Vec<usize>,
        dest: PathBuf,
        immediate: bool,
    ) -> u64 {
        let shown = nodes
            .iter()
            .map(|&n| a.path.join(a.index.path_of(n)))
            .collect();
        self.push(
            OpKind::Extract,
            shown,
            Some(dest),
            Some((a, nodes)),
            immediate,
        )
    }

    /// Adds extracting the whole archive `file` into the folder `dest` (created when missing).
    pub fn add_extract_file(&mut self, file: PathBuf, dest: PathBuf, immediate: bool) -> u64 {
        self.push(OpKind::Extract, vec![file], Some(dest), None, immediate)
    }

    /// Drops a finished (failed) job without reporting it - e.g. to ask for a password and run it again.
    pub fn remove(&mut self, id: u64) {
        self.jobs
            .retain(|j| j.id != id || j.state == JobState::Running);
    }

    /// Adds packing `sources` into the new archive file `dest`.
    pub fn add_pack(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        opts: crate::archive::pack::PackOptions,
        immediate: bool,
    ) -> u64 {
        let id = self.push(OpKind::Pack, sources, Some(dest), None, false);
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
            j.pack = Some(opts);
            j.immediate = immediate;
        }
        if immediate {
            self.start(id);
        }
        id
    }

    fn push(
        &mut self,
        kind: OpKind,
        sources: Vec<PathBuf>,
        dest: Option<PathBuf>,
        extract: Option<(Arc<Archive>, Vec<usize>)>,
        immediate: bool,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.jobs.push(Job {
            id,
            kind,
            sources,
            dest,
            extract,
            pack: None,
            immediate,
            state: JobState::Queued,
            progress: None,
            errors: vec![],
            skipped: 0,
            rate: 0.0,
            sample: None,
            last_write: None,
            cancelled: None,
        });
        if immediate {
            self.start(id);
        }
        id
    }

    fn start(&mut self, id: u64) {
        let Some(j) = self
            .jobs
            .iter_mut()
            .find(|j| j.id == id && j.state == JobState::Queued)
        else {
            return;
        };
        let p = Arc::new(Progress::interactive());
        j.progress = Some(match (&j.extract, &j.pack, &j.dest) {
            (Some((a, nodes)), _, Some(dest)) => {
                crate::archive::extract::spawn(a.clone(), nodes.clone(), dest.clone(), p)
            }
            (_, Some(o), Some(dest)) => {
                crate::archive::pack::spawn(j.sources.clone(), dest.clone(), o.clone(), p)
            }
            (None, None, Some(dest)) if j.kind == OpKind::Extract && j.sources.len() == 1 => {
                crate::archive::extract::spawn_file(j.sources[0].clone(), dest.clone(), p)
            }
            _ => ops::spawn_with(p, j.kind, j.sources.clone(), j.dest.clone()),
        });
        j.state = JobState::Running;
        j.sample = Some((Instant::now(), 0));
        j.last_write = Some(Instant::now());
    }

    /// Runs a queued job right now, in parallel with the rest.
    pub fn start_now(&mut self, id: u64) {
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
            j.immediate = true;
        }
        self.start(id);
    }

    /// Advances the queue: collects finished jobs, updates speeds, starts the next queued job.
    pub fn tick(&mut self) -> Vec<Finished> {
        let mut done = vec![];
        self.stopping.retain(|p| !p.finished.load(Relaxed));
        for j in &mut self.jobs {
            if j.state != JobState::Running {
                continue;
            }
            let Some(p) = j.progress.clone() else {
                continue;
            };
            let stopped = p.finished.load(Relaxed);
            let let_go = !stopped && j.cancelled.is_some_and(|t| t.elapsed() >= CANCEL_WAIT);
            if let_go {
                self.stopping.push(p.clone());
            }
            if stopped || let_go {
                j.errors = p.errors.lock().unwrap().clone();
                j.skipped = p.skipped.load(Relaxed);
                j.state = if j.errors.is_empty() && j.skipped == 0 {
                    JobState::Done
                } else {
                    JobState::Failed
                };
                j.rate = 0.0;
                done.push(Finished {
                    id: j.id,
                    kind: j.kind,
                    failed: let_go || j.state == JobState::Failed,
                    sources: j.sources.clone(),
                });
                continue;
            }
            if let Some((t, b0)) = j.sample {
                let dt = t.elapsed().as_secs_f64();
                if dt >= 0.5 {
                    // (skipping a big file is not speed)
                    let b = p.bytes_written();
                    let idle = p.paused.load(Relaxed) || p.waiting_for_user();
                    if idle || b != b0 {
                        j.last_write = Some(Instant::now());
                    }
                    if j.stalled() {
                        j.rate = 0.0; // measured again when it goes on
                    } else if !idle {
                        let inst = b.saturating_sub(b0) as f64 / dt;
                        j.rate = if j.rate == 0.0 {
                            inst
                        } else {
                            j.rate * 0.7 + inst * 0.3
                        };
                    }
                    j.sample = Some((Instant::now(), b));
                }
            }
        }
        self.jobs.retain(|j| j.state != JobState::Done);
        let busy = self
            .jobs
            .iter()
            .any(|j| j.state == JobState::Running && !j.immediate);
        if !busy && !self.hold {
            if let Some(id) = self
                .jobs
                .iter()
                .find(|j| j.state == JobState::Queued && !j.immediate)
                .map(|j| j.id)
            {
                self.start(id);
            }
        }
        done
    }

    /// Queued jobs are dropped; running ones are told to stop, and disappear when they have, or soon after.
    pub fn cancel(&mut self, id: u64) {
        let Some(i) = self.jobs.iter().position(|j| j.id == id) else {
            return;
        };
        match self.jobs[i].state {
            JobState::Queued => {
                self.jobs.remove(i);
            }
            JobState::Running => {
                self.jobs[i].stop();
            }
            _ => {
                self.jobs.remove(i);
            }
        }
    }

    /// Drops every queued job and tells every running one to stop (each removes its half-written file).
    pub fn cancel_all(&mut self) {
        self.jobs.retain(|j| j.state != JobState::Queued);
        for j in &mut self.jobs {
            if j.state == JobState::Running {
                j.stop();
            }
        }
    }

    /// How many cancelled jobs still wait for the disk?
    pub fn stopping(&self) -> usize {
        self.stopping.len()
    }

    /// Is a job still working (it may be finishing after a cancel)?
    pub fn running(&self) -> bool {
        !self.stopping.is_empty() || self.jobs.iter().any(|j| j.state == JobState::Running)
    }

    pub fn toggle_pause(&mut self, id: u64) {
        if let Some(p) = self
            .jobs
            .iter()
            .find(|j| j.id == id)
            .and_then(|j| j.progress.as_ref())
        {
            p.paused.fetch_xor(true, Relaxed);
        }
    }

    /// Moves a job up (-1) or down (+1) in the list; this changes the order queued jobs run in.
    pub fn move_by(&mut self, id: u64, delta: isize) {
        let Some(i) = self.jobs.iter().position(|j| j.id == id) else {
            return;
        };
        let k = i as isize + delta;
        if k < 0 || k >= self.jobs.len() as isize {
            return;
        }
        let j = self.jobs.remove(i);
        self.jobs.insert(k as usize, j);
    }

    pub fn clear_failed(&mut self) {
        self.jobs.retain(|j| j.state != JobState::Failed);
    }
    /// Anything queued or running?
    pub fn active(&self) -> bool {
        self.jobs
            .iter()
            .any(|j| matches!(j.state, JobState::Queued | JobState::Running))
    }
    pub fn get(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    fn pump(q: &mut Queue, until: impl Fn(&Queue) -> bool) -> Vec<Finished> {
        let mut all = vec![];
        for _ in 0..600 {
            all.extend(q.tick());
            if until(q) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timeout");
    }

    /// A job whose worker hangs in the disk, and one that waits for its turn.
    fn stuck() -> (Queue, Arc<Progress>) {
        let mut q = Queue {
            hold: true,
            ..Default::default()
        };
        for _ in 0..2 {
            q.add(OpKind::Move, vec!["/a".into()], Some("/b".into()), false);
        }
        let p = Arc::new(Progress::interactive());
        p.bytes_total.store(100, Relaxed);
        let j = &mut q.jobs[0];
        j.progress = Some(p.clone());
        j.state = JobState::Running;
        j.sample = Some((Instant::now(), 0));
        j.last_write = Some(Instant::now());
        (q, p)
    }

    #[test]
    fn a_cancelled_job_does_not_wait_for_a_hanging_disk() {
        let (mut q, p) = stuck();
        let id = q.jobs[0].id;
        q.cancel(id);
        assert!(p.cancel.load(Relaxed) && q.jobs[0].cancelling());
        let t = Instant::now();
        let fin = pump(&mut q, |q| q.jobs.len() == 1);
        assert!(t.elapsed() < CANCEL_WAIT * 2);
        assert!(fin.len() == 1 && fin[0].id == id && fin[0].failed);
        assert_eq!(q.stopping(), 1);
        assert!(q.running(), "a quit still gives it a moment");
        p.finished.store(true, Relaxed);
        assert!(q.tick().is_empty(), "reported once");
        assert!(q.stopping() == 0 && !q.running());
    }

    #[test]
    fn no_time_left_is_made_up_while_the_disk_hangs() {
        let (mut q, p) = stuck();
        p.bytes_done.store(50, Relaxed);
        q.jobs[0].sample = Instant::now().checked_sub(STALLED).map(|t| (t, 0));
        q.tick();
        assert!(q.jobs[0].eta_secs().is_some() && !q.jobs[0].stalled());
        let before = Instant::now().checked_sub(STALLED);
        q.jobs[0].last_write = before;
        q.jobs[0].sample = before.map(|t| (t, 50));
        q.tick();
        assert!(q.jobs[0].stalled() && q.jobs[0].eta_secs().is_none());
        // a question is no reason to blame the disk
        p.paused.store(true, Relaxed);
        q.jobs[0].sample = before.map(|t| (t, 50));
        q.tick();
        assert!(!q.jobs[0].stalled());
    }

    #[test]
    fn queued_jobs_run_in_order_one_at_a_time() {
        let d = std::env::temp_dir().join(format!("wc_queue_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("dst")).unwrap();
        for n in ["a", "b", "c"] {
            fs::write(d.join(n), n).unwrap();
        }
        let mut q = Queue {
            hold: true,
            ..Default::default()
        };
        let a = q.add(OpKind::Copy, vec![d.join("a")], Some(d.join("dst")), false);
        let b = q.add(OpKind::Copy, vec![d.join("b")], Some(d.join("dst")), false);
        let c = q.add(OpKind::Copy, vec![d.join("c")], Some(d.join("dst")), false);
        q.tick();
        assert!(
            q.jobs.iter().all(|j| j.state == JobState::Queued),
            "hold keeps everything waiting"
        );
        q.move_by(c, -2); // c, a, b
        assert_eq!(q.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [c, a, b]);
        q.cancel(a);
        q.hold = false;
        q.tick();
        assert_eq!(
            q.jobs
                .iter()
                .filter(|j| j.state == JobState::Running)
                .count(),
            1
        );
        assert_eq!(q.jobs[0].id, c);
        let fin = pump(&mut q, |q| q.jobs.is_empty());
        assert_eq!(fin.len(), 2);
        assert!(d.join("dst/b").exists() && d.join("dst/c").exists() && !d.join("dst/a").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn immediate_runs_in_parallel_and_failures_are_kept() {
        let d = std::env::temp_dir().join(format!("wc_queue2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let mut q = Queue::default();
        let bad = q.add(
            OpKind::Copy,
            vec![d.join("missing")],
            Some(d.join("x")),
            true,
        );
        assert_eq!(q.get(bad).unwrap().state, JobState::Running);
        pump(&mut q, |q| {
            q.get(bad).is_some_and(|j| j.state == JobState::Failed)
        });
        assert!(!q.get(bad).unwrap().errors.is_empty());
        q.clear_failed();
        assert!(q.jobs.is_empty());
        // cancel_all: queued jobs vanish, running ones stop and leave no partial file behind
        fs::write(d.join("big"), "").unwrap();
        fs::File::options()
            .write(true)
            .open(d.join("big"))
            .unwrap()
            .set_len(512 << 20)
            .unwrap();
        fs::create_dir_all(d.join("out")).unwrap();
        let held = q.hold;
        q.hold = true;
        q.add(OpKind::Copy, vec![d.join("big")], Some(d.join("out")), true);
        q.add(
            OpKind::Copy,
            vec![d.join("big")],
            Some(d.join("out")),
            false,
        );
        q.cancel_all();
        assert_eq!(q.jobs.len(), 1, "the queued job is dropped");
        pump(&mut q, |q| !q.running());
        assert_eq!(
            fs::read_dir(d.join("out")).unwrap().count(),
            0,
            "nothing half-written is left"
        );
        q.jobs.clear();
        q.hold = held;
        // pause / resume
        fs::write(d.join("f"), "x").unwrap();
        q.hold = true;
        let id = q.add(OpKind::Copy, vec![d.join("f")], Some(d.join("g")), true);
        q.toggle_pause(id);
        q.toggle_pause(id);
        assert!(!q.get(id).unwrap().paused());
        pump(&mut q, |q| q.jobs.is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn extraction_runs_as_a_job_and_checks_the_archive_is_unchanged() {
        use crate::archive::{testdata, Archive};
        let d = testdata::tmp("q_extract");
        let z = d.join("b.zip");
        testdata::write_zip(&z, &[("docs/a.txt", b"aa"), ("top.txt", b"t")]);
        let a = Arc::new(Archive::open(&z).unwrap());
        let docs = a.index.lookup("docs").unwrap();
        // into a folder that does not exist yet: it is created
        let mut q = Queue::default();
        let id = q.add_extract(a.clone(), vec![docs], d.join("new/out"), true);
        assert_eq!(
            q.jobs[0].sources,
            [z.join("docs")],
            "the queue shows where the entries come from"
        );
        let f = pump(&mut q, |q| q.jobs.is_empty());
        assert_eq!(
            (f[0].id, f[0].kind, f[0].failed),
            (id, OpKind::Extract, false)
        );
        assert_eq!(fs::read(d.join("new/out/docs/a.txt")).unwrap(), b"aa");
        // the archive changed after it was opened: its index no longer fits - nothing is written
        std::thread::sleep(Duration::from_millis(20));
        testdata::write_zip(&z, &[("other.txt", b"something else")]);
        let top = a.index.lookup("top.txt").unwrap();
        q.add_extract(a, vec![top], d.join("out2"), true);
        pump(&mut q, |q| {
            q.jobs.iter().all(|j| j.state == JobState::Failed)
        });
        assert!(q.jobs[0].errors[0].contains("changed since it was opened"));
        assert!(!d.join("out2/top.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_whole_archive_file_is_extracted_and_a_missing_password_stops_it_first() {
        use crate::archive::{set_password, testdata, PASSWORD_REQUIRED};
        let d = testdata::tmp("q_extract_file");
        let z = d.join("all.zip");
        testdata::write_zip(&z, &[("docs/a.txt", b"aa"), ("top.txt", b"t")]);
        let mut q = Queue::default();
        q.add_extract_file(z.clone(), d.join("all"), true);
        let f = pump(&mut q, |q| q.jobs.is_empty());
        assert_eq!((f[0].kind, f[0].failed), (OpKind::Extract, false));
        assert_eq!(fs::read(d.join("all/docs/a.txt")).unwrap(), b"aa");
        assert_eq!(fs::read(d.join("all/top.txt")).unwrap(), b"t");

        // encrypted and no password known: nothing is written, the error says why (the app then asks)
        let e = d.join("secret.zip");
        testdata::write_zip_aes(&e, "pw", &[("s.txt", b"secret")]);
        let id = q.add_extract_file(e.clone(), d.join("secret"), true);
        pump(&mut q, |q| {
            q.jobs.iter().all(|j| j.state == JobState::Failed)
        });
        assert!(
            q.jobs[0].errors[0].contains(PASSWORD_REQUIRED),
            "{:?}",
            q.jobs[0].errors
        );
        assert!(!d.join("secret/s.txt").exists());
        q.remove(id);
        assert!(q.jobs.is_empty());
        // with it, the same job goes through
        set_password(&e, "pw".into());
        q.add_extract_file(e, d.join("secret"), true);
        pump(&mut q, |q| q.jobs.is_empty());
        assert_eq!(fs::read(d.join("secret/s.txt")).unwrap(), b"secret");
        let _ = fs::remove_dir_all(&d);
    }
}
