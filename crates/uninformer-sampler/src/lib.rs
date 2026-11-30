//! Sampling runtime: one OS thread per data domain, immutable snapshots,
//! ArcSwap publication, and a cheap tick notification channel.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use uninformer_model::{
    CapabilitySet, DiskSnapshot, GpuSnapshot, HistoryData, NetworkSnapshot, NpuSnapshot,
    ProcessDetails, ProcessKey, ProcessTable, SensorSnapshot, ServiceSnapshot, SystemSnapshot,
};
use uninformer_platform::Platform;

static INTERVAL_MS: AtomicU64 = AtomicU64::new(1000);
static HISTORY_CAPACITY: AtomicU64 = AtomicU64::new(3600);

pub fn set_interval_ms(ms: u64) {
    INTERVAL_MS.store(ms.clamp(250, 60_000), Ordering::Relaxed);
}

pub fn set_history_capacity(samples: u64) {
    HISTORY_CAPACITY.store(samples.clamp(60, 86_400), Ordering::Relaxed);
}

fn watchdog_missed(last: u64, now: u64) -> bool {
    last == now
}

fn interval() -> Duration {
    Duration::from_millis(INTERVAL_MS.load(Ordering::Relaxed).clamp(250, 60_000))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    Processes,
    System,
    Network,
    Services,
    Disks,
    Gpus,
    Npus,
    Sensors,
    Details,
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
    pub platform: Arc<dyn Platform>,
    pub processes: ArcSwap<ProcessTable>,
    pub system: ArcSwap<SystemSnapshot>,
    pub history: ArcSwap<HistoryData>,
    pub network: ArcSwap<NetworkSnapshot>,
    pub services: ArcSwap<ServiceSnapshot>,
    pub disks: ArcSwap<DiskSnapshot>,
    pub gpus: ArcSwap<GpuSnapshot>,
    pub npus: ArcSwap<NpuSnapshot>,
    pub sensors: ArcSwap<SensorSnapshot>,
    pub details: ArcSwap<ProcessDetails>,
    pub detail_request: ArcSwap<Option<ProcessKey>>,
    pub caps: ArcSwap<CapabilitySet>,
    ticker: Ticker,
}

impl Stores {
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        let caps = platform.capabilities();
        Self {
            platform,
            processes: ArcSwap::from_pointee(ProcessTable::default()),
            system: ArcSwap::from_pointee(SystemSnapshot::default()),
            history: ArcSwap::from_pointee(HistoryData::default()),
            network: ArcSwap::from_pointee(NetworkSnapshot::default()),
            services: ArcSwap::from_pointee(ServiceSnapshot::default()),
            disks: ArcSwap::from_pointee(DiskSnapshot::default()),
            gpus: ArcSwap::from_pointee(GpuSnapshot::default()),
            npus: ArcSwap::from_pointee(NpuSnapshot::default()),
            sensors: ArcSwap::from_pointee(SensorSnapshot::default()),
            details: ArcSwap::from_pointee(ProcessDetails::default()),
            detail_request: ArcSwap::from_pointee(None),
            caps: ArcSwap::from_pointee(caps),
            ticker: Ticker::default(),
        }
    }

    pub fn subscribe(&self) -> Receiver<Tick> {
        self.ticker.subscribe()
    }

    pub fn request_details(&self, key: ProcessKey) {
        self.detail_request.store(Arc::new(Some(key)));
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
    let platform: Arc<dyn Platform> = Arc::from(platform);
    let stores = Arc::new(Stores::new(platform.clone()));
    let stop = Arc::new(AtomicBool::new(false));
    let system_beat = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();

    {
        let stop = stop.clone();
        let beat = system_beat.clone();
        threads.push(
            thread::Builder::new()
                .name("uninformer-system-watchdog".into())
                .spawn(move || {
                    let mut last = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        thread::sleep(interval() * 3);
                        let now = beat.load(Ordering::Relaxed);
                        if watchdog_missed(last, now) && !stop.load(Ordering::Relaxed) {
                            eprintln!(
                                "uninformer: system sampler has not published for {} ms",
                                interval().as_millis() * 3
                            );
                        }
                        last = now;
                    }
                })
                .expect("spawn system watchdog"),
        );
    }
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
                    let mut table = ProcessTable {
                        generation,
                        sampled_at: Instant::now(),
                        sample_cost: started.elapsed(),
                        rows,
                    };
                    table.finalize_tree();
                    process_stores.processes.store(Arc::new(table));
                    process_stores.ticker.send(Tick {
                        domain: Domain::Processes,
                        generation,
                        at: Instant::now(),
                    });
                    sleep_remaining(started, interval());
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
                    push(&mut history.cpu_user, sample.cpu_user_percent);
                    push(&mut history.cpu_system, sample.cpu_system_percent);
                    while history.per_core.len() < sample.per_core.len() {
                        history.per_core.push(Vec::new());
                        history.per_core_user.push(Vec::new());
                        history.per_core_system.push(Vec::new());
                    }
                    for (index, core) in sample.per_core.iter().enumerate() {
                        push(&mut history.per_core[index], *core);
                        if let Some(value) = sample.per_core_user.get(index) {
                            push(&mut history.per_core_user[index], *value);
                        }
                        if let Some(value) = sample.per_core_system.get(index) {
                            push(&mut history.per_core_system[index], *value);
                        }
                    }
                    push(&mut history.mem, memory_percent);
                    push(&mut history.disk_read, sample.disk_read_bps as f32);
                    push(&mut history.disk_write, sample.disk_write_bps as f32);
                    push(&mut history.net_rx, sample.net_rx_bps as f32);
                    push(&mut history.net_tx, sample.net_tx_bps as f32);
                    push(&mut history.gpu, sample.gpu_percent.unwrap_or(0.0));
                    if let Some(battery) = sample.battery_percent {
                        push(&mut history.power, battery as f32);
                    }
                    if let Some(watts) = sample.system_power_watts {
                        push(&mut history.battery_power, watts);
                    }
                    if let Some(charging) = sample.battery_charging {
                        push(&mut history.ac_state, if charging { 1.0 } else { 0.0 });
                    }
                    let sensors = system_stores.sensors.load_full();
                    for sensor in &sensors.sensors {
                        if let Some(value) = sensor.value.value().copied() {
                            let series = history.sensors.entry(sensor.name.clone()).or_default();
                            push(series, value as f32);
                        }
                    }
                    let npus = system_stores.npus.load_full();
                    for device in &npus.devices {
                        if let Some(value) = device.power_watts.value().copied() {
                            push(history.npu_power.entry(device.name.clone()).or_default(), value);
                        }
                        if let Some(value) = device.utilization_percent.value().copied() {
                            push(history.npu_util.entry(device.name.clone()).or_default(), value);
                        }
                    }
                    let gpus = system_stores.gpus.load_full();
                    for adapter in &gpus.adapters {
                        if let Some(value) = adapter.power_watts.value().copied() {
                            push(history.gpu_power.entry(adapter.name.clone()).or_default(), value);
                        }
                        if let Some(value) = adapter.temperature_c.value().copied() {
                            push(history.gpu_temp.entry(adapter.name.clone()).or_default(), value);
                        }
                    }

                    generation = generation.wrapping_add(1);
                    system_beat.fetch_add(1, Ordering::Relaxed);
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
                    sleep_remaining(started, interval());
                }
            })
            .expect("spawn system sampler"),
    );

    {
        let mut source = platform.network_source();
        let store_stores = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-network-sampler",
            interval(),
            move || source.sample(),
            move |value| store_stores.network.store(Arc::new(value)),
            |value: &mut NetworkSnapshot| value.generation = value.generation.wrapping_add(1),
            stores.clone(),
            Domain::Network,
        );
    }
    {
        let mut source = platform.service_source();
        let store_stores = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-service-sampler",
            Duration::from_secs(2),
            move || source.sample(),
            move |value| store_stores.services.store(Arc::new(value)),
            |value: &mut ServiceSnapshot| value.generation = value.generation.wrapping_add(1),
            stores.clone(),
            Domain::Services,
        );
    }
    {
        let mut source = platform.disk_source();
        let store_stores = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-disk-sampler",
            Duration::from_secs(2),
            move || source.sample(),
            move |value| store_stores.disks.store(Arc::new(value)),
            |value: &mut DiskSnapshot| value.generation = value.generation.wrapping_add(1),
            stores.clone(),
            Domain::Disks,
        );
    }
    {
        let mut source = platform.gpu_source();
        let store_stores = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-gpu-sampler",
            interval(),
            move || source.sample(),
            move |value| store_stores.gpus.store(Arc::new(value)),
            |value: &mut GpuSnapshot| value.generation = value.generation.wrapping_add(1),
            stores.clone(),
            Domain::Gpus,
        );
    }
    {
        let mut source = platform.npu_source();
        let store_stores = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-npu-sampler",
            Duration::from_secs(2),
            move || source.sample(),
            move |value| store_stores.npus.store(Arc::new(value)),
            |value: &mut NpuSnapshot| value.generation = value.generation.wrapping_add(1),
            stores.clone(),
            Domain::Npus,
        );
    }
    {
        let mut source = platform.sensor_source();
        let store_stores = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-sensor-sampler",
            Duration::from_secs(2),
            move || source.sample(),
            move |value| store_stores.sensors.store(Arc::new(value)),
            |value: &mut SensorSnapshot| value.generation = value.generation.wrapping_add(1),
            stores.clone(),
            Domain::Sensors,
        );
    }

    let detail_platform = platform.clone();
    let detail_stores = stores.clone();
    let detail_stop = stop.clone();
    threads.push(
        thread::Builder::new()
            .name("uninformer-detail-sampler".into())
            .spawn(move || {
                let mut generation = 0u64;
                while !detail_stop.load(Ordering::Relaxed) {
                    let requested = **detail_stores.detail_request.load();
                    if let Some(key) = requested {
                        let started = Instant::now();
                        let mut details = detail_platform.process_details(key);
                        generation = generation.wrapping_add(1);
                        details.generation = generation;
                        details.sampled_at = Instant::now();
                        detail_stores.details.store(Arc::new(details));
                        detail_stores.ticker.send(Tick {
                            domain: Domain::Details,
                            generation,
                            at: Instant::now(),
                        });
                        let elapsed = started.elapsed();
                        let wait = Duration::from_millis(750).saturating_sub(elapsed);
                        thread::sleep(wait);
                    } else {
                        thread::sleep(Duration::from_millis(250));
                    }
                }
            })
            .expect("spawn detail sampler"),
    );

    SamplerHandle {
        stores,
        stop,
        threads,
    }
}

fn spawn_snapshot_thread<T, Sample, Store, Bump>(
    threads: &mut Vec<thread::JoinHandle<()>>,
    stop: &Arc<AtomicBool>,
    name: &str,
    interval: Duration,
    mut sample: Sample,
    mut store: Store,
    mut bump: Bump,
    stores: Arc<Stores>,
    domain: Domain,
) where
    T: Send + 'static,
    Sample: FnMut() -> T + Send + 'static,
    Store: FnMut(T) + Send + 'static,
    Bump: FnMut(&mut T) + Send + 'static,
{
    let thread_stop = stop.clone();
    threads.push(
        thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let mut value = sample();
                    bump(&mut value);
                    store(value);
                    stores.ticker.send(Tick {
                        domain,
                        generation: 0,
                        at: Instant::now(),
                    });
                    sleep_remaining(started, interval);
                }
            })
            .expect("spawn snapshot sampler"),
    );
}

fn push(series: &mut Vec<f32>, value: f32) {
    series.push(value);
    let cap = HISTORY_CAPACITY.load(Ordering::Relaxed).clamp(60, 86_400) as usize;
    if series.len() > cap {
        series.remove(0);
    }
}

fn sleep_remaining(started: Instant, interval: Duration) {
    let elapsed = started.elapsed();
    if elapsed < interval {
        thread::sleep(interval - elapsed);
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::watchdog_missed;

    #[test]
    fn watchdog_fires_only_when_the_beat_is_unchanged() {
        assert!(watchdog_missed(7, 7));
        assert!(!watchdog_missed(7, 8));
    }
}
