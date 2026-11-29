#![deny(clippy::disallowed_types, clippy::disallowed_methods)]
//! Sampling runtime: one OS thread per data domain, immutable snapshots,
//! ArcSwap publication, and a cheap tick notification channel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use uninformer_model::{CapabilitySet, HistoryData, ProcessTable, SystemSnapshot};
use uninformer_platform::Platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    Processes,
    System,
}

#[derive(Clone, Copy, Debug)]
pub struct Tick {
    pub domain: Domain,
    pub generation: u64,
    pub at: Instant,
}

#[derive(Default)]
struct Ticker {
    senders: Mutex<Vec<Sender<Tick>>>,
}

impl Ticker {
    fn subscribe(&self) -> Receiver<Tick> {
        let (sender, receiver) = mpsc::channel();
        self.senders.lock().unwrap().push(sender);
        receiver
    }

    fn send(&self, tick: Tick) {
        let mut senders = self.senders.lock().unwrap();
        senders.retain(|sender| sender.send(tick).is_ok());
    }
}

pub struct Stores {
    pub processes: ArcSwap<ProcessTable>,
    pub system: ArcSwap<SystemSnapshot>,
    pub history: ArcSwap<HistoryData>,
    pub caps: ArcSwap<CapabilitySet>,
    ticker: Ticker,
}

impl Stores {
    pub fn new(caps: CapabilitySet) -> Self {
        Self {
            processes: ArcSwap::from_pointee(ProcessTable::default()),
            system: ArcSwap::from_pointee(SystemSnapshot::default()),
            history: ArcSwap::from_pointee(HistoryData::default()),
            caps: ArcSwap::from_pointee(caps),
            ticker: Ticker::default(),
        }
    }

    pub fn subscribe(&self) -> Receiver<Tick> {
        self.ticker.subscribe()
    }
}

pub struct SamplerHandle {
    pub stores: Arc<Stores>,
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl SamplerHandle {
    pub fn subscribe(&self) -> Receiver<Tick> {
        self.stores.subscribe()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for SamplerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

pub fn start(platform: Box<dyn Platform>) -> SamplerHandle {
    let stores = Arc::new(Stores::new(platform.capabilities()));
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();

    let mut process_source = platform.process_source();
    let process_stores = stores.clone();
    let process_stop = stop.clone();
    threads.push(
        thread::Builder::new()
            .name("uninformer-process-sampler".into())
            .spawn(move || {
                let mut generation = 0u64;
                while !process_stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let rows = process_source.sample(started);
                    generation = generation.wrapping_add(1);
                    let table = ProcessTable {
                        generation,
                        sampled_at: Instant::now(),
                        sample_cost: started.elapsed(),
                        rows,
                    };
                    process_stores.processes.store(Arc::new(table));
                    process_stores.ticker.send(Tick {
                        domain: Domain::Processes,
                        generation,
                        at: Instant::now(),
                    });
                    sleep_remaining(started, Duration::from_secs(1));
                }
            })
            .expect("spawn process sampler"),
    );

    let mut system_source = platform.system_source();
    let system_stores = stores.clone();
    let system_stop = stop.clone();
    threads.push(
        thread::Builder::new()
            .name("uninformer-system-sampler".into())
            .spawn(move || {
                let mut generation = 0u64;
                let mut history = HistoryData::default();
                while !system_stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let sample = system_source.sample();
                    let memory_percent = if sample.mem_total > 0 {
                        sample.mem_used as f32 / sample.mem_total as f32 * 100.0
                    } else {
                        0.0
                    };
                    push(&mut history.cpu, sample.cpu_percent);
                    push(&mut history.mem, memory_percent);
                    push(&mut history.disk_read, sample.disk_read_bps as f32);
                    push(&mut history.disk_write, sample.disk_write_bps as f32);
                    push(&mut history.net_rx, sample.net_rx_bps as f32);
                    push(&mut history.net_tx, sample.net_tx_bps as f32);

                    generation = generation.wrapping_add(1);
                    system_stores.system.store(Arc::new(SystemSnapshot {
                        generation,
                        sampled_at: Instant::now(),
                        sample,
                    }));
                    system_stores.history.store(Arc::new(history.clone()));
                    system_stores.ticker.send(Tick {
                        domain: Domain::System,
                        generation,
                        at: Instant::now(),
                    });
                    sleep_remaining(started, Duration::from_secs(1));
                }
            })
            .expect("spawn system sampler"),
    );

    SamplerHandle {
        stores,
        stop,
        threads,
    }
}

fn push(series: &mut Vec<f32>, value: f32) {
    series.push(value);
    if series.len() > 120 {
        series.remove(0);
    }
}

fn sleep_remaining(started: Instant, interval: Duration) {
    let elapsed = started.elapsed();
    if elapsed < interval {
        thread::sleep(interval - elapsed);
    }
}
