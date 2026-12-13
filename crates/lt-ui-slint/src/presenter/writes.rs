//! Config writes from the UI, one at a time in the order they were issued.

use std::future::Future;
use std::pin::Pin;

use tokio::sync::{mpsc, watch};

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Clone, Copy, Default)]
struct QueueState {
    closed: bool,
    busy: bool,
}

/// Runs writes strictly in push order: the next starts only after the previous engine call
/// returned, so the engine sees the changes in the order they committed. Run control and
/// status reads do not go through it.
#[derive(Clone)]
pub struct WriteQueue {
    jobs: mpsc::UnboundedSender<Job>,
    state: watch::Sender<QueueState>,
}

impl WriteQueue {
    /// Starts the worker on the current runtime.
    pub fn spawn() -> Self {
        let (jobs, mut rx) = mpsc::unbounded_channel::<Job>();
        let (state, _rx) = watch::channel(QueueState::default());
        let worker_state = state.clone();
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                let mut run = false;
                worker_state.send_modify(|s| {
                    if !s.closed {
                        s.busy = true;
                        run = true;
                    }
                });
                if !run {
                    continue;
                }
                job.await;
                worker_state.send_modify(|s| s.busy = false);
            }
        });
        Self { jobs, state }
    }

    pub fn push(&self, job: impl Future<Output = ()> + Send + 'static) {
        if self.state.borrow().closed {
            return;
        }
        // The worker lives as long as the runtime.
        let _ = self.jobs.send(Box::pin(job));
    }

    /// Stops accepting or starting any further writes without waiting for the active one.
    pub fn close_now(&self) {
        self.state.send_modify(|s| s.closed = true);
    }

    /// Accepts no more writes and waits for the one in progress, if any.
    pub async fn close(&self) {
        self.close_now();
        let mut rx = self.state.subscribe();
        let _ = rx.wait_for(|s| !s.busy).await;
    }
}
