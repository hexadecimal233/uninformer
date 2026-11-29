# 03 — Architecture and build plan

Date: 2026-11-30
Product: **Unix Informer** — a System Informer-class system monitor for macOS (primary) and Linux, written in Rust with `gpui-kit 0.11.0`.
Constraints: no runtime CLI execution for data; no DLL/plugin loading; one privileged helper binary re-executed with `--helper`; every feature in `01-systeminformer.md` and `02-feasibility.md` is in scope.

Companion documents: `01-systeminformer.md` (feature/UX source), `02-feasibility.md` (verdicts, helper, fallbacks), `04-platform-recon.md` (verified gpui/tray/native probes), `05-reference-tools.md` (comparative tools).

---

## 1. Design principles

1. **Snapshot, don't share mutable state.** Sampling threads publish immutable, `Arc`-shared domain snapshots. The UI reads the latest snapshot without locks and never performs a syscall.
2. **Unknown is a value.** Privilege-gated or unsupported data is `FieldState::Unavailable(reason)`, never `0`, empty string, or a fabricated placeholder.
3. **Capabilities, not modes.** A `CapabilitySet` describes what is available now (helper installed, TCC granted, device present). UI and action routing are driven by it.
4. **Static modules, one binary.** All functionality is compiled in and registered by an explicit static list. No `dlopen`, no plugin ABI, no optional runtime modules.
5. **Boring concurrency.** OS threads + bounded channels + `ArcSwap`. No async runtime in samplers or platform code. GPUI's executor is used only for UI tick/coalescing and IPC streaming.
6. **One sampling path per domain.** CPU/system, processes, network, disks, GPU/sensors, services and hardware each have exactly one owner thread; UI observers cannot create duplicate polling.
7. **Explicit privilege boundary.** The GUI never runs as root. The helper is a closed, typed RPC service with code-signing-based peer auth (macOS) or executable-hash + polkit (Linux).
8. **Everything is inspectable after the fact.** Every chart, table and property page has an export path (CSV/JSON), and the helper logs every privileged action.
9. **No external commands for data.** `std::process::Command` is banned workspace-wide; data comes from syscalls, sysctl, libproc, Mach, IOKit, NetworkStatistics, D-Bus, netlink, procfs, sysfs or eBPF. The only process creation is the explicit user-initiated “Run as…”/“Open” path in `uninformer-helper/src/spawn.rs`, with no data-collection callers.

---

## 2. Cargo workspace

```
unix-informer/
├── Cargo.toml                     # [workspace] members, workspace deps, lints
├── rust-toolchain.toml            # pinned stable (>= 1.92 for tray-icon 0.27)
├── clippy.toml                    # disallowed-methods: Command::*
├── deny.toml                      # bans libloading/dlopen2/shared_library
├── xtask/                         # build, bundle, notarize, lint-no-cli, fixtures
├── crates/
│   ├── uninformer-model/
│   ├── uninformer-platform/
│   ├── uninformer-platform-macos/
│   ├── uninformer-platform-linux/
│   ├── uninformer-sampler/
│   ├── uninformer-modules/
│   ├── uninformer-ui/
│   ├── uninformer-tray/
│   ├── uninformer-ipc/
│   ├── uninformer-helper/
│   ├── uninformer-persist/
│   └── uninformer-app/            # the only binary target: `uninformer`
├── packaging/
│   ├── macos/                     # Info.plist, helper LaunchDaemon plist, entitlements, notarize
│   └── linux/                     # systemd units, polkit policy, desktop file
├── docs/
└── tests/                         # cross-crate integration tests and no-CLI canary
```

### 2.1 Dependency graph (compile-time, acyclic)

```
uninformer-app
 ├── uninformer-ui ── uninformer-tray
 │      │              └── (macOS: tray-icon/objc2; Linux: ksni)
 │      ├── uninformer-modules ── uninformer-sampler ── uninformer-platform
 │      │                                  │                ├── uninformer-platform-macos
 │      │                                  │                └── uninformer-platform-linux
 │      ├── uninformer-persist
 │      └── uninformer-ipc (client)
 ├── uninformer-helper ── uninformer-ipc (server) ── uninformer-platform-*
 └── uninformer-model (everywhere)
```

`uninformer-helper` is a library; the `uninformer` binary dispatches to it when `argv[1] == "--helper"`. This is the single-binary requirement.

### 2.2 Workspace dependencies (pinned majors)

| Concern | Crates |
|---|---|
| UI | `gpui-kit = "0.11.0"` (features `component`, `assets`, `inspector`; default `x11` inert on macOS), `tray-icon = "0.27"` (macOS target only, `default-features = false`), `ksni = "0.3.8"` (Linux target only), `tiny-skia = "0.12"` |
| macOS native | `libc`, `libproc = "0.15"`, `mach2 = "0.7"`, `io-kit-sys = "0.5"`, `objc2 = "0.6"`, `objc2-app-kit = "0.3"`, `objc2-foundation = "0.3"`, `objc2-io-kit = "0.3"`, `objc2-service-management = "0.3"`, `objc2-security = "0.3"`, `core-foundation = "0.10"`, `security-framework = "3.7"`, `system-configuration = "0.8"`, `block2`, `dispatch2` |
| Linux native | `procfs = "0.18"`, `netlink-sys = "0.9"`, `netlink-packet-sock-diag = "0.5"`, `netlink-packet-route = "0.34"`, `rtnetlink = "0.19"`, `udev = "0.9"`, `zbus = "6.5"`, `nvml-wrapper = "0.13"` (optional feature), `aya = "0.16"` (optional feature), `perf-event2 = "0.7"`, `x11rb = "0.14"`, `wayland-client = "0.31"`, `sd-journal = "0.1"` |
| Capture | `pcap = "2.5"`, `etherparse = "0.21"` (helper only) |
| Model/IPC | `serde = "1"`, `postcard = "1.1"`, `arc-swap = "1.9"`, `async-channel = "2.5"`, `crossbeam-channel = "0.5"`, `smallvec = "1"`, `bitflags = "2"` |
| Persistence | `rusqlite = { version = "0.43", features = ["bundled"] }`, `toml = "0.8"`, `serde_json = "1"` |
| Text/net | `regex = "1"`, `hickory-resolver = "0.26"`, `maxminddb = "0.33"`, `ureq = { version = "3.5", features = ["rustls"] }`, `csv = "1"`, `sha2 = "0.11"`, `ed25519-dalek = "3"` |
| Time/IDs | `uuid = { version = "1", features = ["v4", "serde"] }`, `jiff = "0.2"` (or `time`) |

No runtime loader crates. No shell-out crates for monitoring.

---

## 3. Core model (`uninformer-model`)

### 3.1 Identity and field state

```rust
// ids.rs
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Debug)]
pub struct ProcessKey { pub pid: u32, pub start: u64 }   // start = start time in ns since boot
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadKey { pub process: ProcessKey, pub tid: u64, pub start: u64 }
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FlowKey { pub pid: ProcessKey, pub proto: Proto, pub local: SocketAddr, pub remote: SocketAddr, pub start: u64 }
```

```rust
// field.rs
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FieldState<T> {
    Value(T),
    Loading,
    Unavailable(UnavailableReason),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnavailableReason {
    RequiresHelper,
    HelperNotInstalled,
    HelperRequiresApproval,
    PermissionDenied,
    SipProtected,
    NotEntitled { feature: &'static str },
    DeviceNotSupported,
    PrivateApiUnavailable,
    NotApplicable { reason: &'static str },
    Stale { age_ms: u64 },
}
impl<T> FieldState<T> {
    pub fn value(&self) -> Option<&T>;
    pub fn is_available(&self) -> bool;
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> FieldState<U>;
}
```

Every table cell and property page is rendered from `FieldState`; there is no `unwrap_or_default()` in UI formatting. `Option<T>` is reserved for genuinely optional non-gated data (e.g. a process has no bundle id).

### 3.2 Domain records

```rust
pub struct ProcessRecord {
    pub key: ProcessKey,
    pub ppid: u32,
    pub name: Arc<str>,
    pub exe: FieldState<Arc<Path>>,
    pub cmdline: FieldState<Arc<[String]>>,
    pub cwd: FieldState<Arc<Path>>,
    pub user: Arc<str>, pub uid: u32, pub gid: u32,
    pub state: ProcessState,
    pub cpu: CpuUsage,             // user/system ticks + delta %
    pub memory: MemoryUsage,       // footprint, resident, virtual, faults, compressed
    pub disk: DiskUsage,           // read/write bytes + rates
    pub net: NetUsage,             // flows count, rx/tx rates where available
    pub threads: FieldState<u32>,
    pub fds: FieldState<u32>,
    pub ports: FieldState<u32>,    // Mach ports (macOS) / fds with socket/pipe (Linux)
    pub signature: FieldState<Signature>,
    pub bundle_id: Option<Arc<str>>,
    pub launchd_label: Option<Arc<str>>,
    pub systemd_unit: Option<Arc<str>>,
    pub cgroup: Option<Arc<str>>,
    pub arch: Arch,
    pub started_at: SystemTime,
    pub energy_nj: Option<u64>,
}
```

Other records: `SystemSample` (CPU per core, memory breakdown, swap, pressure, load, uptime, frequency, power, battery), `FlowRecord`, `DiskRecord`, `GpuRecord`, `SensorRecord`, `ServiceRecord`, `HardwareNode`, `WindowRecord`, `UserRecord`, `EventRecord`.

All strings are `Arc<str>`; arrays use `SmallVec`/`Arc<[…]>`; records are `Clone` but cloning is cheap for shared fields. Snapshots are immutable.

### 3.3 Snapshot containers

```rust
pub struct ProcessTable {
    pub generation: u64,
    pub sampled_at: Instant,
    pub sample_cost: Duration,
    pub rows: Vec<ProcessRecord>,             // sorted by name for stable default
    pub index: HashMap<ProcessKey, u32>,
    pub parents: HashMap<ProcessKey, ProcessKey>,
    pub roots: Vec<ProcessKey>,
    pub totals: ProcessTotals,
    pub errors: Vec<DomainError>,             // partial failures, per uid/permission
}
pub struct SystemSnapshot { pub generation: u64, pub sampled_at: Instant, pub sample: SystemSample, pub errors: Vec<DomainError> }
// NetworkSnapshot, DiskSnapshot, GpuSnapshot, SensorSnapshot, ServiceSnapshot, HardwareSnapshot, WindowSnapshot, UserSnapshot
```

The sampler publishes `Arc<Snapshot>` into `ArcSwap<Arc<Snapshot>>`. The UI reads `load_full()`; no locks. Generation increments monotonically per domain; UI only re-renders changed domains.

### 3.4 History/ring buffers (`history.rs`)

```rust
pub struct Sample { pub t: Instant, pub v: f32 }
pub struct HistorySeries { cap: usize, min_step: Duration, data: VecDeque<Sample> }
impl HistorySeries {
    pub fn push(&mut self, t: Instant, v: f32);
    pub fn range(&self, from: Instant) -> impl Iterator<Item = &Sample>;
    pub fn downsample(&self, buckets: usize) -> Vec<Sample>; // min/max/avg per bucket
    pub fn last(&self) -> Option<Sample>;
}
pub struct HistorySet { /* cpu_user, cpu_system, mem_used, mem_pressure, disk_r, disk_w, net_rx, net_tx, gpu, power, temp, per-core Vec<HistorySeries> */ }
```

- Default: 1 s cadence, 300 samples (5 min) for UI; second tier 5 s × 720 (1 h); third tier 60 s × 1440 (24 h) only for page-open history, computed by downsampling on insert, not by storing raw 1 s for a day.
- Per-row sparklines use a 60-sample ring per process, populated only while the row is visible (subscribe/unsubscribe from UI) to bound memory.
- Tray uses a 60-sample ring at 1 s; no per-frame allocation beyond the raster buffer.

### 3.5 Rules and events

```rust
pub struct HighlightRule {
    pub id: Uuid, pub name: String, pub enabled: bool, pub priority: i32,
    pub scope: RuleScope, pub predicate: Predicate, pub style: RowStyle,
}
pub enum Predicate { All(Vec<Predicate>), Any(Vec<Predicate>), Not(Box<Predicate>), Cmp { field: FieldId, op: CmpOp, value: Value } }
pub struct RowStyle { pub background: Option<Rgba>, pub foreground: Option<Rgba>, pub bold: bool, pub icon: Option<IconName> }
```

Rules are data (TOML/JSON), evaluated in the UI for visible rows and cached per `ProcessKey`+rule-generation; event rules (notifications) are evaluated on `DomainEvent` in the UI task. Defaults encode System Informer's semantic colors (new, removed, suspended/frozen, debugged, elevated/root, unsigned, helper-denied, protected/SIP).

---

## 4. Platform abstraction (`uninformer-platform`)

```rust
pub trait Platform: Send + Sync + 'static {
    fn capability_probe(&self) -> CapabilitySet;
    fn process_source(&self) -> Box<dyn ProcessSource>;
    fn system_source(&self) -> Box<dyn SystemSource>;
    fn network_source(&self) -> Box<dyn NetworkSource>;
    fn disk_source(&self) -> Box<dyn DiskSource>;
    fn gpu_source(&self) -> Box<dyn GpuSource>;
    fn sensor_source(&self) -> Box<dyn SensorSource>;
    fn service_source(&self) -> Box<dyn ServiceSource>;
    fn hardware_source(&self) -> Box<dyn HardwareSource>;
    fn window_source(&self) -> Box<dyn WindowSource>;
    fn user_source(&self) -> Box<dyn UserSource>;
    fn detail_service(&self) -> Box<dyn DetailService>;   // threads/modules/memory/handles/env for one process
    fn action_service(&self) -> Box<dyn ActionService>;   // typed actions; routes helper vs direct
    fn helper(&self) -> Option<Arc<dyn HelperClient>>;
}
```

`ProcessSource::snapshot(&self, previous: Option<&ProcessTable>, budget: Duration) -> Result<ProcessTable, DomainError>`; sources are `Send` and are owned by their sampler thread. Trait methods are synchronous and must not block beyond the budget; long operations (detail fetch, SMART, service control) live in `DetailService`/`ActionService` and run on their own worker pool.

`CapabilitySet`:

```rust
bitflags! { pub struct Caps: u32 { const PROCESS_BASIC=1<<0; const PROCESS_DETAIL=1<<1; const TASK_MEMORY=1<<2; const NET_FLOWS=1<<3; const NET_RATES=1<<4; const DISK_SMART=1<<5; const SENSORS=1<<6; const GPU=1<<7; const GPU_POWER=1<<8; const ES_EVENTS=1<<9; const CAPTURE=1<<10; const LAUNCHD_SYSTEM=1<<11; const KEXT_WRITE=1<<12; const SPAWN_AS=1<<13; const SCREEN_TITLES=1<<14; const AX_ACTIONS=1<<15; /* ... */ } }
pub struct CapabilitySet { pub caps: Caps, pub reasons: BTreeMap<Capability, Availability>, pub helper: HelperState, pub probed_at: Instant }
```

Platform selection is a compile-time `cfg` in `uninformer-app`:

```rust
#[cfg(target_os = "macos")] fn platform() -> Arc<dyn Platform> { Arc::new(uninformer_platform_macos::MacPlatform::new()) }
#[cfg(target_os = "linux")] fn platform() -> Arc<dyn Platform> { Arc::new(uninformer_platform_linux::LinuxPlatform::new()) }
```

### 4.1 macOS implementation map

| File | Responsibility | Key APIs |
|---|---|---|
| `platform-macos/src/proc.rs` | process enumeration, identity, basic/task info, rusage, args/env, paths, signature | `proc_listpids`, `proc_pidinfo(PROC_PIDTBSDINFO, PROC_PIDT_SHORTBSDINFO, PROC_PIDTASKINFO, PROC_PIDTASKALLINFO)`, `proc_pidpath`, `proc_name`, `proc_pid_rusage(RUSAGE_INFO_V6)`, `sysctl KERN_PROCARGS2/KERN_PROC_ALL`, `SecStaticCode*` |
| `mach.rs` | task ports, threads, memory, Mach ports, dumps | `task_for_pid`, `task_threads`, `thread_info`, `thread_get_state`, `mach_vm_region_recurse`, `mach_vm_read_overwrite`, `mach_vm_write`, `mach_vm_protect`, `mach_port_space_info` |
| `sys.rs` | system CPU/VM/load/uptime/frequency | `host_statistics64(HOST_VM_INFO64)`, `host_statistics(HOST_CPU_LOAD_INFO)`, `host_processor_info(PROCESSOR_CPU_LOAD_INFO)`, `mach_timebase_info`, `sysctlbyname`, `getloadavg` |
| `disk.rs` | volumes, mount info, disk counters, DiskArbitration | `getfsstat`, `statfs`, `DADiskCreateFromBSDName`, `DADiskCopyDescription`, `DADiskUnmount/Eject`, IOKit `IOBlockStorageDriver` |
| `smart.rs` | NVMe/ATA SMART | `IOCreatePlugInInterfaceForService` + `IONVMeSMARTInterface::SMARTReadData`; `IOATASMARTInterface`; UUIDs from `NVMeSMARTLibExternal.h` / `ATASMARTLib.h` |
| `gpu.rs` | GPU utilization/memory/power/temp | IOKit `IOAccelerator` `PerformanceStatistics`, `Metal` device enumeration, IOReport channels (weak-linked `libIOReport.tbd`), `AGCInfo`/`AppUsage` |
| `smc.rs` | SMC read/write (fans, power, temps where present) | `IOServiceGetMatchingService("AppleSMC")`, `IOServiceOpen`, `IOConnectCallStructMethod` with `SMCKeyData`; capability probe handles absence |
| `sensors.rs` | temperature/power sensors | SMC keys; IOHIDEventSystemClient thermal services (private, weak); IOReport `Energy Model` |
| `power.rs` | battery/AC | `AppleSmartBattery` IOKit properties, `IOPSCopyPowerSourcesInfo`, `IOPSGetPowerSourceDescription` |
| `net.rs` | interfaces, routes, ARP/NDP, DNS, pcblist | `getifaddrs`, `sysctl NET_RT_IFLIST2/NET_RT_DUMP/NET_RT_FLAGS`, `net.inet.tcp.pcblist_n`, SystemConfiguration `SCDynamicStoreCopyValue`, CoreWLAN for SSID (Location TCC) |
| `netstats.rs` | per-flow/per-process network | weak-linked `NetworkStatistics.framework`: `NStatManagerCreate`, `NStatManagerAddAllTCP/UDP`, `NStatSourceSetDescriptionBlock`, keys `kNStatSrcKeyPID`, `kNStatSrcKeyProcessName`, `kNStatSrcKeyLocal`, `kNStatSrcKeyRemote`, `kNStatSrcKeyRxBytes`, `kNStatSrcKeyTxBytes`, `kNStatSrcKeyTCPState`, `kNStatSrcKeyInterface` |
| `launchd.rs` | service enumeration/control | `launch_msg` + `launch_data_*` (`GetJobs`, `GetJob`, `StartJob`, `StopJob`, `SubmitJob`, `RemoveJob`), plist parsing, `SMAppService` for own login item |
| `io.rs` | IOKit registry/hardware/firmware | `IOServiceGetMatchingServices`, `IORegistryEntryCreateCFProperties`, `IORegistryEntryGetChildIterator`, `KextManagerCopyLoadedKextInfo`, `IOPlatformExpertDevice` |
| `windows.rs` | window list/properties/actions, app metadata, reveal/open | `CGWindowListCopyWindowInfo`, `AXUIElementCreateApplication`, `AXUIElementCopyAttributeValue`, `AXUIElementPerformAction`, `NSRunningApplication`, `NSWorkspace` (`runningApplications`, `activateApplication`, `openURL`/`openFile` for explicit user actions; never for data) |
| `users.rs` | users, utmp sessions, audit sessions | `getpwent`, `getutxent`, `audit_session_self`, `audit_token_to_asid` |
| `events.rs` | process/file events | EndpointSecurity `es_new_client`/`es_subscribe` (if entitled), `kqueue(EVFILT_PROC)`, FSEvents for user-level file events |
| `probe.rs` | capability detection | service presence, TCC probes, helper caps, task-port trial on own child? (never on unrelated processes) |

Important implementation details:

- `libIOReport` is a private dylib with a `.tbd` in the SDK. Weak-link it at build time (`-weak_framework`/`-weak-lIOReport` link arguments in `build.rs`) and check symbol availability at load; if absent, `PrivateApiUnavailable`. Same for IOHID private functions. This is link-time weak binding, not `dlopen`; there is no runtime loader or plugin mechanism.
- `NetworkStatistics.framework` is private; weak-link and check symbol addresses before use. All calls are in-process. Fallback is pcblist + libproc/helper.
- `launch_msg` is deprecated but explicitly documented as having no replacement for listing/starting/stopping jobs (`launch.h`). Verified on macOS 27.3: `GetJobs` returned 560 entries unprivileged. Isolate it in `launchd.rs` so a future removal is one file.
- `KextManager*` lives in `IOKit.framework/Headers/kext/KextManager.h`; listing is unprivileged, writes are helper ops.
- SMC: do not assume `AppleSMC` exists. The probe on this host found none; `smc.rs` returns `DeviceNotSupported` and sensors use IOReport/IOHID only. No fabricated fan/temperature values.
- SMART: `IONVMeSMARTInterface` is a user client, not a CLI; attempt only when the storage service exposes `NVMe SMART Capable`/the interface. Otherwise `DeviceNotSupported`.
- Window titles: `CGWindowListCopyWindowInfo` returns names only with Screen Recording; `AXUIElement` requires Accessibility. The capability probe records both independently; the window page can show owner/bounds without TCC and titles/actions with it.

### 4.2 Linux implementation map

| File | Responsibility | Key APIs |
|---|---|---|
| `proc.rs` | process/thread enumeration, identity, args/env/cwd, creds, limits | `procfs` (`/proc/<pid>/{stat,status,statm,smaps_rollup,io,cmdline,environ,maps,fd,fdinfo,task}`), `pidfd_open`, `getrlimit`/`prlimit` |
| `sys.rs` | CPU/memory/swap/load/uptime | `/proc/stat`, `/proc/meminfo`, `/proc/vmstat`, `/proc/loadavg`, `/proc/uptime`, `/sys/devices/system/cpu/cpu*/cpufreq`, `/sys/class/thermal` |
| `net.rs` | interfaces/routes/neighbors/sockets | rtnetlink (`netlink-packet-route`/`rtnetlink`), `NETLINK_SOCK_DIAG` (`inet_diag`, `unix_diag`, `netlink-packet-sock-diag`), ethtool ioctls (`SIOCETHTOOL`), `/proc/net/*` fallback |
| `net_ebpf.rs` | per-process bytes/events | `aya` tracepoints (`sched_process_exec/exit/fork`, `tcp_sendmsg`/`tcp_cleanup_rbuf` or socket maps), CO-RE; `CAP_BPF`/`CAP_PERFMON` |
| `service.rs` | systemd units | `zbus` to `org.freedesktop.systemd1` (`ListUnits`, `GetUnit`, `GetAll`, `StartUnit`, `StopUnit`, `RestartUnit`, `EnableUnitFiles`, `DisableUnitFiles`), polkit; journal via `sd-journal` |
| `disk.rs` | disks/partitions/mounts | `/proc/mounts`, `statvfs`, `/sys/class/block`, `/proc/diskstats`, udev |
| `smart.rs` | NVMe/ATA SMART | `NVME_IOCTL_ADMIN_CMD` (`/dev/nvme*`), `SG_IO` ATA pass-through; helper |
| `gpu.rs` | GPU | `/sys/class/drm/card*/device/{gpu_busy_percent,mem_info_*}`, hwmon, fdinfo; `nvml-wrapper` for NVIDIA |
| `sensor.rs` | sensors/fans | `/sys/class/hwmon/*/{temp*,fan*,power*,in*}`, `/sys/class/thermal` |
| `power.rs` | battery/AC/RAPL | `/sys/class/power_supply/*`, `/sys/class/powercap/*/energy_uj` |
| `hardware.rs` | device tree | `/sys/devices`, `/sys/bus/*`, udev properties, `/sys/class/dmi/id` |
| `module.rs` | kernel modules | `/proc/modules`, `/sys/module`; `finit_module`/`delete_module` (helper) |
| `windows_x11.rs` | X11 window list/actions | `x11rb`: `_NET_CLIENT_LIST`, `_NET_WM_NAME`, `_NET_WM_PID`, `_NET_ACTIVE_WINDOW`, geometry, `XRaiseWindow`, `WM_DELETE_WINDOW` |
| `windows_wayland.rs` | Wayland window list where supported | `wayland-client` + `ext-foreign-toplevel-list-v1`; capability probe per compositor |
| `users.rs` | users/sessions | `getpwent`, `getutxent`, logind D-Bus, `/proc/<pid>/loginuid`, cgroups |
| `events.rs` | process events | eBPF tracepoints; netlink proc connector; pidfd/poll fallback |
| `probe.rs` | capability detection | hidepid, `sock_diag`, `perf_event_paranoid`, `unprivileged_bpf_disabled`, hwmon/DRM/SNI presence, helper caps |

Linux notes:

- Read `/proc` via `procfs`/`std::fs`; do not invoke `ps`, `ss`, `lsof`, `systemctl`, `modprobe`, `ethtool`, `smartctl`.
- `sock_diag` returns inode/uid; map inode→pid by scanning `/proc/*/fd` (visible processes; helper for all).
- eBPF is optional at the crate feature level but included in the release build; if the kernel disallows it, capability reason and fallback are live.
- systemd control uses D-Bus directly; polkit prompts through the desktop. OpenRC has no API (see `02` §7); listing only.
- X11 and Wayland backends are both compiled; the probe picks the runtime session type.

---

## 5. Sampling runtime (`uninformer-sampler`)

### 5.1 Threads

| Thread | Cadence | Produces | Notes |
|---|---|---|---|
| `sampler-process` | 1 s (configurable 0.5–5 s) | `ProcessTable` + per-process history | Delta CPU/IO/net; full rebuild into a new `Arc` table; budget 20 ms p95 (50 ms hard cap) |
| `sampler-system` | 1 s | `SystemSnapshot` + `HistorySet` | host/sysfs ticks; per-core; memory/pressure/swap; battery/power |
| `sampler-network` | 1 s | `NetworkSnapshot` | flows, interface counters, rates; resolution queue off-thread |
| `sampler-disk` | 1 s | `DiskSnapshot` | counters + rates; SMART on slow lane |
| `sampler-gpu` | 1 s | `GpuSnapshot` | IOReport/drm/fdinfo; power/temp |
| `sampler-sensors` | 1 s (slow lane 5 s) | `SensorSnapshot` | SMC/hwmon/IOHID; missing sensors omitted |
| `sampler-services` | 5 s + event-driven | `ServiceSnapshot` | launch_msg/systemd; incremental diff |
| `sampler-hardware` | 30 s + hotplug | `HardwareSnapshot` | IOKit/udev; stable tree |
| `detail-worker` (N=2) | on demand | `ProcessDetail` (threads, modules, memory, handles, env, ports) | Per-selected-process; TTL 2 s; cancels when selection changes |
| `action-worker` (N=2) | on demand | action results | Direct syscalls or helper RPC; never blocks sampler |
| `resolver` | on demand | hostname/GeoIP/DNS | Bounded queue, cache, timeouts |
| `event-bridge` | streaming | `DomainEvent` | ES/eBPF/kqueue/notify → normalized events |

Threads are named with `std::thread::Builder::name`, run at utility QoS on macOS (`thread_policy_set`/`qos_class_self` via helper not needed; use `std::thread` and `setpriority` for own threads if desired), and exit on `SamplerControl::Stop` via a `Condvar` + timeout wait, so shutdown is deterministic.

### 5.2 Publication and UI coalescing

```rust
pub struct Stores {
    pub processes: ArcSwap<Arc<ProcessTable>>,
    pub system: ArcSwap<Arc<SystemSnapshot>>,
    pub network: ArcSwap<Arc<NetworkSnapshot>>,
    pub disks: ArcSwap<Arc<DiskSnapshot>>,
    pub gpus: ArcSwap<Arc<GpuSnapshot>>,
    pub sensors: ArcSwap<Arc<SensorSnapshot>>,
    pub services: ArcSwap<Arc<ServiceSnapshot>>,
    pub hardware: ArcSwap<Arc<HardwareSnapshot>>,
    pub windows: ArcSwap<Arc<WindowSnapshot>>,
    pub users: ArcSwap<Arc<UserSnapshot>>,
    pub events: async_channel::Sender<DomainEvent>,
    pub caps: ArcSwap<CapabilitySet>,
}
```

- Sampler writes: build new snapshot → `store.store(Arc::new(snapshot))` → `ticks.send(DomainTick { domain, generation, at })` on a bounded channel (capacity 32, `try_send`; drop tick, count `dropped_ticks`).
- UI has one `cx.spawn` loop at 250 ms: drains ticks, compares generations, updates only affected page entities, calls `cx.notify()`. Rendering is therefore at most 4 Hz for structural changes, while charts use their own 1 Hz data slices. No syscall ever runs on the main thread.
- Backpressure is explicit: if the UI is busy, the sampler does not wait; the newest snapshot is always available and `dropped_ticks` is surfaced in the status bar only when nonzero.
- Detail requests: `DetailRequest { key, kind, deadline }` → `async_channel` to `detail-worker`; response `DetailResponse { key, kind, generation, result: FieldState<T> }`. The UI shows `Loading` immediately and replaces it on arrival. If the process exits, the response is discarded by key.
- Staleness: each snapshot carries `sampled_at` and `cost`; UI renders `Stale` when `now - sampled_at > 3 × cadence` (e.g. machine sleep) and shows a reconnecting state; it never presents old values as live.

### 5.3 Process table build (algorithm)

1. Enumerate keys: macOS `proc_listpids` + `PROC_PIDTBSDINFO`; Linux `procfs::process::all_processes`.
2. For each PID, read cheap fields first (name/path/uid/ppid/state/start); if the previous snapshot has the same `ProcessKey`, reuse `Arc` strings and expensive fields when their TTL is valid.
3. Compute CPU deltas from previous ticks and monotonic time; guard against counter wrap and process restart.
4. Compute memory/IO deltas; mark fields `Unavailable` when the API returns `EPERM`/`KERN_FAILURE` rather than substituting 0.
5. Build parent map; detect cycles; roots = PID 1/launchd and kernel task; orphan reparenting.
6. Sort rows by the persisted default sort (Name asc); actual display sorting is applied in the UI over an index, but a stable base order avoids reshuffling equal keys.
7. Publish; keep `previous` for the next tick and for “removed process” highlighting.

PID reuse is handled by `ProcessKey.start`; selections/expansion are keyed by it. If a key disappears, its history is kept for a short grace period (60 s) for the “terminated” highlight, then dropped.

### 5.4 Network flow build

- macOS: `NetworkStatistics` description blocks deliver dictionaries per flow; map keys to `FlowRecord`; accumulate `RxBytes/TxBytes` deltas; flows keyed by `(pid, proto, local, remote, start)`; stale after 30 s idle. If the framework is unavailable, parse `pcblist_n` and, with helper, attach owners via `PROC_PIDFDSOCKETINFO`.
- Linux: `sock_diag` dump for TCP/UDP/UNIX with inode/uid; map inodes to PIDs by scanning `/proc/*/fd`; rates only from eBPF maps when available; otherwise show totals and mark rates unavailable.
- Hostname/DNS/GeoIP resolution is queued with a 1 s budget and 256-entry LRU; resolution failures render the numeric address, not a fake name.

### 5.5 Detail service

`DetailService` provides per-selected-process data on demand:

| Kind | macOS | Linux | Helper |
|---|---|---|---|
| Threads | `task_threads` + `thread_info` | `/proc/<pid>/task` | task port |
| Modules | remote dyld info / `PROC_PIDREGIONPATHINFO` | `/proc/<pid>/maps` + ELF | task port for remote dyld |
| Memory map | `mach_vm_region_recurse` | `/proc/<pid>/maps` + smaps | task port |
| Handles | `PROC_PIDLISTFDS` + fdinfo; Mach ports | `/proc/<pid>/fd` + fdinfo | other users/ports |
| Environment | `KERN_PROCARGS2` | `/proc/<pid>/environ` | other users |
| Windows | `CGWindowListCopyWindowInfo` + AX | X11/Wayland | TCC for AX/titles |
| Files | `proc_listpidspath`, fdinfo | `/proc/<pid>/fd` | other users |

Details are never part of the 1 s process table; this keeps the hot path small and avoids task ports for every row.

---

## 6. Built-in module registry (`uninformer-modules`)

### 6.1 Trait and contribution points

```rust
pub trait Module: Send + Sync + 'static {
    fn id(&self) -> ModuleId;
    fn title(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn icon(&self) -> IconName;
    fn category(&self) -> ModuleCategory;
    fn pages(&self) -> &'static [PageDescriptor];          // tabs, tools-menu pages, property tabs
    fn columns(&self, page: PageId) -> &'static [ColumnDescriptor];
    fn actions(&self) -> &'static [ActionDescriptor];
    fn samplers(&self) -> &'static [SamplerDescriptor];    // requested domains/cadence
    fn settings(&self) -> SettingsSchema;                  // rendered generically
    fn capabilities(&self) -> &'static [CapabilityRequirement];
    fn create_page(&self, page: PageId, cx: &mut App) -> Box<dyn PageView>;
    fn create_property_page(&self, page: PageId, process: ProcessKey, cx: &mut App) -> Option<Box<dyn PropertyView>>;
}

pub static MODULES: &[&dyn Module] = &[
    &processes::MODULE, &services::MODULE, &network::MODULE, &network_tools::MODULE,
    &disks::MODULE, &gpu::MODULE, &npu::MODULE, &sensors::MODULE, &power::MODULE,
    &hardware::MODULE, &kernel::MODULE, &firmware::MODULE, &windows::MODULE,
    &users::MODULE, &security::MODULE, &files::MODULE, &notes::MODULE,
    &online_checks::MODULE, &updater::MODULE, &agent::MODULE, &managed_runtime::MODULE,
    &notifications::MODULE, &toolstatus::MODULE,
];
```

- Registration is a static slice, not a linker-section or runtime registry. Tests can enumerate it and assert unique IDs, valid page IDs, and that every required capability has a fallback.
- Modules cannot load code, spawn processes for data, or bypass `Platform`; they consume sampler snapshots and typed actions.
- A module's settings are a `SettingsSchema` (fields, types, defaults, descriptions) rendered by the generic settings page, so adding a module does not require bespoke UI code.
- Module order in the Tools menu/system-monitor section switcher is explicit; the process list remains the landing surface.

### 6.2 Module list (replacing SI plugins)

| Module | Pages / property tabs | Samplers | Key actions | SI plugin parity |
|---|---|---|---|---|
| `processes` | Processes, process General/Performance/Statistics/Threads/Libraries/Memory/Handles & Ports/Credentials/Environment/Services/Files & Network/Windows/Code Signing/GPU/Notes | process, detail | kill/suspend/resume/restart/priority/QoS/I-O policy/affinity tags/dump/copy/open location/run as | core + ToolStatus process parts |
| `services` | Services, service Overview/Dependencies/Triggers/Logs/Environment | services | start/stop/restart/enable/disable/load/unload | core + ExtendedServices |
| `network` | Connections, Interfaces, Routes & DNS, per-process network | network | copy, resolve, filter, terminate owning process, open capture | core network + ExtendedTools network stats |
| `network_tools` | Ping, Traceroute, Whois, GeoIP | none (on-demand) | run probe, copy results | NetworkTools |
| `disks` | Disks & Volumes, Disk I/O, disk details, SMART | disks (slow lane SMART) | mount/unmount/eject, SMART read, export | ExtendedTools disk |
| `gpu` | GPU, GPU details, per-process GPU | gpu | copy, open process | ExtendedTools GPU |
| `npu` | Accelerators | gpu/sensors | copy | ExtendedTools NPU |
| `sensors` | Sensors & Fans | sensors | fan mode (helper), export | HardwareDevices/ExtendedTools sensors |
| `power` | Power & Battery | system | export | ExtendedTools power |
| `hardware` | Devices, Device properties | hardware (30 s/hotplug) | bind/unbind (Linux helper), properties, copy | HardwareDevices |
| `kernel` | Kernel Extensions/Modules, Kernel info | hardware/module | load/unload (helper), copy | ExtendedTools drivers/pool/ETW substitute |
| `firmware` | Firmware/SMBIOS/ACPI/TPM | system/hardware | copy | ExtendedTools firmware |
| `windows` | Windows, window properties | windows (on demand/1 s) | focus, raise, close, highlight, AX actions | WindowExplorer |
| `users` | Users & Sessions | users | copy, filter processes by user | core users/sessions |
| `security` | Code signing details, signature columns | process | verify, copy cdhash/team | core verify |
| `files` | Find file owner, open files | detail (on demand) | reveal, copy path, terminate holder | core find handles/DLLs |
| `notes` | Notes | none | add/edit/delete note; per-executable defaults | UserNotes |
| `online_checks` | Online checks | none | hash lookup/upload with confirmation | OnlineChecks |
| `updater` | Updates | none (manual/periodic HTTP) | check/download/install; verify signature | Updater |
| `agent` | Agent/MCP | shares snapshots | enable server, approve tools | AgentTools |
| `managed_runtime` | Managed runtime (read-only, optional) | detail | inspect EventPipe metadata where present | DotNetTools substitute (not parity) |
| `notifications` | Rules, log | events | edit filters, open log | ExtendedNotifications |
| `toolstatus` | Toolbar/status/tray settings | system | configure items/graphs/tray modes | ToolStatus |

### 6.3 Contribution point mapping (SI → module API)

| SI plugin contribution | unix-informer equivalent |
|---|---|
| `PhPluginCreateTabPage` | `Module::pages` + `create_page` |
| Process/thread/module/service/handle context menu | `Module::actions` + `context_menu` on the table/page |
| Process property pages | `Module::create_property_page` |
| Tray icons | `uninformer-tray::TrayModel` registered by modules; icons rasterized by the shared renderer |
| Mini-info sections | `MiniInfoSection` registered by modules (`Module::mini_info`) |
| Sysinfo sections | `Module::system_info_section` |
| Column registration | `ColumnDescriptor` per page; the table builds columns from the active module plus the core set |
| Highlighting colors | Rule engine + module defaults; no callback ABI |
| Options pages | `SettingsSchema`; helper/TCC pages are core, module settings auto-rendered |
| Notification filters | `NotificationRule` in the notifications module |
| Plugin signing/KPH restriction | Gone: all modules are part of the signed app; helper caps are the only privilege boundary |

---

## 7. UI architecture with gpui-kit 0.11

### 7.1 Shell bootstrap

`crates/uninformer-app/src/main.rs`:

```rust
fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--helper") {
        return uninformer_helper::run_daemon();      // no gpui, no window server
    }
    uninformer_ui::run()
}
```

`crates/uninformer-ui/src/lib.rs`:

```rust
pub fn run() -> anyhow::Result<()> {
    // Single instance before any sampler/helper/UI is created.
    let instance = InstanceGuard::acquire_or_activate()?; // flock + per-user Unix socket
    if instance.is_secondary() { return Ok(()); }

    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        component::theme::Theme::change(component::theme::ThemeMode::Dark, None, cx);

        let stores = SamplerSupervisor::start(platform(), SamplerConfig::default())?;
        let windows = WindowManager::new(stores.clone(), cx);
        let tray = uninformer_tray::install(cx, stores.clone(), windows.commands()); // main thread, inside NSApplication.run

        // The landing screen is the process list; no dashboard, no sidebar.
        windows.open_main(cx)?;
        instance.activate_on_message(cx, windows.commands());
    });
    Ok(())
}
```

`Shell` is the main-window root view. It owns:

- `Arc<Stores>` and `Arc<CapabilitySet>`;
- the main tab selection (`Processes`, `Services`, `Network`),
- the process table entity and its delegate state,
- the command palette state,
- the toolbar/search entities,
- the UI tick task.

`WindowManager` (same crate) owns every window handle and is the only place that opens/closes/raises windows:

```rust
pub enum AppWindow { Main, Monitor, Process(ProcessKey) }
pub struct WindowManager {
    handles: RefCell<HashMap<AppWindow, AnyWindowHandle>>,
    stores: Arc<Stores>,
}
impl WindowManager {
    pub fn open_main(&self, cx: &mut App) -> Result<()>;
    pub fn show_monitor(&self, cx: &mut App) -> Result<()>;          // singleton, non-modal
    pub fn show_process(&self, key: ProcessKey, cx: &mut App) -> Result<()>; // one per key, reuse/focus
    pub fn close(&self, window: AppWindow, cx: &mut App);
    pub fn activate(&self, window: AppWindow, cx: &mut App);
}
```

Every window is created with `gpui_kit::open_window`, which wraps the content in `gpui_base::Root`; `Root` supplies dialogs, notifications and focus management. The main window is created first and is the only window created at launch.

### 7.2 Window and layout tree (canonical, process-list-first)

There is **no persistent sidebar**. The main window is the process list; System Monitor and process details are separate windows. The layout specification is mirrored in `01-systeminformer.md` §5. `gpui_component::sidebar` is therefore intentionally unused for app navigation; `gpui_component::tree` is used only inside a module that genuinely needs a hierarchy (for example service dependencies), never as the app shell.

#### Main window (`AppWindow::Main`)

```
WindowOptions: 1120×720 default, min 820×460, title "Unix Informer — <host>"
v_flex
├── compact title strip (30 px; traffic lights; no large custom title)
├── Toolbar (32 px)
│    refresh · pause · find · file/handle finder · System Monitor · options · always-on-top
│    [micro sparkline CPU 96×18] [mem] [disk] [net]        search Input (flex, min 180 px)
├── TabBar (26 px): Processes | Services | Network           (text + count badge, no icons)
├── list header (22 px)
├── process table (flex_1)  ← the primary surface, tree indentation, 20 px rows
├── optional detail peek (180 px, collapsed by default)
└── StatusBar (22 px): CPU · Mem · Free · Procs/Threads/FDs · I/O · selected · interval · helper chip
```

- Tabs use `gpui_component::tab::{TabBar, Tab}` with `.underline()`; `Processes` is always the initial tab. Services/Network are the same TreeNew-equivalent table component with different delegates.
- The toolbar uses text `Button`/`IconButton` with tooltips; the only images are the four micro-sparklines and the search magnifier. No sidebar, no page icons, no decorative cards.
- The process table is `DataTable`/`TableState<ProcessTableDelegate>`; it fills all remaining height. Set `DataTable::new(&state).with_size(component::Size::Size(px(20.))).header_row_height(px(22.))`; column cells use `.paddings(px(2.))` vertical / 4 px horizontal and 11 px font. Row height is configurable 18/22 by swapping the `Size` value; numeric monospaced optional.
- Default process columns: Name (16 px icon + 10 px disclosure + indent), PID, CPU %, Memory, Disk I/O, Network ↓/↑, Threads, User, Status/Signature. All SI columns are in the chooser.
- A bottom detail peek is optional and off by default; when enabled it is 180 px tall and shows sparklines + command line + quick actions. It never replaces the list.
- Closing the main window hides it by default when a tray host exists (tray/monitor keep running); on Linux without a StatusNotifier host it quits. `⌘Q` always quits.

#### System Monitor window (`AppWindow::Monitor`, singleton, non-modal)

```
WindowOptions: 960×600 default, min 760×480, title "System Monitor"
v_flex
├── header 28 px: Overview | CPU | Memory | Disk | Network | GPU | Sensors | Power
│                 [1m] [5m] [15m] [1h]   pause   "Processes"
├── dense grid (2 columns): chart tiles 260×140, 1 px separators, 11 px labels
│    Overview: CPU stacked area · Memory · Disk R/W · Network RX/TX · GPU · Sensors
├── per-core strip (10 px bars) / secondary table (top processes by metric, 10 rows)
└── no status bar; a 20 px footer shows sample latency and "live/scrub"
```

- Opened by `⌘M`, toolbar, Tools menu, or tray menu. Never opened at launch.
- Singleton; `show_monitor` raises/focuses an existing window; closing hides it.
- Charts use `AreaChart`/`LineChart` with `.x_axis(false).grid(false).appear(false).point_count(300)`, a fixed y-domain where meaningful, hover crosshair and scrub. No large hero numbers; values are 11 px labels in the chart header.
- Section tabs switch the grid content; the selected section may expand to a 2×-wide chart. Secondary tables use the same compact row style.

#### Process details window (`AppWindow::Process(key)`, one per process, non-modal)

```
WindowOptions: 980×700 default, min 720×520, title "<name> (<pid>)"
v_flex
├── compact header 30 px: icon · name · pid · user · status glyphs · quick actions
├── TabBar 28 px: General | Performance | Threads | Modules | Handles/Files | Network |
│                 Memory | Environment | Security/Signature | (GPU | Services | Windows | Notes)
├── page content: 2-column property grid (label 140 px, value flex, 22 px rows) or compact table
└── optional footer actions (terminate/suspend/priority/run as/open location/copy)
```

- Double-click (or Enter) on a process row calls `WindowManager::show_process(key)`; an existing window for the same `ProcessKey` is focused, not duplicated.
- The window is a real top-level window, not a sheet/modal; the main list stays interactive.
- Closing releases the detail entity and its subscriptions. If the process exits, the window stays with a “process exited” banner and the last snapshot.
- Performance tab: three 240×100 charts (CPU, memory, disk I/O). Other tabs use compact tables with 20 px rows and a search/export toolbar only.
- Unavailable tabs stay visible but disabled with a lock glyph and a one-line reason.

#### Tray

`uninformer-tray` creates one `NSStatusItem`/SNI item with a dynamic graph icon and optional text. Left click opens the native menu (right click opens the same menu): live CPU/Mem/Net section, “System Monitor…”, “Processes…”, Pause/Resume, Tray display submenu (mode/graph/text/size), Settings, About, Quit. Choosing “System Monitor…” calls `WindowManager::show_monitor`. Update at 1 Hz from the main-thread foreground task; no animation.

### 7.3 Virtualized process table with tree indentation

`gpui_component::table` is the grid: `TableState<D>` + `DataTable`. There is no built-in tree table, so the tree is a **flattened visible-row projection** owned by the delegate:

```rust
pub struct ProcessTableDelegate {
    table: Arc<ProcessTable>,
    visible: Vec<ProcessKey>,              // flattened by expansion set
    expanded: HashSet<ProcessKey>,
    filter: FilterState,
    sort: (ColumnId, SortOrder),
    columns: Vec<Column>,
    selection: HashSet<ProcessKey>,
    history: Arc<HistorySet>,
    caps: Arc<CapabilitySet>,
}
impl TableDelegate for ProcessTableDelegate {
    fn rows_count(&self, _: &App) -> usize { self.visible.len() }
    fn columns_count(&self, _: &App) -> usize { self.columns.len() }
    fn column(&self, ix: usize, _: &App) -> Column { self.columns[ix].clone() }
    fn render_td(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement { ... }
    fn render_tr(&mut self, row: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> { ... }
    fn context_menu(&mut self, row: usize, menu: PopupMenu, ...) -> PopupMenu { self.build_process_menu(row, menu, cx) }
    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> { ... }
    fn row_label(&self, row: usize, _: &App) -> Option<SharedString> { ... }
}
```

Key rules:

- The Name cell renders indent guides (`depth * 12 px`), a disclosure triangle (`IconName::ChevronRight/Down`) with a hitbox that toggles `expanded` and calls `table_state.update(cx, |s, cx| { s.refresh(cx); s.notify(); })`, then icon + name. The delegated `on_click` must not also select the row; use `stop_propagation`.
- Cells with `FieldState::Unavailable` render `—` + lock via a shared `FieldCell` widget; tooltip comes from `UnavailableReason::message()`.
- History columns use a custom `Sparkline` canvas (see §7.5), not a full chart per row.
- On each sampler tick, `Shell` updates `delegate.table` and `delegate.history`, recomputes `visible` only if the expansion/filter/sort or the table generation changed, then `table_state.update(cx, |s, cx| { s.refresh(cx); })`.
- Selection is keyed by `ProcessKey`; after a refresh, map the selected indices back. Double-click (`TableEvent::DoubleClickedRow`) opens a property window for the selected key.
- Sorting: `TableEvent::SelectRow` etc. are for selection; sorting is handled by the delegate's `perform_sort`, which sorts `visible` by the column's cached values. The precomputed `SortKeys` struct per row (CPU, memory, name lowercase, pid, start) avoids allocations during sort.
- Filtering: a normalized `SearchIndex` per row (lowercased name/exe/cmdline/user/label/pid/uid) built when the row is created; predicates (`pid:`, `uid:`, `port:`, `proto:`, `state:`, `signed:`) are parsed once per query.
- Accessibility: implement `cell_label`/`row_label`; `DataTable::accessibility_label("Processes")`; keyboard navigation is provided by the table; `Ctrl+F` focuses the search `Input`.

### 7.4 Details windows (property pages)

Details windows are separate, non-modal top-level windows, one per `ProcessKey`, owned by `WindowManager`:

```rust
gpui_kit::open_window(
    WindowOptions {
        titlebar: Some(TitlebarOptions { title: Some(format!("{} ({})", name, pid).into()), ..Default::default() }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(120.), px(120.)), size(px(980.), px(700.))))),
        ..Default::default()
    },
    cx,
    |window, cx| cx.new(|cx| ProcessProps::new(key, stores.clone(), window, cx)),
)?;
```

`WindowManager::show_process(key)` first looks up `handles[AppWindow::Process(key)]`; if present it activates/raises that window and returns. Only one detail window exists per process key. Closing the window removes the handle and drops the detail subscriptions.

Inside, `TabBar::new("process-props").children([Tab::new().label("General"), ...]).selected_index(i).on_click(...)` switches pages. Tabs are text-only; unavailable tabs are disabled with a lock glyph and a tooltip reason. Each page is an entity that requests its detail slice on activation and renders `Skeleton`/`Loading` until the detail worker responds. Pages that require unavailable capabilities render a `CapabilityNotice` with a fix button, not an empty page. The 2-column property grid uses 140 px labels, 22 px rows, and the same 11.5 px type as the list.

### 7.5 Charts, sparklines and scrub

- Main charts use `gpui_component::chart::{AreaChart, LineChart}`:

```rust
let data: Vec<ChartPoint> = history.range(window).map(|s| ChartPoint { t: s.t, v: s.v }).collect();
AreaChart::new(data)
    .id(("cpu-chart", page_id))
    .x(|p| p.t_label())
    .y(|p| p.v)
    .stroke(cx.theme().chart_1)
    .fill(cx.theme().chart_1.opacity(0.18))
    .y_domain(0., 100.)
    .x_axis(false).grid(false).interactive(true).appear(false)
    .point_count(300)
```

- Stacked CPU (user/system), network (RX/TX) and disk (read/write) use `AreaChart` with two `y` accessors and two fills; memory/pressure use a line + reference line; temperature/power use `LineChart` with a fixed y-domain and a reference line for throttle.
- Per-row sparklines: implement `Sparkline` with `gpui::canvas` and `PathBuilder`; it paints a filled path under a 1 px stroke, uses the row's history ring, and returns early when width/height < 4 px. No `LineChart` per row (allocation and hover cost).
- Scrubbing: a `ScrubController` stores the hovered x position and a paused sample index; charts show a vertical crosshair and a value tooltip; the status bar says `SCRUB 14:03:22`; moving the pointer to the right edge or pressing `End` returns to live. Sampling never stops.
- Tray icon graphs use the same `HistorySeries` but render through `tiny-skia` (see §8).

### 7.6 Status bar, toolbar, command palette

- `StatusBar::new().left(...).right(...)` with configurable item entities; each item renders a label + value + optional mini-sparkline. Items are loaded from settings, matching SI's item catalog.
- Toolbar graph strip is four `Sparkline` widgets bound to `HistorySet`; clicking one calls `WindowManager::show_monitor` with that section selected. Toolbar buttons use `Button::new(...).ghost()` and `Tooltip`; tabs and buttons are text-first.
- Command palette uses `gpui_component::command::{Command, CommandState, CommandItem}`; commands: open main/monitor/details, find process/connection, pause/resume, toggle tray text, open options, install helper, export visible table, toggle theme. Actions are registered once and shared with menus/keybindings.
- Menus: `component::menu::{AppMenuBar, PopupMenu}`, `native_menu` for the macOS application menu; shortcuts use `KeyBinding`/`actions!` from gpui. The app menu includes About, Settings, Services, Hide, Quit. Monitoring pages (Disks, GPU, Sensors, Power) are reachable from the System Monitor’s section switcher; Hardware, Windows, Users, Kernel, Notes, Online Checks and Agent are reachable from Tools. None of them is a sidebar.
- Notifications: `component::notification::{Notification, NotificationType}`; OS notifications via `UNUserNotificationCenter`/D-Bus are a separate path in `uninformer-tray` or `platform` so they work when the window is closed.

### 7.7 Theming

- Default dark theme is defined in `uninformer-ui/src/theme.rs` as a `ThemeConfig`/semantic token override applied with `Theme::change(ThemeMode::Dark, None, cx)` then `Theme::global_mut(cx)`; the same file defines row semantic colors for new/removed/suspended/elevated/unsigned/protected/helper-denied.
- Light theme is supported for accessibility; “follow system” uses `Theme::sync_system_appearance`.
- Row striping, selection, focus ring, border and muted text all come from theme tokens; no hard-coded colors in pages.
- Graph colors are stable across themes (series palette), but fills use `opacity` so dark/light both read correctly.
- Reduced motion: charts call `.appear(false)`; no animated transitions beyond gpui defaults; respect `cx.reduce_motion()` if available.

### 7.8 Keyboard map

| Key | Action |
|---|---|
| ↑/↓, PgUp/PgDn, Home/End | Move selection in the active table |
| ←/→ | Collapse/expand selected tree row |
| Enter | Open details for the selected process |
| Space | Pause/resume live sampling |
| ⌘F / Ctrl+F | Focus search in the active list |
| ⇧⌘F | Find file/handle owner |
| ⌘M | Show/hide System Monitor |
| ⌘0 | Show/activate the main process list |
| ⌘1 / ⌘2 / ⌘3 | Main tabs: Processes / Services / Network |
| ⌘K | Command palette |
| ⌘R | Refresh now |
| ⌘, | Settings |
| Delete | Terminate (confirmation) |
| Esc | Clear search / close transient panel |
| Tab / Shift-Tab | Move focus (search ↔ table ↔ status) |
| ⌘W | Close the focused window (main hides; details closes) |
| ⌘Q | Quit the app and the sampler |

### 7.9 gpui-kit component map (exact usage)

| Surface | gpui-kit API | File |
|---|---|---|
| App entry, platform, init | `gpui_kit::application().run`, `gpui_kit::init(cx)` | `uninformer-app/src/main.rs`, `uninformer-ui/src/lib.rs` |
| Main window | `gpui_kit::open_window(WindowOptions { titlebar: Some(TitlebarOptions { appears_transparent: true, .. }), window_bounds: ..., .. }, cx, build)`; content root `Shell` implements `Render` | `uninformer-ui/src/shell.rs` |
| Root overlays/dialogs | `gpui_base::Root` (installed by `open_window`), `component::dialog`, `component::notification` | `shell.rs`, `uninformer-ui/src/dialogs.rs` |
| Main tabs | `component::tab::{TabBar, Tab}` with `.underline()`, `.selected_index()`, `.on_click()` | `uninformer-ui/src/shell.rs` |
| Toolbar | `component::button::{Button, IconButton}`, `component::tooltip::Tooltip`, `component::input::{Input, InputState}` | `uninformer-ui/src/toolbar.rs` |
| Process grid | `component::table::{DataTable, TableState, TableDelegate, Column, ColumnSort, TableEvent}`; `DataTable::new(&state).with_size(Size::Size(px(20.))).header_row_height(px(22.))` | `uninformer-ui/src/process/table.rs` |
| Tree disclosure | custom hitbox in `render_td` + `IconName::ChevronRight/Down` (no tree-table component) | `uninformer-ui/src/process/table.rs` |
| Status bar | `component::status_bar::StatusBar` (`.left()`, `.right()`, `.child()`) | `uninformer-ui/src/status.rs` |
| Monitor window | `open_window` + `TabBar` section switcher + `component::chart::{AreaChart, LineChart}` in a 2-column `grid_layout`/`h_flex`/`v_flex` | `uninformer-ui/src/pages/monitor.rs` |
| Monitor micro-charts | `gpui::canvas` + `PathBuilder` (`Sparkline`) for per-core/top-process strips | `uninformer-ui/src/widgets/sparkline.rs` |
| Details window | `open_window` per `ProcessKey`, `TabBar`, 2-column property grid (`v_flex`/`h_flex`), compact `DataTable` for list tabs | `uninformer-ui/src/process/props/*.rs` |
| Context menus | `component::menu::{PopupMenu, ContextMenuExt}`; destructive items via `PopupMenuItem` with danger color | `uninformer-ui/src/menus.rs` |
| Command palette | `component::command::{Command, CommandState, CommandItem}` | `uninformer-ui/src/commands.rs` |
| Theme | `component::theme::{Theme, ThemeMode}`, `Theme::change(ThemeMode::Dark, None, cx)`, `Theme::global_mut(cx)` | `uninformer-ui/src/theme.rs` |
| Tray | `tray-icon 0.27` (`TrayIconBuilder`, `Icon::from_rgba`, `TrayIconEvent`) on macOS; `ksni 0.3.8` on Linux; `tiny-skia` raster | `uninformer-tray/src/{macos,linux,raster}.rs` |
| Window activation/policy | `gpui::App::activate`, `WindowHandle::activate_window`, `App::set_activation_policy(ActivationPolicy::Accessory)` | `uninformer-ui/src/window_manager.rs` |
| Tests | `#[gpui_kit::test]`, `gpui_kit::test` helpers | `uninformer-ui/tests/*.rs` |

Monitor window options: `960×600` (`WindowBounds::Windowed`), title “System Monitor”, non-modal, `window_min_size` 760×480; `WindowManager` stores its `AnyWindowHandle` and calls `activate_window` on repeat opens. Details window options: `980×700`, min 720×520, one per `ProcessKey`; `WindowManager` is the only creator. The main window is `1120×720`, min 820×460, created once at launch.

---

## 8. Tray architecture (`uninformer-tray`)

### 8.1 Shared model

```rust
pub struct TrayModel {
    pub mode: TrayMode,             // CpuHistory, CpuText, Memory, Disk, Network, Gpu, Temperature, Static
    pub show_text: bool,
    pub size: TraySize,             // Compact 22×22, Normal 32×18, Wide 44×22
    pub palette: TrayPalette,
    pub visible: bool,
    pub last: Arc<TrayFrame>,       // small snapshot: label + series + state
}
pub struct TrayFrame { pub title: String, pub tooltip: String, pub series: [(f32, Rgba); 2], pub text: String }
```

A 1 Hz task in `Shell` builds `TrayFrame` from `HistorySet`/`CapabilitySet` and hands it to the platform backend via a main-thread command channel. No syscalls; only formatted data.

### 8.2 macOS backend

- Use `tray-icon 0.27` (it creates `NSStatusBar.systemStatusBar().statusItemWithLength(NSVariableStatusItemLength)`), created **inside** the `gpui_kit::application().run` callback, which is inside `[NSApplication run]` (verified in `04-platform-recon.md`).
- Keep the `TrayIcon` in `Shell` or a main-thread `Rc<RefCell<Option<TrayIcon>>>`; dropping it removes the item.
- Left click opens the native menu (`with_menu_on_left_click(true)`), matching the canonical tray behavior; right click opens the same menu. The menu starts with live CPU/Mem/Net values, then “System Monitor…”, “Processes…”, Pause/Resume, Tray display, Settings, About, Quit. Choosing “System Monitor…” calls `WindowManager::show_monitor`.
- Dynamic icon: `tiny-skia::Pixmap` (RGBA, premultiplied) → `tray_icon::Icon::from_rgba(bytes, w, h)` → `tray.set_icon(Some(icon))`. Title: `tray.set_title(Some(format!("CPU {pct}%")))`; tooltip via `set_tooltip`.
- Menu: `tray_icon::menu::{Menu, MenuItem, CheckMenuItem, PredefinedMenuItem}`; callbacks send `TrayCommand` into an `async_channel` consumed by the GPUI foreground task (open monitor, open main, pause, set tray mode, settings, quit). Menu updates (checkmarks) happen on the main thread only.
- Icon rendering at 2× (44×22 points → 88×44 px) with `tiny-skia`; the graph uses the same two-series palette as the toolbar; text variants draw a short label (`CPU 42%`) via `tiny-skia`’s text? `tiny-skia` has no text; use `cosmic-text`/`fontdb` to rasterize text into the pixmap, or use `NSStatusItem.button.title` for text and keep the icon graphic-only. Decision: **icon = graph only; text = button title**, which is SI-like (icon plus text variants) and avoids font rasterization. For the “text only” mode, set a 1×1 transparent icon and use `title`.
- The taskbar/Dock overlay equivalent: macOS has no API for a Dock overlay graph; this is documented as not applicable (the tray carries it). No fake feature.
- Menu bar-only mode: `App::set_activation_policy(ActivationPolicy::Accessory)` when the user chooses “Menu bar only”; switch back to `Regular` before showing the main window.

### 8.3 Linux backend

- `ksni 0.3.8` implements `org.kde.StatusNotifierItem` over D-Bus in-process. No GTK, no libappindicator.
- `Tray::icon_pixmap` accepts ARGB32 pixmaps; reuse the same `tiny-skia` raster (convert premultiplied RGBA → ARGB32). `title` shows the text next to the icon; `tooltip` carries the rich text.
- Menu: `ksni::menu::{MenuItem, StandardItem, CheckmarkItem, SubMenu}`; callbacks send `TrayCommand` to the UI channel.
- Capability probe: check `org.kde.StatusNotifierWatcher` on the session bus. If absent, no tray item is created; Settings → Tray shows “No StatusNotifier host is running; install/enable an AppIndicator host”, and the app remains fully usable. This is an environment limitation, not a hidden failure.
- Only one tray item by default (the SI “multiple icons” model is a Windows shell idiom); the mode menu switches CPU/memory/disk/network/GPU/temperature. Optionally allow up to 3 items via `ksni::TrayService::spawn` per item if the host supports it; the model supports it, the default is one.

### 8.4 Raster pipeline

`uninformer-tray/src/raster.rs`:

```rust
pub fn render(frame: &TrayFrame, size: TraySize, scale: f32) -> Pixmap {
    let (w, h) = size.pixels(scale);
    let mut pixmap = Pixmap::new(w, h).unwrap();
    pixmap.fill(Color::TRANSPARENT);
    let mut paint = Paint::default();
    paint.set_color(series_color(0));
    let mut pb = PathBuilder::new();
    // area path for series 0, clipped to the icon rect, bottom-up
    // optional second series path with the second color
    pixmap.fill_path(&pb.finish().unwrap(), &paint, FillRule::Winding, Transform::identity(), None);
    pixmap
}
```

The raster is a pure function tested with golden hashes; no AppKit/D-Bus in the test path.

---

## 9. IPC and helper (`uninformer-ipc`, `uninformer-helper`)

The full privilege model is in `02-feasibility.md` §3–4. Architecture-level commitments:

- `uninformer-ipc` owns `Message`, `Op`, `CapabilitySet`, framing, versioning, and both transports:
  - `xpc.rs` (macOS): libxpc listener/client; `xpc_connection_set_peer_code_signing_requirement` on the listener; `postcard` body in an `xpc_dictionary` data value.
  - `unix.rs` (Linux): `UnixListener` with `SO_PEERCRED`, length-prefixed `postcard`, `/proc/<pid>/exe` verification, polkit for mutating ops.
- `uninformer-helper` owns the daemon loop and ops; it depends on `uninformer-platform-macos`/`linux` only for low-level FFI wrappers, not on UI.
- The helper is compiled into the same binary but behind a `helper` module; `--helper` initializes tracing/audit and never touches `gpui`.
- `HelperClient` implements `CapabilitySet` handshake and typed methods; `ActionService` chooses direct vs helper per action and capability.
- Tests use an in-memory transport and a fake `HelperClient`; the real transports get integration tests on CI.

---

## 10. Persistence (`uninformer-persist`)

| Data | File | Format |
|---|---|---|
| App settings (intervals, theme, tray, columns, filters, page state, privacy) | `~/Library/Application Support/io.uninformer/config.toml` / `$XDG_CONFIG_HOME/uninformer/config.toml` | TOML via `serde` |
| Highlight/notification rules | `.../rules.toml` | TOML; validation on load, unknown fields rejected with a UI error |
| Notes | `.../notes.sqlite` | SQLite (`rusqlite`, bundled), FTS5 optional; keyed by executable identity (path + cdhash / path + inode) and by process key |
| Window geometry / main-tab state / column widths / monitor section | `.../layout.json` | JSON, atomic write (temp + rename), versioned |
| Helper audit (read-only UI) | helper-owned; UI reads `/var/log/uninformer/helper.jsonl` with permission check | JSONL |
| Exports | user-selected path | CSV/JSON; no background writes |

Atomic writes use `tempfile` in the same directory + `rename`. Corrupt config falls back to defaults and surfaces a single notification with the parse error; it never blocks startup.

Settings are versioned (`schema = 1`); migrations are explicit functions, tested with fixtures. No settings are stored in the helper; the helper has only its installed identity and audit state.

---

## 11. Build order checklist (all items are release blockers)

The order is dependency-driven. Every feature in `01`/`02` appears below; there is no later bucket.

| Step | Build | Files | Acceptance |
|---|---|---|---|
| 0 | Workspace, model, capability, history, rule engine, formatting | `Cargo.toml`, `clippy.toml`, `deny.toml`, `uninformer-model/src/*` | `cargo test -p uninformer-model`; `FieldState` never renders zero for unknown; history ring/downsample tests; rule predicate tests |
| 1 | macOS platform core: processes, system, users, signature, file→process, launchd listing, kext listing | `platform-macos/src/{proc,sys,users,security,launchd,io}.rs`, `ffi/*` | Golden fixtures from this host; 1,000-process snapshot < 20 ms; launch_msg 560 jobs test; no privileged calls |
| 2 | Linux platform core: procfs, system, users, modules list, hardware read | `platform-linux/src/{proc,sys,users,module,hardware}.rs` | Fixtures from a Linux CI container/host; hidepid/no-permission states; no CLI |
| 3 | Sampler supervisor, stores, ticks, history, detail/action workers, capability probe | `uninformer-sampler/src/*`, `uninformer-platform/src/*` | Sampling at 1 Hz with bounded memory; UI never blocks; drop counter; staleness tests |
| 4 | UI shell: single-instance guard, window manager, main process-list window, tabs, compact toolbar, status bar, search, theme, command palette, table infrastructure | `uninformer-ui/src/{app,shell,window_manager,instance,toolbar,status,search,theme,commands}.rs`, `widgets/*` | Main window is the process list (no sidebar); 20 px rows; single instance activates existing window; table virtualizes 100k rows; keyboard/accessibility smoke via `#[gpui_kit::test]` |
| 5 | Processes page: columns, tree flattening, selection, sorting/filtering, sparkline cells, context menu, mini info; monitor popup | `uninformer-ui/src/pages/processes.rs`, `process/{table,columns,tree,actions,mini_info}.rs`, `pages/monitor.rs`, `widgets/chart.rs`; `uninformer-modules/src/processes.rs` | Tree expand/collapse survives refresh; PID reuse selection; unavailable cells show lock; 60 Hz scroll; ⌘M opens the dense monitor (not the landing screen); charts 260×140 |
| 6 | Details windows: General, Performance, Threads, Modules, Handles/Files, Network, Memory, Environment, Security/Signature; one per process, reused/focused | `uninformer-ui/src/process/props/*.rs`, `window_manager.rs`, `uninformer-modules/src/processes.rs` | Double-click opens a non-modal window; second double-click focuses it; each page loads independently; loading/unavailable states; no UI-thread syscalls |
| 7 | Services (launchd + systemd): list, columns, details tabs, actions | `platform-macos/src/launchd.rs`, `platform-linux/src/service.rs`, `modules/services.rs`, `pages/services.rs` | Listing matches `launchctl`/systemd truth; user-domain actions work; system domain requires helper with clear reason |
| 8 | Network: flows, per-process rates, interfaces, routes/DNS, connection table, network tools | `platform-macos/src/{net,netstats}.rs`, `platform-linux/src/{net,net_ebpf}.rs`, `modules/{network,network_tools}.rs`, `pages/network.rs` | Flows match OS truth; rates only when measured; private-API fallback test; DNS/GeoIP timeouts |
| 9 | Disks: volumes, counters, per-process disk I/O, SMART slow lane, mount/eject | `platform-macos/src/{disk,smart}.rs`, `platform-linux/src/{disk,smart}.rs`, `modules/disks.rs`, `pages/disks.rs` | Capacity/mount correctness; SMART absent shows `DeviceNotSupported`; eject confirmation/helper |
| 10 | Compute/hardware: GPU, NPU, sensors, power/battery, devices, kernel, firmware, system info | `platform-*/src/{gpu,npu,sensors,power,hardware,io,module,firmware}.rs`, `modules/*`, `pages/*` | Per-device probes; no SMC on this host → sensors unavailable; GPU utilization read; hardware tree; kext/module list |
| 11 | Windows explorer + users/sessions | `platform-macos/src/windows.rs`, `platform-linux/src/windows_{x11,wayland}.rs`, `modules/{windows,users}.rs` | TCC/AX states; X11 full; Wayland protocol probe; window actions confirm |
| 12 | Notes, security/signature, find-file, online checks, updater, agent/MCP, managed runtime substitute | `modules/{notes,security,files,online_checks,updater,agent,managed_runtime}.rs`, `uninformer-persist/src/*` | SQLite notes; hash-only online default; signed update verification; MCP read-only defaults; DotNetTools marked not parity |
| 13 | Notifications, rules editor, highlighting, settings, tray model + macOS/Linux backends | `modules/notifications.rs`, `ui/widgets/{rule_editor,capability}.rs`, `ui/pages/settings.rs`, `uninformer-tray/*` | Dynamic tray icon/text at 1 Hz; rule preview; TCC/helper install flows; SNI absence handled |
| 14 | Helper: XPC/launchd daemon, Linux socket/systemd/polkit, typed ops, audit, capability handshake | `uninformer-helper/src/*`, `uninformer-ipc/src/*`, `packaging/macos/*`, `packaging/linux/*` | Peer-code-signing rejection test; helper absent fallback; task-port/memory/dump/threads/kill/priority/SMC/SMART/BPF/PKTAP/ES/launchd/kext/device/update ops; audit log; idle exit |
| 15 | Packaging, signing, notarization, CI, performance budgets, fuzzing, no-CLI canary | `xtask/*`, `packaging/*`, `.github/workflows/*`, `tests/no_cli.rs` | `.app` launches; helper registers; notarization/stapling; deb/rpm; `PATH` canary never fires; fuzz targets; budgets met |

Feature coverage check (explicit):

- Process list/tree/columns/properties/actions/highlight/search/mini-info: steps 0,3,5,6,13.
- Services/launchd/systemd/drivers/kexts: steps 1,2,7,10,14.
- Network/connections/rates/interfaces/tools/capture: steps 3,8,14.
- Disks/SMART/IO, GPU/NPU/sensors/power/battery/hardware/firmware: steps 1,2,9,10,14.
- Windows/users/sessions/notes/security/files/online/updater/agent/managed: steps 1,2,11,12,14.
- Tray/charts/status/toolbar/notifications/rules/settings: steps 4,13.
- Helper/entitlements/TCC/fallbacks: steps 3,14,15.
- No CLI/no DLL: steps 0,15 and every step’s acceptance.

Feature → file map (the implementation owner for each row; tests live beside the file):

| Feature family | Primary files |
|---|---|
| Process enumeration/identity/tree/columns | `uninformer-platform-macos/src/proc.rs`, `uninformer-platform-linux/src/proc.rs`, `uninformer-sampler/src/process_store.rs`, `uninformer-ui/src/process/{table,columns,tree}.rs` |
| Process actions (kill/suspend/resume/restart/priority/QoS/I-O/affinity tags) | `uninformer-platform-*/src/action.rs`, `uninformer-helper/src/ops/{signal,priority}.rs`, `uninformer-ui/src/process/actions.rs` |
| Process details: threads/modules/memory/handles/ports/env/security | `uninformer-platform-*/src/detail.rs`, `uninformer-sampler/src/detail.rs`, `uninformer-ui/src/process/props/*.rs` |
| Process dump / memory read-write | `uninformer-helper/src/ops/{memory,dump}.rs`, `uninformer-ui/src/process/props/memory.rs` |
| Highlight/search/rules/mini-info | `uninformer-model/src/rule.rs`, `uninformer-ui/src/{search,menus}.rs`, `uninformer-ui/src/process/mini_info.rs` |
| Services (launchd/systemd) | `uninformer-platform-macos/src/launchd.rs`, `uninformer-platform-linux/src/service.rs`, `uninformer-modules/src/services.rs`, `uninformer-ui/src/pages/services.rs` |
| Drivers/kexts/modules | `uninformer-platform-macos/src/io.rs` (`KextManagerCopyLoadedKextInfo`), `uninformer-platform-linux/src/module.rs`, `uninformer-helper/src/ops/kext.rs` |
| Network flows/rates/interfaces/routes/DNS | `uninformer-platform-macos/src/{net,netstats}.rs`, `uninformer-platform-linux/src/{net,net_ebpf}.rs`, `uninformer-sampler/src/network_store.rs`, `uninformer-ui/src/pages/network.rs` |
| Network tools (ping/traceroute/whois/GeoIP) | `uninformer-modules/src/network_tools.rs`, `uninformer-platform-*/src/net_tools.rs` |
| Packet capture/DPI | `uninformer-helper/src/ops/capture.rs`, `uninformer-modules/src/capture.rs`, `uninformer-ui/src/pages/capture.rs` |
| Disks/volumes/I-O/SMART | `uninformer-platform-macos/src/{disk,smart}.rs`, `uninformer-platform-linux/src/{disk,smart}.rs`, `uninformer-modules/src/disks.rs`, `uninformer-ui/src/pages/disks.rs` |
| GPU/NPU | `uninformer-platform-macos/src/{gpu,ioreport}.rs`, `uninformer-platform-linux/src/gpu.rs`, `uninformer-modules/src/{gpu,npu}.rs` |
| Sensors/fans | `uninformer-platform-macos/src/{smc,sensors}.rs`, `uninformer-platform-linux/src/sensor.rs`, `uninformer-modules/src/sensors.rs` |
| Battery/power | `uninformer-platform-macos/src/power.rs`, `uninformer-platform-linux/src/power.rs`, `uninformer-modules/src/power.rs` |
| Hardware/devices/firmware/ACPI/TPM | `uninformer-platform-macos/src/io.rs`, `uninformer-platform-linux/src/hardware.rs`, `uninformer-modules/src/{hardware,firmware}.rs` |
| Windows (CG/AX, X11/Wayland) | `uninformer-platform-macos/src/windows.rs`, `uninformer-platform-linux/src/windows_{x11,wayland}.rs`, `uninformer-modules/src/windows.rs` |
| Users/sessions/audit | `uninformer-platform-*/src/users.rs`, `uninformer-helper/src/ops/audit.rs`, `uninformer-modules/src/users.rs` |
| Code signing/signature columns | `uninformer-platform-macos/src/security.rs`, `uninformer-platform-linux/src/security.rs`, `uninformer-modules/src/security.rs` |
| File → process / open files | `uninformer-platform-macos/src/proc.rs` (`proc_listpidspath`), `uninformer-platform-linux/src/proc.rs`, `uninformer-modules/src/files.rs` |
| Notes | `uninformer-persist/src/notes.rs`, `uninformer-modules/src/notes.rs`, `uninformer-ui/src/pages/notes.rs` |
| Notifications/rules/log | `uninformer-model/src/event.rs`, `uninformer-modules/src/notifications.rs`, `uninformer-ui/src/widgets/rule_editor.rs` |
| Online checks | `uninformer-modules/src/online_checks.rs` (ureq + rustls) |
| Updater | `uninformer-modules/src/updater.rs`, `uninformer-helper/src/ops/update.rs`, `xtask` signing key |
| Agent/MCP | `uninformer-modules/src/agent.rs` (JSON-RPC, loopback/stdio) |
| Managed runtime substitute | `uninformer-modules/src/managed_runtime.rs` (EventPipe read-only, optional) |
| Tray (macOS/Linux) | `uninformer-tray/src/{model,raster,macos,linux}.rs` |
| Toolbar/status/monitor charts | `uninformer-ui/src/{toolbar,status}.rs`, `uninformer-ui/src/pages/monitor.rs`, `uninformer-ui/src/widgets/{chart,sparkline}.rs` |
| Main shell/tabs/window manager/single instance | `uninformer-ui/src/{shell,window_manager,instance}.rs`, `uninformer-app/src/main.rs` |
| Settings/columns/theme | `uninformer-persist/src/{settings,rules,layout}.rs`, `uninformer-ui/src/{theme,commands}.rs` |
| IPC/helper | `uninformer-ipc/src/*`, `uninformer-helper/src/*`, `packaging/macos/*`, `packaging/linux/*` |
| Capability probes/fallbacks | `uninformer-platform/src/probe.rs`, `uninformer-platform-*/src/probe.rs`, `uninformer-ui/src/widgets/capability.rs` |

---

## 12. Verification plan

### 12.1 Unit and fixture tests

- Parsers: sysctl buffers (`kinfo_proc`, `KERN_PROCARGS2`, `pcblist_n`), netlink messages, launchd `launch_data` trees, plists, NVMe SMART structs, hwmon/sysfs, IOKit property dictionaries, X11/Wayland events.
- Golden fixtures are captured raw buffers/dictionaries, checked into `tests/fixtures/<platform>/`; tests decode without privileges. Capture scripts are research tools only, not shipped/runtime.
- History: ring wrap, downsampling, scrub indexing, gap/stale handling.
- Rules: predicate evaluation, priority/override, default colors, serialization round-trip, invalid rule rejection.
- Formatting: bytes/rates/percent/time, negative/NaN, unavailable reasons, human names.

### 12.2 Integration tests

- Sampler with a fake `Platform` producing deterministic snapshots: tick ordering, generation monotonicity, drop behavior, PID reuse, detail cancellation, stale transitions.
- Helper protocol with in-memory transport: every `Op` round-trip, malformed frames, size limits, deadline expiry, cancel, capability gating.
- macOS: XPC peer requirement accepts a correctly signed test app and rejects an unsigned helper client (CI with ad-hoc signatures; production uses Developer ID).
- Linux: UDS peer credential check, executable-hash mismatch rejection, polkit denial path (mock authority).
- No-CLI canary: run the app with a temporary `PATH` containing a script that writes a marker; exercise all pages and actions that do not need helper; marker must not exist. The helper is tested separately with a canary for `execve` outside `spawn.rs`.

### 12.3 UI tests (`gpui-kit` test-support)

- `#[gpui_kit::test]` render the main window with a 10,000-row fixture; assert the process table is the only landing surface (no sidebar), only the visible range is painted, 20 px rows, sorting/selection by `ProcessKey`, expand/collapse updates visible rows, search filters, unavailable cells render the lock state.
- Window manager: double-click opens one details window per `ProcessKey`; a second double-click focuses the same handle instead of creating a new window; closing releases it; `⌘M` opens exactly one monitor window; the monitor does not appear at launch.
- Single instance: start a second instance against a held lock/socket; assert it exits and sends an activate command, with no second sampler or helper client.
- Details: each page renders loading then value/unavailable; tab switching does not leak tasks; unavailable tabs remain visible and disabled with a reason.
- Tray: menu contains System Monitor/Processes/Pause/Tray display/Settings/Quit; selecting System Monitor calls the manager; raster golden PNG/hash for each mode/size; no AppKit/D-Bus in the raster test.
- Accessibility: `cell_label`/`row_label` present for every column and row; disclosure triangle has an accessible label.

### 12.4 Performance budgets

| Budget | Target |
|---|---|
| Process snapshot (1,500 procs) | < 20 ms p95 |
| System snapshot | < 3 ms |
| Network snapshot (2,000 flows) | < 15 ms |
| UI frame during 1 Hz updates | < 8 ms p95 |
| Scroll (10k rows) | 60 fps |
| Idle CPU (window hidden, tray only) | < 0.5% of one core |
| Memory (1,500 procs + 5 min history) | < 250 MB RSS |
| Helper idle | exits after 300 s; 0% CPU when idle |
| Startup to first process table | < 400 ms after window creation |

Benchmarks live in `benches/` and run on CI with thresholds; regressions fail.

### 12.5 Security tests

- Fuzz `postcard` decode, plist/launch_data, netlink, PCAP, and SMART structs.
- Helper rejects: wrong protocol, oversized frame, unknown op, peer outside requirement, root-owned peer, missing entitlement, canceled deadline.
- Update signature verification rejects tampered manifest/payload and rollback.
- Online-check module never uploads without explicit confirmation (test with a mock HTTP server).

---

## 13. Packaging and distribution

### 13.1 macOS

- `xtask bundle-macos` builds release, creates `Unix Informer.app` with `Info.plist`, `Contents/MacOS/uninformer`, `Contents/Library/LaunchDaemons/io.uninformer.helper.plist`, icons, and localizations.
- Sign with Developer ID Application, hardened runtime; sign the helper (same binary) with the debugger entitlement and optional ES entitlement.
- Notarize with `notarytool` and staple; build-time only, never at runtime.
- DMG installer; first launch explains helper installation and TCC; no silent privileged install.
- Minimum macOS: 13 (SMAppService daemon APIs); tested on 27.3. Older versions run in limited mode? No: the deployment target is macOS 13; versions below are unsupported, stated in `Info.plist`/docs, not a feature deferral.

### 13.2 Linux

- `.deb`/`.rpm` packages with `/usr/bin/uninformer`, systemd socket/service units, polkit policy, `uninformer` group, desktop file, icons, man page.
- AppImage: user-space only; helper not installed; app runs limited and says why.
- Flatpak: sandbox blocks system-wide monitoring; explicitly limited mode with an explanation; not the recommended distribution.
- Test matrix: Ubuntu/Fedora/Debian with systemd; KDE and GNOME (AppIndicator extension) for tray; X11 and Wayland; x86_64 and aarch64.

### 13.3 CI

- macOS arm64 + x86_64 (cross-compile or runners), Linux x86_64 + aarch64.
- `cargo fmt --check`, `clippy -D warnings` (including `disallowed_methods`), `cargo test`, `cargo deny check`, `xtask lint-no-cli`, `xtask check-budgets`, UI tests with `test-support`, packaging smoke.
- Fixture capture jobs are separate and manual; CI never requires root or TCC.

---

## 14. Risks and mitigations

| Risk | Mitigation |
|---|---|
| `gpui-kit` 0.11 is a fast-moving facade over `gpui-pre 0.3.14` | Pin exact versions in `Cargo.lock` and workspace; wrap component usage behind `uninformer-ui/src/widgets` adapters; upgrade in a dedicated PR with UI tests |
| `tray-icon 0.27` MSRV 1.92 | Pin toolchain; CI checks MSRV; macOS target-only dependency avoids Linux GTK/libappindicator |
| Private APIs (IOReport, NetworkStatistics, IOHID, SMC) change | Isolate in `ffi/` modules, weak-link, runtime symbol checks, capability reasons; public fallbacks (pcblist, libproc, IOKit properties) always compiled |
| SIP blocks task ports for Apple binaries | `SipProtected` field state; user-level data remains; no attempt to bypass |
| ES entitlement unavailable | `NotEntitled` capability; kqueue/polling fallback; UI copy explains fidelity loss |
| No AppleSMC on some Apple Silicon models | capability probe + `DeviceNotSupported`; IOReport/IOHID used where present; no fake sensors |
| launchd `launch_msg` deprecation | One-file isolation; plist/PID fallback; verified working on macOS 27.3 |
| Linux diversity (systemd/OpenRC, X11/Wayland, eBPF permissions) | capability probe per subsystem; systemd primary; OpenRC listing-only; X11 full, Wayland protocol-dependent; eBPF optional with proc fallback |
| Helper installation friction | Clear onboarding, capability-driven UI, app fully usable without helper, no repeated nags |
| Memory/CPU cost with many processes | Immutable snapshots + Arc reuse, visible-row history only, 4 Hz UI coalescing, budgets in CI |
| No-CLI rule erosion | lint + canary + review checklist; `Command` is a compile error via clippy |
| Accessibility/table tree hit targets | dedicated disclosure hitbox; `cell_label`/`row_label`; keyboard tests |
| Tray SNI absence on Linux | explicit detection and explanation; no fake tray; window remains primary |

---

## 15. Decisions recorded (ADR-style)

1. **Process list first; no sidebar.** The main window is the process tree/list with a compact top tab strip (Processes/Services/Network), matching System Informer’s built-in pages. The System Monitor is a separate popup/window opened on demand; process details are separate non-modal windows. This supersedes the earlier sidebar draft.
2. **`tray-icon` on macOS, `ksni` on Linux.** Verified main-thread NSStatusItem via gpui; avoids GTK/libappindicator on Linux and keeps the tray in-process. No tray helper process.
3. **Static module slice, no plugin ABI.** Compile-time modules, explicit registry, no `libloading`/`dlopen`.
4. **Immutable snapshots + ArcSwap + threads.** No async runtime in samplers; UI coalesces at 4 Hz; no locks on the UI read path.
5. **`FieldState` everywhere.** Unavailable data is explicit and actionable; no zero/fake fallbacks.
6. **XPC + peer code-signing requirement on macOS; UDS + peer creds + executable hash + polkit on Linux.** Typed ops only; no shell/path escape.
7. **Private APIs only where no public equivalent exists, always with a compiled fallback and a visible capability reason.** This applies to NetworkStatistics, IOReport, IOHID sensors, and SMC.
8. **No kext, no system extension required.** EndpointSecurity is optional; the app never asks the user to disable SIP or reduce boot security. Kext load/unload is an explicit user action that reports platform restrictions.
9. **All green features work with no helper.** The helper improves fidelity and enables destructive/privileged actions; it is never a prerequisite for the process list, system charts, connections, disks, or tray.
