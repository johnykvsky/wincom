//! Operations queue: copy/move/delete jobs that run one after another (queued) or right away (immediate),
//! with pause, cancel, reordering and speed / time-left estimates.
use crate::ops::{self, OpKind, Policy, Progress};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Instant;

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
    pub sources: Vec<PathBuf>,
    pub dest: Option<PathBuf>,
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
}

impl Job {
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
        self.progress
            .as_ref()
            .is_some_and(|p| p.conflict.lock().unwrap().is_some())
    }
}

/// Reported once when a job finishes.
pub struct Finished {
    pub id: u64,
    pub kind: OpKind,
    pub failed: bool,
}

#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    /// when set, queued jobs are not started (running ones continue)
    pub hold: bool,
    next_id: u64,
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
        self.next_id += 1;
        let id = self.next_id;
        self.jobs.push(Job {
            id,
            kind,
            sources,
            dest,
            immediate,
            state: JobState::Queued,
            progress: None,
            errors: vec![],
            skipped: 0,
            rate: 0.0,
            sample: None,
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
        j.progress = Some(ops::spawn(
            j.kind,
            j.sources.clone(),
            j.dest.clone(),
            Policy::Ask,
        ));
        j.state = JobState::Running;
        j.sample = Some((Instant::now(), 0));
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
        for j in &mut self.jobs {
            if j.state != JobState::Running {
                continue;
            }
            let Some(p) = j.progress.clone() else {
                continue;
            };
            if p.finished.load(Relaxed) {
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
                    failed: j.state == JobState::Failed,
                });
                continue;
            }
            if let Some((t, b0)) = j.sample {
                let dt = t.elapsed().as_secs_f64();
                if dt >= 0.5 {
                    let b = p.bytes_done.load(Relaxed);
                    if !p.paused.load(Relaxed) && p.conflict.lock().unwrap().is_none() {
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

    /// Queued jobs are dropped; running ones are told to stop (and disappear when they report finished).
    pub fn cancel(&mut self, id: u64) {
        let Some(i) = self.jobs.iter().position(|j| j.id == id) else {
            return;
        };
        match self.jobs[i].state {
            JobState::Queued => {
                self.jobs.remove(i);
            }
            JobState::Running => {
                if let Some(p) = &self.jobs[i].progress {
                    p.cancel.store(true, Relaxed);
                }
            }
            _ => {
                self.jobs.remove(i);
            }
        }
    }

    /// Drops every queued job and tells every running one to stop (each removes its half-written file).
    pub fn cancel_all(&mut self) {
        self.jobs.retain(|j| j.state != JobState::Queued);
        for j in &self.jobs {
            if let (JobState::Running, Some(p)) = (j.state, &j.progress) {
                p.cancel.store(true, Relaxed);
            }
        }
    }

    /// Is a job still working (it may be finishing after a cancel)?
    pub fn running(&self) -> bool {
        self.jobs.iter().any(|j| j.state == JobState::Running)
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
}
