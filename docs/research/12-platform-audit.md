# 12 — Platform capability and one-shot audit

Date: 2026-11-30
Snapshot: `9367ad5` (`perf: gate signatures, 5s process cadence, slow domains`), clean tree.
Scope: audit the `Platform` boundary, capability model, sampler cadence, and one-shot
(detail/action) paths on macOS and Linux. No app code is changed by this document.
Read-only checks at the snapshot: `cargo check -p uninformer-ui` passed with 14 warnings;
`cargo test -p uninformer-sampler -p uninformer-platform --lib` passed (5 tests).

Audit limits: this workstation is macOS. macOS behaviour was reviewed against the code and the
probes in `04`/`06`/`11`; Linux behaviour is a static review of `crates/uninformer-platform-linux`
and `crates/uninformer-helper/src/service_linux.rs`. No Linux runtime probe or cross-target build
was run, so Linux-specific defects (D-Bus service actions, `/proc` scan cost, cgroup parsing) are
code-evidenced but not observed on a Linux host.

Line numbers are from the snapshot above. They will drift; symbol names and file paths are the
stable citation. This document distinguishes **defects** (wrong or missing behaviour with a
user-visible consequence) from **design smells** (maintainability, not current breakage).

Companion documents: `03-architecture.md` (intended model), `04-platform-recon.md` (native API
inventory), `06-collector-probe.md` (measured collector behaviour), `09-core-topology.md`
(P/E cores), `10-column-catalog.md` (SI columns), `11-vitals.md` (SMC/SMART/power reference).

---

## 0. Verdict

| Question | Answer | Severity |
|---|---|---|
| Is the capability model complete and discoverable? | No. `CapabilitySet` is five booleans with no per-source state or reasons, probed once at startup, and not used to gate UI or actions. The helper has a good per-op/per-source model, but it is a second, disconnected model. | P1 |
| Can unknown/new sources be added without touching the core? | No. `Platform` is a closed trait with one method per domain; adding a domain edits the trait, both platforms, the sampler, `Stores`, and the UI. The static module registry described in `03` does not exist. | P1 |
| Are fallback chains real? | Partly. The helper probes real per-source alternatives; the platform layer hardcodes `SourceStatus` values and does not attempt the listed fallbacks. | P1 |
| Are privileged/helper paths modeled? | No. `Platform` has no helper or action service. The sampler owns a five-method `HelperOps`; the helper wire protocol exposes ES, capture, launchd properties/plists, NVMe logs, SMC enumerate and IOReport, but the app cannot call them. | P1 |
| Are unavailable reasons precise? | No. `FieldState` carries a free-form `String`; there is no `UnavailableReason` enum and no `Loading` state. Some reasons are actively wrong (for example "requires helper" for SIP-protected processes). | P2 |
| Is the sampler over-honored? | Yes. Details, SMART, helper process fallback, and Linux socket/inode scans are periodic and repeated far beyond their useful lifetime. There is no fresh-now API. | P1 |
| Are one-shot capabilities basically absent? | They exist only for process details and process actions, and both are miswired. SMART, service properties/actions, window inspection, per-key sensors, connection lookup, file→process, ES, capture and hardware/users are snapshot-only or absent. | P1 |

Top five defects:

1. **P0 — `process_details` runs synchronously on the UI thread.** Opening a details window calls
   `platform.process_details(key)` inline (`crates/uninformer-ui/src/lib.rs:1272-1288`), which walks
   regions, FDs, environment and signature on macOS (`crates/uninformer-platform-macos/src/lib.rs:2836`)
   and maps/FDs/threads/sockets on Linux (`crates/uninformer-platform-linux/src/linux.rs:2830`).
   The UI freezes for the duration, contradicting the boundary comment at
   `crates/uninformer-platform/src/lib.rs:53-58`.
2. **P0 — helper calls reconnect per operation with a 30 s timeout.** `call()` opens a fresh
   connection for every helper op (`crates/uninformer-app/src/helper.rs:91-94`), and the client
   timeout is 30 s (`crates/uninformer-ipc/src/lib.rs:23`). The process sampler invokes
   `task_info` for every CPU-unavailable row (`crates/uninformer-sampler/src/lib.rs:74-103`);
   the disk sampler invokes SMART every disk tick (`:507`, `:122-137`); details invoke
   `task_threads` (`:117`). The client sends a 30 s deadline but has no read timeout, so a slow
   helper stalls a sampler for at least 30 s per call and longer if the peer stops responding.
3. **P0 — service actions shell out to `launchctl`/`systemctl` from the UI thread.** The UI builds
   CLI commands and blocks on `.output()` (`crates/uninformer-ui/src/lib.rs:5478-5594`). On Linux
   it always passes `--user` (`:5575-5579`), so system units fail, while the in-process zbus
   implementation is dead code (`crates/uninformer-platform-linux/src/linux.rs:35-48`). The
   no-CLI canary only scans platform/sampler crates (`crates/uninformer-app/tests/no_process_spawn.rs:20-28`),
   so this violation is invisible.
4. **P0/P1 — the detail request is never cleared and there is one global slot.** `request_details`
   stores `Some(key)` (`crates/uninformer-sampler/src/lib.rs:232-234`); the detail thread re-runs
   the full fetch every 750 ms forever (`:574-594`). Closing a details window does not clear it
   (`crates/uninformer-ui/src/lib.rs:6465-6474`). Two details windows share one `details` slot;
   only the last requested key receives updates (`:6496`, `:6613-6627`).
5. **P1 — the capability model is decorative.** `CapabilitySet` is five booleans
   (`crates/uninformer-model/src/lib.rs:842-875`), computed once in `Stores::new`
   (`crates/uninformer-sampler/src/lib.rs:207`); only the two helper fields are updated later, so
   `gpu`/`battery`/`smart` never reflect TCC or helper changes, and `smart` is never set true. The
   process delegate stores a `CapabilitySet` but never reads it (`crates/uninformer-ui/src/lib.rs:3412`,
   `:3426`, `:3438`). Missing domains (windows, users, hardware, events) have no trait method at all
   (`crates/uninformer-platform/src/lib.rs:47-97`).

---

## 1. What the boundary actually is

### 1.1 `Platform` today

`crates/uninformer-platform/src/lib.rs:47-97`:

```rust
pub trait Platform: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> CapabilitySet;
    fn process_source(&self) -> Box<dyn ProcessSource>;
    fn system_source(&self) -> Box<dyn SystemSource>;
    fn process_details(&self, key: ProcessKey) -> ProcessDetails;   // synchronous
    fn set_signature_checks(&self, _enabled: bool) {}
    fn process_action(&self, key: ProcessKey, action: ProcessAction) -> Result<(), String>;
    fn network_source(&self) -> Box<dyn NetworkSource>;
    fn service_source(&self) -> Box<dyn ServiceSource>;
    fn disk_source(&self) -> Box<dyn DiskSource>;
    fn gpu_source(&self) -> Box<dyn GpuSource>;
    fn sensor_source(&self) -> Box<dyn SensorSource>;
    fn npu_source(&self) -> Box<dyn NpuSource>;
}
```

This is a **closed list of domains plus two synchronous object operations**. There is no
`DetailService`, `ActionService`, `QueryService`, `HelperClient`, `HardwareSource`, `WindowSource`,
`UserSource` or `EventSource`. `03-architecture.md:223-240` specifies all of those; the code does
not have them.

`ProcessSource` is also narrower than the architecture:

```rust
pub trait ProcessSource: Send + 'static {
    fn sample(&mut self, now: Instant) -> Vec<ProcessRecord>;
}
```

There is no `snapshot(previous, budget)` signature, no `DomainError`, and no budget enforcement
(contrast `03-architecture.md:240`). A source cannot report "partial failure" except through
per-row `Unavailable` strings.

### 1.2 `CapabilitySet` today

`crates/uninformer-model/src/lib.rs:842-875`:

```rust
pub struct CapabilitySet {
    pub helper_installed: bool,
    pub helper_detail: String,
    pub gpu: bool,
    pub battery: bool,
    pub translation_detection: bool,
    pub smart: bool,
    pub notes: Vec<String>,
}
```

There is no capability ID, no per-source state, no reason, no probe timestamp, and no TTL.
`03-architecture.md:236-240` promises a bitflags `Caps` set plus `reasons: BTreeMap<Capability,
Availability>`; that shape does not exist.

The only production write is in the helper monitor:

```rust
let mut caps = (*store.caps.load_full()).clone();
caps.helper_installed = connected;
caps.helper_detail = snapshot.status_detail.clone();
store.caps.store(Arc::new(caps));
```

(`crates/uninformer-app/src/helper.rs:352-358`). `gpu`, `battery`, `translation_detection` and
`smart` are never updated after startup. macOS and Linux both initialise `smart: false`
(`crates/uninformer-platform-macos/src/lib.rs:718-731`;
`crates/uninformer-platform-linux/src/linux.rs:62-85`), so the field is permanently false even
when the helper's `SmartRead` path returns data (Linux) or identity only (macOS).

### 1.3 The helper capability model

The helper model is materially better than the platform model:

- `PrivilegedOp` is a closed enum of eight ops (`crates/uninformer-ipc/src/lib.rs:29-38`).
- `OpCapability` carries an aggregate state plus `Vec<SourceState>` per source
  (`:84-122`).
- macOS probes task ports, SMC/IOReport, SMART (NVMe/ATA), launchd, ES and BPF per source
  (`crates/uninformer-helper/src/service_macos.rs:64-198`).
- Linux probes pidfd/Yama, `process_vm_readv`, SMART devices, AF_PACKET/perf, and marks
  SMC/launchd/ES as macOS-only (`crates/uninformer-helper/src/service_linux.rs:46-168`).

Two problems keep this from being a capability model:

1. It is **not the platform capability model**. `Platform::capabilities()` does not consult it.
   The sampler owns a separate `helper_ops` (`crates/uninformer-sampler/src/lib.rs:186-203`),
   and the UI reads `HelperSnapshot` rows separately (`crates/uninformer-ui/src/lib.rs:5083-5105`).
2. Its aggregate can overstate availability. `from_sources_primary` takes the **first** source's
   state (`crates/uninformer-ipc/src/lib.rs:96-107`). For SMART, the first source is "NVMe
   controller present", so `SmartRead` can be `Available` even though the next source says the
   SMART/Health log page is not exposed (`crates/uninformer-helper/src/service_macos.rs:115-143`;
   `crates/uninformer-helper/src/ops/smart.rs:33-69` returns identity only, all health fields
   `None`). The UI then formats that identity as a SMART value (`crates/uninformer-app/src/helper.rs:189-207`).

### 1.4 Per-snapshot `SourceStatus`

Each domain snapshot carries `Vec<SourceStatus>` (`crates/uninformer-model/src/lib.rs:897-903`).
This is the only place a user can see "source X is denied/unsupported", and it is useful. It is
not a capability API: it is produced **after** sampling, it cannot gate an action before the
first tick, and several values are hardcoded rather than probed:

- macOS network: `socket-endpoints` is always `Denied("Privileged helper required")`, `pcblist` is
  always `Unsupported("Kernel PCB walking is not wired in this build")`
  (`crates/uninformer-platform-macos/src/lib.rs:3623-3628`).
- macOS disk: `smart` is always `Denied("Requires the privileged helper")`
  (`:4003-4007`), even if the helper is connected and the device is unsupported.
- Linux capabilities: `smart = false` unconditionally (`crates/uninformer-platform-linux/src/linux.rs:65-72`).

### 1.5 UI surface

The main window has only three pages: Processes, Services, Network
(`crates/uninformer-ui/src/lib.rs:3362-3384`). Disks, GPU, sensors, NPU and power are reachable
only through the separate System Monitor (`monitor_items`, `:8810+`). There is no Windows, Users,
Hardware, Kernel, or Files page.

Process details has nine tabs: General, Performance, Threads, Modules, Handles, Network, Memory,
Environment, Security (`:6476-6486`). There is no Windows, Files, Services or GPU tab. The model
has no fields for them either (`crates/uninformer-model/src/lib.rs:533-549`).

Process actions are a fixed string-ID list: Details, Kill, Suspend, Resume, Priority (normal/high/
low), QoS, Copy, Open, Reveal (`:5415-5427`). Service actions are Start, Stop, Restart, Load,
Unload (`:5434-5440`). There are no disk, window, sensor, file, or connection actions.

---

## 2. Capability defects and gaps

### 2.1 Capabilities are not discoverable per source

The platform layer exposes only the five booleans. The helper layer exposes per-op/per-source
rows, but only after a helper connection, and the two are not joined. A caller cannot ask
"is SMART available for disk0, and if not, why?" without inspecting three unrelated places:
`CapabilitySet.smart`, `DiskSnapshot.sources`, and `HelperSnapshot.capability("SmartRead")`.

This is a defect, not style: the UI cannot choose a remedy because it does not have a single
typed answer. The current settings page only prints `caps.helper_label()` and
`caps.helper_detail` (`crates/uninformer-ui/src/lib.rs:5177-5183`).

### 2.2 Capabilities are probed once and never refreshed

`Stores::new` calls `platform.capabilities()` once (`crates/uninformer-sampler/src/lib.rs:207`).
Nothing re-probes after:

- the user grants Screen Recording, Accessibility, Full Disk Access or Location;
- the helper is installed/approved/connected;
- a device is hot-plugged;
- the helper's own capabilities change (its probe is recomputed every 30 s in
  `crates/uninformer-app/src/helper.rs:389`, `:408`, but only the two helper booleans reach
  `CapabilitySet`).

The helper refresh loop itself is a 30 s polling loop, not an on-demand probe. It re-runs SMART,
IOReport, BPF and task probes on every refresh (`crates/uninformer-helper/src/service_macos.rs:64-198`).

### 2.3 Fallback chains are not real at the platform layer

`03-architecture.md:334-336` describes fallbacks and workers. The platform layer mostly records
a status string instead of trying the next source:

| Capability | Declared fallback | Actual behaviour |
|---|---|---|
| macOS per-process sockets | NetworkStatistics → pcblist + libproc | Only libproc FD scan; pcblist is hardcoded `Unsupported` (`macos:3623-3628`) |
| macOS SMART | NVMe SMART → ATA SAT → helper | Direct path always `Unavailable`; helper string only; capability can say Available with no health data (`macos:3956-4007`; `smart.rs:33-69`) |
| macOS network rates | NET_RT_IFLIST2 64-bit → getifaddrs | Only `getifaddrs` (`macos:3634-3707`), with 32-bit counters |
| Linux SMART | NVMe ioctl → ATA SG_IO → helper | Direct path always `Unavailable` (`linux:2057-2059`); helper supports it but is not called |
| Linux service control | systemd D-Bus → cgroup listing | D-Bus listing works; action method is inherent and unreachable through `dyn Platform` (`linux:35-48`) |
| macOS service control | launchd in-process → helper | User services use `launchctl` CLI (`ui:5554`); system services use helper |

The helper's per-source probes are real, but `from_sources_primary` does not execute a chain; it
just reports the first source. There is no shared "try direct, then helper, then Unsupported"
executor.

### 2.4 Privileged/helper paths are not modeled at the boundary

- `Platform` has no `helper()` method. The sampler stores `helper_ops` as an `ArcSwap<Option<Arc<dyn HelperOps>>>`
  (`crates/uninformer-sampler/src/lib.rs:186-203`), and the app installs it in
  `crates/uninformer-app/src/helper.rs:361-378`.
- `HelperOps` is a closed five-method interface: `task_threads`, `task_info`, `smart`, `smc_write`,
  `launchd_action` (`crates/uninformer-sampler/src/lib.rs:30-36`).
- The wire protocol supports much more: task ports, task memory, SMC read/write/enumerate,
  IOReport channels, SMART, NVMe log pages, launchd list/action/properties/install/remove, ES,
  and packet capture (`crates/uninformer-ipc/src/lib.rs:183-203`, `:235-266`; dispatch at
  `crates/uninformer-helper/src/service_macos.rs:201-335` and
  `crates/uninformer-helper/src/service_linux.rs:188-223`).
- Consequences: ES events, packet capture, launchd properties/plists, NVMe log pages, SMC reads/
  enumerate, IOReport channels, and task-memory reads are **advertised but unreachable**.
  `HelperOps` does expose SMART (as a `String`), `smc_write` (no UI caller), and `launchd_action`;
  Linux helper SMART is reachable only through that periodic string path, and Linux capture is not
  reachable at all.
- Process actions never route to the helper. macOS QoS returns an error telling the user to
  install the helper (`macos:2954-2957`), but no helper path exists. Linux actions are direct
  `kill`/`setpriority` only (`linux:3054-3104`); other-user targets fail with EPERM and no helper
  fallback.

### 2.5 Missing capabilities and whether they are reachable

Legend: **yes** = usable today; **partial** = exists but gated/miswired; **no** = no API/UI path.

| Capability | macOS | Linux | Reachable today? |
|---|---|---|---|
| Per-process CPU/memory for other users | helper `task_info` | helper `task_info` | partial — per-row reconnect, 30 s timeout |
| Other-user threads | helper `task_threads` | helper `task_threads` | partial — only if direct details denied |
| Other-user memory regions / handles / environment | task port + `PROC_PIDLISTFDS` etc. in helper | `process_vm_readv`, `/proc` | no — `HelperOps` has no method; details only fills threads |
| One-shot SMART read | helper `SmartRead` | helper `SmartRead` | no — only periodic sampler; no UI refresh |
| Structured SMART fields | `SmartInfo` exists | `SmartInfo` exists | no — flattened to a `String` (`helper.rs:189-207`) |
| Service actions | helper for system; CLI for user | CLI | partial — Linux system units broken; no trait method |
| Service properties / dependencies / triggers | helper `LaunchdProperties` | zbus `GetAll` | no — helper op and inherent method unreachable |
| Window list / titles / AX actions | CGWindowList/AX absent | X11/Wayland absent | no |
| File→process / find handles | `proc_listpidspath` absent | `/proc/*/fd` scan absent | no |
| Per-key sensor read | SMC/IOReport read only in bulk | hwmon read only in bulk | no |
| Fan control / SMC write | helper `SmcWrite` | n/a | no — `smc_write` exists in `HelperOps` but no UI caller |
| GPU/NPU per process | not exposed (correct) | vendor APIs absent | no — leave `Unsupported`, do not fake |
| Packet capture | helper BPF | helper AF_PACKET | no |
| EndpointSecurity events | helper `es_new_client` | n/a | no |
| launchd plist install/remove | helper ops | n/a | no |
| NVMe log pages | helper op (returns unsupported) | helper op | no |
| Hardware tree | sensor snapshot hardware nodes only | `/sys` readers only | partial — no `HardwareSource`, no page |
| Users / sessions | absent | absent | no |
| cgroups / namespaces | n/a | unit/container strings only | partial — no namespace IDs (`linux:635-667`) |
| Disk mount/eject | DiskArbitration absent | sysfs absent | no |
| Connection lookup by 5-tuple/pid | full snapshot + per-pid scan | full snapshot | partial — no indexed query |
| Process windows/files/services tabs | absent | absent | no |

Additional model gaps not visible as separate rows: `SystemSample` has no thermal state,
memory-pressure level, or compressor/compressed breakdown (`crates/uninformer-model/src/lib.rs:273-312`);
`NetworkInterface` has no SSID/VPN name (`:513-531`); `DiskRecord` has no queue/busy, power-on
hours, or structured SMART attributes (`:653-668`); `ProcessRecord` has no window title/status and
no per-process GPU (the latter is intentionally unavailable per `11-vitals.md:430-439`).
`GpuRecord` does have renderer/tiler split (`:680-692`), but the System Monitor does not surface it
as a separate engine series.

### 2.6 Unavailable reasons are imprecise

`FieldState` is `Value(T) | Unavailable(String)` (`crates/uninformer-model/src/lib.rs:16-19`).
`03-architecture.md:105-120` specifies `Loading` and `UnavailableReason` (RequiresHelper,
HelperNotInstalled, PermissionDenied, SipProtected, NotEntitled, DeviceNotSupported,
PrivateApiUnavailable, NotApplicable, Stale). None of that exists. Consequences:

- macOS sets `cpu_unavailable = Some("Requires privileged helper")` whenever both
  `PROC_PIDTASKINFO` and `proc_pid_rusage` fail (`macos:1064-1068`). That is also the result for
  SIP-protected/Apple processes where a helper may not help.
- SMART reasons always say "requires the privileged helper" (`macos:3956`, `:3994`;
  `linux:2057`), even when the helper is connected but the device does not expose SMART.
- The UI compares reason strings literally: `"No process selected"`, `"Process no longer exists"`,
  `"Physical disk (not a mount)"` (`ui:1283`, `:6616`, `:9436`). Renaming a reason silently
  changes behaviour.
- The helper capability model has typed `Denied`/`Unsupported` (`ipc:40-74`), but the platform
  model does not reuse it.

### 2.7 Capability narrowing: closed enums, hardcoded lists, single-source assumptions

- **Closed `PrivilegedOp`** (`ipc:29-38`) plus a hardcoded list in `HelperCapabilities::unavailable`
  (`ipc:136-168`) plus a `_ => "Unknown operation"` label (`helper.rs:210-221`). Adding an op
  requires edits in at least four places.
- **Capability IDs are Debug strings.** `HelperCapabilityRow.op` is
  `format!("{op:?}", op = cap.op)` (`helper.rs:251-273`), and the UI checks the literal
  `"LaunchdSystem"` (`ui:5491`). This is not a stable identifier.
- **Closed `ProcessAction`** is a `String` ID plus optional value (`model:912-940`). Unsupported
  actions are still offered: QoS appears in the menu (`ui:5423`) but macOS always returns an error
  (`macos:2954`).
- **Closed `Platform` domains.** Adding a domain means editing the trait, both platform impls,
  `Stores`, sampler threads, and UI. The static `uninformer-modules` registry from
  `03-architecture.md:423-435` is absent from the workspace (`Cargo.toml:3-13`).
- **Single-source assumptions.** `NetworkSource` returns one snapshot; there is no per-source
  query or fallback execution. `DiskSource` returns mounts and physical disks in one list, with
  string-tagged rows (`"Physical disk (not a mount)"`).
- **Snapshot-only APIs.** `ProcessDetails` is one fixed struct with every domain
  (`model:533-549`); there is no `DetailKind`, so a caller cannot ask for threads only. The UI
  cannot lazy-load a tab.
- **No `Loading` state.** The UI has no way to render "fetching" vs "denied"; `FieldState` only
  has Value/Unavailable. `03-architecture.md:363`, `:675` explicitly require `Loading`/`Skeleton`.

Positive note: `RequestOp::Unknown` preserves forward compatibility on the wire
(`ipc:264-265`), and `SourceStatus` is a useful per-snapshot diagnostic. Keep both.

---

## 3. Sampler and one-shot audit

### 3.1 What genuinely needs periodic sampling

Periodic snapshots are correct for values that are deltas or time series:

- process CPU time/memory/I/O deltas (for the table and sparklines);
- system CPU, per-core ticks, memory/swap/pressure, load;
- network/disk cumulative counters (rates);
- GPU utilization/power and sensor values while a chart is visible;
- history rings.

Periodic sampling is **not** justified for object inspection or actions:

- process threads/modules/handles/memory map/environment/security;
- SMART health (minutes-scale, expensive, one-shot);
- service properties/dependencies/triggers;
- window list/titles/AX attributes;
- per-key sensor reads when no chart is visible;
- hardware inventory (hotplug-driven, not 30 s polling);
- file→process lookup and connection lookup by tuple;
- helper capabilities (event-driven, not a 30 s probe storm).

### 3.2 Current cadence

From `crates/uninformer-sampler/src/lib.rs:38`, `:460`, `:469-562`:

| Domain | Cadence | Notes |
|---|---:|---|
| Process table | 5 s (configurable 1–10 s) | `INTERVAL_MS` default 5000; UI clamp `ui:627` |
| System | 1 s | history push |
| Network | 5 s | full flow/interface scan |
| Services | 30 s | launchd/systemd list |
| Disks | 6 s | includes SMART helper call |
| GPU | 5 s | |
| NPU | 10 s | |
| Sensors | 10 s | all keys/channels |
| Details | 750 ms loop | forever while `detail_request` is `Some` |
| Helper capabilities | 30 s | `app/helper.rs:389`, `:408` |

The 5 s process cadence is a deliberate performance trade-off in the snapshot commit, but it is
slow for a process monitor: CPU percentages and the tree update only every 5 s. The UI settings
clamp to 1–10 s (`ui:627`), so a user can ask for 1 s but the default is 5 s.

### 3.3 The sampler re-samples expensive data

**Details (all domains, forever).** `request_details` stores `Some(key)` and never clears it
(`sampler:232-234`). The detail thread reads it, calls `process_details` (all domains), sleeps
750 ms, and repeats (`:574-594`). Closing the window does not clear the slot; `DetailsView::drop`
only saves bounds (`ui:6465-6474`). Opening details also performs a second, synchronous full fetch
on the UI thread (`ui:1282`) and writes it into the same global slot (`:1288`), so the first open
pays twice.

**SMART every 6 s.** `fill_disk_smart` calls `ops.smart(&disk.device)` for every disk whose
`smart` is `Unavailable` (`sampler:122-137`), from the disk sampler (`:507`). There is no TTL.
SMART is a one-shot, minutes-scale datum; `11-vitals.md:129-130` notes Vitals caches it for 60 s.
The helper's `SmartRead` carries a 30 s deadline (`ipc:23`) and has no client read timeout, so a
wedged device or helper can block the disk sampler for at least 30 s.

**Helper fallback per row.** `fill_process_cpu_from_helper` iterates every row with
`cpu_unavailable` and calls `ops.task_info` (`sampler:74-103`). Each call goes through
`call()` → `connect_default()` (`helper.rs:91-94`), so a helper connection is opened per row per
process tick. A 30 s op deadline can stall the process sampler for at least 30 s per row, and
indefinitely if the helper stops reading. There is no batch, cache, or failure backoff.

**Linux details and network scan all FDs.** `collect_details` calls `collect_flows()`
(`linux:2872`), which calls `socket_inode_map()` (`:1484-1486`), which walks every `/proc/<pid>/fd`
and readlinks every entry (`:1580-1604`). This runs every 750 ms while details are open, and again
from the network sampler every 5 s (`:1275`). For a few thousand FDs this is a continuous
filesystem walk.

**Linux per-process sampling reads `smaps_rollup` three times.** `read_pss_or_rss` (`linux:262`),
`read_shared_bytes` (`:326`), and `read_private_bytes` (`:278`) each open and parse
`/proc/<pid>/smaps_rollup`. Add `/proc/<pid>/status`, `io`, `cmdline`, `cgroup`, `exe`, `cwd`,
`fd` directory, and executable metadata; all per process per 5 s. `smaps_rollup` is the most
expensive of these and is read three times when once would do.

**macOS network scans every PID's FDs.** `MacNetworkSource::sample` iterates `list_pids()` and
calls `socket_flows(pid, ...)` for each (`macos:3581-3592`), every 5 s. The source itself reports
that system-wide PCB walking is not wired (`:3627`). This is O(PIDs × FDs) and misses other-user
sockets.

### 3.4 There is no fresh-now path

- The toolbar Refresh button calls `poll(cx)` (`ui:1344-1350`), which only reads the latest
  snapshots and updates the view (`ui:1063-1067`). It does **not** request a sample.
- `Stores` exposes `request_details` but no `request_sample(domain)`, no `invalidate`, no
  per-domain refresh.
- There is no query API with a request ID, deadline, or completion signal. The only "request" is
  the single `detail_request` slot.
- Worst-case user wait: services 30 s, sensors/NPU 10 s, disks 6 s, process table 5 s; a helper
  action can block up to 30 s.
- `ProcessDetails` has a `generation` but no request ID; the UI cannot tell whether a published
  result belongs to its request or to another window's key. `details_snapshot` simply accepts any
  generation for the same key (`ui:6613-6627`).

### 3.5 Staleness is not surfaced for tables/details

Snapshots carry `sampled_at`, and charts show a stale label (`ui:6111`, `:6269`). Tables and
details do not. A 30 s-old service state or 10 s-old sensor is rendered exactly like live data.
Details caches are unbounded in time: `details_snapshot` keeps the last value for the key, and
there is no `Stale { age_ms }` reason.

### 3.6 Caches and invalidation

- macOS `MacProcessSource` keeps `cmdline_cache`, `cwd_cache`, `fd_cache`, `arch_cache`,
  `bundle_cache`, `file_meta_cache`, and `signature_cache` (`macos:783-800`). `fd_cache` has a
  30 s TTL; `cmdline`/`cwd` are cached forever keyed by `ProcessKey`. A process that calls `chdir`
  will show the old cwd until it exits; exited keys are never pruned, so the maps grow with churn.
  `previous` is replaced each tick (`macos:1306`) and is not part of the leak.
- Linux has no caches; it pays the full read cost every tick.
- Helper capabilities are recomputed every 30 s, including SMART/IOReport/BPF probes.
- SMART has no TTL or negative cache: a device that returns unsupported is retried every 6 s.
- There is no invalidation on process exit, device hotplug, helper reconnect, or TCC change.

---

## 4. One-shot inventory (what can be queried/executed now)

| Capability | Direct on-demand today | Periodic only | Missing entirely | Latency / staleness |
|---|---|---|---|---|
| Process basic row | — | 5 s process table | — | up to 5 s old |
| Process details (all domains) | `Platform::process_details` | 750 ms sampler loop | per-kind query | UI-blocking on open; then up to 750 ms + fetch |
| Threads | inside `process_details`; helper fallback | 750 ms | per-kind query | 750 ms+; helper 30 s worst case |
| Modules | inside `process_details` | 750 ms | per-kind query | same |
| Handles/FDs | inside `process_details` | 750 ms | per-kind query | same |
| Memory map | inside `process_details` | 750 ms | per-kind query | same |
| Environment | inside `process_details` | 750 ms | per-kind query | same |
| Security/signature | inside `process_details` (synchronous `SecStaticCode`) | process table uses async signature cache | per-kind query | can block the detail fetch |
| Process actions | `Platform::process_action` | — | typed action service/worker | synchronous UI call |
| Service list | — | 30 s | on-demand list | up to 30 s old |
| Service action | UI CLI / helper for system | — | `Platform` action | blocks UI; Linux system units fail |
| Service properties | Linux inherent method; helper op | — | reachable API | unavailable |
| SMART | helper op | 6 s disk tick | one-shot/structured/TTL | up to 6 s; helper up to 30 s |
| Sensor values | — | 10 s all-sensor sample | per-key read | up to 10 s |
| Sensor/fan write | helper `smc_write` exists | — | UI/action path | unavailable |
| Network flows | — | 5 s full scan | indexed lookup by pid/tuple | up to 5 s; Linux FD walk |
| Window list/AX | — | — | everything | unavailable |
| File→process | — | — | everything | unavailable |
| Hardware tree | — | sensor snapshot hardware nodes | `HardwareSource` | ad hoc |
| Users/sessions | — | — | everything | unavailable |
| Packet capture | helper op | — | UI/API path | unavailable |
| ES events | helper op | — | UI/API path | unavailable |
| launchd properties/plists | helper ops | — | UI/API path | unavailable |
| NVMe log pages | helper op | — | UI/API path | unavailable |
| Helper capabilities | 30 s refresh | — | per-op on-demand probe | up to 30 s |

**Conclusion for question 3:** only process details and process actions are direct platform
calls. Details are routed through a single global snapshot slot with no request identity, no
deadline, no cancellation, and no per-kind granularity; actions are synchronous UI calls with no
worker and no helper routing. Everything else is periodic or absent. So "one-shot capabilities"
are not literally absent, but they are not usable as a general facility.

---

## 5. System Informer comparison

| System Informer behaviour | Evidence | unix-informer today |
|---|---|---|
| Process property sheet on demand; modal per invocation, placement/active page persisted | `07:487-498` | One window per key, but one global details slot; other windows freeze (`ui:1272-1305`, `sampler:574-594`) |
| Each page fills independently; General refreshes ~1 s, other pages on provider ticks | `07:491-492`, `:506-508` | Full details fetched every 750 ms; all nine tabs share one snapshot; no per-tab request |
| Pages show "Loading…" until their own data arrives; unavailable data is not faked | `07:491-492` | No `Loading` variant; tabs always render the last snapshot; no capability-based disable |
| Find handles or DLLs (system-wide object search) | `01:119`, `:179-181` | Absent; no file→process or handle search |
| Threads/modules/handles property pages with per-tab tables and actions | `01:140-146` | Present as read-only lists inside one details snapshot; no per-tab actions |
| Service control is a typed SCM/D-Bus/launchd action | `01:164` | UI shells out to `launchctl`/`systemctl`; Linux D-Bus action is dead code |
| SMART is a one-shot storage query (`01:408`); Vitals caches it 60 s (`11:129-130`) | `01:408`; `11:129-130` | Helper string every 6 s; no structured health; capability can overstate |
| Refresh (F5) forces one provider refresh; refresh interval presets | `07:63-65`, `:286-288` | Refresh only re-renders; no forced sample; interval clamped 1–10 s |
| Graphs refresh on demand / with provider ticks | `07:286-288` | Monitor reads latest snapshots; no per-domain force refresh |

The important gap is not the visual design; it is that SI treats **object inspection** as an
on-demand query with its own lifetime, while unix-informer treats it as another sampler domain.
That is the root cause of the detail-slot and staleness defects.

---

## 6. Defect table

Severity: **P0** = freeze/stall, policy breach, or continuous expensive work; **P1** = missing or
incorrect capability with a user-visible consequence; **P2** = imprecision/maintainability.

| ID | Sev | Defect | Evidence | User-visible impact |
|---|---|---|---|---|
| D1 | P0 | `process_details` runs on the UI thread, including synchronous signature verification | `ui:1272-1288`; `macos:2836-2840`, `:2868`, `:2827-2833`; `linux:2830` | Opening details freezes the window for a full region/FD/env/signature scan |
| D2 | P0 | Helper reconnect per op; 30 s deadline, no client read timeout, on sampler threads | `helper.rs:91-94`; `ipc:23`; `sampler:74-103`, `:117`, `:122-137` | Process/disk/detail samplers stall at least 30 s per call; connection storm |
| D3 | P0 | Service actions spawn `launchctl`/`systemctl` from UI; helper install/approval also spawns | `ui:5478-5594`; `helper.rs:59`, `:67`; `linux_install.rs:73`; `no_process_spawn.rs:20-28` | UI blocks; Linux system units use `--user` and fail; no-CLI policy breached |
| D4 | P0 | Detail request never cleared; one global slot | `sampler:232-234`, `:574-594`; `ui:6465-6474`, `:6496` | Perpetual 750 ms full fetch after close; second details window starves |
| D5 | P1 | `CapabilitySet` is five bools, no reasons/sources, probed once, unused | `model:842-875`; `sampler:207`; `helper.rs:352-358`; `ui:3412` | UI cannot disable unavailable features or show a remedy; stale after TCC/helper changes |
| D6 | P1 | Platform fallback chains are hardcoded statuses, not probes | `macos:3623-3628`, `:4003-4007`; `linux:65-72` | Declared fallbacks never run; misleading Denied/Unsupported |
| D7 | P1 | No one-shot query API; details are all-or-nothing | `platform:53-58`; `model:533-549`; `sampler:232` | No per-tab fetch, deadline, request ID, or cancel |
| D8 | P1 | Windows/users/hardware/events domains absent | `platform:47-97`; `ui:3362-3384`; `Cargo.toml:3-13` | No Windows, Users, Hardware, Kernel, Files pages; no event stream |
| D9 | P1 | Linux service D-Bus action unreachable; UI uses CLI | `linux:35-48`; `ui:5561-5589` | Linux service control is broken for system units and bypasses typed API |
| D10 | P1 | Helper advertises ops with no app call path | `sampler:30-36`; `ipc:183-203`, `:235-266`; `service_macos:201-335` | ES, capture, launchd props/plists, NVMe logs, SMC reads unavailable |
| D11 | P1 | SMART sampled every 6 s; string-only; capability overstates | `sampler:507`, `:122-137`; `smart.rs:33-69`; `service_macos:115-143` | No real health data; helper load; "SMART available" can be identity only |
| D12 | P1 | Refresh button does not force a sample | `ui:1344-1350`, `:1063-1067` | User cannot get fresh data now; waits 5–30 s |
| D13 | P1 | Staleness not shown for tables/details | `ui:6111`, `:6269`; snapshots carry `sampled_at` | 30 s services / 10 s sensors presented as live |
| D14 | P1 | Linux sampler reads `smaps_rollup` 3×/pid; details/network walk all FDs | `linux:262`, `:278`, `:326`, `:2872`, `:1484-1486`, `:1580-1604` | High CPU/IO, battery drain, hidepid failures |
| D15 | P1 | macOS network scans every PID's FDs every 5 s | `macos:3581-3592` | O(PIDs × FDs); misses other-user sockets |
| D16 | P1 | Other-user deep details not implemented | `sampler:30-36`; `ipc:241-246`; `macos:2836-2921` | Env/handles/memory for other users stay Unavailable |
| D17 | P1 | No file→process / find handles; no window inspection | absent in `model`/`ui`; `01:119`, `:179-181` | SI parity gaps; cannot find a file's owner or inspect windows |
| D18 | P1 | No `Loading` state; UI cannot show progress | `model:16-19`; `03:105-120`, `:363`, `:675` | Stale/denied/unfetched are indistinguishable; no skeleton |
| D19 | P2 | Unavailable reasons are free-form and sometimes wrong | `macos:1064-1068`, `:3956`; `ui:1283`, `:6616`, `:9436` | Wrong remedy ("install helper" for SIP); brittle string matching |
| D20 | P2 | Capability IDs are Debug strings | `helper.rs:251-273`; `ui:5491` | Renaming an enum variant silently breaks gating |
| D21 | P2 | Closed `PrivilegedOp`, hardcoded unavailable list, wildcard label | `ipc:29-38`, `:136-168`; `helper.rs:210-221` | Adding an op needs edits in at least four places; unknown ops are opaque |
| D22 | P2 | `ProcessAction` string IDs; unsupported QoS offered | `model:912-940`; `macos:2954`; `ui:5423` | User clicks an action that always errors |
| D23 | P2 | Unbounded macOS caches; cwd cached forever | `macos:783-800` | Memory growth under process churn; stale cwd after `chdir` |
| D24 | P2 | `ProcessSource::sample` has no budget/error contract | `platform:15-17`; `03:240` | No way to enforce or report sampling budget |
| D25 | P2 | `CapabilitySet` is a dead field in the process delegate | `ui:3412`, `:3426`, `:3438` | Capability plumbing suggests gating that does not exist |
| D26 | P2 | `set_signature_checks` is a global side-channel on `Platform` | `platform:62-64`; `ui:1066` | UI preference mutates platform state; awkward for tests/multiple windows |
| D27 | P2 | Process cadence default 5 s | `sampler:38`; `ui:627` | Process CPU/tree lag; user must change settings |
| D28 | P2 | Helper capability refresh re-probes SMART/IOReport/BPF every 30 s | `app/helper.rs:389`, `:408`; `service_macos:64-198` | Periodic privileged probe cost; should be event-driven/on-demand |
| D29 | P2 | Linux details synthesize `SignatureInfo` from uid/gid/caps; Security tab says "Signed: No" | `linux:2887-2895`; `ui:7420-7427` | Misleading security claim; should be `Unavailable(NotApplicable)` with capabilities shown separately |

---

## 7. Refactor design (incremental, no rewrite)

The snapshot core is sound and should stay. Add three seams: **capabilities**, **queries**,
**actions**. Do not replace `ProcessSource`/`SystemSource`; do not add plugins or runtime CLI.

### 7.1 Capability model v2

Add to `uninformer-model`:

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CapabilityId(&'static str);           // stable, not Debug

pub enum CapState {
    Available,
    Denied { reason: DenyReason },
    Unsupported { reason: UnsupportedReason },
    Unknown,
}

pub enum DenyReason {
    RequiresHelper, HelperNotInstalled, HelperNotApproved,
    PermissionDenied, TccDenied { service: &'static str },
    NotEntitled { entitlement: &'static str },
    SipProtected, Stale { age_ms: u64 },
}

pub enum UnsupportedReason {
    DeviceNotSupported, PrivateApiUnavailable,
    NotApplicable { reason: &'static str }, NotImplemented,
}

pub struct SourceCapability {
    pub source: &'static str,
    pub state: CapState,
    pub detail: String,
}

pub struct Capability {
    pub id: CapabilityId,
    pub state: CapState,
    pub sources: Vec<SourceCapability>,
    pub probed_at: Instant,
    pub ttl: Duration,
}

pub struct CapabilitySnapshot {
    pub generation: u64,
    pub capabilities: BTreeMap<CapabilityId, Capability>,
}
```

Keep `CapabilitySet` as a compatibility view (or delete it once callers migrate). A static
registry, not a plugin system:

```rust
pub struct CapabilityDescriptor {
    pub id: CapabilityId,
    pub label: &'static str,
    pub probe: fn(&dyn Platform) -> Capability,
    pub fallback: &'static [CapabilityId],   // declared chain
}
pub static CAPABILITIES: &[CapabilityDescriptor] = &[ /* process.detail, smart, es, capture, ... */ ];
```

`Platform` gains default methods:

```rust
fn capability_snapshot(&self) -> CapabilitySnapshot { /* from CAPABILITIES */ }
fn refresh_capabilities(&self, ids: &[CapabilityId]) -> CapabilitySnapshot { /* default no-op */ }
```

`probe` must test **data readiness**, not service presence. For SMART, open the device and attempt
the log page (or report `Unsupported(DeviceNotSupported)`); do not mark `Available` because an
`IONVMeController` exists. For SMC, read a known key, not just open the service. For task ports,
probe a real target class and report `Denied(NotEntitled)`/`Denied(SipProtected)` distinctly.

UI: every page/tab/action descriptor names a `CapabilityId`. Disabled tabs render a lock and the
typed reason; no empty page. `CapabilitySnapshot.generation` is compared in the UI poll loop.

### 7.2 Query service (one-shot)

Add to `uninformer-platform`:

```rust
pub enum DetailKind {
    Threads, Modules, Handles, Memory, Environment, Network,
    Security, Windows, Files, Services, All,
}

pub struct DetailRequest {
    pub key: ProcessKey,
    pub kind: DetailKind,
}

pub enum Query {
    ProcessDetail(DetailRequest),
    Smart { device: String },
    Sensor { key: String },
    ServiceProperties { label: String },
    WindowList { pid: Option<u32> },
    FlowLookup { pid: Option<u32>, tuple: Option<(String, String)> },
    FileOwners { path: PathBuf },
    Hardware,
    Users,
}

pub trait QueryService: Send + Sync {
    fn query(&self, query: Query, deadline: Instant) -> Result<QueryValue, QueryError>;
}
```

`Platform::query_service() -> Option<Arc<dyn QueryService>>` defaults to `None`. The default
implementation of `process_detail(key, kind)` calls `process_details(key)` and selects one field;
macOS/Linux override the kinds that can be fetched cheaply (threads via `PROC_PIDLISTTHREADS`,
modules via `PROC_PIDREGIONPATHINFO`, handles via `PROC_PIDLISTFDS`, etc.) so a General tab does
not walk the memory map.

`QueryHub` in `uninformer-sampler`:

- bounded `mpsc` request queue, N=2 detail workers + 1 device/service worker;
- each request has `request_id`, `key`, `kind`, `deadline`, `priority`, `cache_policy`;
- responses published per request ID (or per `(key, kind)` slot) with generation and timestamp;
- cancel token on window close/selection change; stale responses discarded by key/request ID;
- no OS call on the UI thread; the UI only enqueues and renders.

`CachePolicy`:

```rust
pub enum CachePolicy { UseFresh(Duration), ForceRefresh, NoCache }
```

Suggested TTLs: threads 1 s, modules 5 s, handles 2 s, memory 2 s, environment 30 s (immutable
after exec), security 30 s (immutable after exec), network 2 s, windows 2 s, services 5 s,
SMART 60 s, sensor 1 s, hardware 30 s/hotplug.

Invalidate on: `ProcessKey` mismatch, process exit, `ProcessTable.generation` change for that key,
explicit Refresh, helper reconnect, TCC change, device hotplug, successful action.

### 7.3 Action service (typed)

```rust
pub enum Action {
    Process { key: ProcessKey, action: ProcessAction },
    Service { label: String, action: ServiceAction },
    Disk { device: String, action: DiskAction },     // mount/eject/SMART refresh
    Window { id: u64, action: WindowAction },        // focus/raise/close
    Sensor { key: String, action: SensorAction },    // fan mode
}

pub struct ActionRequest { pub id: u64, pub action: Action, pub deadline: Instant }
pub struct ActionResult { pub id: u64, pub outcome: Result<ActionValue, ActionError>, pub audit: String }

pub trait ActionService: Send + Sync {
    fn execute(&self, request: ActionRequest) -> ActionResult;
}
```

`Platform::action_service()` defaults to `None`. The app installs an `ActionService` that routes
direct → helper → unsupported based on the capability snapshot. Actions run on an action worker,
never the UI or sampler thread. The helper path uses one persistent RPC client (see 7.5).

Remove the UI's `launchctl`/`systemctl` branches. Linux service actions call the existing zbus
`systemd_action` through the trait (system bus + polkit); macOS user actions use `launch_msg`
in-process, system actions use the helper; no shell.

### 7.4 Sampler responsibilities

Keep periodic sampling only for charted/visible data:

| Domain | New responsibility |
|---|---|
| Process | cheap rows + deltas; no helper per-row loop. Batch `task_info` for inaccessible rows (one helper request for N keys), rate-limit to e.g. 1 batch/5 s, back off on failure. |
| System | unchanged 1 s; history. |
| Network | use one system-wide source where available (macOS `pcblist_n`/NetworkStatistics, Linux sock_diag) and one inode map per tick, not per details request. |
| Services | list every 30 s; invalidate on action; properties on demand. |
| Disks | counters only; no SMART. SMART is a `QueryService::Smart` with 60 s cache and explicit refresh. |
| GPU/NPU/sensors | sample only while a chart/page is visible (subscription); per-key sensor reads on demand. |
| Details | removed as a sampler domain; replaced by `QueryHub`. |
| Helper | capabilities event-driven; reconnect/refresh on demand; no 30 s probe storm. |

Visibility-driven cadence: `Stores` exposes `set_domain_active(Domain, bool)`; the sampler slows
or skips inactive domains. This preserves the existing one-owner-per-domain design.

### 7.5 Helper routing

Replace the per-call `connect_default()` with one helper RPC worker:

- owns a single `DefaultClient` (or reconnects with exponential backoff);
- accepts typed requests over a bounded channel;
- assigns request IDs, enforces per-op deadlines (e.g. task_info 2 s, threads 2 s, SMART 30 s,
  capture 30 s);
- multiplexes responses by request ID (the wire already has `request_id`);
- gates every request on the capability snapshot before sending;
- audits every action (the helper already logs, `service_macos.rs:337-356`).

Extend `HelperOps` to typed methods that map to existing `RequestOp`s: `task_info_batch`,
`task_threads`, `read_memory`, `smart` (return `SmartInfo`, not `String`), `smc_read`, `smc_write`,
`smc_enumerate`, `ioreport_channels`, `launchd_properties`, `launchd_install_plist`,
`launchd_remove_plist`, `endpoint_security`, `packet_capture`, `nvme_log_pages`. This is a manual
match over the existing enum, not a macro/plugin.

### 7.6 UI loading and staleness

Add `FieldState::Loading` (or a parallel `QueryState<T> { Idle, Loading { id }, Ready { value, at },
Failed { reason } }`). Details tabs:

- request only their `DetailKind` on activation;
- render `Skeleton` while `Loading`;
- keep the previous value but show a `Stale { age_ms }` badge after the TTL;
- disable a tab/action with a lock and the typed capability reason when unavailable;
- Refresh on a tab issues `ForceRefresh` for that kind; global Refresh forces the visible domain;
- no shared global details slot: each window subscribes to its own request ID/key.

### 7.7 Missing domains via the static registry

Add `HardwareSource`, `WindowSource`, `UserSource` as optional `Platform` methods with empty
defaults (smallest change), or as `Query` variants if they are on-demand only:

- Windows: macOS `CGWindowListCopyWindowInfo` + AX (TCC-gated); Linux X11 `_NET_CLIENT_LIST` /
  Wayland `ext-foreign-toplevel-list-v1`. Model `WindowRecord`; page and actions.
- Users: `getpwent`/`getutxent`, Linux logind; model `UserRecord`.
- Hardware: IOKit registry / sysfs + udev; model `HardwareNode` tree (reuse sensor nodes).
- Events: ES/eBPF streaming as a separate channel; not a snapshot domain.

For file→process: `Query::FileOwners { path }`; macOS `proc_listpidspath`, Linux scan
`/proc/*/fd` and `/proc/*/maps` with a bounded cache. For connection lookup: `Query::FlowLookup`
over the existing flow index; do not rescan all FDs per request.

### 7.8 Migration phases

**Phase 0 — P0 hotfixes (minimal additive trait changes only):**
1. Move the synchronous `process_details` call off the UI thread; open the window with a local
   loading placeholder (until Phase 1 adds `FieldState::Loading`) and enqueue a detail request.
   If short-lived capture is required, do it on the query worker.
2. Clear/cancel the detail request when a window closes or selection changes; add a request ID and
   discard stale responses. At minimum, store `Option<(ProcessKey, u64)>` and fetch once per ID.
3. Add the persistent helper RPC worker; set per-op deadlines; batch/rate-limit `task_info`;
   add reconnect backoff.
4. Remove `launchctl`/`systemctl` from the UI. Add `Platform::service_action` with a default
   unsupported implementation; Linux calls zbus, macOS calls launch_msg/helper.
5. Extend the no-CLI canary to `uninformer-ui` and `uninformer-app` with an explicit allowlist for
   `launch::spawn_argv`/open and helper install paths; ban `launchctl`, `systemctl`, `pkexec`.

**Phase 1 — capability + query seam:**
6. Add `CapabilityId`/`CapState`/`CapabilitySnapshot`; add `Platform::capability_snapshot` and keep
   `capabilities()` as a compatibility view; refresh on helper/TCC changes; use it to disable
   tabs/actions.
7. Add `QueryService`, `DetailKind`, `QueryHub`, per-kind TTL, cancellation, `Loading`/`Stale`.
8. Convert details tabs to per-kind requests; delete the 750 ms global detail loop.

**Phase 2 — actions + missing domains:**
9. Add typed `ActionService`; route process/service/disk/window/sensor actions; audit.
10. Add one-shot SMART/sensor reads, service properties, window/user/hardware sources,
    file→process and flow lookup.
11. Expose the existing helper ops (ES, capture, launchd props/plists, NVMe logs, SMC, IOReport)
    through typed `HelperOps` methods.

**Phase 3 — adaptive/visibility:**
12. Subscribe visible domains; slow inactive samplers; per-key sensor subscriptions; keep history
    independent of UI visibility.

### 7.9 Acceptance criteria

- No OS call or helper call on the UI thread (test with a fake slow platform).
- Details: one fetch per `(key, kind, request)`; no fetch after close; two windows update
  independently; `Loading` → `Ready`/`Failed`; stale badge after TTL.
- Refresh forces a sample/query for the visible domain within 100 ms; it does not merely re-render.
- SMART is not sampled more than once per 60 s unless `ForceRefresh`; a device with no health data
  reports `Unsupported(DeviceNotSupported)`, not `Available`.
- Linux system service start/stop/restart works without a CLI and without `--user`.
- Capability snapshot drives every disabled tab/action with a typed reason.
- No `std::process` in platform/sampler/UI/app except the explicit user launch allowlist.

---

## 8. Test strategy

### 8.1 Unit tests

- **Capability registry:** every `CapabilityDescriptor` has a probe, a non-empty label, a declared
  fallback chain, and returns a typed `CapState` (never a bare string). Test each `DenyReason` and
  `UnsupportedReason` maps to a distinct message.
- **Capability refresh:** fake platform changes TCC/helper state; `refresh_capabilities` updates
  only the requested IDs and increments `generation`.
- **SMART truthfulness:** fake `QueryService` returns identity-only `SmartInfo`; assert the
  capability is `Unsupported(DeviceNotSupported)` or a `Partial` state, not `Available`.
- **QueryHub:** deadline expiry returns `TimedOut`; cancel drops the request and discards a late
  response; single-flight collapses duplicate `(key, kind)` requests; stale response by request ID
  is ignored.
- **Cache TTL:** fake platform counts calls; assert `UseFresh(1s)` serves from cache, `ForceRefresh`
  calls once, `NoCache` always calls; process exit invalidates.
- **Action routing:** fake direct/helper services; assert direct is preferred when capability is
  available, helper when denied, `Unsupported` when neither; assert no UI thread call.
- **No-CLI:** scan all crates for `std::process`, `launchctl`, `systemctl`, `pkexec` with a small
  allowlist (`uninformer-ui/src/launch.rs`, `uninformer-helper/src/spawn.rs` if it exists).

### 8.2 Integration tests

- **Slow details:** fake platform sleeps 500 ms in `process_details`; open details; assert the UI
  event loop remains responsive and renders `Loading`, then `Ready`.
- **Two details windows:** open A and B; assert both receive independent updates; close A; assert
  B continues and A's request is cancelled.
- **Process exit:** exit during a detail query; assert the response is discarded and the window
  shows "exited" with the last captured values, not a spinner forever.
- **SMART cadence:** run the disk sampler for 30 s with a fake clock; assert SMART called once,
  not once per tick.
- **Helper reconnect:** kill the fake helper mid-call; assert the RPC worker reconnects with
  backoff and the sampler does not block longer than the per-op deadline.
- **Linux service action:** fake zbus or a test unit; assert `StartUnit` is called on the system
  bus, not `systemctl --user`.
- **Staleness:** freeze a snapshot's `sampled_at`; assert the table/detail shows `Stale { age }`
  after the TTL.

### 8.3 Performance checks

- Count file opens per process tick on Linux with a wrapper around the readers; assert
  `smaps_rollup` is read once per process per tick, not three times.
- Count `/proc/*/fd` scans: details refresh should not trigger a full inode map per 750 ms; the
  network sampler should own the map and publish it.
- Measure UI frame time while opening details; assert no frame > 16 ms attributable to the detail
  fetch.
- Measure helper connections per minute under a table with 50 inaccessible rows; assert one
  persistent connection, not 50 per tick.

### 8.4 Platform contract tests

For each platform, a table-driven test over `CAPABILITIES`:

- probe returns a typed state;
- every `Available` capability has a real read/action test (or a documented `NotApplicable`);
- every `Denied`/`Unsupported` has a non-empty detail and a remedy;
- `SourceStatus` rows in snapshots agree with the capability snapshot (no "Denied" capability with
  an "Available" source, and vice versa).

---

## 9. Direct answers to the owner's questions

1. **Capability model defects/gaps.** Yes. The platform model is five booleans, not per-source,
   not refreshable for non-helper fields, and not used. The helper model is good but disconnected
   and can overstate (SMART). Fallback chains are mostly hardcoded statuses. Privileged/helper paths
   are not in `Platform`. Missing capabilities: other-user deep details, one-shot/structured SMART,
   service properties/actions, windows/AX, file→process, per-key sensors/fan control, GPU/NPU per
   process, packet capture, ES, launchd plists, hardware/users, cgroups/namespaces, disk
   mount/eject.
2. **Sampler over-honored.** Yes. Periodic is right for counters/deltas/charts; it is wrong for
   object details, SMART, service properties, windows, per-key sensors, hardware, and helper
   capabilities. The sampler re-samples details every 750 ms forever, SMART every 6 s, and helper
   task info per row per tick. There is no fresh-now API; Refresh only re-renders.
3. **One-shot absent.** Process details/actions are direct calls, but details are routed through
   one global snapshot with no request ID/deadline/cancel/per-kind, and actions are synchronous
   UI calls with no worker/helper routing. SMART, services, windows, sensors, connections,
   file→process are snapshot-only or missing.
4. **System Informer.** SI uses on-demand property pages, per-tab loading, handle/module queries,
   typed service actions, one-shot SMART, and a Refresh that forces provider updates. unix-informer
   uses one global details snapshot, all-domain fetches, CLI service actions, periodic SMART, and a
   no-op Refresh.
5. **Defect table and plan.** Sections 6 and 7. The plan preserves the snapshot core and adds
   capability/query/action seams incrementally; no rewrite, no plugins, no runtime CLI.
6. **Capability narrowing.** Closed `Platform` domains, closed `PrivilegedOp`, Debug-string
   capability IDs, string `ProcessAction`s, hardcoded source statuses, single-source snapshots,
   and snapshot-only `ProcessDetails` all narrow what can be added or queried. The wire-level
   `RequestOp::Unknown` is the one good extension seam; keep it and add a matching app-side typed
   dispatch.

---

## 10. Evidence index (quick lookup)

| Topic | File:line |
|---|---|
| `Platform` trait | `crates/uninformer-platform/src/lib.rs:47-97` |
| `ProcessSource::sample` | `crates/uninformer-platform/src/lib.rs:15-17` |
| `CapabilitySet` | `crates/uninformer-model/src/lib.rs:842-875` |
| `FieldState` | `crates/uninformer-model/src/lib.rs:16-19` |
| `ProcessDetails` | `crates/uninformer-model/src/lib.rs:533-549` |
| `ProcessAction` | `crates/uninformer-model/src/lib.rs:912-940` |
| `SourceStatus` | `crates/uninformer-model/src/lib.rs:897-903` |
| `Stores` / `request_details` | `crates/uninformer-sampler/src/lib.rs:186-203`, `:232-234` |
| Detail loop | `crates/uninformer-sampler/src/lib.rs:565-601` |
| Sampler cadences | `crates/uninformer-sampler/src/lib.rs:38`, `:460`, `:469-562` |
| Helper fallback | `crates/uninformer-sampler/src/lib.rs:63-137` |
| Helper `call()` | `crates/uninformer-app/src/helper.rs:91-94` |
| Helper capabilities UI | `crates/uninformer-app/src/helper.rs:251-358` |
| Helper ops trait | `crates/uninformer-sampler/src/lib.rs:30-36` |
| IPC timeout | `crates/uninformer-ipc/src/lib.rs:23` |
| `PrivilegedOp` | `crates/uninformer-ipc/src/lib.rs:29-38` |
| `OpCapability` | `crates/uninformer-ipc/src/lib.rs:84-122` |
| `RequestOp` / registry | `crates/uninformer-ipc/src/lib.rs:183-203`, `:235-266` |
| macOS capabilities | `crates/uninformer-platform-macos/src/lib.rs:718-731` |
| macOS details/actions | `crates/uninformer-platform-macos/src/lib.rs:2836-2971` |
| macOS CPU unavailable | `crates/uninformer-platform-macos/src/lib.rs:1064-1068` |
| macOS network source | `crates/uninformer-platform-macos/src/lib.rs:3581-3631` |
| macOS disk/SMART | `crates/uninformer-platform-macos/src/lib.rs:3853-4010` |
| Linux capabilities/service action | `crates/uninformer-platform-linux/src/linux.rs:35-48`, `:62-85` |
| Linux details | `crates/uninformer-platform-linux/src/linux.rs:2830-2911` |
| Linux flows/inode map | `crates/uninformer-platform-linux/src/linux.rs:1484-1486`, `:1580-1604` |
| Linux smaps reads | `crates/uninformer-platform-linux/src/linux.rs:262`, `:278`, `:326` |
| UI open details | `crates/uninformer-ui/src/lib.rs:1272-1288` |
| UI detail tabs | `crates/uninformer-ui/src/lib.rs:6476-6486` |
| UI detail request/close | `crates/uninformer-ui/src/lib.rs:6465-6474`, `:6496`, `:6613-6627` |
| UI service action CLI | `crates/uninformer-ui/src/lib.rs:5478-5594` |
| UI refresh | `crates/uninformer-ui/src/lib.rs:1344-1350`, `:1063-1067` |
| UI pages/actions | `crates/uninformer-ui/src/lib.rs:3362-3384`, `:5415-5440` |
| No-CLI canary | `crates/uninformer-app/tests/no_process_spawn.rs:20-28` |
| SMART helper | `crates/uninformer-helper/src/ops/smart.rs:33-69` |
| macOS helper dispatch | `crates/uninformer-helper/src/service_macos.rs:201-335` |
| Linux helper dispatch | `crates/uninformer-helper/src/service_linux.rs:188-223` |
| Intended architecture | `docs/research/03-architecture.md:105-120`, `:223-240`, `:334-336`, `:363-364`, `:386-398`, `:423-435`, `:675` |
| SI property pages | `docs/research/07-si-interactions-settings.md:506-515`, `:816`, `:873` |
| SI refresh | `docs/research/07-si-interactions-settings.md:63-65`, `:286-288` |
| SI handles/find | `docs/research/01-systeminformer.md:119`, `:140-146`, `:179-181` |
| Vitals SMART cache | `docs/research/11-vitals.md:129-130` |
