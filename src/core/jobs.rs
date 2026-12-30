//! Runs file operations one after another, away from the UI.

use std::{
    collections::VecDeque,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender};

use super::ops::{Job, Progress, Report};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

pub enum Event {
    Progress(Progress),
    Finished(Report),
}

struct Queued {
    job: Job,
    cancel: Arc<AtomicBool>,
}

pub struct Waiting {
    pub label: String,
    cancel: Arc<AtomicBool>,
}

pub struct Queue {
    sender: Sender<Queued>,
    /// The first one is running.
    pub waiting: VecDeque<Waiting>,
    pub progress: Progress,
}

pub struct Worker {
    jobs: Receiver<Queued>,
    events: Sender<Event>,
}

impl Queue {
    pub fn new() -> (Self, Worker, Receiver<Event>) {
        let (sender, jobs) = async_channel::unbounded();
        let (events, receiver) = async_channel::unbounded();
        let queue = Self {
            sender,
            waiting: VecDeque::new(),
            progress: Progress::default(),
        };
        (queue, Worker { jobs, events }, receiver)
    }

    pub fn push(&mut self, job: Job) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.waiting.push_back(Waiting {
            label: job.label(),
            cancel: cancel.clone(),
        });
        // Fails only when the worker is gone, which happens only on the way out.
        self.sender.try_send(Queued { job, cancel }).ok();
    }

    pub fn cancel_current(&self) -> bool {
        self.waiting
            .front()
            .inspect(|job| job.cancel.store(true, std::sync::atomic::Ordering::Relaxed))
            .is_some()
    }

    pub fn cancel_all(&self) {
        for job in &self.waiting {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn finished(&mut self) {
        self.waiting.pop_front();
        self.progress = Progress::default();
    }
}

impl Worker {
    pub async fn run(self) {
        while let Ok(Queued { job, cancel }) = self.jobs.recv().await {
            let mut last: Option<Instant> = None;
            let report = job.run(&cancel, &mut |progress| {
                if last.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL) {
                    last = Some(Instant::now());
                    self.events.try_send(Event::Progress(progress.clone())).ok();
                }
            });
            self.events.try_send(Event::Finished(report)).ok();
        }
    }
}
