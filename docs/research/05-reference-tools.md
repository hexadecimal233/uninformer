# 05 — Reference tools: UX patterns and native data sources

Date: 2026-11-30
Purpose: study six system-monitor implementations for distinctive UX and native data acquisition, separate what unix-informer should adopt from what it must not (runtime CLIs, plugin loaders, estimates presented as measurements), and record where each gap was folded into `01-systeminformer.md` and `03-architecture.md`.

All repositories were cloned shallow and read at the commits below. Licenses matter: `syswatch`, `Stats`, and `bottom` are MIT; `btop` and `RustNet` are Apache-2.0; `mission-center` is GPL-3.0. unix-informer takes **design and API knowledge**, not code, from the GPL project.

| Tool | Repo (verified remote) | Commit | License | Role |
|---|---|---|---|---|
| syswatch | `github.com/matthart1983/syswatch` | `942b344` (2026-11-29) | MIT | macOS/Linux TUI; dense multi-panel view, history scrubbing, session recording, anomaly cards, macOS IOReport/SMC sampler |
| Stats | `github.com/exelban/stats` | `fa4235c` (2026-11-29) | MIT | macOS menu-bar monitor; per-module status items, popups, SMC/IOReport/IOKit data |
| btop | `github.com/aristocratos/btop` | `dff655f` (2026-11-28) | Apache-2.0 | C++ TUI; graph density/themes, presets, process tree/signal menu, correct macOS in-process collectors |
| RustNet | `github.com/domcyrus/rustnet` | `160b695` (2026-11-28) | Apache-2.0 | Rust network TUI; per-process connection attribution, DPI, capture export, PKTAP/eBPF backends |
| mission-center | fork: `github.com/Hoshino-Yumetsuki/mission-center`; upstream: `gitlab.com/mission-center-devs/mission-center` | fork `fd2af23` (2026-11-19) | GPL-3.0 | GTK4/Libadwaita Linux monitor + macOS port; performance-page IA, collector/UI split, services page |
| bottom | `github.com/ClementTsang/bottom` | `ed27699` (2026-11-29) | MIT | Rust TUI; customizable widget layout, basic mode, process table, time-series widgets |

Verification notes:

- **RustNet owner:** the active repository is `domcyrus/rustnet`; the crate is `rustnet-monitor` by `domcyrus` (crates.io). There is no other active owner for this project; the clone's `origin` points at `domcyrus/rustnet`.
- **mission-center:** `Hoshino-Yumetsuki/mission-center` is a **fork**, not upstream. Its README points to `gitlab.com/mission-center-devs/mission-center` and `missioncenter.io`; its `third_party/magpie/platform-macos/` and `run-macos.sh` are fork additions. Upstream is a GTK4/Libadwaita Linux application. Cite the fork only for macOS-port observations, never as the canonical project.
- **Stats helper:** the fan-control helper is a privileged `NSXPCListener` installed with legacy `SMJobBless` (`Kit/helpers.swift:1077-1300`, `SMC/Helper/main.swift`). It also uses a shell `ls` to check installation (`Kit/helpers.swift:1104`), which is exactly the pattern unix-informer rejects.

---

## 1. syswatch (matthart1983/syswatch)

### 1.1 What it is

A Rust/ratatui terminal monitor for macOS and Linux with twelve tabs: Overview, CPU, Memory, Disks, Filesystems, Procs, GPU, Power, Services, Net, Timeline, Insights (`README.md`). It offers Full/Lite/Dense views, 120-sample live history with scrubbing, session recording (`.swr`), snapshots/JSON, and heuristic anomaly cards. It is explicitly read-only and runs without sudo where possible.

### 1.2 Distinctive UX

- **Dense mode** (`--dense`, 130×44): CPU, memory, network, per-core activity, disk throughput and processes on one screen. The layout is a fixed grid of small panels, not cards (`src/ui/lite.rs`, `src/ui/chrome.rs`, `src/ui/graph.rs`).
- **History scrubbing**: ←/→ moves through the 120-sample ring; `End` returns to live; the chrome shows `LIVE`, `PAUSE`, `SCRUB` (`src/ui/chrome.rs:79-92`). This is the best interaction in the tool and is adopted for unix-informer charts.
- **Two graph styles**: solid block bars and btop-style braille area/dot plots with a right-bright/left-dim fade and optional dot grid (`src/ui/graph.rs:20-120`). The fade/grid aesthetic is adopted in spirit for dense monitor charts; the terminal glyphs are not.
- **Insights**: pure functions over history produce severity-ranked anomaly cards with a culprit process and a suggested tab (`src/insights/mod.rs:1-60`). Useful as a future “Insights” strip in the monitor; the current design only shows charts + top processes, so this is **not** adopted to avoid adding a tab that is not process-first.
- **Recording/diff**: `--record`, `--replay`, `snapshot --json`, `why`, `diff` (`README.md`) are valuable for diagnostics, but not part of the initial product surface; table/chart exports cover the need.

### 1.3 Data acquisition (what to keep / reject)

| Area | Implementation | Verdict |
|---|---|---|
| macOS power/GPU/fans | `macpow` crate: IOReport channels + AppleSMC (`src/collect/macos_sampler.rs`, `src/collect/power.rs`) | **Keep the API knowledge**: IOReport for energy/perf channels, SMC for fans/temps. unix-informer implements its own weak-linked IOReport/SMC wrappers with capability probes. |
| macOS process/memory/network counters | `sysinfo` crate + direct libc syscalls (`src/collect/collector.rs`, `src/collect/proc_memory.rs`) | **Keep**: sysinfo 0.40 is in-process sysctl/libproc on macOS; unix-informer prefers direct libproc/sysctl for detail but accepts sysinfo-style totals. |
| Per-process bandwidth | `nettop -P` subprocess (`src/collect/proc_bandwidth.rs`) | **Reject**. Use `NetworkStatistics` / pcblist + libproc / helper fallback. |
| Services | `launchctl list` / `systemctl` subprocess (`src/collect/services.rs`) | **Reject**. Use `launch_msg`/plist and systemd D-Bus. |
| GPU identity/stats | `system_profiler` + `ioreg` subprocess (`src/collect/gpu.rs:1-5,231-314`) | **Reject**. Use IOKit `IOAccelerator`/IOReport directly. |
| Battery/power source | `ioreg` + `pmset` subprocess (`src/collect/power.rs:82-102`) | **Reject**. Use IOKit `AppleSmartBattery` + IOPowerSources + SMC. |
| Disk SMART | optional `smart` feature, no stable in-process path | unix-informer attempts `IONVMeSMARTInterface`/`ATA` user clients and reports `DeviceNotSupported` when absent. |

The collector's bounded-subprocess helper (`src/collect/command.rs`) is a well-written anti-pattern: it proves how many Apple facts people reach for the CLI to obtain. unix-informer replaces each one with the framework named above.

### 1.4 Adopt / do not adopt

- Adopt: dense fixed grid, 18–22 px-equivalent compact rows, micro-sparklines in headers, history scrub with `LIVE/PAUSE/SCRUB`, 1 Hz sampler with a slower lane, per-core strip, top-process tables under charts.
- Do not adopt: terminal-only interaction, tab-everything IA, anomaly cards/recording in the first surface, any subprocess data path, color theme files.

---

## 2. Stats for macOS (exelban/stats)

### 2.1 What it is

A native Swift/AppKit menu-bar monitor with modules for CPU, GPU, RAM, Disk, Net, Sensors, Battery, Bluetooth, Clock, and Remote (`Modules/`). Each module can contribute a menu-bar item and a popup with charts, values and top processes.

### 2.2 Distinctive UX

- **Per-module status items**: `Kit/module/widget.swift:329` creates `NSStatusBar.system.statusItem(withLength:)`; each module chooses icon/text/graph and a popup. The menu bar is the primary surface; the popup is the detail.
- **Popup composition**: `Modules/CPU/popup.swift` uses a 180-sample line chart, column/pie variants, CPU details, per-core frequencies, and a top-process list; the popup is a compact panel, not a full window.
- **Module settings** include widget type, update interval, chart history, colors, and which values to show; charts are small and dense.
- **Privileged fan control** via an XPC helper (`SMC/Helper/*`, `Kit/helpers.swift:1077+`), installed only when the user enables fan control. The app otherwise reads sensors without root.

### 2.3 Data acquisition

| Area | Implementation | Verdict |
|---|---|---|
| CPU ticks/per-core | `host_statistics` / `host_processor_info`, `sysctlbyname` (`Modules/CPU/readers.swift:31-180`) | **Keep** exact APIs. |
| CPU temperature/power | SMC keys (`TC0D/TC0E/...`) and IOReport (`Modules/CPU/readers.swift:281-535`) | **Keep**: SMC where present, IOReport energy/performance channels otherwise. |
| GPU | IOKit `IOAccelerator` + IOReport (`Modules/GPU/reader.swift:64-330`) | **Keep**: `PerformanceStatistics` keys and IOReport `GPU Stats`/`Energy Model`. |
| Disk I/O | IOKit `IOBlockStorageDriver` `Statistics` (`Modules/Disk/readers.swift:248-308`) | **Keep**. |
| Disk capacity/volumes | `FileManager`/`getmntinfo` equivalents, DiskArbitration; `diskutil` only in helper paths | unix-informer uses `getfsstat`/DiskArbitration. |
| Sensors/fans | SMC read; helper writes (`Modules/Sensors`, `SMC/smc.swift`) | **Keep** read path; helper for writes. |
| Battery | IOKit `AppleSmartBattery`, IOPowerSources (`Modules/Battery/readers.swift:16-166`) | **Keep**. |
| Network | `getifaddrs`, `sysctl` route/interface data, CoreWLAN/SystemConfiguration (`Modules/Net/readers.swift`) | **Keep**; SSID needs Location TCC. |
| SAM/helper install | `SMJobBless` + `AuthorizationCreate`, shell `ls` check | **Reject the shell check and legacy bless**. unix-informer uses `SMAppService.daemon` + XPC peer requirement. |

### 2.4 Adopt / do not adopt

- Adopt: menu-bar-first interaction, dynamic graph/text icon, compact popup with chart + top processes + detail rows, per-module settings, capability-gated fan helper, small charts.
- Do not adopt: multiple permanent status items by default (one dynamic item with modes is cleaner and matches the owner requirement), Swift/AppKit UI, `SMJobBless` legacy install, shell checks, any per-module polling without a shared sampler.

---

## 3. btop (aristocratos/btop)

### 3.1 What it is

A C++ terminal resource monitor (continuation of bashtop/bpytop) with CPU/memory/network/temperature/disk graphs, process tree, signal menu, presets, themes, battery meter, and optional GPU support. macOS support is first-class.

### 3.2 Distinctive UX

- **Graph density**: braille/block graphs with selectable symbols, auto-scaling network graphs, gradients, and a fixed box layout; themes are data files.
- **Presets**: up to nine named box layouts, cycled with `p`; each preset selects boxes and sizes (`src/btop_config.cpp:86-95,477-520`). This is the closest TUI analogue to “workspaces”; unix-informer does not adopt arbitrary layout editing, but the monitor’s section switcher provides fixed, dense presets.
- **Process interaction**: tree view, follow process, pause list, detailed stats, send any signal, filter, sort (`src/btop_input.cpp:220-480`, README features). unix-informer adopts the tree, filter, pause and signal menu; “follow” is replaced by stable selection by `ProcessKey`.
- **Mouse support**: clickable key hints and scrolling in lists/menus (README). unix-informer uses native mouse behavior in tables and charts.
- **macOS collectors are correct**: `src/osx/btop_collect.cpp` uses libproc, Mach host statistics, `sysctl`, IOHID thermal services, IOReport, AppleSMC (`src/osx/smc.cpp:50-110`). No shelling out for stats.

### 3.3 Data acquisition

| Area | Implementation | Verdict |
|---|---|---|
| CPU/memory/processes | libproc, `host_statistics64`, `host_processor_info`, `sysctl` (`src/osx/btop_collect.cpp:239-770`) | **Keep** APIs. |
| GPU (Apple Silicon) | IOReport channels (`IOReportCopyChannelsInGroup`, `IOReportCreateSamples`, `IOReportCreateSamplesDelta`) (`btop_collect.cpp:78-97,210-330`) | **Keep**; weak-link + probe. |
| Sensors | IOHIDEventSystemClient thermal services + AppleSMC (`btop_collect.cpp:99-113,346-400`; `src/osx/smc.cpp`) | **Keep**; capability-dependent. |
| Battery | IOKit power sources | **Keep**. |
| GPU Linux | NVML/DRM sysfs, dynamic loading of vendor libs | unix-informer uses `nvml-wrapper`/sysfs directly (Rust), not dlopen of arbitrary libs. |
| Process signals | `kill(2)` from the TUI | **Keep** as a direct user action; helper for other users. |

### 3.4 Adopt / do not adopt

- Adopt: compact graph grammar (area + line overlays, fixed scale hints), per-core strip, process tree + signal menu + filter + pause, preset-like monitor sections, monospaced numeric alignment.
- Do not adopt: terminal rendering, theme file format, arbitrary box layout editor, keyboard-only modality, any dynamic library loading for GPU backends (unix-informer links NVML optionally at build time).

---

## 4. RustNet (domcyrus/rustnet)

### 4.1 What it is

A Rust network monitor (TUI + headless JSON) showing live TCP/UDP/QUIC connections with process attribution, application-protocol identification, filters, connection health, and PCAP/PCAPNG export. Runs on Linux, macOS, Windows and FreeBSD.

### 4.2 Distinctive UX

- **Connection-first table**: process, PID, remote/local, protocol, state, bandwidth, RTT/health, trend sparkline; responsive column hiding as the terminal narrows (`src/ui/connection_table.rs:1-120`).
- **Details pane** with per-connection metadata and protocol decoding; **filters** by process/address/port/protocol; **sections** (Connections, System, Details, Applications, Capture, Graphs) selected by a tab strip (`src/ui/sections.rs:1-40`).
- **DPI**: HTTP, TLS/SNI, DNS, SSH and QUIC identification from packet payloads; capture export with annotations (`README.md` highlights).
- **Privilege degradation is explicit**: PKTAP needs root; without it, process attribution falls back to `lsof` and the UI says so (`crates/rustnet-capture/src/lib.rs:23-46,215-292`).

### 4.3 Data acquisition

| Area | Implementation | Verdict |
|---|---|---|
| macOS process metadata | `proc_pidinfo`, `proc_pidpath`, `PROC_PIDTBSDINFO`/short BSD (`crates/rustnet-host/src/macos/process.rs:1-140`) | **Keep**. |
| macOS socket ownership | `/usr/sbin/lsof` fallback (`macos/process.rs`) | **Reject**. Use `NetworkStatistics` + `proc_pidfdinfo` + helper. |
| macOS capture/process metadata | pcap `pktap` device (linktype 149), root required (`crates/rustnet-capture/src/lib.rs:215-292`) | **Keep** as the helper capture path; unix-informer also parses with `etherparse`. |
| Linux attribution | eBPF socket maps (libbpf-rs) + procfs (`crates/rustnet-host/src/linux/ebpf/*`) | **Keep**; unix-informer uses `aya` + procfs. |
| Windows | ETW + IP Helper | Not applicable to unix-informer. |
| Protocol DPI | packet parsing in `rustnet-core` | **Keep** as the Packet Capture module’s parser; no per-packet data in the connection table unless capture is on. |

### 4.4 Adopt / do not adopt

- Adopt: connection table column order and responsive visibility, per-flow rates/total bytes, filter syntax, details pane, protocol labels, explicit “requires privilege” degradation, PKTAP/eBPF architecture, PCAP export.
- Do not adopt: TUI, lsof fallback, process attribution presented as measured when it is guessed (syswatch-style approximation), Windows/FreeBSD backends.

---

## 5. mission-center (fork Hoshino-Yumetsuki/mission-center; upstream GitLab mission-center-devs/mission-center)

### 5.1 What it is and which repo

Mission Center is a GTK4/Libadwaita resource monitor for Linux with CPU, memory, disk, network, GPU, fan, battery and services pages, plus an apps/processes table. The canonical source is **GitLab `mission-center-devs/mission-center`**; the GitHub repo studied here is a **fork** that adds a macOS port (`third_party/magpie/platform-macos/`, `run-macos.sh`, macOS `cfg` branches in UI/service code). The fork is useful for macOS porting observations but is not upstream.

### 5.2 Distinctive UX

- **Performance page IA**: a left device list (CPU, Memory, Disk, Network, GPU, Fan, Battery) and a right detail pane with a summary graph, per-core/per-device charts, and information panels (`src/performance_page/*`). The section list is explicit; charts are large but information-dense.
- **Summary graph** aggregates devices and groups network interfaces by kind (wired/wireless/VPN/virtual/other) (`src/performance_page/summary_graph.rs:1-90`). unix-informer adopts the grouping idea for the monitor’s network section and the interface table.
- **Apps page / process table**: name, PID, CPU, memory, swap, disk, network, GPU columns; selection action bar with Stop / Force Stop / Details (`src/table_view/mod.rs:100-270`, `process_action_bar.rs`); details dialog.
- **Services page**: systemd/OpenRC units with start/stop/restart and logs; on the macOS fork it shows only a capped subset of user launchd jobs because it shells out to `launchctl` (`src/services_page/mod.rs:98-108`, `third_party/magpie/platform-macos/src/services.rs`).
- **Minified summary view**: a small always-visible performance summary; interesting, but unix-informer’s monitor + tray cover it without a second window mode.

### 5.3 Architecture and data acquisition

- **Collector/UI split**: `src/magpie_client/` talks over nng IPC to a `magpie` collector (`third_party/magpie/`). This is a strong precedent for isolating sampling from UI, but unix-informer uses in-process threads + `ArcSwap` (no extra daemon) plus the privileged helper only for root operations.
- **macOS process data**: libproc + Mach time (`platform-macos/src/processes.rs:1-140`) — good.
- **macOS GPU**: IOReport FFI (`platform-macos/src/gpus.rs:190-330`) — good.
- **macOS network**: `getifaddrs`/`sysctl` for interface stats, but also `networksetup`/`netstat` subprocesses (`platform-macos/src/network.rs:178-216`) — **reject the subprocesses**.
- **macOS disks**: IOKit `IOBlockStorageDriver` stats, but `diskutil`/`ioreg` subprocesses for details (`platform-macos/src/disks.rs:182-306`) — **reject subprocesses**; keep IOKit stats.
- **macOS services**: `launchctl` subprocesses for list/start/stop (`platform-macos/src/services.rs`) — **reject**; use `launch_msg` + plist, helper for system domain.
- **macOS apps/about/battery**: `system_profiler`, `sw_vers`, `ioreg` (`about.rs`, `battery.rs`, `apps.rs`, `memory.rs`) — **reject**; use IOKit/SystemConfiguration/NSWorkspace.
- **Linux**: sysinfo/nvtop/procfs/netlink are in-process; service control via systemd/OpenRC subprocesses (`src/services_page`), of which systemd D-Bus is adopted and OpenRC control is dropped with a stated limitation.

### 5.4 Adopt / do not adopt

- Adopt: performance-page section IA (device list → detail), summary graph, network grouping by interface kind, process table columns (including disk/network/GPU), compact selection action bar, details dialog, services page structure.
- Do not adopt: GTK4/Libadwaita styling, nng collector daemon, any macOS CLI collector, capped/partial launchd lists, GPL code.

---

## 6. bottom (ClementTsang/bottom)

### 6.1 What it is

A Rust TUI system monitor with CPU/memory/network/temperature/disk-I/O time-series widgets, disk capacity/temperature/battery widgets, a process widget with tree/search/sort/kill, customizable layouts, themes, basic mode, and mouse support.

### 6.2 Distinctive UX

- **Customizable widget layout**: rows of widgets, per-widget configuration, expansion to a single widget, and a simple “basic mode” (`README.md`; `src/options/config/layout.rs`, `src/app/layout_manager.rs`). This is powerful but complex; unix-informer deliberately keeps a fixed main list and a fixed dense monitor grid with sections, because the owner requires a process-list-first surface.
- **Time-series widgets with zoom**: change the displayed time interval, legends, and per-widget options; unix-informer adopts the time-window selector and scrub, not arbitrary widget rearrangement.
- **Process widget**: sortable columns, search, tree mode, kill signals, and a detailed process view; unix-informer’s main list matches this behavior, with SI’s column catalog and details windows.
- **Keyboard-first + mouse**: unix-informer uses native table/mouse behavior plus a list-first keymap.
- **Widgets for disk capacity, temperature, battery**: unix-informer puts these in the monitor’s Disk/Sensors/Power sections and the hardware/disk pages.

### 6.3 Data acquisition

- `sysinfo = "=0.40.4"` with `component`, `disk`, `network`, `system`, `user` features (`Cargo.toml`), plus `nvml-wrapper` and `starship-battery` optional. `sysinfo` is in-process on macOS/Linux (sysctl/libproc/procfs), so it is an acceptable dependency, but unix-informer’s platform crates use the underlying APIs directly for detail and capability reasons.
- No runtime CLI path for core stats was found in the reviewed code.

### 6.4 Adopt / do not adopt

- Adopt: time-window zoom, process tree/search/kill, compact widget-like chart tiles, battery/temperature/disk widgets in the monitor, mouse+keyboard parity.
- Do not adopt: arbitrary layout editor, basic mode as a separate UI, TUI rendering, widget configuration schema.

---

## 7. Cross-tool comparison

| Concern | syswatch | Stats | btop | RustNet | mission-center | bottom | unix-informer decision |
|---|---|---|---|---|---|---|---|
| Landing surface | tabs | menu bar | fixed boxes | connection table | performance page | widget grid | **Process list** (owner requirement) |
| Process tree | list | popup top list | tree + follow | n/a | table | tree | SI-style tree/list; stable `ProcessKey` |
| Process details | tab drill-in | popup | detailed panel | connection details | dialog | detailed view | Non-modal per-process window with tabs |
| Charts | dense braille/bars + scrub | small popup charts | dense braille | trend sparklines | large detail charts | zoomable time series | Dense monitor popup + 96×18 toolbar strips + per-row sparklines |
| System monitor | tabs/dense | popups | boxes | graphs section | performance page | widgets | Separate singleton monitor window, 2×3 chart grid |
| Tray/status | none | NSStatusItem per module | none | none | none | none | One dynamic NSStatusItem/SNI with modes; no per-module clutter |
| Network | interface + estimated per-process (CLI) | interface | interface | per-process flows + DPI | interface + connections | interface | Per-process flows via NetworkStatistics/sock_diag; capture/DPI in helper |
| Sensors | macpow SMC/IOReport | SMC/IOReport/IOHID | SMC/IOHID/IOReport | n/a | fans/battery | temperature/battery | SMC/IOHID/IOReport/hwmon with capability probe; no fake values |
| GPU | IOReport/ioreg | IOAccelerator/IOReport | IOReport/NVML | n/a | IOReport/NVML | NVML | IOAccelerator/IOReport/DRM/NVML; per-process only where exposed |
| Disk SMART | optional/absent | disk stats | disk I/O | n/a | SMART via diskutil/CLI | disk I/O | IONVMeSMART/ATA ioctl, helper; explicit unsupported state |
| Battery | IOKit/pmset | IOKit | IOKit | n/a | IOKit/ioreg | battery crate | IOKit AppleSmartBattery/IOPowerSources; no CLI |
| History | 120 samples + recording | 180 samples | configurable | short trend | live charts | zoomable | 1 s ring + 5 min/1 h tiers + scrub |
| Alerts/insights | anomaly cards | notifications | none | connection health | none | none | Notification rules + highlight rules; no anomaly tab |
| Privileged helper | none (read-only) | SMJobBless XPC fan helper | none | root PKTAP/eBPF | none (Linux polkit) | none | SMAppService daemon + XPC; Linux systemd/polkit |
| CLI use for data | yes (reject) | helper install shell (reject) | no | lsof fallback (reject) | yes on macOS (reject) | no | **No runtime CLI anywhere** |

---

## 8. Gaps filled in the canonical docs

| Reference finding | Where incorporated |
|---|---|
| Dense multi-panel system view, 1 Hz sampling, history scrub, `LIVE/PAUSE/SCRUB` | `01` §5.3 (System Monitor), §5.8; `03` §7.2, §7.5 |
| Per-process network flows with process/PID/local/remote/proto/state/rates | `01` §5.7, §6.1 P6/N1/N2; `03` §5.4, module `network` |
| Network interface grouping by kind, interface table | `01` §5.3/§5.7; `03` module `network` |
| GPU utilization/memory/power, per-process where exposed, no fake VRAM | `01` §6.4 D4; `02` §7.2; `03` platform `gpu.rs` |
| Sensors/fans via SMC/IOHID/IOReport/hwmon, capability probe, no AppleSMC assumption | `01` §6.4 D6; `02` §2.1, §7.2; `03` platform `sensors.rs`/`smc.rs` |
| Disk SMART via IOKit user client / NVMe ioctl, explicit `DeviceNotSupported` | `01` §6.4 D3; `02` §7.2; `03` platform `smart.rs` |
| Battery/AC/health/power via IOKit/power_supply, no `pmset` | `01` §6.4 D7; `03` platform `power.rs` |
| Compact process table columns, action bar, details dialog | `01` §5.4, §5.7; `03` §7.3/§7.4 |
| Tray dynamic graph/text, popup/menu, 1 Hz | `01` §5.8; `03` §8 |
| Collector/UI separation | `03` §5 (samplers vs UI), not a separate daemon |
| Time-window zoom + process tree/search/kill | `01` §5.8; `03` §7.2/§7.3 |
| No-CLI rule and rejected patterns | `02` §6; `03` §1/§15 |

---

## 9. Anti-patterns explicitly rejected

1. **Runtime CLI collection.** Every studied tool except btop/RustNet-core/bottom has at least one macOS collector that shells out (`launchctl`, `ioreg`, `pmset`, `system_profiler`, `diskutil`, `networksetup`, `netstat`, `nettop`, `lsof`, `ss`). unix-informer replaces each with the framework/syscall listed in `02` §6 and enforces it with clippy + a canary test.
2. **Estimates presented as measurements.** syswatch multiplies interface throughput by connection count and labels it with `~`; unix-informer instead marks per-process rates unavailable unless they are measured (NetworkStatistics/eBPF), and shows connection counts otherwise.
3. **Plugin/DLL loading.** None of the studied tools copy System Informer’s DLL plugin model; unix-informer uses the static module registry.
4. **Extra collector daemon.** mission-center’s nng `magpie` split is sound engineering, but unix-informer already has a privileged helper; adding a second IPC daemon for unprivileged data increases failure modes. Sampling stays in-process; only privilege crosses a process boundary.
5. **GTK/libappindicator tray dependency on Linux.** `tray-icon`’s Linux backend pulls GTK/libappindicator; unix-informer uses `ksni` (pure D-Bus SNI) and `tray-icon` only on macOS.
6. **GPL code reuse.** mission-center is GPL-3.0; unix-informer uses its IA observations only, not code.
7. **Legacy `SMJobBless` + shell checks.** Stats’ helper install path is replaced by `SMAppService.daemon` and XPC peer code-signing requirements.
8. **Anomaly/insight tabs before the core list is excellent.** syswatch’s insights are well-designed but would dilute the process-list-first surface; notification/highlight rules cover the operational need.
