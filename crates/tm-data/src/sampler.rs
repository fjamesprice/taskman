//! Background sampling thread driven by the refresh rate, publishing immutable snapshots.

use crate::collector::{Collector, Options};
use crate::features::Features;
use crate::snapshot::Snapshot;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tm_settings::RefreshRate;

enum Cmd {
    SetRate(RefreshRate),
    SampleNow,
    Stop,
}

pub struct Sampler {
    latest: Arc<RwLock<Option<Arc<Snapshot>>>>,
    tx: Sender<Cmd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sampler {
    /// Starts the thread. Each published snapshot is also sent to `on_sample`'s channel.
    pub fn start(features: Features, opts: Options, rate: RefreshRate) -> (Self, Receiver<Arc<Snapshot>>) {
        let latest = Arc::new(RwLock::new(None));
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (stx, srx) = mpsc::channel::<Arc<Snapshot>>();
        let l2 = latest.clone();
        let thread = std::thread::Builder::new()
            .name("tm-sampler".into())
            .spawn(move || {
                let mut c = Collector::new(features, opts);
                let mut rate = rate;
                let mut next = Instant::now();
                loop {
                    let wait = match rate.interval() {
                        Some(_) => next.saturating_duration_since(Instant::now()),
                        None => Duration::from_secs(3600),
                    };
                    let mut take = false;
                    match rx.recv_timeout(wait) {
                        Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                        Ok(Cmd::SetRate(r)) => {
                            rate = r;
                            next = Instant::now();
                            continue;
                        }
                        Ok(Cmd::SampleNow) => take = true,
                        Err(RecvTimeoutError::Timeout) => {
                            if rate.interval().is_some() {
                                take = true;
                            }
                        }
                    }
                    if take {
                        let s = Arc::new(c.sample());
                        *l2.write().unwrap() = Some(s.clone());
                        if stx.send(s).is_err() {
                            // nobody listening; keep publishing to `latest`
                        }
                        if let Some(iv) = rate.interval() {
                            next += iv;
                            let now = Instant::now();
                            if next < now {
                                next = now + iv;
                            }
                        }
                    }
                }
            })
            .expect("spawn sampler");
        (Sampler { latest, tx, thread: Some(thread) }, srx)
    }

    pub fn latest(&self) -> Option<Arc<Snapshot>> {
        self.latest.read().unwrap().clone()
    }

    pub fn set_rate(&self, r: RefreshRate) {
        let _ = self.tx.send(Cmd::SetRate(r));
    }

    /// Takes a sample immediately (also works while paused, like F5 in the old UI).
    pub fn sample_now(&self) {
        let _ = self.tx.send(Cmd::SampleNow);
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
