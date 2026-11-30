# 11 — Vitals (macOS): sensors, power, per-device UX

Date: 2026-11-30
Reference: `slawek19926/Vitals@933fa2f` (release 1.2.5.156, 2026-11-27), shallow clone at
`/tmp/vitals`. Vitals is GPL-3.0 (`LICENSE`); this document takes API facts and interaction
design only, no code. Vitals paths are relative to that checkout; unix-informer paths are
relative to this repository. All findings are research only; no app code is changed.

## 0. Summary

Vitals is the most complete open-source macOS reference for the parts unix-informer has not
built: an SMC sensor tree, power-rail verification, per-device performance pages, battery
detail, SMART presentation, threshold alerts, and a fixed-width menu bar.

Four findings change decisions in this repository:

1. **SMC reads are unprivileged on this host.** `docs/research/02-feasibility.md:56` and
   `docs/research/04-platform-recon.md:23` say there is no AppleSMC service on `Mac17,5`.
   That is wrong: `IOServiceMatching("AppleSMC")` matches
   `AppleSMCKeysEndpoint` at `IOService:/AppleARMPE/.../AppleSMCKeysEndpoint`, opens without
   privilege (`IOServiceOpen` returns 0), exposes 2506 keys, and returned
   `Tp01=78.969 °C`, `PSTR=13.549 W`, `PDTR=11.614 W`, `TB0T=35.600 °C`. Vitals relies on
   exactly this path (`Sources/SysCore/Sensors.cpp:128-192`). `ioreg -c AppleSMC` is the wrong
   probe: it does not match the endpoint subclass.
2. **IOReport “Energy Model” is not uniformly frozen.** CPU/ANE/DRAM channels returned 0 under
   load, but the `GPU Energy` channel returned 595–715 mJ per 1.2 s (about 0.5 W idle) on this
   non-root host. Vitals only sums channels named `GPU` and therefore shows no GPU power
   (`Sources/SysCore/Sensors.cpp:284-292`). The README’s blanket “frozen for everything except
   Apple’s tools” claim is too broad for this host.
3. **CPU/GPU frequency state is readable without `powermetrics`.** IOReport `CPU Stats`
   exposes per-cluster performance-state residency (`ECPU`, `ECPM`, `PCPU`, `PCPM`); `GPU Stats`
   exposes `GPUPH` P-states. Both are unprivileged and non-zero. Vitals instead takes clocks
   from a root `powermetrics` subprocess (`Sources/Helper/main.swift:13-35`), which unix-informer
   forbids.
4. **Per-process energy is a real counter, not just a heuristic.** `RUSAGE_INFO_V6.ri_energy_nj`
   returned 1.70 mJ idle and 3.83 J over a 1.97 s busy loop. Vitals reads `RUSAGE_INFO_V4`
   (`Sources/SysCore/SysInfo.cpp:192-199`) and approximates energy from CPU + disk + context
   switches (`Sources/App/Monitor.swift:20-36`, tooltip at
   `Sources/App/Controllers/ProcessesViewController.swift:219`).

What to adopt: SMC read path and key taxonomy, P/V/I rail verification, per-device pages,
sensor min/max tree, fresh-source precedence, fixed-width menu bar text, scrub-linked history.
What to reject: runtime CLI collection, `powermetrics`, per-metric menu bar clutter, the
17-item sidebar, flat 12×8 chart grid, and the phosphor/bloom theme zoo.

---

## 1. Feature inventory

### 1.1 Product surface

Vitals 1.2.5.156 has 18 lazily loaded controllers (`Sources/App/Controllers/MainWindowController.swift:5-24`,
`.../SidebarViewController.swift:48-70`), 17 content pages plus Settings: Summary, Performance,
Processes, Hardware/System Information, Services, Users, Power & Sensors, Apple Silicon,
Connections, Startup, Installed Apps, Drivers, Disk Space, Benchmarks, Bluetooth, Health,
and System Overview.

| Area | Vitals implementation | Missing vs System Informer | Missing vs unix-informer |
|---|---|---|---|
| CPU | Total/user/system; per-core graphs; P/E clusters; per-core kernel split | Column-level aggregate, per-thread CPU, CPU sets | Already equal or deeper (`SystemSample`, `CoreKind`) |
| GPU | `IOAccelerator` device/renderer/tiler %, memory use/alloc, per-device graph | Per-process GPU, engine queues, GPU page faults, GPU power history | unix-informer has only utilization/memory, no engine split |
| GPU per process | **Absent** (no column, no detail row) | SI ExtendedTools has it | Both absent; see §4.6 |
| Memory | app/wired/compressed/cached/free, swap, pressure level, page faults, compressor stats, memory graph | Working set/private/commit columns, memory regions, page-file detail | unix-informer has used/swap; no pressure/compressor breakdown |
| Disk I/O | Per physical disk: type, interconnect, NVMe/SATA/USB, link, capacity, read/write rates, queue busy, SMART | Per-file I/O, per-process disk bytes (SI has), disk history sparkline | unix-informer has per-disk rates and model/SMART string; no media taxonomy |
| Disk space | Parallel `getattrlistbulk` scan, treemap with zoom/drill, file-type ring, largest files, Trash | Volume shadow copies, file locks | Not in unix-informer; separate concern |
| Network | Per interface: type (Wi-Fi/Ethernet/BT PAN/hotspot/VPN), SSID, IPv4/6, MAC, MTU, link speed, media, errors/drops/collisions, rates; per-interface graph | Per-process byte rates, packet capture, DPI, connection latency | unix-informer has socket flows but only name/addresses/bytes/rates per interface |
| Connections | `lsof`-parsed TCP/UDP table grouped by app/destination, socket inspector, local/remote/listen filters | Kernel connection objects, owner module, ETW | unix-informer has direct libproc socket flows; Vitals is CLI |
| Battery/power | Percent, charging, AC, time-to-empty/full, cycles, design/nominal capacity, voltage, current, temperature, health, watts; SMC `PSTR`/`PDTR`/`PPBR` | Power scheme, energy impact per process, battery history | unix-informer has percent/charging only |
| Sensors/fans | Full SMC key tree: `T*` temperatures (CPU/GPU/ANE/memory/SSD/battery/ambient/VRM), `P*` power, `V*` voltage, `I*` current, `F*` fans; min/max; heat colouring | IOHID thermal services, per-sensor thresholds | unix-informer currently reports SMC `Denied`; no sensor tree |
| Thermal pressure | `ProcessInfo.thermalState` + hottest sensor + pressure graph | Throttle counters, fan curve | unix-informer has no thermal state |
| Processes | PPID tree, icons, CPU/mem/threads/disk R-W/energy/wakeups/time/path, quit/signal/nice/sample/inspect/follow, exited rows for 8 s, PID-reuse-safe actions | Threads/stacks, modules, handles, memory regions, Mach ports, tokens, mitigations, .NET, windows, wait chains | unix-informer has the deep process model; Vitals does not |
| Services | launchd jobs via `launchctl print`, actions through helper allowlist | Dependencies, triggers, recovery, service accounts | unix-informer has services + helper |
| Alerts/notifications | Thresholds for temperature, CPU, swap, memory pressure, free space, battery, one process; macOS notifications; 300-event log | Event filters, per-object notifications, file logging | unix-informer has no alert engine |
| Charts/history | In-memory 600 s ring, 30 top processes per sample, 60 fps scrolling, scrub/pin/range | Persisted tiers, export formats, per-row sparklines | unix-informer has hover tooltip and ring data; no pin/range or process rewind |
| Menu bar | Seven independent items (CPU, memory, GPU, temperature, network, disk, power), fixed width, simple/advanced popover, value/graph/both | Taskbar overlay, mini-info pinning | unix-informer tray has six metrics and modes; no power/fan item |
| Settings | ten sections, label + control + explanatory hint, profile presets, per-metric menu bar config, permissions/helper status | Policy/registry-style advanced tree | unix-informer has tabs; less explanatory copy |
| Benchmarks | CPU single/multi, memory bandwidth, sequential disk write/read, Metal GPU; history + CSV | None (SI has no benchmark suite) | Absent; not a monitoring requirement |
| Search | Global search across processes, disks, interfaces, sensors, pages; jumps to page and prefills filter | Cross-object property search | unix-informer has process filter; no global search |
| Cross-platform | macOS 13+ only | Windows-only | unix-informer adds Linux; Vitals cannot |

### 1.2 What Vitals is missing that matters

Against System Informer, the gaps are structural, not cosmetic: no thread/stack inspector, no
module list, no handle/FD table, no memory-region read/protect, no Mach port space, no token or
privilege editing, no integrity/mitigation/verification columns, no per-process GPU or network
throughput, no service dependency graph, no device tree with properties, no kernel/ETW
equivalent, no wait chains, no window explorer, no symbol provider, no plugin or remote agent,
and no column aggregation. It also has no persisted multi-tier history and no per-row
sparklines.

Against unix-informer, Vitals has no Linux, no process-detail tabs, no direct socket-flow
model, no code-signature/mitigation columns, no hardware device tree, and no MCP/agent surface.
It does have the sensor/power/SMART/alerts/menu-bar breadth that unix-informer has not yet
implemented.

---

## 2. Architecture

### 2.1 Targets and modules

`Package.swift:5-70` defines six targets; four matter here:

| Target | Language | Role |
|---|---|---|
| `SysCore` | C++17, plain C API | libproc, sysctl, Mach, IOKit, AppleSMC, IOReport (`Sources/SysCore/include/SysCore.h:1-181`) |
| `Vitals` | Swift + AppKit | UI, `Monitor` sampler, theme, localization, health, alerts, updater, controllers/views/widgets |
| `VitalsHelper` | Swift executable + `SysCore` | root LaunchDaemon: process list, `powermetrics`, launchd actions, priority |
| `HelperKit` | Swift library | XPC protocol, command runner, peer trust, admin check |

`Sources/App` is 17.1k Swift LOC; `Sources/SysCore` is 1.9k C++ LOC. There is no plugin system,
no Electron, no third-party runtime dependency, and no separate collector daemon.

### 2.2 Sampling pipeline

`Monitor` is a singleton (`Sources/App/Monitor.swift:444-520`):

- one serial `DispatchSourceTimer` at the user interval (default **0.1 s**, options
  0.1/0.25/0.5/1/2 s, `:473-478`), with 20 ms leeway; 200 ms leeway and
  `max(interval, 1 s)` in background (`:505-517`);
- a second serial `auxQueue` for expensive SMC and XPC reads so the main tick does not drift
  (`:444-447`);
- each domain has its own cadence: processes 0.5 s, SMC/IOReport power 0.9 s, temperatures
  2.4 s hot / 8 s cold, `P*/V*/I*/F*` keys 2.8 s hot / 12 s cold, disks 2 s, interfaces 0.5 s
  (`:522-528`, `:592`);
- snapshots are posted on the main queue as `NotificationCenter.snapshotUpdated`; pages are
  created lazily and refresh only when visible;
- history is a 600 s ring with the top 30 processes per sample (`:440-443`);
- expensive side reads are cached: SMART 60 s TTL (`Sources/App/DiskDetails.swift:45-63`),
  `system_profiler` memory description once at startup (`Monitor.swift:480-499`).

This is a sound “one owner per domain, immutable snapshot” shape, close to unix-informer’s
sampler design. The weakness is that every domain still runs through one `Snapshot` struct at
the fastest interval, even when only one page is visible.

### 2.3 Data-source map

| Domain | API / syscall | Vitals location |
|---|---|---|
| Process list | `sysctl(CTL_KERN,KERN_PROC_ALL)`, `proc_pidpath` | `Sources/SysCore/SysInfo.cpp:134-176` |
| Per-process CPU/mem/disk | `proc_pid_rusage(RUSAGE_INFO_V4)`, `proc_pidinfo(PROC_PIDTASKINFO)` | `SysInfo.cpp:188-209` |
| CPU ticks | `host_processor_info(PROCESSOR_CPU_LOAD_INFO)` | `SysInfo.cpp:240-278` |
| Memory | `host_statistics64(HOST_VM_INFO64)`, `sysctl vm.swapusage`, `kern.memorystatus_*` | `SysInfo.cpp:282-327` |
| Disks / volumes | IOKit `IOBlockStorageDriver`, `IOMedia`, `getfsstat` | `SysInfo.cpp:381-598` |
| Battery | `IOPSCopyPowerSourcesInfo`, `AppleSmartBattery` properties | `SysInfo.cpp:603-688` |
| Interfaces | `getifaddrs` + `if_data`, IOKit MAC fallback | `SysInfo.cpp:691-780` |
| GPU | IOKit `IOAccelerator` `PerformanceStatistics` | `SysInfo.cpp:789-870` |
| Hardware | `sysctl hw.*`, `machdep.cpu.*`, `kern.*`, IORegistry | `SysInfo.cpp:871-892` |
| SMC | `AppleSMC` user client: `#KEY`, read-index, key-info, read-bytes | `Sources/SysCore/Sensors.cpp:32-33`, `:113-192` |
| IOReport | `dlopen` of `libIOReport.dylib`, `Energy Model` delta | `Sensors.cpp:229-318` |
| ANE identity | recursive IORegistry scan for `ANEDevicePropertyNumANECores` | `Sensors.cpp:392-411` |
| Wi-Fi/VPN | CoreWLAN, CoreLocation, `SCDynamicStore`; `scutil --nc` via CLI | `Sources/App/NetworkInfo.swift:80-170` |
| SMART | `diskutil info -plist` via CLI | `Sources/App/DiskDetails.swift:64-88` |
| Services | `launchctl print` via CLI | `Sources/App/Controllers/ServicesViewController.swift:97-99` |
| Connections | `lsof -nP -iTCP -iUDP` via CLI | `.../ConnectionsViewController.swift:222` |
| System info | `system_profiler -json` via CLI | `.../SystemInfoViewController.swift:176` |
| Security | `csrutil`, `fdesetup`, `spctl`, `defaults` via CLI | `.../SystemOverviewViewController.swift:182-185` |
| Users | `dscl`, `who` via CLI | `.../UsersViewController.swift:180-205` |
| Drivers | `kmutil`, `systemextensionsctl` via CLI | `.../DriversViewController.swift:177-219` |
| Startup | `launchctl print-disabled`, `osascript` via CLI | `.../StartupViewController.swift:91-117` |
| Bluetooth | CoreBluetooth + `ioreg` CLI for battery | `.../BluetoothViewController.swift:228` |
| Helper power | `/usr/bin/powermetrics -i 1000 --samplers cpu_power,gpu_power,ane_power -f plist` | `Sources/Helper/main.swift:13-35` |

The measurement core is genuinely native. The long tail of peripheral pages is not.

### 2.4 Runtime CLI subprocesses (all forbidden for unix-informer data)

Vitals shells out for both data and actions. Data-producing commands observed:

| Command | Purpose | Location |
|---|---|---|
| `/usr/bin/powermetrics` | CPU/GPU/ANE watts and clocks, root helper | `Sources/Helper/main.swift:13-35` |
| `/usr/sbin/system_profiler` | memory description; full system-info tree | `Monitor.swift:490`; `SystemInfoViewController.swift:176` |
| `/usr/sbin/diskutil` | disk info + SMART | `DiskDetails.swift:64` |
| `/usr/sbin/lsof` | connection table; per-process FD/socket counts | `ConnectionsViewController.swift:222`; `ProcessesViewController.swift:745-746` |
| `/bin/ps` | process inspect sheet | `ProcessesViewController.swift:744` |
| `/bin/launchctl` | service list, startup disabled state | `ServicesViewController.swift:97-99`; `StartupViewController.swift:91-95` |
| `/usr/sbin/scutil` | VPN service list | `NetworkInfo.swift:99` |
| `/usr/sbin/ipconfig` | DHCP server/lease | `NetworkInfo.swift:204-206` |
| `/usr/sbin/ioreg` | Bluetooth battery | `BluetoothViewController.swift:228` |
| `/usr/bin/pmset` | power mode | `PerformanceViewController.swift:1006` |
| `/usr/bin/kmutil`, `/usr/bin/systemextensionsctl` | loaded kexts/extensions | `DriversViewController.swift:177-219` |
| `/usr/bin/csrutil`, `/usr/bin/fdesetup`, `/usr/sbin/spctl`, `/usr/bin/defaults` | SIP/FileVault/Gatekeeper/firewall | `SystemOverviewViewController.swift:182-185` |
| `/usr/bin/dscl`, `/usr/bin/who` | users/sessions | `UsersViewController.swift:180-205` |
| `/usr/bin/sample` | process sample | `ProcessesViewController.swift:734` |

Actions and updater paths also use `osascript`, `open`, `codesign`, and `launchctl`
(`Sources/App/HelperClient.swift:168-169`, `Updater.swift:212-250`). The action paths are
user-initiated and are not the same violation as polling; the data paths are exactly what
unix-informer’s clippy canary forbids.

### 2.5 Privilege, helper, signing, sandbox

- The app has **no entitlements file** and **no App Sandbox** key in `Resources/Info.plist.in`;
  it is a normal unsandboxed AppKit app. It is built with hardened runtime:
  `codesign --options runtime` (`build.sh:71-73`).
- Two privilege paths: install the LaunchDaemon, or relaunch the whole app as administrator
  (`SettingsViewController.swift:194-204`, `AppDelegate.swift:309-310`).
- Helper installation prefers `SMAppService.daemon` and falls back to legacy `SMJobBless`
  (`HelperClient.swift:48-160`). The helper bundle embeds `SMAuthorizedClients` with the team
  OU (`Resources/Helper-Info.plist.in:8-12`); the app declares `SMPrivilegedExecutables`
  (`Resources/Info.plist.in:20-24`).
- XPC peer trust is derived from the app’s own signature, not a caller-supplied team
  (`HelperKit/RuntimeSupport.swift:93-121`), and each connection must be root or an
  administrator (`HelperAccess`, `:137-155`). The listener sets a code-signing requirement
  (`Sources/Helper/main.swift:180-197`).
- Helper commands are restricted: launchd verbs are an enum allowlist, domains must match the
  caller UID, labels are validated (`HelperKit.swift:17-45`, `RuntimeSupport.swift:124-134`).
  Process priority and service actions recheck caller identity; process actions carry a
  `(pid, startTimeMicros)` identity (`ProcessActions.swift:7-27`).
- Releases are signed with an Apple Development certificate, **not notarized** (`README.md`
  “Privileges”). The updater verifies signature/team/bundle before install
  (`Updater.swift:212-250`). A personal team cannot install `SMAppService` daemons, hence the
  `SMJobBless` fallback; this is why Vitals asks for an Apple Developer membership.
- There is no sandbox, no App Store path, and no way to install the helper from an ad-hoc
  signature. unix-informer’s Developer ID + notarized, unsandboxed model is the right one;
  Vitals’ `SMJobBless` fallback should not be copied.

### 2.6 Correctness and freshness patterns worth keeping

`PowerReadings` timestamps the **acquisition**, not the display: 6 s max age, helper sample
wins over local IOReport, stale samples are flagged, and absent data stays absent
(`Sources/App/PowerReadings.swift:5-45`). `Snapshot.powerStale` and `powerSource` are exposed
to the UI. The performance page explicitly explains why fields show “—” on macOS 26/27
(`PerformanceViewController.swift:234`, `:317`). This is the correct model for
`FieldState::Unavailable(reason)`.

---

## 3. UI/UX

### 3.1 Window, navigation, settings

- Main window 1240×800, min 980×640, `NSSplitViewController`, sidebar 210 px, 30 px rows,
  unified toolbar with global search and sidebar tracking separator
  (`MainWindowController.swift:118-190`).
- Settings is a category list (220 px, 30 px rows) plus a scrolling card column; each row is
  label + control + explanatory hint, grouped by ten icon-headed sections (Appearance, Charts,
  Alerts, Menu bar, Processes, Permissions, Helper, Startup, Desktop panels, About)
  (`SettingsViewController.swift:54-291`). The “Profile” preset maps Oszczędny/Standard/
  Diagnostyczny to 2 s / 0.5 s / 0.1 s and animation settings (`:91-98`).
- Performance uses a fixed 330 px subsystem list with 60 px cells and a detail pane; per-disk
  and per-interface cells are inserted after their parent and re-indexed when devices appear
  or disappear (`PerformanceViewController.swift:74-120`, `:414-566`). Each device gets its own
  graph.
- Summary is four meters (CPU/GPU/TEMP/RAM), a CPU graph, top-15 process table, memory graph,
  and four tiles (network/disk/GPU/power) (`SummaryViewController.swift:47-110`). This is a
  useful “glance page” pattern, but it duplicates the Performance page.

### 3.2 Menu bar and popovers

- One `NSStatusItem` per enabled metric, not one merged item; fixed width measured from the
  longest representative text so readings do not shift neighbours (`StatusItemController.swift:79-94`;
  `Widgets/FloatingWidgets.swift:71-108`). Monospaced 10.5 pt, 4 px horizontal padding.
- Network has an optional two-row layout drawn as a template image with monospaced 9 pt text
  (`StatusItemController.swift:15-43`).
- Values are padded to fixed character widths; colour is subsystem accent, then warning at
  65 %, critical at 85 % of a per-metric normalized level (`FloatingWidgets.swift:54-69`,
  `:92-107`).
- Clicking opens a transient popover: headline value, 64 px graph (180 samples), key/value
  rows, top-process or device list, and Open/Settings/Quit. “Detailed” adds a 420 px scroll of
  grouped readings; width 330 simple / 360 detailed (`Widgets/MenuBarPopover.swift:28-120`).
- Up to seven independent, opt-in items (default: none, `Prefs.swift:100-110`) is more chrome
  than needed. unix-informer should keep per-metric items available but default to one/two;
  the fixed-width padding and threshold colours are the reusable parts.

### 3.3 Charts

`GraphView` uses Core Animation layers and a shared ticker (`Views/GraphView.swift`):

- scrolling is phase-based: each new sample translates the plot by one step over ~88 % of the
  sampling interval, so 60 fps motion is continuous without re-pathing every frame (`:127-150`,
  `:286-315`);
- grid is **12×8** (4×3 compact), axis labels 100/50/0 %, 34 px left pad for the percent axis,
  labels 10.5 pt (9 pt compact) (`:198-224`, `:153-157`);
- fill is flat alpha 0.10 (0.12–0.16 in modern style), optional wide translucent “glow” stroke
  instead of CoreGraphics shadow, line 1.6–2.0 px (`:25`, `:245-263`);
- Y range is fixed percent, auto-scaled to 1/2/5/10 × 10^n, or auto-range over history with
  25 % headroom (`:428-446`);
- history mode: first click pins a time cursor and activates scrub, mouse move tracks the
  nearest sample, drag selects a range, second click at the same point or double-click clears;
  cursor stays when the pointer leaves. It reports sample indices from the right to the page,
  which rewinds the top-process list (`:55-75`, `:374-425`).
- It has **no numeric tooltip**; the only feedback is cursor lines and the rewound table.

Against `docs/research/08-chart-spec.md`, this is under-specified: flat fill instead of the SI
gradient, 12×8 grid instead of a light 4×4/8×4, no hover value readout, and no per-series
legend interaction. Keep 08’s fill/gradient and hover tooltip; borrow only phase scrolling and
pin/drag semantics.

### 3.4 Density, icons, themes

- SF Symbols throughout, 13–14 pt, template images for menu bar; text uses SF Pro (or Avenir
  Next in “TMOG” style); numbers are monospaced.
- Two visual systems: “Modern macOS” (12 px cards, shadow, thin lines, system accent) and
  “Classic VFD” (segmented LED bars, glow, subsystem-coloured borders) (`Theme.swift:1-80`,
  `SettingsViewController.swift:86-89`). Display modes add mono/green/amber/blue phosphor,
  saturation/bloom sliders and HDR boost (`Theme.swift:8-40`, `ColorsPopoverController.swift`).
- This is a theme zoo, not a design system. unix-informer should keep one semantic token set
  with light/dark variants and a single accent policy; no phosphor modes.

### 3.5 Sensor presentation

The Power & Sensors page is the strongest UI idea in the app
(`PowerFreqViewController.swift:139-305`):

- one outline tree rooted at the machine model, then CPU/GPU/ANE/memory/storage/battery/power/
  other/fans;
- temperature groups by SMC prefix (`Tp*`, `Te*`, `Tg*`, `TB*`, `Tm*`, `TM*`, `TH*`, remainder);
- each row is value + session min + session max, with “reset min/max”;
- fixed ranges for percentages and watts, adaptive ranges for rails, inverted ranges for
  battery level and spare blocks;
- heat colouring from a per-key temperature range; stable values do not flash;
- unavailable leaves show a localized “Unavailable”, not a fake zero (`:350-380`);
- keys have best-effort friendly names plus the raw key in parentheses (`:313-327`).

Weaknesses: hardcoded scales (`PSTR`/`PDTR` fixed 0–45 W, battery flow 0–40 W) misrender on
desktop Macs; grouping by prefix is heuristic; fans are read-only.

### 3.6 Adopt / reject

**Adopt**

1. SMC sensor tree with value/min/max, fixed/adaptive/inverted ranges, and per-key heat.
2. P/V/I rail verification before showing watts/volts/amps.
3. Per-device performance cells with their own graph, driven by stable device keys.
4. Scrub that rewinds the top-process list to the selected sample.
5. Fixed-width monospaced menu-bar text; warning/critical colour thresholds; two-row network.
6. Acquisition-time freshness, source precedence, and explicit “—”/reason for missing power.
7. Settings rows with one-line explanatory hints and monitoring-profile presets.
8. Global search that jumps to the owning page and prefills the filter.
9. Accessibility description on graph menu-bar images.
10. PID-reuse-safe action identity rechecked immediately before the syscall.

**Reject**

1. Any CLI data collection, especially `powermetrics`, `system_profiler`, `diskutil`, `lsof`,
   `launchctl`, `ps`, `scutil`, `ioreg`, `pmset`, `kmutil`, `csrutil`, `dscl`.
2. Root `powermetrics` for clocks; use IOReport state residency instead.
3. Seven independent menu-bar items as a default posture; one dynamic item plus opt-in extras.
4. 12×8 chart grid, flat fill, and 60 fps layer scrolling as defaults.
5. Phosphor/bloom/HDR theme modes and two parallel visual systems.
6. 17-item sidebar with per-device pages; prefer modules and contextual lists.
7. Hardcoded watt scales and a hardcoded marketing-name table.
8. Proxy “energy impact”/“wakeups” where real counters exist.
9. `SMJobBless` fallback; use `SMAppService` only, with a clear “helper unavailable” state.
10. `system_profiler` just to label RAM type.

---

## 4. Extension opportunities for unix-informer

Each item names the source evidence and the macOS feasibility. “Unavailable” means
`FieldState::Unavailable(reason)` / `SourceState::Denied|Unsupported`, never a zero.

### 4.1 Read-only SMC in-process (highest value)

**Evidence.** Vitals opens `AppleSMC`, caches key info, enumerates `#KEY`, reads `T*` (excluding
`T*SP` setpoints, only `flt `/`sp78`, 5–125 °C), and reads `P*`/`V*`/`I*`/`F*`
(`Sensors.cpp:32-33`, `:87-122`, `:165-192`, `:415-444`). Local probe: service
`AppleSMCKeysEndpoint`, `IOServiceOpen` kr=0, 2506 keys, `Tp01=78.969 °C`,
`PSTR=13.549 W`, `PDTR=11.614 W`, `TB0T=35.600 °C`.

**Feasibility.** Read is unprivileged; only writes need root. Implement a read-only
`MacSensorSource` path in `uninformer-platform-macos`; keep `uninformer-helper/src/ops/smc.rs`
for writes. Capability-probe once; if `IOServiceMatching("AppleSMC")` fails, report
`Unsupported(no AppleSMC endpoint)`, not a global “no sensors”. Fanless hosts simply have no
`F*` keys.

**Do not copy Vitals’ defects.** Its decoder has no `fpe2`/`fp2e` branch even though the fan
filter accepts `fpe2` (`Sensors.cpp:38-120` vs `:433`); fans of that type are silently dropped.
Its `readKeys` allocates a 2506-entry array and rescans every key for each prefix every 2.8 s
(`Monitor.swift:574-579`). Cache the filtered key lists and key info once.

### 4.2 Power-rail verification and fans

**Evidence.** Vitals pairs `P<sfx>` with `V<sfx>` and `I<sfx>`, requires
`|P − V·I| ≤ max(0.25 W, 60 % of V·I)`, range-checks 0–500 W / 0–60 V / 0–50 A, and latches a
rail once verified (`Monitor.swift:156-176`). This is a good defense against mis-typed SMC keys
being shown as watts.

**Feasibility.** Pure arithmetic over SMC values. Show unverified keys in a separate
“unverified” group or hide them; never assign a unit without the check. For fan control:
Vitals does not implement it; SMC writes require root and the helper already has a write path.
If added, make it explicit, clamp to `F0Mn`/`F0Mx` when present, restore on exit, and report
`Unsupported` when the model ignores writes. Fan write keys are unverified on this fanless
host; do not ship a guessed key list.

### 4.3 Frequency state without `powermetrics`

**Evidence.** IOReport `CPU Stats` (62 channels) exposes `CPU Complex Performance States` with
states `IDLE`, `V0P5`…`V5P0` for `ECPU`/`ECPM`, and 18 states for `PCPU`/`PCPM`; residency
counters were non-zero unprivileged. `GPU Stats` (173 channels) exposes `GPU Performance States`
`GPUPH` with `P1`…`P11` residency.

**Feasibility.** Same `dlopen` + subscription API Vitals already uses, but call
`IOReportStateGetCount/GetNameForIndex/GetResidency` on the state channels. Compute
residency percentages over the sampling interval; expose a per-cluster histogram and the
dominant state. Do **not** convert `VxPy`/`Px` names to MHz without a verified voltage-state
table; label them as performance states. This removes the `powermetrics` dependency for clocks.

### 4.4 GPU energy (correct Vitals’ blind spot)

**Evidence.** In `Energy Model` on this host, `CPU Energy`, `ANE`, `DRAM`, and the channel
literally named `GPU` returned 0 mJ; `CPU Energy` stayed 0 under four busy loops. The channel
named `GPU Energy` returned 595–715 mJ per 1.2 s (≈0.5 W) unprivileged, repeatably. Vitals
matches only `n == "GPU"` and then sets `available=false` if CPU+GPU+ANE+DRAM are all zero
(`Sensors.cpp:284-292`), so it discards the working channel.

**Feasibility.** Parse each channel name and unit (`mJ`, `uJ`, `nJ`), sum only channels that
are non-zero and recognized; expose `gpu_watts` from `GPU Energy`. Keep CPU/ANE/DRAM power
`Unavailable(frozen counters)` unless a channel proves otherwise. This is a capability probe
per channel, not a platform-wide verdict.

### 4.5 Per-process energy (real, already modeled)

**Evidence.** `rusage_info_v6.ri_energy_nj` is at `values[40]` in the existing Rust mirror
(`crates/uninformer-platform-macos/src/lib.rs:985-1005`) and is already populated. Probe:
1,695,774 nJ idle; +3,828,960,270 nJ over 1.97 s busy (≈1.9 W). Vitals uses V4 and a proxy
instead (`SysInfo.cpp:192-199`, `Monitor.swift:20-36`).

**Feasibility.** Compute a per-process energy rate from the delta between samples and show it
as mW or J/s; for other users, use the helper. This is measured, not estimated, so it can
replace the proxy “energy impact”. Caution: the Rust `RusageInfoV6` mirror is **424 bytes**
(`uuid` + 51×u64) while the kernel struct is **464 bytes**; index 40 is inside the current
mirror, but any tail field read (or trusting the call) requires enlarging the mirror first.
`proc_pid_rusage` has no size argument and the kernel ABI struct is 464 bytes, so a 424-byte
buffer is a latent overflow.

### 4.6 Per-process GPU: do not ship yet

**Evidence.** `task_power_info_v2.task_gpu_utilisation` exists in the SDK. Own-process probe
returned 0 before and after 300 Metal compute dispatches (≈1 s of GPU work), so the field is
not populated for an ordinary process on this host. Vitals does not attempt it.

**Decision.** Keep `gpu_percent` `Unavailable(no verified per-process GPU source)`. Do not
derive a percentage from GPU energy or from aggregate utilization. Revisit only if a helper/
entitlement path demonstrably increments a per-task counter. This is a negative result that
prevents fake data; it does not narrow the GPU page.

### 4.7 GPU memory, engines, temperature

**Evidence.** `IOAccelerator.PerformanceStatistics` on this host exposes
`Device Utilization %`, `Renderer Utilization %`, `Tiler Utilization %`,
`In use system memory` (838 MB), `Alloc system memory` (4.05 GB), `Allocated PB Size`.
Vitals reads the utilization and both memory keys (`SysInfo.cpp:830-850`) and exposes them as
separate `memUsed`/`memAlloc` values, with no total.

**Feasibility.** Add `renderer_percent`, `tiler_percent`, `memory_in_use`, `memory_allocated`
to `GpuRecord`/`GpuSnapshot`. Leave `memory_total` unavailable on unified memory rather than
using “Alloc” as total. GPU temperature from `GPU Stats/Temperature` returned err=10 on this
host; use SMC `Tg*` if present, else `Unavailable`.

### 4.8 Battery and power source

**Evidence.** Vitals reads `IOPSCopyPowerSourcesInfo` for percent, charging, AC, time-to-empty/
full, health, then `AppleSmartBattery` for cycle count, design/nominal capacity, voltage,
amperage, temperature (`SysInfo.cpp:603-688`). Watts = `|mA|·mV/1e6`
(`Monitor.swift:96-101`). This host is a desktop with no battery, so the desktop path must be
`Unavailable(no battery)` rather than zero.

**Feasibility.** Extend the existing battery percent/charging fields with the same fields;
keep `PSTR` (system) and `PDTR` (DC input) as separate SMC power records. Keep the 6 s
freshness/precedence rule from `PowerReadings`.

### 4.9 Network interface detail and VPN/SSID

**Evidence.** Vitals distinguishes Wi-Fi/Ethernet/Bluetooth PAN/hotspot/VPN, reads
`SCDynamicStore` for service names and addresses, CoreWLAN for SSID, and falls back to IOKit
for the MAC because `getifaddrs` hides it (`NetworkInfo.swift:80-170`, `SysInfo.cpp:688-780`).
It also reads MTU, link speed, media, errors, drops, collisions (`SysInfo.cpp:724-780`).

**Feasibility.** `getifaddrs`/`if_data` gives the counters; `SystemConfiguration`
(`SCNetworkServiceCopyAll`, `SCDynamicStore`) gives service/VPN names without `scutil`; CoreWLAN
gives SSID but requires Location TCC, so keep it `Denied(TCC)` when not granted. Extend
`NetworkInterface` with `kind`, `mac`, `mtu`, `link_speed_mbps`, `media`, `rx_errors`,
`tx_errors`, `drops`, `collisions`, `ssid`, `vpn_name`. This is a visible-data upgrade without
touching the flow model.

### 4.10 Disk media taxonomy and SMART without `diskutil`

**Evidence.** Vitals enumerates `IOMedia` whole disks and `IOBlockStorageDriver` statistics,
exposing BSD name, product, interconnect, SSD/HDD, NVMe/SATA/USB/card-reader, PCIe link,
capacity, internal/removable (`SysCore.h:70-98`, `SysInfo.cpp:381-580`). Its SMART fields come
from `diskutil info -plist`: status, temperature (K), power-on hours, power cycles, percentage
used, available spare, unsafe shutdowns, media errors, data units read/written ×512000
(`DiskDetails.swift:7-90`).

**Feasibility.** Keep the media taxonomy (already partly in `DiskRecord`). Read SMART through
`IONVMeSMARTInterface::SMARTReadData` / `IOATASMARTInterface` in the helper
(`uninformer-helper/src/ops/smart.rs` already exists), not `diskutil`. Map the same fields into
`DiskRecord.smart` as structured values; USB bridges that do not expose it stay
`Unsupported(DeviceNotSupported)`.

### 4.11 Thermal pressure, health, and alert rules

**Evidence.** Vitals exposes `ProcessInfo.thermalState`, `kern.memorystatus_vm_pressure_level`,
`kern.memorystatus_level`; health checks cover free space, SMART, battery, thermal, memory,
load, zombies, and security. Alerts require a condition to persist 5 s, repeat no more than
every 600 s, keep a 300-event log, and use `UNUserNotificationCenter` only after opt-in
(`Sources/App/Alerts.swift:24-119`; `SystemHealth.swift:48-175`).

**Feasibility.** Add `thermal_state`, `memory_pressure_level`, `memory_free_percent`,
`compressed_bytes`, `wired_bytes` to `SystemSample`; implement the alert engine in the sampler/
UI with rule IDs and event log. Security checks that need CLI (`csrutil`, `fdesetup`, `spctl`)
must be replaced by framework/sysctl equivalents or reported `Unavailable`; do not copy the
CLI calls.

### 4.12 Menu bar additions

**Evidence.** Vitals’ seven modules include temperature and power, each with fixed-width text,
threshold colour, and a popover with value/graph/both (`FloatingWidgets.swift:5-120`;
`MenuBarPopover.swift:28-120`). uninformer’s tray already has CPU/Memory/Network/Disk/GPU/
Sensors with Graph/Text/Both (`crates/uninformer-tray/src/lib.rs:41-100`).

**Feasibility.** Add `TrayMetric::Power` (system watts) and optionally `Fan`; keep `Sensors`
configurable to a named sensor (hottest/CPU/GPU). Adopt fixed-width padding and warn/critical
colours; do not adopt seven-default items. The popover can reuse the existing chart hover
model plus a pinned range.

### 4.13 History scrub tied to the process list

**Evidence.** Vitals keeps 600 s of samples with the top 30 processes per sample
(`Monitor.swift:440-443`) and, when the chart cursor is pinned, replaces the top-process table
with the selected generation or averages the selected range
(`SummaryViewController.swift:136-137`, `:394-470`). unix-informer’s
`HistoryData` currently stores only series arrays (`crates/uninformer-model/src/lib.rs:323-338`)
and the UI hover only previews a value (`crates/uninformer-ui/src/lib.rs:4805-4835`).

**Feasibility.** Extend `HistoryData` with a bounded process-summary ring (key, name, CPU,
memory, generation) and add pinned-range state to `ChartState`; when pinned, the process table
queries the ring instead of the live `ProcessTable`. Keep the live table one click away. This
is the strongest interaction idea in Vitals and is cheap because the sampler already stamps
generations.

### 4.14 ANE identity, not utilization

**Evidence.** Vitals scans IORegistry `DeviceProperties` for
`ANEDevicePropertyNumANECores` and `ANEDevicePropertyTypeANEArchitectureTypeStr`
(`Sensors.cpp:392-411`); local `ioreg` shows `16` cores and `h17`. It does not claim ANE
utilization; it labels “power-gated blocks” and refuses to turn that into a percentage
(`PerformanceViewController.swift:230-234`).

**Feasibility.** Add ANE core count/architecture as `HardwareNode` metadata. Do not add an ANE
“usage” percentage unless a real counter is found; ANE power is `Unavailable` on this host.

### 4.15 Scope note

Benchmarks, the disk-space treemap, Bluetooth, installed apps, startup items, and driver
lists are real Vitals features but are separate products from a System Informer-class monitor.
Nothing in this study argues for removing them from unix-informer’s roadmap; they are simply
not evidence for the sensor/power extension above.

---

## 5. Implementation checklist (no code)

| # | Change | Files |
|---:|---|---|
| 1 | Add sensor metadata: `key`, `category`, `group`, unit, session min/max, `verified`, `available reason`; keep per-key `SourceState`. | `crates/uninformer-model/src/lib.rs` |
| 2 | Extend `GpuRecord`/`GpuSnapshot` with renderer/tiler %, `memory_in_use`, `memory_allocated`, P-state residency; leave `memory_total` unavailable when unified. | `crates/uninformer-model/src/lib.rs` |
| 3 | Extend `NetworkInterface` with kind, MAC, MTU, link speed, media, errors/drops/collisions, SSID, VPN name. | `crates/uninformer-model/src/lib.rs` |
| 4 | Extend `DiskRecord`/SMART with interconnect, medium, architecture, link, internal/removable, NVMe fields (temperature K, hours, cycles, % used, spare, unsafe shutdowns, media errors, data units). | `crates/uninformer-model/src/lib.rs` |
| 5 | Extend `SystemSample`/battery with thermal state, memory pressure/free percent, compressed/wired, time-to-empty/full, cycles, design/nominal capacity, voltage/current/temperature/watts. | `crates/uninformer-model/src/lib.rs` |
| 6 | Add read-only SMC module: `#KEY`/read-index/key-info/read-bytes, cached key list and key info, `flt`/`sp78`/`fpe2`/`fp2e`/`ui*`/`si*`/`ioft`, `T*`/`P*`/`V*`/`I*`/`F*` filters. | new `crates/uninformer-platform-macos/src/smc.rs`; wire `MacPlatform::sensor_source` in `.../lib.rs` |
| 7 | Move SMC read off the helper; keep only SMC write behind `SmcWrite`; no `powermetrics` anywhere. | `crates/uninformer-helper/src/ops/smc.rs`, `crates/uninformer-ipc/src/lib.rs` |
| 8 | Add IOReport module: guarded `dlopen`, Energy Model delta with unit parsing, `GPU Energy` only, CPU/GPU state residency; capability probe per channel; zero means `Unavailable`, not 0 W. | new `crates/uninformer-platform-macos/src/ioreport.rs`; reuse `crates/uninformer-helper/src/ops/ioreport.rs` only for diagnostics |
| 9 | Populate per-process energy from `RUSAGE_INFO_V6.ri_energy_nj` delta; enlarge `RusageInfoV6` to the 464-byte ABI before any tail field; keep `gpu_percent` unavailable until verified. | `crates/uninformer-platform-macos/src/lib.rs` |
| 10 | Add GPU memory/engine keys from `IOAccelerator.PerformanceStatistics`; add disk media taxonomy from `IOMedia`/`IOBlockStorageDriver`. | `crates/uninformer-platform-macos/src/lib.rs` |
| 11 | Replace CLI-backed detail sources with frameworks: SystemConfiguration for VPN/service names, CoreWLAN for SSID (TCC), `IONVMeSMARTInterface` for SMART, libproc for FDs/sockets, launchd API for jobs. | `crates/uninformer-platform-macos/src/lib.rs`; `crates/uninformer-helper/src/ops/{smart,launchd}.rs` |
| 12 | Add per-domain cadence and capability gating: cheap 1 s, processes 0.5–1 s, SMC 2–8 s, IOReport 1 s, disks/interfaces 2 s; skip domains that are `Unavailable`; pause hidden windows. | `crates/uninformer-sampler/src/lib.rs` |
| 13 | Add the sensor tree panel: groups, value/min/max, fixed/adaptive/inverted ranges, heat colour, reset; localize “Unavailable”. | `crates/uninformer-ui/src/lib.rs` |
| 14 | Add pinned chart scrub and process rewind: extend `ChartState` with pinned range; extend `HistoryData` with a top-N process ring. | `crates/uninformer-ui/src/lib.rs`, `crates/uninformer-model/src/lib.rs`, `crates/uninformer-sampler/src/lib.rs` |
| 15 | Add tray `Power` (and optional `Fan`) metric; fixed-width monospaced text, warn/critical colours; keep the default item count low. | `crates/uninformer-tray/src/lib.rs` |
| 16 | Add alert engine: rule IDs, 5 s sustain, 600 s repeat, 300-event log, opt-in notifications. | `crates/uninformer-sampler/src/lib.rs` / `crates/uninformer-ui/src/lib.rs` |
| 17 | Packaging: remain unsandboxed, Developer ID + notarized; `SMAppService` only, no `SMJobBless` fallback; verify helper peer by signing requirement. | `packaging/macos/Info.plist`, `.../uninformer.entitlements`, `crates/uninformer-helper/src/service_macos.rs` |
| 18 | Tests: SMC type/decode fixtures, rail verification, IOReport delta/unit parser, missing-service and frozen-channel behavior, energy delta monotonicity, 464-byte rusage ABI. | `crates/uninformer-platform-macos/src/`, `crates/uninformer-sampler/src/` |

---

## Appendix A — Local probe evidence (2026-11-30, macOS 27.3, Mac17,5, uid 501)

| Probe | Result |
|---|---|
| `IOServiceGetMatchingService("AppleSMC")` | class `AppleSMCKeysEndpoint`, path `.../smc@FC600000/.../AppleSMCKeysEndpoint` |
| `IOServiceOpen(AppleSMC)` | `kr=0x0`, connection opened |
| `#KEY` read | 2506 keys; type `ui32` |
| `Tp01`, `PSTR`, `PDTR`, `TB0T` | 78.969 °C, 13.549 W, 11.614 W, 35.600 °C |
| `F0Ac` | key not found (fanless host) |
| IOReport `Energy Model` | 93 channels; CPU/ANE/DRAM/`GPU` = 0 mJ; `GPU Energy` = 595–715 mJ per 1.2 s |
| IOReport `CPU Stats` | 62 channels; `ECPU` 7 states, `PCPU` 18 states, non-zero residency |
| IOReport `GPU Stats` | 173 channels; `GPUPH` 16 states, `P1`–`P3` non-zero, `P4`–`P11` zero at idle |
| `GPU Stats/Temperature` | `err=10` for all temperature channels |
| `rusage_info_v6.ri_energy_nj` | 1,695,774 nJ idle; +3,828,960,270 nJ over 1.97 s busy |
| `task_power_info_v2.task_gpu_utilisation` | 0 before and after 300 Metal dispatches |
| `sizeof(rusage_info_v6)` | 464 bytes; uninformer mirror is 424 bytes |

Probes were temporary C programs run outside the repository; no probe file or build artifact
is part of this change.

## Appendix B — Document corrections required outside this file

`docs/research/02-feasibility.md:56` and `docs/research/04-platform-recon.md:23` should be
corrected: AppleSMC is present and readable on this host. The correct statement is “the
AppleSMC endpoint is present via `IOServiceMatching`, read-only SMC is unprivileged, and only
fan/SMC writes need the helper; `ioreg -c AppleSMC` is not a valid presence test.”

Similarly, `docs/research/02-feasibility.md:55` says per-process GPU is only
`AGCInfo.fLastSubmissionPID`-style private data; that remains unproven, and
`task_gpu_utilisation` did not increment in the probe, so the current `Unavailable` state is
correct rather than a gap to close by guessing.
