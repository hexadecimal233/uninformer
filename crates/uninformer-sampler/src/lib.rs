//! Sampling runtime: one OS thread per data domain, immutable snapshots,
//! ArcSwap publication, and a cheap tick notification channel.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use uninformer_model::{
    CapabilitySet, DiskSnapshot, FieldState, GpuSnapshot, HistoryData, NetworkSnapshot, NpuSnapshot,
    HelperSnapshot, ProcessDetails, ProcessKey, ProcessRecord, ProcessTable, SensorSnapshot, ServiceSnapshot,
    SystemSnapshot, ThreadRecord,
};
use uninformer_platform::Platform;

/// Privileged operations that fall back to the helper when direct access is
/// denied. Implemented by the app; absent until the helper connects.
#[derive(Clone, Copy, Debug, Default)]
pub struct HelperTaskSample {
    pub user_time_ns: u64,
    pub system_time_ns: u64,
    pub resident_bytes: u64,
    pub footprint_bytes: u64,
    pub virtual_bytes: u64,
    pub thread_count: u32,
}

pub trait HelperOps: Send + Sync {
    fn task_threads(&self, pid: u32, start: u64) -> Result<Vec<ThreadRecord>, String>;
    fn task_info(&self, pid: u32, start: u64) -> Result<HelperTaskSample, String>;
    fn smart(&self, device: &str) -> Result<String, String>;
    fn smc_write(&self, key: &str, data: &[u8]) -> Result<(), String>;
    fn launchd_action(&self, action: &str, label: &str) -> Result<i32, String>;
    fn service_action(&self, action: &str, name: &str, system: bool) -> Result<(), String>;
}

static INTERVAL_MS: AtomicU64 = AtomicU64::new(5000);
static INACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const INACTIVE_CADENCE: Duration = Duration::from_secs(10);
static HISTORY_CAPACITY: AtomicU64 = AtomicU64::new(3600);

pub fn set_interval_ms(ms: u64) {
    INTERVAL_MS.store(ms.clamp(250, 60_000), Ordering::Relaxed);
}

pub fn set_inactive(inactive: bool) {
    INACTIVE.store(inactive, Ordering::Relaxed);
}

fn effective_interval_for(base: Duration, inactive: bool) -> Duration {
    if inactive { base.max(INACTIVE_CADENCE) } else { base }
}

fn effective_interval(base: Duration) -> Duration {
    effective_interval_for(base, INACTIVE.load(Ordering::Relaxed))
}

pub fn set_history_capacity(samples: u64) {
    HISTORY_CAPACITY.store(samples.clamp(60, 86_400), Ordering::Relaxed);
}

fn fill_process_cpu_from_helper(
    rows: &mut [ProcessRecord],
    stores: &Stores,
    previous: &mut std::collections::HashMap<ProcessKey, (Instant, u64)>,
    cores: f64,
) {
    let guard = stores.helper_ops.load();
    let Some(ops) = guard.as_ref().clone() else {
        return;
    };
    let now = Instant::now();
    for row in rows.iter_mut() {
        if row.cpu_unavailable.is_none() {
            continue;
        }
        let Ok(sample) = ops.task_info(row.key.pid, row.key.start) else {
            continue;
        };
        let total = sample.user_time_ns.saturating_add(sample.system_time_ns);
        if let Some((at, last)) = previous.get(&row.key) {
            let elapsed = now.duration_since(*at).as_secs_f64();
            if elapsed > 0.0 && total >= *last {
                let used = (total - last) as f64 / 1_000_000_000.0;
                let per_core = used / elapsed * 100.0;
                row.cpu_per_core_percent = per_core as f32;
                row.cpu_percent = (per_core / cores) as f32;
            }
        }
        previous.insert(row.key, (now, total));
        row.cpu_time_ns = total;
        row.user_time_ns = sample.user_time_ns;
        row.system_time_ns = sample.system_time_ns;
        row.memory_bytes = if sample.footprint_bytes > 0 {
            sample.footprint_bytes
        } else {
            sample.resident_bytes
        };
        row.resident_bytes = FieldState::Value(sample.resident_bytes);
        row.memory_unavailable = None;
        row.cpu_unavailable = None;
    }
}

fn fill_details_from_helper(
    details: &mut ProcessDetails,
    ops: Option<Arc<dyn HelperOps>>,
    key: ProcessKey,
) {
    if !matches!(details.threads, FieldState::Unavailable(_)) {
        return;
    }
    let Some(ops) = ops else {
        return;
    };
    if let Ok(threads) = ops.task_threads(key.pid, key.start) {
        details.threads = FieldState::Value(threads);
    }
}

fn fill_disk_smart(snapshot: &mut DiskSnapshot, ops: Option<Arc<dyn HelperOps>>) {
    let Some(ops) = ops else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    for disk in &mut snapshot.disks {
        if !matches!(disk.smart, FieldState::Unavailable(_)) {
            continue;
        }
        if !seen.insert(disk.device.clone()) {
            continue;
        }
        if let Ok(text) = ops.smart(&disk.device) {
            disk.smart = FieldState::Value(text);
        }
    }
}

fn detail_cache_fresh(details: &ProcessDetails, now: Instant) -> bool {
    now.duration_since(details.sampled_at) < Duration::from_secs(2)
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
    pub details_cache: ArcSwap<std::collections::HashMap<ProcessKey, ProcessDetails>>,
    pub detail_generation: AtomicU64,
    pub detail_request: ArcSwap<Option<ProcessKey>>,
    detail_tx: Sender<ProcessKey>,
    detail_rx: Mutex<Option<Receiver<ProcessKey>>>,
    detail_cancel: Sender<ProcessKey>,
    detail_cancelled: Arc<Mutex<std::collections::HashSet<ProcessKey>>>,
    pub caps: ArcSwap<CapabilitySet>,
    pub helper: ArcSwap<HelperSnapshot>,
    pub helper_ops: ArcSwap<Option<Arc<dyn HelperOps>>>,
    ticker: Ticker,
}

impl Stores {
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        let caps = platform.capabilities();
        let (detail_tx, detail_rx) = mpsc::channel();
        let (detail_cancel, cancel_rx) = mpsc::channel();
        let detail_cancelled = Arc::new(Mutex::new(std::collections::HashSet::new()));
        let cancelled = detail_cancelled.clone();
        thread::Builder::new()
            .name("uninformer-detail-cancel".into())
            .spawn(move || {
                while let Ok(key) = cancel_rx.recv() {
                    cancelled.lock().unwrap().insert(key);
                }
            })
            .ok();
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
            details_cache: ArcSwap::from_pointee(std::collections::HashMap::new()),
            detail_generation: AtomicU64::new(0),
            detail_request: ArcSwap::from_pointee(None),
            detail_tx,
            detail_rx: Mutex::new(Some(detail_rx)),
            detail_cancel,
            detail_cancelled,
            caps: ArcSwap::from_pointee(caps),
            helper: ArcSwap::from_pointee(HelperSnapshot::default()),
            helper_ops: ArcSwap::from_pointee(None),
            ticker: Ticker::default(),
        }
    }

    pub fn subscribe(&self) -> Receiver<Tick> {
        self.ticker.subscribe()
    }

    pub fn request_details(&self, key: ProcessKey) {
        self.detail_request.store(Arc::new(Some(key)));
        let _ = self.detail_tx.send(key);
    }

    pub fn cancel_details(&self, key: ProcessKey) {
        let _ = self.detail_cancel.send(key);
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
                let mut helper_cpu: std::collections::HashMap<ProcessKey, (Instant, u64)> =
                    std::collections::HashMap::new();
                let cores = std::thread::available_parallelism()
                    .map(|n| n.get() as f64)
                    .unwrap_or(1.0);
                while !process_stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let mut rows = process_source.sample(started);
                    fill_process_cpu_from_helper(&mut rows, &process_stores, &mut helper_cpu, cores);
                    generation = generation.wrapping_add(1);
                    let mut table = ProcessTable {
                        generation,
                        sampled_at: Instant::now(),
                        sample_cost: started.elapsed(),
                        rows,
                    };
                    table.finalize_tree();
                    if std::env::var_os("UNINFORMER_CPU_DIAG").is_some() {
                        let sum: f32 = table.rows.iter().map(|row| row.cpu_percent).sum();
                        let hidden = table.rows.iter().filter(|row| row.cpu_unavailable.is_some()).count();
                        let sys = process_stores.system.load().sample.cpu_percent;
                        eprintln!(
                            "cpu-diag rows={} sum={sum:.2} system={sys:.2} unavailable={hidden} cores={:.0}",
                            table.rows.len(), cores
                        );
                        for pid in [1u32, 619, 927, 9863] {
                            if let Some(row) = table.rows.iter().find(|row| row.key.pid == pid) {
                                eprintln!("uid-diag pid={pid} user={} uid={} name={}", row.user, row.uid, row.name);
                            } else {
                                eprintln!("uid-diag pid={pid} MISSING");
                            }
                        }
                    }
                    process_stores.processes.store(Arc::new(table));
                    process_stores.ticker.send(Tick {
                        domain: Domain::Processes,
                        generation,
                        at: Instant::now(),
                    });
                    sleep_remaining(started, effective_interval(interval()));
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
                let mut last_sensor_generation = 0u64;
                let mut last_npu_generation = 0u64;
                let mut last_gpu_generation = 0u64;
                while !system_stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let sample_time = Instant::now();
                    let sample = system_source.sample();
                    push_stamp(&mut history.stamps, sample_time);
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
                    if sensors.sampled_at.is_some()
                        && sensors.generation != last_sensor_generation
                    {
                        last_sensor_generation = sensors.generation;
                        let at = sensors.sampled_at.unwrap_or(sample_time);
                        for sensor in &sensors.sensors {
                            if let Some(value) = sensor.value.value().copied() {
                                let series = history.sensors.entry(sensor.name.clone()).or_default();
                                push(series, value as f32);
                                push_stamp(
                                    history.sensor_stamps.entry(sensor.name.clone()).or_default(),
                                    at,
                                );
                            }
                        }
                    }
                    let npus = system_stores.npus.load_full();
                    if npus.sampled_at.is_some() && npus.generation != last_npu_generation {
                        last_npu_generation = npus.generation;
                        let at = npus.sampled_at.unwrap_or(sample_time);
                        for device in &npus.devices {
                            if let Some(value) = device.power_watts.value().copied() {
                                push(history.npu_power.entry(device.name.clone()).or_default(), value);
                                push_stamp(history.npu_power_stamps.entry(device.name.clone()).or_default(), at);
                            }
                            if let Some(value) = device.utilization_percent.value().copied() {
                                push(history.npu_util.entry(device.name.clone()).or_default(), value);
                                push_stamp(history.npu_util_stamps.entry(device.name.clone()).or_default(), at);
                            }
                        }
                    }
                    let gpus = system_stores.gpus.load_full();
                    if gpus.sampled_at.is_some() && gpus.generation != last_gpu_generation {
                        last_gpu_generation = gpus.generation;
                        let at = gpus.sampled_at.unwrap_or(sample_time);
                        for adapter in &gpus.adapters {
                            if let Some(value) = adapter.power_watts.value().copied() {
                                push(history.gpu_power.entry(adapter.name.clone()).or_default(), value);
                                push_stamp(history.gpu_power_stamps.entry(adapter.name.clone()).or_default(), at);
                            }
                            if let Some(value) = adapter.temperature_c.value().copied() {
                                push(history.gpu_temp.entry(adapter.name.clone()).or_default(), value);
                                push_stamp(history.gpu_temp_stamps.entry(adapter.name.clone()).or_default(), at);
                            }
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
                    sleep_remaining(started, effective_interval(Duration::from_secs(1)));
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
            Duration::from_secs(5),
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
            Duration::from_secs(30),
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
        let disk_ops = stores.clone();
        spawn_snapshot_thread(
            &mut threads,
            &stop,
            "uninformer-disk-sampler",
            Duration::from_secs(6),
            move || {
                let mut snapshot = source.sample();
                fill_disk_smart(
                    &mut snapshot,
                    disk_ops.helper_ops.load().as_ref().clone(),
                );
                snapshot
            },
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
            Duration::from_secs(5),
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
            Duration::from_secs(10),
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
            Duration::from_secs(10),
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
    let detail_rx = stores
        .detail_rx
        .lock()
        .unwrap()
        .take()
        .expect("detail receiver is installed once");
    threads.push(
        thread::Builder::new()
            .name("uninformer-detail-worker".into())
            .spawn(move || {
                let mut pending: std::collections::HashSet<ProcessKey> =
                    std::collections::HashSet::new();
                while !detail_stop.load(Ordering::Relaxed) {
                    match detail_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(key) => {
                            pending.insert(key);
                            while let Ok(key) = detail_rx.try_recv() {
                                pending.insert(key);
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    for key in pending.drain() {
                        if detail_stores
                            .detail_cancelled
                            .lock()
                            .unwrap()
                            .remove(&key)
                        {
                            continue;
                        }
                        let fresh = detail_stores
                            .details_cache
                            .load()
                            .get(&key)
                            .is_some_and(|details| detail_cache_fresh(details, Instant::now()));
                        if fresh {
                            continue;
                        }
                        let mut details = detail_platform.process_details(key);
                        fill_details_from_helper(
                            &mut details,
                            detail_stores.helper_ops.load().as_ref().clone(),
                            key,
                        );
                        let generation = detail_stores
                            .detail_generation
                            .fetch_add(1, Ordering::Relaxed)
                            .wrapping_add(1);
                        details.generation = generation;
                        details.sampled_at = Instant::now();
                        let mut cache =
                            (**detail_stores.details_cache.load()).clone();
                        cache.insert(key, details.clone());
                        detail_stores.details_cache.store(Arc::new(cache));
                        if **detail_stores.detail_request.load() == Some(key) {
                            detail_stores.details.store(Arc::new(details));
                        }
                        detail_stores.ticker.send(Tick {
                            domain: Domain::Details,
                            generation,
                            at: Instant::now(),
                        });
                    }
                }
            })
            .expect("spawn detail worker"),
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
                    sleep_remaining(started, effective_interval(interval));
                }
            })
            .expect("spawn snapshot sampler"),
    );
}

fn push_stamp(series: &mut Vec<Instant>, value: Instant) {
    series.push(value);
    let cap = HISTORY_CAPACITY.load(Ordering::Relaxed).clamp(60, 86_400) as usize;
    if series.len() > cap {
        series.remove(0);
    }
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

#[cfg(test)]
mod helper_fallback_tests {
    use super::*;
    use uninformer_model::{DiskRecord, FieldState, ProcessKey, ProcessRecord, ProcessState};

    struct FakeOps {
        threads: Vec<ThreadRecord>,
    }

    impl HelperOps for FakeOps {
        fn task_threads(&self, _pid: u32, _start: u64) -> Result<Vec<ThreadRecord>, String> {
            Ok(self.threads.clone())
        }
        fn task_info(&self, _pid: u32, _start: u64) -> Result<HelperTaskSample, String> {
            Ok(HelperTaskSample {
                user_time_ns: 100,
                system_time_ns: 50,
                resident_bytes: 4096,
                footprint_bytes: 6144,
                virtual_bytes: 8192,
                thread_count: 2,
            })
        }
        fn smart(&self, device: &str) -> Result<String, String> {
            Ok(format!("SMART {device}: healthy"))
        }
        fn smc_write(&self, _key: &str, _data: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn launchd_action(&self, _action: &str, _label: &str) -> Result<i32, String> {
            Ok(0)
        }
        fn service_action(&self, _action: &str, _name: &str, _system: bool) -> Result<(), String> {
            Ok(())
        }
    }

    fn thread(id: u64) -> ThreadRecord {
        ThreadRecord {
            id,
            name: FieldState::Unavailable("test".into()),
            state: ProcessState::Running,
            user_time_ns: 10,
            system_time_ns: 5,
            cpu_percent: 0.0,
            priority: 0,
        }
    }

    #[test]
    fn denied_threads_are_filled_from_the_helper() {
        let mut details = ProcessDetails::default();
        details.threads = FieldState::Unavailable("permission denied".into());
        let ops: Arc<dyn HelperOps> = Arc::new(FakeOps { threads: vec![thread(7)] });
        fill_details_from_helper(&mut details, Some(ops), ProcessKey { pid: 1, start: 2 });
        match details.threads {
            FieldState::Value(rows) => assert_eq!(rows.len(), 1),
            other => panic!("expected helper threads, got {other:?}"),
        }
    }

    #[test]
    fn smart_is_filled_only_when_direct_access_is_denied() {
        let mut disk = DiskRecord {
            device: "disk0".into(),
            mount: FieldState::Value("Physical disk".into()),
            filesystem: FieldState::Value("APFS".into()),
            total_bytes: FieldState::Value(0),
            used_bytes: FieldState::Value(0),
            free_bytes: FieldState::Value(0),
            read_bps: FieldState::Value(0.0),
            write_bps: FieldState::Value(0.0),
            model: FieldState::Value("Test".into()),
            media: FieldState::Value("SSD".into()),
            interconnect: FieldState::Value("PCIe".into()),
            internal: Some(true),
            removable: Some(false),
            smart: FieldState::Unavailable("SMART requires the privileged helper".into()),
        };
        let mut snapshot = DiskSnapshot { disks: vec![disk.clone()], ..DiskSnapshot::default() };
        let ops: Arc<dyn HelperOps> = Arc::new(FakeOps { threads: Vec::new() });
        fill_disk_smart(&mut snapshot, Some(ops));
        assert!(matches!(snapshot.disks[0].smart, FieldState::Value(_)));
        disk.smart = FieldState::Value("direct".into());
        let mut snapshot = DiskSnapshot { disks: vec![disk.clone()], ..DiskSnapshot::default() };
        fill_disk_smart(&mut snapshot, None);
        assert!(matches!(snapshot.disks[0].smart, FieldState::Value(_)));
    }
}

#[cfg(test)]
mod cadence_tests {
    use super::{effective_interval_for, INACTIVE_CADENCE};
    use std::time::Duration;

    #[test]
    fn independent_domain_cadences_are_preserved_active() {
        assert_eq!(effective_interval_for(Duration::from_secs(1), false), Duration::from_secs(1));
        assert_eq!(effective_interval_for(Duration::from_secs(2), false), Duration::from_secs(2));
        assert_eq!(effective_interval_for(Duration::from_secs(3), false), Duration::from_secs(3));
        assert_eq!(effective_interval_for(Duration::from_secs(4), false), Duration::from_secs(4));
        assert_eq!(effective_interval_for(Duration::from_secs(5), false), Duration::from_secs(5));
        assert_eq!(effective_interval_for(Duration::from_secs(10), false), Duration::from_secs(10));
    }

    #[test]
    fn inactive_slows_every_domain_without_changing_user_value() {
        assert_eq!(effective_interval_for(Duration::from_secs(1), true), INACTIVE_CADENCE);
        assert_eq!(effective_interval_for(Duration::from_secs(3), true), INACTIVE_CADENCE);
    }
}

#[cfg(test)]
mod detail_cache_tests {
    use super::detail_cache_fresh;
    use std::time::{Duration, Instant};
    use uninformer_model::ProcessDetails;

    #[test]
    fn detail_cache_is_keyed_ttl_bounded() {
        let keyed = ProcessDetails {
            key: uninformer_model::ProcessKey { pid: 42, start: 7 },
            sampled_at: Instant::now(),
            ..ProcessDetails::default()
        };
        assert!(detail_cache_fresh(&keyed, Instant::now()));
        let stale = ProcessDetails {
            sampled_at: Instant::now() - Duration::from_secs(3),
            ..keyed.clone()
        };
        assert!(!detail_cache_fresh(&stale, Instant::now()));
        assert_eq!(stale.key.pid, 42);
    }
}
